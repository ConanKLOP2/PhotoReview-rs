//! Rust-only: `WicMerger`, the exposure blend. Most tests use a fake decoder and a fake encoder over an in-memory file
//! system; the last ones decode and write synthetic JPEGs in a `TempRoot` with WIC.
#![cfg(windows)]

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use pr_app::coordinators::export::ExportFailure;
use pr_app::coordinators::merge::{
    MergeFailure, MergeKind, MergeOptions, MergePhoto, MergeRequest, MergeStage, Merged, Merger,
};
use pr_core::abstractions::{FileStat, FileSystem, SourceReader};
use pr_core::diagnostics::metrics::ReviewMetrics;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_imaging::decode_types::{
    DecodeBox, DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, ImageInfo, PlatformImage,
};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::exif_summary::{ExifRational, ExifSummary};
use pr_imaging::memory_headroom::{MemoryInfo, MemoryInfoSource};
use pr_imaging::merge::pano_geometry::{focal_from_35mm, to_cylinder};
use pr_imaging::pixel_memory::PixelBufferImageCodec;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::service::{PreviewImage, PreviewImageService, PreviewServiceConfig};
use pr_platform_win::wic::cache_adapters::WicPreviewPayloadCodec;
use pr_platform_win::wic::cache_image::encode_jpeg;
use pr_platform_win::wic::decoder::WicDirectDecoder;
use pr_platform_win::wic::export_exif::{ExportExif, insert_exif};
use pr_shell::composition::exporter::FullRawDecode;
use pr_shell::composition::merger::{MERGE_CACHE_BYTES, Restore, WicMerger, trim_previews};
use pr_test_support::{FakeFileSystem, FaultInjectionFileSystem, FaultKind, FaultPlan, FsOp, TempRoot};

const A: &str = r"C:\photos\a.jpg";
const B: &str = r"C:\photos\b.jpg";
const C: &str = r"C:\photos\c.jpg";
const JPEG: [u8; 4] = [0xFF, 0xD8, 0xFF, 0xD9];
const GIB: i64 = 1024 * 1024 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the fake decoder makes of one path.
#[derive(Clone)]
struct Shot {
    /// Size of the photo, as its header says it.
    size: (i32, i32),
    /// Grey of the left and of the right half.
    grey: (u8, u8),
    /// The exposure time is one over this.
    speed: Option<u32>,
    degraded: bool,
}

impl Shot {
    fn grey(value: u8) -> Self {
        Self {
            size: (64, 48),
            grey: (value, value),
            speed: None,
            degraded: false,
        }
    }

    fn at_speed(value: u8, speed: u32) -> Self {
        Self {
            speed: Some(speed),
            ..Self::grey(value)
        }
    }
}

/// Runs when a header is read, with the path.
type HeaderHook = Box<dyn Fn(&Path) + Send + Sync>;

#[derive(Default)]
struct Decoder {
    shots: HashMap<PathBuf, Shot>,
    on_header: Option<HeaderHook>,
    /// Cancelled while decoding.
    cancels: Option<CancelToken>,
    /// The box of every decode.
    boxes: Mutex<Vec<DecodeBox>>,
}

impl Decoder {
    fn of(shots: &[(&str, Shot)]) -> Self {
        Self {
            shots: shots
                .iter()
                .map(|(path, shot)| (PathBuf::from(path), shot.clone()))
                .collect(),
            ..Self::default()
        }
    }

    fn shot(&self, path: &Path) -> Result<&Shot, DecodeError> {
        self.shots.get(path).ok_or(DecodeError::Format {
            message: "not a picture".to_owned(),
        })
    }
}

impl ImageDecoder for Decoder {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        lock(&self.boxes).push(request.decode_box());
        if let Some(cancel) = &self.cancels {
            cancel.cancel();
        }
        let shot = self.shot(&request.path)?;
        let (width, height) = shot.size;
        // A big photo is stood in for by a small picture: only its box and its original size matter.
        let (across, down) = (width.min(64), height.min(48));
        let mut pixels = PixelBuffer::allocate(across, down, PixelLayout::Bgr32).expect("allocate");
        for (index, pixel) in pixels.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
            let column = i32::try_from(index).expect("small") % across;
            let value = if column < across / 2 { shot.grey.0 } else { shot.grey.1 };
            pixel.copy_from_slice(&[value, value, value, 255]);
        }
        let bytes = pixels.byte_count();
        let options = DecodedImageOptions {
            downscaled: across < width,
            original_width: width,
            original_height: height,
            is_degraded_fallback: shot.degraded,
            exif: shot.speed.map(|speed| ExifSummary {
                exposure_time: Some(ExifRational::new(1, speed)),
                ..ExifSummary::default()
            }),
            ..DecodedImageOptions::default()
        };
        let image = DecodedImage::new(PlatformImage::Pixels(Arc::new(pixels)), across, down, bytes, options)
            .expect("decoded image");
        Ok(Arc::new(image))
    }

    fn read_info(&self, path: &str) -> Result<ImageInfo, DecodeError> {
        if let Some(hook) = &self.on_header {
            hook(Path::new(path));
        }
        let (width, height) = self.shot(Path::new(path))?.size;
        Ok(ImageInfo::new(width, height))
    }
}

/// Size and pixels handed to the fake encoder.
type Encoded = Arc<Mutex<Vec<((i32, i32), Vec<u8>)>>>;

fn memory(available: i64) -> Arc<dyn MemoryInfoSource> {
    Arc::new(move || MemoryInfo {
        total_available: available,
        load: 0,
    })
}

fn merger_with(
    file_system: Arc<dyn FileSystem>,
    decoder: Arc<Decoder>,
    memory: Arc<dyn MemoryInfoSource>,
) -> (WicMerger, Encoded) {
    merger_full_raw(file_system, decoder, memory, Box::new(|_: &str, _: &CancelToken| None))
}

