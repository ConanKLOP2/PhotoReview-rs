//! Rust-only: the HDR merge of `WicMerger`, with a fake sensor decoder, fake RAW headers and a fake preview encoder
//! over an in-memory file system. No WIC call.
#![cfg(windows)]

use std::collections::{BTreeMap, HashMap};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use pr_app::coordinators::merge::{
    MergeFailure, MergeKind, MergeOptions, MergePhoto, MergeRequest, MergeStage, Merged, Merger,
};
use pr_core::abstractions::{FileStat, FileSystem, SourceReadPriority};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_imaging::decode_types::{DecodeRequest, DecodedImageView, ImageInfo};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::exif_summary::{ExifRational, ExifSummary};
use pr_imaging::memory_headroom::MemoryInfo;
use pr_imaging::metadata_reader::{ExifRead, ExifReader};
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::raw_linear::{HighlightMode, LinearImage, LinearOptions, LinearRawDecoder};
use pr_libraw::decoder::NOT_ENOUGH_MEMORY_MESSAGE;
use pr_platform_win::wic::export_exif::ExportExif;
use pr_shell::composition::merger::WicMerger;
use pr_test_support::FakeFileSystem;

/// The darkest, the middle and the brightest frame, in the order of selection.
const A: &str = r"C:\photos\a.nef";
const B: &str = r"C:\photos\b.nef";
const C: &str = r"C:\photos\c.nef";
const RESULT: &str = r"C:\photos\Merged\a-hdr.dng";
const PREVIEW: [u8; 4] = [0xFF, 0xD8, 0xFF, 0xD9];
const GIB: i64 = 1024 * 1024 * 1024;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A merge never reads a RAW as an ordinary picture.
struct NoDecoder;

impl ImageDecoder for NoDecoder {
    fn decode(&self, _request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        panic!("an HDR merge is made from the sensor data");
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        panic!("an HDR merge takes the sizes from the sensor data");
    }
}

/// Every sample of a frame is one value.
#[derive(Clone, Copy)]
struct Frame {
    size: (i32, i32),
    value: u16,
}

#[derive(Default)]
struct Sensor {
    frames: HashMap<PathBuf, Frame>,
    /// The samples of a frame that is not one value.
    pictures: HashMap<PathBuf, Vec<u16>>,
    /// The file whose decode is refused for memory, as LibRaw says it.
    refuses: Option<PathBuf>,
    /// Cancelled during a decode.
    cancels: Option<CancelToken>,
    /// Every decode: the file and whether its bytes came with the request.
    decoded: Mutex<Vec<(PathBuf, bool)>>,
}

impl LinearRawDecoder for Sensor {
    fn decode_linear(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        panic!("a bracket is decoded with a fixed white level");
    }

    fn decode_linear_with(
        &self,
        request: &DecodeRequest,
        options: LinearOptions,
        _cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        assert_eq!(options.highlight, HighlightMode::Clip);
        assert!(options.fixed_white);
        lock(&self.decoded).push((request.path.clone(), request.bytes.is_some()));
        if let Some(cancel) = &self.cancels {
            cancel.cancel();
        }
        if self.refuses.as_ref() == Some(&request.path) {
            return Err(DecodeError::InvalidOperation {
                message: NOT_ENOUGH_MEMORY_MESSAGE.to_owned(),
            });
        }
        let frame = self.frames.get(&request.path).ok_or(DecodeError::Canceled)?;
        let (width, height) = frame.size;
        let samples = usize::try_from(width * height * 3).expect("size");
        Ok(LinearImage {
            width,
            height,
            rgb: self
                .pictures
                .get(&request.path)
                .cloned()
                .unwrap_or_else(|| vec![frame.value; samples]),
            scale: 1.0,
        })
    }
}

/// The exposure time of a photo is one over the number; no number, no EXIF.
struct Headers(HashMap<String, u32>);

impl ExifReader for Headers {
    fn read_exif(&self, path: &str, _priority: SourceReadPriority) -> ExifRead {
        self.0.get(path).map_or(ExifRead::Absent, |&speed| {
            ExifRead::Found(ExifSummary {
                exposure_time: Some(ExifRational::new(1, speed)),
                ..ExifSummary::default()
            })
        })
    }
}