fn merger_full_raw(
    file_system: Arc<dyn FileSystem>,
    decoder: Arc<Decoder>,
    memory: Arc<dyn MemoryInfoSource>,
    full_raw: FullRawDecode,
) -> (WicMerger, Encoded) {
    let encoded = Encoded::default();
    let seen = Arc::clone(&encoded);
    let merger = WicMerger::new(file_system, decoder, full_raw, Box::new(|_: &str| None), memory).with_encoder(
        Box::new(move |pixels: &PixelBuffer, _quality: i32, _exif: &ExportExif| {
            lock(&seen).push((
                (pixels.width(), pixels.height()),
                pixels.bytes().expect("bytes").to_vec(),
            ));
            Ok(JPEG.to_vec())
        }),
    );
    (merger, encoded)
}

fn merger(file_system: Arc<dyn FileSystem>, decoder: Decoder) -> (WicMerger, Encoded) {
    merger_with(file_system, Arc::new(decoder), memory(16 * GIB))
}

fn disk(paths: &[&str]) -> Arc<FakeFileSystem> {
    let disk = Arc::new(FakeFileSystem::new());
    for path in paths {
        disk.add_file(path, path.as_bytes());
    }
    disk
}

fn request(file_system: &dyn FileSystem, paths: &[&str]) -> MergeRequest {
    MergeRequest {
        photos: paths
            .iter()
            .map(|path| MergePhoto {
                path: (*path).to_owned(),
                stat: file_system.get_file_stat(Path::new(path)).unwrap_or(FileStat {
                    length: 1,
                    last_write_utc: DateTimeUtc::MIN,
                }),
                turns: 0,
            })
            .collect(),
        options: MergeOptions {
            align: false,
            ..MergeOptions::default()
        },
    }
}

fn run(merger: &WicMerger, request: &MergeRequest) -> Result<Merged, MergeFailure> {
    merger.merge(request, &CancelToken::new(), &|_| {})
}

fn read(file_system: &dyn FileSystem, path: &Path) -> Vec<u8> {
    let mut bytes = Vec::new();
    file_system
        .open_read_shared(path, 4096)
        .expect("open")
        .read_to_end(&mut bytes)
        .expect("read");
    bytes
}

/// The blue channel at `(x, y)`.
fn pixel(encoded: &Encoded, x: usize, y: usize) -> u8 {
    let encoded = lock(encoded);
    let ((width, _), bytes) = &encoded[0];
    let width = usize::try_from(*width).expect("width");
    bytes[(y * width + x) * 4]
}

fn three_greys() -> Decoder {
    Decoder::of(&[(A, Shot::grey(40)), (B, Shot::grey(120)), (C, Shot::grey(220))])
}

#[test]
fn a_blend_is_published_in_merged_and_the_sources_are_only_read() {
    let disk = disk(&[A, B, C]);
    let before: Vec<_> = [A, B, C].map(|path| disk.get_file_stat(Path::new(path))).into();
    let (merger, encoded) = merger(disk.clone(), three_greys());
    let stages = Mutex::new(Vec::new());

    let merged = merger
        .merge(&request(&*disk, &[A, B, C]), &CancelToken::new(), &|stage| {
            lock(&stages).push(stage);
        })
        .expect("merge");

    assert_eq!(merged.path, PathBuf::from(r"C:\photos\Merged\b-blend.jpg"));
    assert_eq!((merged.width, merged.height, merged.bytes), (64, 48, 4));
    assert!(!merged.reduced);
    assert!(!merged.preview_only);
    let read_bytes = u64::try_from(A.len() + B.len() + C.len()).expect("small");
    assert_eq!(merged.source_bytes_read, read_bytes);
    let value = pixel(&encoded, 20, 20);
    assert!((41..220).contains(&value), "{value}");
    let stages = lock(&stages);
    assert_eq!(stages.first(), Some(&MergeStage::Reading { done: 0, total: 3 }));
    assert!(stages.iter().any(|stage| matches!(stage, MergeStage::Blending { .. })));
    assert_eq!(stages.last(), Some(&MergeStage::Writing));
    assert_eq!(disk.count(FsOp::Delete), 0);
    assert_eq!(disk.count(FsOp::OpenAppend), 1, "only the temp file is written");
    for (path, stat) in [A, B, C].into_iter().zip(before) {
        assert_eq!(disk.get_file_stat(Path::new(path)), stat);
        assert_eq!(read(&*disk, Path::new(path)), path.as_bytes());
    }
}

#[test]
fn the_reference_is_the_middle_exposure() {
    let disk = disk(&[A, B, C]);
    let decoder = Decoder::of(&[
        (A, Shot::at_speed(200, 25)),
        (B, Shot::at_speed(40, 400)),
        (C, Shot::at_speed(120, 100)),
    ]);
    let (merger, _) = merger(disk.clone(), decoder);

    let merged = run(&merger, &request(&*disk, &[A, B, C])).expect("merge");

    assert_eq!(merged.path, PathBuf::from(r"C:\photos\Merged\c-blend.jpg"));
}

#[test]
fn the_stored_quarter_turn_is_applied_clockwise() {
    let disk = disk(&[A, B]);
    let half = Shot {
        grey: (40, 200),
        ..Shot::grey(0)
    };
    let (merger, encoded) = merger(disk.clone(), Decoder::of(&[(A, half.clone()), (B, half)]));
    let mut turned = request(&*disk, &[A, B]);
    for photo in &mut turned.photos {
        photo.turns = 1;
    }

    let merged = run(&merger, &turned).expect("merge");

    assert_eq!((merged.width, merged.height), (48, 64));
    // The left half is at the top after a clockwise turn.
    assert!(pixel(&encoded, 24, 8) < 80);
    assert!(pixel(&encoded, 24, 56) > 160);
}

#[test]
fn photos_of_different_turned_sizes_are_refused() {
    let disk = disk(&[A, B]);
    let upright = Shot {
        size: (48, 64),
        ..Shot::grey(90)
    };
    let (merger, _) = merger(disk.clone(), Decoder::of(&[(A, Shot::grey(90)), (B, upright)]));
    let mut mixed = request(&*disk, &[A, B]);

    assert_eq!(run(&merger, &mixed), Err(MergeFailure::SizesDiffer));
    assert_eq!(disk.all_files().len(), 2);

    // Turned, the second photo is as large as the first.
    mixed.photos[1].turns = 1;
    assert!(run(&merger, &mixed).is_ok());
}

#[test]
fn a_missing_and_a_changed_photo_are_refused() {
    let disk = disk(&[A, B]);
    let (merger, encoded) = merger(disk.clone(), three_greys());

    assert_eq!(run(&merger, &request(&*disk, &[A, C])), Err(MergeFailure::PhotoMissing));
    let seen = request(&*disk, &[A, B]);
    disk.add_file(B, b"another picture at the same path");
    assert_eq!(run(&merger, &seen), Err(MergeFailure::Changed));
    assert!(lock(&encoded).is_empty());
    assert_eq!(disk.all_files().len(), 2);
}

#[test]
fn a_photo_that_changes_after_its_header_was_read_is_not_decoded() {
    let disk = disk(&[A, B]);
    let changing = disk.clone();
    let mut decoder = three_greys();
    // The header of the last photo is read after that of the first.
    decoder.on_header = Some(Box::new(move |path: &Path| {
        if path == Path::new(B) {
            changing.add_file(A, b"rewritten by another program");
        }
    }));
    let decoder = Arc::new(decoder);
    let (merger, _) = merger_with(disk.clone(), decoder.clone(), memory(16 * GIB));

    assert_eq!(run(&merger, &request(&*disk, &[A, B])), Err(MergeFailure::Changed));
    assert!(lock(&decoder.boxes).is_empty());
}

#[test]
fn a_degraded_decode_and_an_unreadable_picture_are_refused() {
    let disk = disk(&[A, B, C]);
    let degraded = Shot {
        degraded: true,
        ..Shot::grey(90)
    };
    let (merger, _) = merger(disk.clone(), Decoder::of(&[(A, Shot::grey(90)), (B, degraded)]));

    assert_eq!(run(&merger, &request(&*disk, &[A, B])), Err(MergeFailure::ReducedOnly));
    assert!(matches!(
        run(&merger, &request(&*disk, &[A, C])),
        Err(MergeFailure::Decode(_))
    ));
    assert_eq!(disk.all_files().len(), 3);
}

#[test]
fn photos_without_common_features_do_not_overlap() {
    let disk = disk(&[A, B, C]);
    let (merger, encoded) = merger(disk.clone(), three_greys());
    let mut aligned = request(&*disk, &[A, B, C]);
    aligned.options.align = true;

    let result = run(&merger, &aligned);

    assert_eq!(
        result,
        Err(MergeFailure::NoOverlap {
            name: "a.jpg".to_owned()
        })
    );
    assert!(lock(&encoded).is_empty());
    assert_eq!(disk.all_files().len(), 3);
}

#[test]
fn the_number_of_photos_is_limited() {
    let disk = disk(&[A]);
    let (merger, _) = merger(disk.clone(), three_greys());

    assert_eq!(run(&merger, &request(&*disk, &[A])), Err(MergeFailure::TooFewPhotos));
    assert_eq!(run(&merger, &request(&*disk, &[A; 8])), Err(MergeFailure::TooLarge));
}

#[test]
fn without_free_memory_nothing_is_decoded() {
    let disk = disk(&[A, B]);
    let decoder = Arc::new(three_greys());
    let (merger, _) = merger_with(disk.clone(), decoder.clone(), memory(GIB));

    assert_eq!(
        run(&merger, &request(&*disk, &[A, B])),
        Err(MergeFailure::NotEnoughMemory)
    );
    assert!(lock(&decoder.boxes).is_empty());
}

#[test]
fn a_tight_budget_decodes_at_the_planned_size_and_a_cancel_stops_there() {
    let disk = disk(&[A, B, C]);
    let large = Shot {
        size: (4000, 3000),
        ..Shot::grey(90)
    };
    let cancel = CancelToken::new();
    let mut decoder = Decoder::of(&[(A, large.clone()), (B, large.clone()), (C, large)]);
    decoder.cancels = Some(cancel.clone());
    let decoder = Arc::new(decoder);
    // 128 MiB above the reserve.
    let (merger, encoded) = merger_with(disk.clone(), decoder.clone(), memory(GIB + GIB / 8));

    let result = merger.merge(&request(&*disk, &[A, B, C]), &cancel, &|_| {});

    assert_eq!(result, Err(MergeFailure::Canceled));
    assert_eq!(*lock(&decoder.boxes), [DecodeBox::new(2528, 1896)]);
    assert!(lock(&encoded).is_empty());
    assert_eq!(disk.all_files().len(), 3);
}

#[test]
fn the_cache_is_trimmed_for_the_blend_and_restored_after_a_failure() {
    let disk = disk(&[A, B]);
    let log = Arc::new(Mutex::new(Vec::new()));
    let record = Arc::clone(&log);
    let (merger, _) = merger_with(disk.clone(), Arc::new(three_greys()), memory(GIB));
    let merger = merger.with_cache_trim(Box::new(move || {
        lock(&record).push("trim");
        let record = Arc::clone(&record);
        Restore::new(move || lock(&record).push("restore"))
    }));

    assert!(run(&merger, &request(&*disk, &[A, B])).is_err());

    assert_eq!(*lock(&log), ["trim", "restore"]);
}