fn disk() -> Arc<FakeFileSystem> {
    let disk = Arc::new(FakeFileSystem::new());
    for path in [A, B, C] {
        disk.add_file(path, path.as_bytes());
    }
    disk
}

/// The dark frame holds what the two others have clipped.
fn sensor(size: (i32, i32)) -> Sensor {
    let frame = |value| Frame { size, value };
    Sensor {
        frames: [(A, frame(40_000)), (B, frame(u16::MAX)), (C, frame(u16::MAX))]
            .into_iter()
            .map(|(path, frame)| (PathBuf::from(path), frame))
            .collect(),
        ..Sensor::default()
    }
}

fn headers() -> Headers {
    Headers(
        [(A, 200), (B, 100), (C, 50)]
            .into_iter()
            .map(|(path, speed)| (path.to_owned(), speed))
            .collect(),
    )
}

/// The sizes of the previews that were encoded.
type Previews = Arc<Mutex<Vec<(i32, i32)>>>;

fn merger(disk: &Arc<FakeFileSystem>, sensor: &Arc<Sensor>, headers: Headers, available: i64) -> (WicMerger, Previews) {
    let previews = Previews::default();
    let seen = Arc::clone(&previews);
    let merger = WicMerger::new(
        disk.clone(),
        Arc::new(NoDecoder),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
        Arc::new(move || MemoryInfo {
            total_available: available,
            load: 0,
        }),
    )
    .with_linear(sensor.clone())
    .with_raw_exif(Arc::new(headers))
    .with_encoder(Box::new(move |pixels: &PixelBuffer, _: i32, _: &ExportExif| {
        lock(&seen).push((pixels.width(), pixels.height()));
        Ok(PREVIEW.to_vec())
    }));
    (merger, previews)
}

fn request(disk: &FakeFileSystem, paths: &[&str]) -> MergeRequest {
    MergeRequest {
        photos: paths
            .iter()
            .map(|path| MergePhoto {
                path: (*path).to_owned(),
                stat: disk.get_file_stat(Path::new(path)).unwrap_or(FileStat {
                    length: 1,
                    last_write_utc: DateTimeUtc::MIN,
                }),
                turns: 0,
            })
            .collect(),
        options: MergeOptions {
            kind: MergeKind::Hdr,
            align: false,
            ..MergeOptions::default()
        },
    }
}

fn run(merger: &WicMerger, request: &MergeRequest) -> Result<Merged, MergeFailure> {
    merger.merge(request, &CancelToken::new(), &|_| {})
}

fn read(disk: &FakeFileSystem, path: &str) -> Vec<u8> {
    let mut bytes = Vec::new();
    disk.open_read_shared(Path::new(path), 4096)
        .expect("open")
        .read_to_end(&mut bytes)
        .expect("read");
    bytes
}

fn u16_at(file: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([file[at], file[at + 1]])
}

fn u32_at(file: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([file[at], file[at + 1], file[at + 2], file[at + 3]])
}

/// The value bytes of each tag of the directory at `offset`, with the field type.
fn ifd(file: &[u8], offset: usize) -> BTreeMap<u16, (u16, Vec<u8>)> {
    (0..usize::from(u16_at(file, offset)))
        .map(|index| {
            let entry = offset + 2 + index * 12;
            let field_type = u16_at(file, entry + 2);
            let size = match field_type {
                3 => 2,
                4 => 4,
                5 | 10 => 8,
                _ => 1,
            };
            let length = size * u32_at(file, entry + 4) as usize;
            let at = if length <= 4 {
                entry + 8
            } else {
                u32_at(file, entry + 8) as usize
            };
            (u16_at(file, entry), (field_type, file[at..at + length].to_vec()))
        })
        .collect()
}

/// The samples of the raw picture of a DNG.
fn samples(file: &[u8]) -> Vec<u16> {
    let main = ifd(file, u32_at(file, 4) as usize);
    let raw = ifd(file, u32_at(&main[&330].1, 0) as usize);
    numbers(&raw[&273])
        .into_iter()
        .zip(numbers(&raw[&279]))
        .flat_map(|(offset, count)| {
            file[offset as usize..(offset + count) as usize]
                .chunks_exact(2)
                .map(|b| u16_at(b, 0))
        })
        .collect()
}