#[test]
fn a_disk_failure_reports_write_and_leaves_nothing_behind() {
    let disk = disk(&[A, B]);
    let faulty = Arc::new(FaultInjectionFileSystem::new(disk.clone()));
    // The first change is the Merged folder, the second the temp file.
    faulty.arm(Some(FaultPlan {
        at: 2,
        kind: FaultKind::FailOnce,
    }));
    let (merger, _) = merger(faulty, three_greys());

    let result = run(&merger, &request(&*disk, &[A, B]));

    assert!(matches!(result, Err(MergeFailure::Write(_))), "{result:?}");
    assert_eq!(disk.all_files().len(), 2);
    assert!(!disk.directory_exists(Path::new(r"C:\photos\Merged")));
}

#[test]
fn raw_previews_are_reported() {
    let (first, second) = (r"C:\photos\a.cr3", r"C:\photos\b.cr3");
    let disk = disk(&[first, second]);
    let decoder = Decoder::of(&[(first, Shot::grey(60)), (second, Shot::grey(180))]);
    let (merger, _) = merger(disk.clone(), decoder);

    let merged = run(&merger, &request(&*disk, &[first, second])).expect("merge");

    assert!(merged.preview_only);
}

#[test]
fn every_other_photo_takes_part_where_the_reference_is_clipped() {
    for (first, last) in [(100, 255), (255, 100)] {
        let disk = disk(&[A, B, C]);
        // The reference, B, is clipped: only one of the others shows the scene.
        let decoder = Decoder::of(&[(A, Shot::grey(first)), (B, Shot::grey(255)), (C, Shot::grey(last))]);
        let (merger, encoded) = merger(disk.clone(), decoder);

        run(&merger, &request(&*disk, &[A, B, C])).expect("merge");

        let value = pixel(&encoded, 20, 20);
        assert!((95..=115).contains(&value), "{value} from {first}, 255, {last}");
    }
}

#[test]
fn a_reduced_blend_turns_the_decode_box_and_says_so() {
    let disk = disk(&[A, B, C]);
    let large = Shot {
        size: (4000, 3000),
        ..Shot::grey(90)
    };
    let decoder = Arc::new(Decoder::of(&[(A, large.clone()), (B, large.clone()), (C, large)]));
    // 128 MiB above the reserve.
    let (merger, encoded) = merger_with(disk.clone(), decoder.clone(), memory(GIB + GIB / 8));
    let mut turned = request(&*disk, &[A, B, C]);
    for photo in &mut turned.photos {
        photo.turns = 1;
    }

    let merged = run(&merger, &turned).expect("merge");

    // Planned at 2028 x 2704 upright; the box is applied before the quarter turn.
    assert_eq!(*lock(&decoder.boxes), [DecodeBox::new(2704, 2028); 3]);
    assert_eq!((merged.width, merged.height), (48, 64));
    assert!(merged.reduced);
    assert_eq!(lock(&encoded)[0].0, (48, 64));
}

const RAW_A: &str = r"C:\photos\a.cr3";
const RAW_B: &str = r"C:\photos\b.cr3";
const RAW_C: &str = r"C:\photos\c.cr3";

/// What a full decode gives: every pixel of the sensor, whatever box was planned.
fn sensor_image(width: i32, height: i32) -> PreviewImage {
    let mut pixels = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    pixels.bytes_mut().expect("bytes").fill(90);
    let bytes = pixels.byte_count();
    let image = DecodedImage::new(
        PlatformImage::Pixels(Arc::new(pixels)),
        width,
        height,
        bytes,
        DecodedImageOptions::default(),
    )
    .expect("decoded image");
    Arc::new(image)
}

#[test]
fn a_full_raw_decode_is_resized_to_the_planned_size() {
    let disk = disk(&[RAW_A, RAW_B]);
    // A thin picture keeps the blend small while the full decode still leaves most of the width of the previews.
    let thin = Shot {
        size: (34_000, 250),
        ..Shot::grey(90)
    };
    let decoder = Arc::new(Decoder::of(&[(RAW_A, thin.clone()), (RAW_B, thin)]));
    let (merger, encoded) = merger_full_raw(
        disk.clone(),
        decoder.clone(),
        memory(GIB + GIB / 8),
        Box::new(|_: &str, _: &CancelToken| Some(Ok(sensor_image(34_000, 250)))),
    );

    let merged = run(&merger, &request(&*disk, &[RAW_A, RAW_B])).expect("merge");

    // Planned at 16115 x 118, into which 34000 x 250 fits as 16048 x 118; the previews would give 19651.
    assert_eq!((merged.width, merged.height), (16048, 118));
    assert_eq!(lock(&encoded)[0].0, (16048, 118));
    assert!(merged.reduced);
    assert!(!merged.preview_only);
    assert!(lock(&decoder.boxes).is_empty());
}

#[test]
fn a_full_raw_decode_without_room_falls_back_to_the_previews() {
    let disk = disk(&[RAW_A, RAW_B, RAW_C]);
    // 37.5 MP: 14 bytes a pixel are more than the whole budget.
    let large = Shot {
        size: (7500, 5000),
        ..Shot::grey(90)
    };
    let decoder = Arc::new(Decoder::of(&[
        (RAW_A, large.clone()),
        (RAW_B, large.clone()),
        (RAW_C, large),
    ]));
    let (merger, _) = merger_full_raw(
        disk.clone(),
        decoder.clone(),
        memory(16 * GIB),
        Box::new(|path: &str, _: &CancelToken| Some(Err(ExportFailure::Decode(format!("full decode of {path}"))))),
    );

    let merged = run(&merger, &request(&*disk, &[RAW_A, RAW_B, RAW_C])).expect("merge");

    assert!(merged.preview_only);
    assert_eq!(*lock(&decoder.boxes), [DecodeBox::new(6091, 4061); 3]);
}