fn numbers((field_type, bytes): &(u16, Vec<u8>)) -> Vec<u32> {
    if *field_type == 3 {
        bytes.chunks_exact(2).map(|b| u32::from(u16_at(b, 0))).collect()
    } else {
        bytes.chunks_exact(4).map(|b| u32_at(b, 0)).collect()
    }
}

#[test]
fn a_bracket_of_three_becomes_a_dng_with_the_range_in_its_baseline_exposure() {
    let disk = disk();
    let sensor = Arc::new(sensor((40, 30)));
    let (merger, previews) = merger(&disk, &sensor, headers(), 16 * GIB);
    let stages = Mutex::new(Vec::new());

    let merged = merger
        .merge(&request(&disk, &[A, B, C]), &CancelToken::new(), &|stage| {
            lock(&stages).push(stage);
        })
        .expect("merged");

    assert_eq!(merged.path, PathBuf::from(RESULT));
    assert_eq!((merged.width, merged.height), (40, 30));
    assert!(!merged.reduced && !merged.preview_only);
    // The middle exposure first, then from dark to bright, each with the bytes read for it.
    let order: Vec<(PathBuf, bool)> = [B, A, C].map(|path| (PathBuf::from(path), true)).into();
    assert_eq!(*lock(&sensor.decoded), order);
    assert_eq!(*lock(&previews), [(40, 30)]);
    let mut expected = vec![MergeStage::Reading { done: 0, total: 3 }];
    for done in 0..3 {
        expected.push(MergeStage::Reading { done, total: 3 });
        expected.push(MergeStage::Blending { done, total: 3 });
    }
    expected.push(MergeStage::Writing);
    assert_eq!(*lock(&stages), expected);

    let file = read(&disk, RESULT);
    assert_eq!(merged.bytes, i64::try_from(file.len()).expect("length"));
    let main = ifd(&file, u32_at(&file, 4) as usize);
    let raw = ifd(&file, u32_at(&main[&330].1, 0) as usize);
    assert_eq!(main[&305].1, b"PhotoReviewRs\0");
    assert_eq!(numbers(&main[&274]), [1]);
    let neutral: Vec<u32> = main[&50728].1.chunks_exact(8).map(|b| u32_at(b, 0)).collect();
    assert_eq!(neutral, [1_000_000; 3]);
    // The dark frame at twice its value: log2(2 x 40000 / 65535) = 0.287734 stops.
    let baseline = u32_at(&main[&50730].1, 0) as i32;
    assert!((baseline - 287_734).abs() <= 5, "{baseline}");
    assert_eq!((numbers(&raw[&256]), numbers(&raw[&257])), (vec![40], vec![30]));
    assert_eq!(samples(&file), vec![u16::MAX; 40 * 30 * 3]);
}

#[test]
fn a_quarter_turn_is_in_the_samples_of_the_result() {
    let disk = disk();
    let sensor = Arc::new(sensor((40, 30)));
    let (merger, previews) = merger(&disk, &sensor, headers(), 16 * GIB);
    let mut turned = request(&disk, &[A, B, C]);
    for photo in &mut turned.photos {
        photo.turns = 1;
    }

    let merged = run(&merger, &turned).expect("merged");
    assert_eq!((merged.width, merged.height), (30, 40));
    assert_eq!(*lock(&previews), [(30, 40)]);
}

#[test]
fn a_taken_name_is_numbered_and_left_alone() {
    let disk = disk();
    disk.add_file(RESULT, b"kept");
    let (merger, _) = merger(&disk, &Arc::new(sensor((40, 30))), headers(), 16 * GIB);

    let merged = run(&merger, &request(&disk, &[A, B, C])).expect("merged");
    assert_eq!(merged.path, PathBuf::from(r"C:\photos\Merged\a-hdr (2).dng"));
    assert_eq!(read(&disk, RESULT), b"kept");
}

#[test]
fn frames_too_large_for_the_free_memory_are_reduced_by_a_whole_factor() {
    let disk = disk();
    // Half of 20 MB: a full decode (5.1 MB) with the accumulator at half size (2.4 MB) fits, at full size (9.6 MB) not.
    let (merger, previews) = merger(&disk, &Arc::new(sensor((3200, 100))), headers(), 20_000_000);

    let merged = run(&merger, &request(&disk, &[A, B, C])).expect("merged");
    assert!(merged.reduced);
    assert_eq!((merged.width, merged.height), (1600, 50));
    assert_eq!(*lock(&previews), [(1600, 50)]);
}