#[test]
fn a_full_raw_decode_that_leaves_a_small_blend_gives_way_to_the_previews() {
    let disk = disk(&[RAW_A, RAW_B, RAW_C]);
    // 34 MP: beside the full decode only 2761 x 1840 fits, the previews give 6091 x 4060.
    let large = Shot {
        size: (7141, 4760),
        ..Shot::grey(90)
    };
    let decoder = Arc::new(Decoder::of(&[
        (RAW_A, large.clone()),
        (RAW_B, large.clone()),
        (RAW_C, large),
    ]));
    let (merger, _) = merger_full_raw(
        disk.clone(),
        decoder.clone(),
        memory(16 * GIB),
        Box::new(|path: &str, _: &CancelToken| Some(Err(ExportFailure::Decode(format!("full decode of {path}"))))),
    );

    let merged = run(&merger, &request(&*disk, &[RAW_A, RAW_B, RAW_C])).expect("merge");

    assert!(merged.preview_only);
    assert_eq!(*lock(&decoder.boxes), [DecodeBox::new(6091, 4060); 3]);
}

#[test]
fn a_failed_full_raw_decode_is_reported() {
    let disk = disk(&[RAW_A, RAW_B]);
    let cases = [
        (ExportFailure::Canceled, MergeFailure::Canceled),
        (
            ExportFailure::Decode("broken".to_owned()),
            MergeFailure::Decode("broken".to_owned()),
        ),
    ];
    for (given, expected) in cases {
        let decoder = Decoder::of(&[(RAW_A, Shot::grey(60)), (RAW_B, Shot::grey(180))]);
        let (merger, encoded) = merger_full_raw(
            disk.clone(),
            Arc::new(decoder),
            memory(16 * GIB),
            Box::new(move |_: &str, _: &CancelToken| Some(Err(given.clone()))),
        );

        assert_eq!(run(&merger, &request(&*disk, &[RAW_A, RAW_B])), Err(expected));
        assert!(lock(&encoded).is_empty());
    }
    assert_eq!(disk.all_files().len(), 2);
}

fn preview_service(root: &TempRoot) -> Arc<PreviewImageService> {
    let mut config = PreviewServiceConfig::new(
        Arc::new(ReviewMetrics::new()),
        Arc::new(|| false),
        Arc::new(|| DecodeBox::new(512, 512)),
        PixelBufferImageCodec::shared(),
        Arc::new(WicPreviewPayloadCodec),
    );
    config.capacity_bytes = GIB;
    config.physical_memory_bytes = 32 * GIB;
    config.disk_cache_directory = Some(root.path().to_path_buf());
    config.disable_disk_cache_override = Some(true);
    config.decoder = Some(Arc::new(Decoder::default()));
    Arc::new(PreviewImageService::new(config).expect("the service builds"))
}

#[test]
fn the_preview_cache_limit_is_lowered_and_put_back() {
    let root = TempRoot::new("merger-trim");
    let previews = preview_service(&root);
    let before = previews.ram_limit();
    assert!(before > MERGE_CACHE_BYTES, "{before}");
    let trim = trim_previews(Arc::clone(&previews));

    let restore = trim();
    assert_eq!(previews.ram_limit(), MERGE_CACHE_BYTES);
    drop(restore);
    assert_eq!(previews.ram_limit(), before);

    // A limit set while the blend runs stays.
    let restore = trim();
    drop(previews.set_ram_limit(Some(MERGE_CACHE_BYTES / 2)));
    drop(restore);
    assert_eq!(previews.ram_limit(), MERGE_CACHE_BYTES / 2);
}

/// SplitMix64, for a repeatable scene.
struct Random(u64);

impl Random {
    fn below(&mut self, bound: u64) -> usize {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        usize::try_from((z ^ (z >> 31)) % bound).expect("below the bound")
    }
}

/// Grey rectangles on a mid grey canvas, which give the alignment its corners.
fn scene(width: usize, height: usize, rectangles: usize) -> Vec<u8> {
    seeded_scene(7, width, height, rectangles)
}

fn seeded_scene(seed: u64, width: usize, height: usize, rectangles: usize) -> Vec<u8> {
    let mut random = Random(seed);
    let mut data = vec![128_u8; width * height];
    for _ in 0..rectangles {
        let left = random.below(width as u64);
        let top = random.below(height as u64);
        let right = (left + 6 + random.below(50)).min(width);
        let bottom = (top + 6 + random.below(50)).min(height);
        let grey = u8::try_from(random.below(256)).expect("a byte");
        for row in top..bottom {
            data[row * width + left..row * width + right].fill(grey);
        }
    }
    data
}

/// The scene as a JPEG, with `percent` of its light.
fn write_shot(path: &Path, scene: &[u8], (width, height): (i32, i32), percent: u32) {
    let mut pixels = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    for (pixel, &grey) in pixels.bytes_mut().expect("bytes").chunks_exact_mut(4).zip(scene) {
        let value = u8::try_from((u32::from(grey) * percent / 100).min(255)).expect("a byte");
        pixel.copy_from_slice(&[value, value, value, 255]);
    }
    let mut jpeg = Vec::new();
    encode_jpeg(&pixels, &mut jpeg, 95).expect("encode");
    std::fs::write(path, jpeg).expect("write the shot");
}

fn wic_decoder() -> Arc<dyn ImageDecoder> {
    Arc::new(WicDirectDecoder::new(
        PixelBufferImageCodec::shared(),
        None::<Arc<dyn SourceReader>>,
        memory(16 * GIB),
    ))
}

/// Writes three shots of one scene and blends them with WIC.
fn blend_jpegs(root: &TempRoot, (width, height): (i32, i32), rectangles: usize) -> (Vec<PathBuf>, Merged) {
    let pixels = |side: i32| usize::try_from(side).expect("a size");
    let scene = scene(pixels(width), pixels(height), rectangles);
    let paths: Vec<PathBuf> = [("dark.jpg", 50), ("mid.jpg", 100), ("light.jpg", 150)]
        .into_iter()
        .map(|(name, percent)| {
            let path = root.join(name);
            write_shot(&path, &scene, (width, height), percent);
            path
        })
        .collect();
    let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
    let names: Vec<&str> = paths.iter().map(|path| path.to_str().expect("unicode path")).collect();
    let mut blend = request(&*file_system, &names);
    blend.options.align = true;
    let merger = WicMerger::new(
        file_system,
        wic_decoder(),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
        memory(16 * GIB),
    );
    let merged = run(&merger, &blend).expect("blend");
    (paths, merged)
}

#[test]
fn three_synthetic_jpegs_blend_into_one_and_stay_as_they_were() {
    let root = TempRoot::new("merger");
    let (paths, merged) = blend_jpegs(&root, (640, 480), 600);

    // Without an exposure time the middle photo of the request is the reference.
    assert!(merged.path.ends_with(r"Merged\mid-blend.jpg"), "{:?}", merged.path);
    assert!(
        (630..=640).contains(&merged.width) && (470..=480).contains(&merged.height),
        "{}x{}",
        merged.width,
        merged.height
    );
    let decoder = wic_decoder();
    let grey_mean = |path: &Path| {
        let request = DecodeRequest::new(path, 0);
        let image = decoder.decode(&request).expect("decode");
        let PlatformImage::Pixels(pixels) = image.platform_image() else {
            panic!("no pixels");
        };
        let bytes = pixels.bytes().expect("bytes");
        let sum: u64 = bytes.chunks_exact(4).map(|pixel| u64::from(pixel[1])).sum();
        sum / (bytes.len() as u64 / 4)
    };
    let (dark, light, blended) = (grey_mean(&paths[0]), grey_mean(&paths[2]), grey_mean(&merged.path));
    assert!(dark < blended && blended < light, "{dark} {blended} {light}");
    let mut left: Vec<_> = std::fs::read_dir(root.path())
        .expect("list")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    left.sort();
    assert_eq!(left, ["Merged", "dark.jpg", "light.jpg", "mid.jpg"]);
}

#[test]
#[ignore = "slow: timing of a blend of 3 x 24 MP, run by hand in a release build"]
fn timing_of_three_24_megapixel_photos() {
    let root = TempRoot::new("merger-timing");
    let started = std::time::Instant::now();
    let (paths, merged) = blend_jpegs(&root, (6000, 4000), 60_000);
    println!(
        "{} photos written and blended to {}x{} in {:?}; reduced: {}",
        paths.len(),
        merged.width,
        merged.height,
        started.elapsed(),
        merged.reduced
    );
}

const SCENE: (usize, usize) = (1280, 520);

/// A 640 x 480 photo of `scene`, taken with a 54 mm (35 mm film) lens by a camera turned so that its centre is `shift`
/// cylinder pixels right of the middle of the scene. The EXIF carries the focal length.
fn write_view(path: &Path, scene: &[u8], shift: f64) {
    let focal = focal_from_35mm(54, 640, 480).expect("a focal length");
    let mut pixels = PixelBuffer::allocate(640, 480, PixelLayout::Bgr32).expect("allocate");
    for (index, pixel) in pixels.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let (px, py) = (index % 640, index / 640);
        let (cx, cy) = to_cylinder(focal, px as f64 - 319.5, py as f64 - 239.5);
        let x = cx + shift + (SCENE.0 - 1) as f64 / 2.0;
        let y = cy + (SCENE.1 - 1) as f64 / 2.0;
        let (left, top) = (x as usize, y as usize);
        let (fx, fy) = (x - left as f64, y - top as f64);
        let mix = |row: usize| {
            let at = row * SCENE.0 + left;
            f64::from(scene[at]) * (1.0 - fx) + f64::from(scene[at + 1]) * fx
        };
        let grey = (mix(top) * (1.0 - fy) + mix(top + 1) * fy + 0.5) as u8;
        pixel.copy_from_slice(&[grey, grey, grey, 255]);
    }
    let mut jpeg = Vec::new();
    encode_jpeg(&pixels, &mut jpeg, 95).expect("encode");
    // IFD0 at 8 points to the Exif IFD at 26, which holds FocalLengthIn35mmFilm.
    let mut tiff = b"II\x2A\0\x08\0\0\0".to_vec();
    for (tag, field_type, value) in [(0x8769_u16, 4_u16, 26_u32), (0xA405, 3, 54)] {
        tiff.extend(1_u16.to_le_bytes());
        tiff.extend(tag.to_le_bytes());
        tiff.extend(field_type.to_le_bytes());
        tiff.extend(1_u32.to_le_bytes());
        tiff.extend(value.to_le_bytes());
        tiff.extend(0_u32.to_le_bytes());
    }
    std::fs::write(path, insert_exif(&jpeg, &tiff).expect("EXIF")).expect("write the view");
}

/// Three views of one scene, not in their order from left to right, and the request for their panorama.
fn three_views(root: &TempRoot) -> (Vec<PathBuf>, MergeRequest) {
    views_named(root, "jpg")
}

fn views_named(root: &TempRoot, extension: &str) -> (Vec<PathBuf>, MergeRequest) {
    let wide = scene(SCENE.0, SCENE.1, 1200);
    let paths: Vec<PathBuf> = [("right", 300.0), ("left", -300.0), ("middle", 0.0)]
        .into_iter()
        .map(|(name, shift)| {
            let path = root.join(format!("{name}.{extension}"));
            write_view(&path, &wide, shift);
            path
        })
        .collect();
    let names: Vec<&str> = paths.iter().map(|path| path.to_str().expect("unicode path")).collect();
    let mut join = request(&PhysicalFileSystem, &names);
    join.options.kind = MergeKind::Panorama;
    (paths, join)
}