#[test]
fn too_little_memory_refuses_the_merge() {
    let disk = disk();
    let (merger, _) = merger(&disk, &Arc::new(sensor((3200, 100))), headers(), 10_000_000);

    let result = run(&merger, &request(&disk, &[A, B, C]));
    assert_eq!(result, Err(MergeFailure::NotEnoughMemory));
    assert_eq!(disk.file_content(RESULT), None);
}

#[test]
fn a_photo_without_exposure_is_refused_before_any_decode() {
    let disk = disk();
    let sensor = Arc::new(sensor((40, 30)));
    let mut known = headers();
    known.0.remove(C);
    let (merger, _) = merger(&disk, &sensor, known, 16 * GIB);

    let result = run(&merger, &request(&disk, &[A, B, C]));
    assert_eq!(result, Err(MergeFailure::ExposureUnknown));
    assert!(lock(&sensor.decoded).is_empty());
}

#[test]
fn a_jpeg_or_a_video_in_the_selection_is_refused() {
    let disk = disk();
    let sensor = Arc::new(sensor((40, 30)));
    let (merger, _) = merger(&disk, &sensor, headers(), 16 * GIB);

    for other in [r"C:\photos\d.jpg", r"C:\photos\d.mp4"] {
        disk.add_file(other, b"other");
        let result = run(&merger, &request(&disk, &[A, other]));
        assert_eq!(result, Err(MergeFailure::NeedsRawBracket), "{other}");
    }
    assert!(lock(&sensor.decoded).is_empty());
}

#[test]
fn a_changed_file_writes_nothing() {
    let disk = disk();
    let (merger, _) = merger(&disk, &Arc::new(sensor((40, 30))), headers(), 16 * GIB);
    let seen = request(&disk, &[A, B, C]);
    disk.add_file(C, b"another file now");

    assert_eq!(run(&merger, &seen), Err(MergeFailure::Changed));
    assert_eq!(disk.file_content(RESULT), None);
}

#[test]
fn a_cancel_during_a_decode_writes_nothing() {
    let disk = disk();
    let cancel = CancelToken::new();
    let sensor = Arc::new(Sensor {
        cancels: Some(cancel.clone()),
        ..sensor((40, 30))
    });
    let (merger, _) = merger(&disk, &sensor, headers(), 16 * GIB);

    let result = merger.merge(&request(&disk, &[A, B, C]), &cancel, &|_| {});
    assert_eq!(result, Err(MergeFailure::Canceled));
    assert_eq!(lock(&sensor.decoded).len(), 1);
    assert_eq!(disk.file_content(RESULT), None);
}

#[test]
fn frames_of_different_sizes_are_refused() {
    let disk = disk();
    let mut mixed = sensor((40, 30));
    mixed.frames.insert(
        PathBuf::from(C),
        Frame {
            size: (30, 40),
            value: 1,
        },
    );
    let (merger, _) = merger(&disk, &Arc::new(mixed), headers(), 16 * GIB);

    let result = run(&merger, &request(&disk, &[A, B, C]));
    assert_eq!(result, Err(MergeFailure::SizesDiffer));
    assert_eq!(disk.file_content(RESULT), None);
}

#[test]
fn without_a_sensor_decoder_there_is_no_hdr_merge() {
    let disk = disk();
    let merger = WicMerger::new(
        disk.clone(),
        Arc::new(NoDecoder),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
        Arc::new(|| MemoryInfo {
            total_available: 16 * GIB,
            load: 0,
        }),
    );

    let result = run(&merger, &request(&disk, &[A, B]));
    assert_eq!(result, Err(MergeFailure::NoSensorDecoder));
}

/// The size of the textured scene, in blocks of 2 x 2 pixels of a frame.
const SCENE: (usize, usize) = (1304, 944);
/// More than the 4 MP the frames are aligned on, so the align pictures are reduced by two.
const TEXTURED: (usize, usize) = (2448, 1728);