fn wic_merger(available: i64) -> WicMerger {
    WicMerger::new(
        Arc::new(PhysicalFileSystem),
        wic_decoder(),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
        memory(available),
    )
}

fn names_in(folder: &Path) -> Vec<std::ffi::OsString> {
    let mut names: Vec<_> = std::fs::read_dir(folder)
        .expect("list")
        .map(|entry| entry.expect("entry").file_name())
        .collect();
    names.sort();
    names
}

#[test]
fn turned_views_join_into_a_panorama_that_shows_the_scene() {
    let root = TempRoot::new("merger-pano");
    let (paths, mut join) = three_views(&root);
    join.options.trim = false;
    let length = |path: &PathBuf| std::fs::metadata(path).expect("metadata").len();
    let lengths: u64 = paths.iter().map(length).sum();
    let stages = Mutex::new(Vec::new());

    let merged = wic_merger(16 * GIB)
        .merge(&join, &CancelToken::new(), &|stage| lock(&stages).push(stage))
        .expect("panorama");

    assert!(merged.path.ends_with(r"Merged\middle-pano.jpg"), "{:?}", merged.path);
    // The views reach 309.2 pixels to each side of their centres, which lie 300 apart.
    assert!((1215..=1223).contains(&merged.width), "{}", merged.width);
    assert!((477..=483).contains(&merged.height), "{}", merged.height);
    assert!(!merged.reduced);
    // Every file was read once: its bytes stayed in RAM between the two passes.
    assert_eq!(merged.source_bytes_read, lengths);
    let total = 3;
    let expected: Vec<MergeStage> = (0..total).map(|done| MergeStage::Reading { done, total }).collect();
    let stages = lock(&stages).clone();
    assert_eq!(stages.first(), Some(&MergeStage::Reading { done: 0, total }));
    assert!(expected.iter().all(|stage| stages.contains(stage)), "{stages:?}");
    assert!(stages.contains(&MergeStage::Aligning), "{stages:?}");
    assert!(stages.contains(&MergeStage::Blending { done: 2, total }), "{stages:?}");
    assert_eq!(stages.last(), Some(&MergeStage::Writing));

    let decode = DecodeRequest::new(&merged.path, 0);
    let image = wic_decoder().decode(&decode).expect("decode");
    let PlatformImage::Pixels(pixels) = image.platform_image() else {
        panic!("no pixels");
    };
    let bytes = pixels.bytes().expect("bytes");
    let (width, height) = (merged.width as usize, merged.height as usize);
    let wide = scene(SCENE.0, SCENE.1, 1200);
    // Where pixel (0, 0) of an exact join lies in the scene: the left edge of the left view, the top of the middle one.
    let focal = focal_from_35mm(54, 640, 480).expect("a focal length");
    let left = (SCENE.0 - 1) as f64 / 2.0 - 300.0 - to_cylinder(focal, 319.5, 0.0).0;
    let top = (SCENE.1 - 1) as f64 / 2.0 - 239.5;
    let (mut difference, mut count) = (0_u64, 0_u64);
    for y in 60..height - 60 {
        for x in 100..width - 100 {
            let (at_x, at_y) = (left + x as f64, top + y as f64);
            let (column, row) = (at_x as usize, at_y as usize);
            let (fx, fy) = (at_x - column as f64, at_y - row as f64);
            let mix = |row: usize| {
                let at = row * SCENE.0 + column;
                f64::from(wide[at]) * (1.0 - fx) + f64::from(wide[at + 1]) * fx
            };
            let grey = (mix(row) * (1.0 - fy) + mix(row + 1) * fy + 0.5) as u8;
            difference += u64::from(bytes[(y * width + x) * 4 + 1].abs_diff(grey));
            count += 1;
        }
    }
    // A simulation of the resampling gives about 1.2 for an exact join, 4.5 at one pixel out of place and 8 at two.
    let mean = difference as f64 / count as f64;
    assert!(mean < 6.0, "{mean}");
    assert_eq!(names_in(root.path()), ["Merged", "left.jpg", "middle.jpg", "right.jpg"]);
}

/// A RAW stand-in: the file holds its embedded preview, a 640 x 480 JPEG, and the header declares a sensor four times as
/// wide.
struct RawViews {
    wic: Arc<dyn ImageDecoder>,
    /// The box of every decode.
    boxes: Mutex<Vec<DecodeBox>>,
}

impl ImageDecoder for RawViews {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        lock(&self.boxes).push(request.decode_box());
        let bytes = std::fs::read(&request.path).map_err(DecodeError::Io)?;
        let preview = self.wic.decode(&request.clone().with_bytes(Arc::from(bytes)))?;
        let options = DecodedImageOptions {
            original_width: 2560,
            original_height: 1920,
            ..DecodedImageOptions::default()
        };
        let image = DecodedImage::new(
            preview.platform_image().clone(),
            preview.pixel_width(),
            preview.pixel_height(),
            preview.estimated_bytes(),
            options,
        )
        .expect("decoded image");
        Ok(Arc::new(image))
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Ok(ImageInfo::new(2560, 1920))
    }
}

#[test]
fn a_raw_panorama_is_joined_from_the_previews_at_their_size() {
    let root = TempRoot::new("merger-pano-raw");
    let (_, join) = views_named(&root, "cr3");
    let decoder = Arc::new(RawViews {
        wic: wic_decoder(),
        boxes: Mutex::new(Vec::new()),
    });
    let merger = WicMerger::new(
        Arc::new(PhysicalFileSystem),
        decoder.clone(),
        // The full decode is on, and is not to be asked for.
        Box::new(|_: &str, _: &CancelToken| Some(Err(ExportFailure::Decode("full decode".to_owned())))),
        Box::new(|_: &str| None),
        memory(16 * GIB),
    );

    let merged = run(&merger, &join).expect("panorama");

    assert!(merged.preview_only);
    // Neither the size limit nor the memory made it smaller: the previews are all there is.
    assert!(!merged.reduced);
    // At the size of the sensor it would be four times as large.
    assert!((900..=1400).contains(&merged.width), "{}", merged.width);
    assert!((380..=600).contains(&merged.height), "{}", merged.height);
    // First the largest preview, though the layout is found within 2000 pixels; then within the size it has.
    let mut boxes = vec![DecodeBox::UNBOUNDED; 3];
    boxes.extend([DecodeBox::new(640, 480); 3]);
    assert_eq!(*lock(&decoder.boxes), boxes);
}

#[test]
fn a_trimmed_panorama_loses_the_empty_edges() {
    let root = TempRoot::new("merger-pano-trim");
    let (_, join) = three_views(&root);

    let merged = run(&wic_merger(16 * GIB), &join).expect("panorama");

    // The top and bottom of the outer corners are 228 pixels from the middle row, not 240.
    assert!((1180..=1219).contains(&merged.width), "{}", merged.width);
    assert!((416..=456).contains(&merged.height), "{}", merged.height);
}

#[test]
fn a_photo_that_overlaps_nothing_is_named_and_nothing_is_written() {
    let root = TempRoot::new("merger-pano-stray");
    let (_, mut join) = three_views(&root);
    let other = root.join("other.jpg");
    write_view(&other, &seeded_scene(99, SCENE.0, SCENE.1, 1200), 0.0);
    let other = other.to_str().expect("unicode path");
    join.photos.extend(request(&PhysicalFileSystem, &[other]).photos);

    let result = run(&wic_merger(16 * GIB), &join);

    assert_eq!(
        result,
        Err(MergeFailure::NoOverlap {
            name: "other.jpg".to_owned()
        })
    );
    assert_eq!(
        names_in(root.path()),
        ["left.jpg", "middle.jpg", "other.jpg", "right.jpg"]
    );
}

#[test]
fn a_source_changed_between_the_two_passes_stops_the_panorama() {
    let root = TempRoot::new("merger-pano-changed");
    let (paths, join) = three_views(&root);

    let result = wic_merger(16 * GIB).merge(&join, &CancelToken::new(), &|stage| {
        if stage == (MergeStage::Blending { done: 0, total: 3 }) {
            std::fs::write(&paths[0], JPEG).expect("change");
        }
    });

    assert_eq!(result, Err(MergeFailure::Changed));
    assert_eq!(names_in(root.path()), ["left.jpg", "middle.jpg", "right.jpg"]);
}

#[test]
fn a_cancel_in_any_stage_of_a_panorama_writes_nothing() {
    let root = TempRoot::new("merger-pano-cancel");
    let (_, join) = three_views(&root);
    let stops: [fn(MergeStage) -> bool; 4] = [
        |stage| matches!(stage, MergeStage::Reading { done: 1, .. }),
        |stage| stage == MergeStage::Aligning,
        |stage| matches!(stage, MergeStage::Blending { done: 1, .. }),
        |stage| stage == MergeStage::Writing,
    ];
    for stop in stops {
        let cancel = CancelToken::new();

        let result = wic_merger(16 * GIB).merge(&join, &cancel, &|stage| {
            if stop(stage) {
                cancel.cancel();
            }
        });

        assert_eq!(result, Err(MergeFailure::Canceled));
        assert_eq!(names_in(root.path()), ["left.jpg", "middle.jpg", "right.jpg"]);
    }
}

#[test]
fn a_panorama_takes_two_to_twelve_photos_and_needs_memory() {
    let disk = disk(&[A, B]);
    let (merger, encoded) = merger(disk.clone(), three_greys());
    let panorama = |paths: &[&str]| {
        let mut join = request(&*disk, paths);
        join.options.kind = MergeKind::Panorama;
        join
    };

    assert_eq!(run(&merger, &panorama(&[A])), Err(MergeFailure::TooFewPhotos));
    assert_eq!(run(&merger, &panorama(&[A; 13])), Err(MergeFailure::TooLarge));
    assert!(lock(&encoded).is_empty());

    let (short, _) = merger_with(disk.clone(), Arc::new(three_greys()), memory(GIB));
    assert_eq!(run(&short, &panorama(&[A, B])), Err(MergeFailure::NotEnoughMemory));
    assert_eq!(disk.all_files().len(), 2);
}

#[test]
#[ignore = "slow: timing of a panorama of 6 x 24 MP, run by hand in a release build"]
fn timing_of_a_panorama_of_six_24_megapixel_photos() {
    let root = TempRoot::new("merger-pano-timing");
    // One flat scene cut into windows that overlap by half: a camera with a very long lens.
    let wide = scene(21_000, 4000, 200_000);
    let paths: Vec<PathBuf> = (0..6)
        .map(|index| {
            let path = root.join(format!("{index}.jpg"));
            let window: Vec<u8> = wide
                .chunks_exact(21_000)
                .flat_map(|row| row[index * 3000..index * 3000 + 6000].iter().copied())
                .collect();
            write_shot(&path, &window, (6000, 4000), 100);
            path
        })
        .collect();
    let names: Vec<&str> = paths.iter().map(|path| path.to_str().expect("unicode path")).collect();
    let mut join = request(&PhysicalFileSystem, &names);
    join.options.kind = MergeKind::Panorama;
    let started = std::time::Instant::now();

    let merged = run(&wic_merger(16 * GIB), &join).expect("panorama");

    println!(
        "6 photos joined to {}x{} in {:?}; reduced: {}",
        merged.width,
        merged.height,
        started.elapsed(),
        merged.reduced
    );
}