/// Grey rectangles on mid grey, the same on every run (SplitMix64).
fn scene() -> Vec<u8> {
    let mut state = 9_u64;
    let mut below = |bound: u64| {
        state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % bound
    };
    let (width, height) = SCENE;
    let mut greys = vec![128_u8; width * height];
    for _ in 0..900 {
        let left = below(width as u64) as usize;
        let top = below(height as u64) as usize;
        let right = (left + 12 + below(60) as usize).min(width);
        let bottom = (top + 12 + below(60) as usize).min(height);
        let grey = below(256) as u8;
        for row in top..bottom {
            greys[row * width + left..row * width + right].fill(grey);
        }
    }
    greys
}

/// What the reference exposure reads at pixel `(x, y)` of the window of the scene that starts at `from`.
fn level(greys: &[u8], from: (usize, usize), x: usize, y: usize) -> u16 {
    1000 + 100 * u16::from(greys[(y / 2 + from.1) * SCENE.0 + x / 2 + from.0])
}

/// The window at `from`, `halves / 2` times as bright as the reference.
fn window(greys: &[u8], from: (usize, usize), halves: u16) -> Vec<u16> {
    let (width, height) = TEXTURED;
    (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .flat_map(|(x, y)| [level(greys, from, x, y) / 2 * halves; 3])
        .collect()
}

#[test]
fn hand_held_frames_are_aligned_on_reduced_pictures_of_the_turned_frames() {
    let disk = disk();
    let greys = scene();
    let mut held = sensor((2448, 1728));
    // The content of the other two sits (74, -24) pixels further than in the reference.
    held.pictures = [(A, (3, 52), 1), (B, (40, 40), 2), (C, (3, 52), 4)]
        .into_iter()
        .map(|(path, from, halves)| (PathBuf::from(path), window(&greys, from, halves)))
        .collect();
    let (merger, _) = merger(&disk, &Arc::new(held), headers(), 16 * GIB);
    let mut hand_held = request(&disk, &[A, B, C]);
    hand_held.options.align = true;
    for photo in &mut hand_held.photos {
        photo.turns = 1;
    }

    let merged = run(&merger, &hand_held).expect("merged");
    assert!(!merged.reduced);
    assert_eq!((merged.width, merged.height), (1728, 2448));

    let found = samples(&read(&disk, RESULT));
    let (stored_width, stored_height) = TEXTURED;
    let brightest = (0..stored_height)
        .flat_map(|y| (0..stored_width).map(move |x| (x, y)))
        .map(|(x, y)| level(&greys, (40, 40), x, y))
        .max()
        .expect("pixels");
    let (mut checked, mut off) = (0_u32, 0_u32);
    for v in (3..stored_width).step_by(13) {
        for u in (5..stored_height).step_by(11) {
            // A quarter turn to the right.
            let expected =
                f64::from(level(&greys, (40, 40), v, stored_height - 1 - u)) * 65535.0 / f64::from(brightest);
            let value = f64::from(found[(v * stored_height + u) * 3 + 1]);
            checked += 1;
            off += u32::from((value - expected).abs() > 2000.0);
        }
    }
    // Aligned within a pixel at most 4 % are off; not aligned, or by the offset of the reduced pictures, over 50 %.
    assert!(off * 10 < checked, "{off} of {checked} samples are off");
}

#[test]
fn frames_with_nothing_to_align_on_are_refused() {
    let disk = disk();
    let (merger, _) = merger(&disk, &Arc::new(sensor((40, 30))), headers(), 16 * GIB);
    let mut hand_held = request(&disk, &[A, B, C]);
    hand_held.options.align = true;

    let result = run(&merger, &hand_held);
    assert_eq!(
        result,
        Err(MergeFailure::NoOverlap {
            name: "a.nef".to_owned()
        })
    );
    assert_eq!(disk.file_content(RESULT), None);
}

#[test]
fn a_decode_refused_for_memory_is_not_enough_memory() {
    // The reference is decoded first, the brightest frame last, with the accumulator held.
    for refused in [B, C] {
        let disk = disk();
        let sensor = Arc::new(Sensor {
            refuses: Some(PathBuf::from(refused)),
            ..sensor((40, 30))
        });
        let (merger, _) = merger(&disk, &sensor, headers(), 16 * GIB);

        let result = run(&merger, &request(&disk, &[A, B, C]));
        assert_eq!(result, Err(MergeFailure::NotEnoughMemory), "{refused}");
        assert_eq!(disk.file_content(RESULT), None);
    }
}
