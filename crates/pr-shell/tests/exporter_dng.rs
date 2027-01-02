//! Rust-only: the linear DNG export of `WicJpegExporter`, with a fake sensor decoder and a fake preview encoder over an
//! in-memory file system. No WIC call.
#![cfg(windows)]

use std::collections::BTreeMap;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};

use pr_app::coordinators::export::{
    ExportEdit, ExportFailure, ExportNote, ExportOptions, ExportRequest, ExportStage, ExportVersion, Exported,
    JpegExporter,
};
use pr_core::abstractions::FileSystem;
use pr_core::edit::blob_store::BlobKey;
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::{Watermark, WatermarkAnchor, WatermarkSource};
use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Shape, Spot, SpotMode};
use pr_core::edit::store::identify;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{DecodeRequest, DecodedImageView, ImageInfo};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::raw_base::sensor_gains;
use pr_imaging::develop::{
    CropRecipe, Detail, DevelopTone, Geometry, Grain, LensRecipe, Look, RawRecipe, ToneRecipe, Vignette,
};
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::raw_linear::{HighlightMode, LinearImage, LinearRawDecoder};
use pr_platform_win::wic::export::{ExportContent, ExportError};
use pr_platform_win::wic::export_exif::ExportExif;
use pr_shell::composition::exporter::WicJpegExporter;
use pr_test_support::FakeFileSystem;

const RAW: &str = r"C:\photos\a.cr3";
const JPG: &str = r"C:\photos\a.jpg";
const DNG: &str = r"C:\photos\Export\a.dng";
const CONTENT: &[u8] = b"sensor";
const PREVIEW: [u8; 4] = [0xFF, 0xD8, 0xFF, 0xD9];
const WIDTH: i32 = 40;
const HEIGHT: i32 = 30;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A RAW is never read as an ordinary picture by a DNG export.
struct NoDecoder;

impl ImageDecoder for NoDecoder {
    fn decode(&self, _request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        panic!("a DNG is made from the sensor data");
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Err(DecodeError::Canceled)
    }
}

struct Linear(LinearImage);

impl LinearRawDecoder for Linear {
    fn decode_linear(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        Ok(self.0.clone())
    }
}

/// 40 x 30 with every sample different, half a stop of highlight data above white.
fn sensor() -> LinearImage {
    LinearImage {
        width: WIDTH,
        height: HEIGHT,
        rgb: (0..3_600u16).map(|at| at * 17).collect(),
        scale: 2.0,
    }
}

/// The sizes of the pictures handed to the preview encoder.
type Previews = Arc<Mutex<Vec<(i32, i32)>>>;

struct Rig {
    disk: Arc<FakeFileSystem>,
    exporter: WicJpegExporter,
    previews: Previews,
}

/// `cancels`: cancelled while the preview is encoded.
fn rig_with(cancels: Option<CancelToken>) -> Rig {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(RAW, CONTENT);
    let previews = Previews::default();
    let seen = Arc::clone(&previews);
    let exporter = WicJpegExporter::new(
        disk.clone(),
        Arc::new(NoDecoder),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
    )
    .with_linear(Arc::new(Linear(sensor())))
    .with_encoder(Box::new(
        move |pixels: Arc<PixelBuffer>, options: &ExportOptions, _: &ExportExif, _: &CancelToken| {
            assert_eq!(options.format, ExportFormat::Jpeg);
            assert!(options.watermark.is_none() && options.longest_side.is_none());
            lock(&seen).push((pixels.width(), pixels.height()));
            if let Some(cancel) = &cancels {
                cancel.cancel();
            }
            Ok::<Box<dyn ExportContent>, ExportError>(Box::new(PREVIEW.to_vec()))
        },
    ));
    Rig {
        disk,
        exporter,
        previews,
    }
}

fn rig() -> Rig {
    rig_with(None)
}

fn sensor_edit(exposure: i32, temperature: i32) -> ExportEdit {
    Look {
        raw: RawRecipe {
            source: 1,
            exposure,
            temperature,
            ..RawRecipe::default()
        },
        ..Look::default()
    }
}

fn request(edit: ExportEdit) -> ExportRequest {
    ExportRequest {
        source: RAW.to_owned(),
        edit,
        options: ExportOptions {
            format: ExportFormat::Dng,
            ..ExportOptions::default()
        },
        version: None,
        number: 1,
    }
}

fn run(rig: &Rig, request: &ExportRequest) -> Result<Exported, ExportFailure> {
    rig.exporter.export(request, &CancelToken::new(), &|_| {})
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

/// The tags of a DNG the tests look at.
struct Dng {
    main: BTreeMap<u16, (u16, Vec<u8>)>,
    raw: BTreeMap<u16, (u16, Vec<u8>)>,
    file: Vec<u8>,
}

impl Dng {
    fn read(disk: &FakeFileSystem, path: &str) -> Self {
        let file = read(disk, path);
        assert_eq!(&file[..4], b"II*\0");
        let main = ifd(&file, u32_at(&file, 4) as usize);
        let raw = ifd(&file, u32_at(&main[&330].1, 0) as usize);
        Self { main, raw, file }
    }

    fn numbers((field_type, bytes): &(u16, Vec<u8>)) -> Vec<u32> {
        if *field_type == 3 {
            bytes.chunks_exact(2).map(|b| u32::from(u16_at(b, 0))).collect()
        } else {
            bytes.chunks_exact(4).map(|b| u32_at(b, 0)).collect()
        }
    }

    fn orientation(&self) -> u32 {
        Self::numbers(&self.main[&274])[0]
    }

    /// `AsShotNeutral` in millionths.
    fn neutral(&self) -> Vec<u32> {
        self.main[&50728].1.chunks_exact(8).map(|b| u32_at(b, 0)).collect()
    }

    /// `BaselineExposure` in millionths of a stop.
    fn baseline(&self) -> i32 {
        u32_at(&self.main[&50730].1, 0) as i32
    }

    /// `DefaultCropOrigin` then `DefaultCropSize`.
    fn crop(&self) -> Vec<u32> {
        [50719, 50720]
            .iter()
            .flat_map(|tag| Self::numbers(&self.raw[tag]))
            .collect()
    }

    fn preview_size(&self) -> (u32, u32) {
        (Self::numbers(&self.main[&256])[0], Self::numbers(&self.main[&257])[0])
    }

    fn samples(&self) -> Vec<u16> {
        Self::numbers(&self.raw[&273])
            .into_iter()
            .zip(Self::numbers(&self.raw[&279]))
            .flat_map(|(offset, count)| {
                self.file[offset as usize..(offset + count) as usize]
                    .chunks_exact(2)
                    .map(|b| u16_at(b, 0))
            })
            .collect()
    }
}

#[test]
fn a_raw_is_written_with_its_samples_as_decoded_and_its_exposure_as_a_value() {
    let rig = rig();
    let stages = Mutex::new(Vec::new());

    let exported = rig
        .exporter
        .export(&request(sensor_edit(50, 0)), &CancelToken::new(), &|stage| {
            lock(&stages).push(stage)
        })
        .expect("export");

    assert_eq!(exported.path, PathBuf::from(DNG));
    assert_eq!(
        (
            exported.width,
            exported.height,
            exported.preview_only,
            exported.levels16
        ),
        (WIDTH, HEIGHT, false, None)
    );
    assert!(exported.notes.is_empty(), "{:?}", exported.notes);
    assert_eq!(
        *lock(&stages),
        [ExportStage::Reading, ExportStage::Processing, ExportStage::Writing]
    );
    let dng = Dng::read(&rig.disk, DNG);
    assert_eq!(exported.bytes, dng.file.len() as i64);
    assert_eq!(dng.samples(), sensor().rgb);
    assert_eq!(dng.neutral(), [1_000_000; 3]);
    // One stop of the scale of the samples and half a stop of exposure.
    assert_eq!(dng.baseline(), 1_500_000);
    assert_eq!(dng.orientation(), 1);
    assert_eq!(dng.crop(), [0, 0, 40, 30]);
    assert_eq!(dng.preview_size(), (40, 30));
    assert!(!dng.main.contains_key(&700));
    assert_eq!(read(&rig.disk, RAW), CONTENT);
}

#[test]
fn a_warm_white_balance_raises_the_red_gain_in_the_values_of_the_file() {
    let rig = rig();
    let edit = sensor_edit(-100, 60);
    let gains = sensor_gains(&edit.raw).rgb;
    let least = gains.into_iter().fold(f64::INFINITY, f64::min);
    assert!(gains[0] > gains[2], "red above blue: {gains:?}");

    run(&rig, &request(edit)).expect("export");

    let dng = Dng::read(&rig.disk, DNG);
    let neutral = dng.neutral();
    let expected: Vec<u32> = gains
        .iter()
        .map(|gain| (least / gain * 1_000_000.0).round() as u32)
        .collect();
    assert_eq!(neutral, expected);
    // A reader divides by the neutral: the smaller it is, the larger the gain.
    assert!(neutral[0] < neutral[2], "{neutral:?}");
    // One stop of scale, minus one of exposure, plus that of the smallest gain.
    let stops = (least.log2() * 1_000_000.0).round() as i32;
    assert!((dng.baseline() - stops).abs() <= 1, "{} {stops}", dng.baseline());
    assert_eq!(dng.samples(), sensor().rgb);
}

#[test]
fn without_sensor_development_the_values_are_neutral() {
    let rig = rig();

    run(&rig, &request(ExportEdit::default())).expect("export");

    let dng = Dng::read(&rig.disk, DNG);
    assert_eq!(dng.neutral(), [1_000_000; 3]);
    assert_eq!(dng.baseline(), 1_000_000);
}

#[test]
fn quarter_turns_are_the_orientation_and_the_crop_the_default_crop() {
    let crop = CropRecipe {
        size: 500,
        offset_x: -1000,
        ..CropRecipe::default()
    };
    let rect = crop.rect(WIDTH, HEIGHT);
    assert!(!rect.is_full(WIDTH, HEIGHT));
    for (turns, orientation) in [(0, 1), (1, 6), (2, 3), (3, 8)] {
        let rig = rig();
        let mut edit = sensor_edit(0, 0);
        edit.crop = Some(crop);
        edit.geometry.turns = turns;

        let exported = run(&rig, &request(edit)).expect("export");

        let shown = if turns % 2 == 0 {
            (rect.width, rect.height)
        } else {
            (rect.height, rect.width)
        };
        assert_eq!((exported.width, exported.height), shown, "{turns}");
        assert!(exported.notes.is_empty(), "{turns} {:?}", exported.notes);
        // The preview is drawn without the turns: the orientation turns it with the samples.
        assert_eq!(*lock(&rig.previews), [(rect.width, rect.height)], "{turns}");
        let dng = Dng::read(&rig.disk, DNG);
        assert_eq!(dng.orientation(), orientation, "{turns}");
        assert_eq!(
            dng.crop(),
            [rect.x, rect.y, rect.width, rect.height].map(|value| value as u32),
            "{turns}"
        );
        assert_eq!(dng.samples(), sensor().rgb, "{turns}");
    }
}

#[test]
fn a_straightened_photo_has_no_default_crop_and_says_so() {
    let rig = rig();
    let mut edit = sensor_edit(0, 0);
    edit.crop = Some(CropRecipe {
        size: 500,
        ..CropRecipe::default()
    });
    edit.geometry = Geometry {
        straighten: 300,
        ..Geometry::default()
    };

    let exported = run(&rig, &request(edit)).expect("export");

    assert_eq!(exported.notes, [ExportNote::Geometry, ExportNote::Crop]);
    assert_eq!((exported.width, exported.height), (WIDTH, HEIGHT));
    assert_eq!(Dng::read(&rig.disk, DNG).crop(), [0, 0, 40, 30]);
}

#[test]
fn the_notes_name_what_the_file_does_not_hold() {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: Point { x: 50_000, y: 0 },
            to: Point { x: 50_000, y: 60_000 },
        },
        range: None,
        tone: MaskTone {
            exposure: 100,
            ..MaskTone::default()
        },
    };
    let spot = Spot {
        mode: SpotMode::Clone,
        target: Point { x: 25_000, y: 50_000 },
        source: Point { x: 72_000, y: 50_000 },
        radius: 3_000,
        feather: 25,
        opacity: 100,
    };
    let mut edit = sensor_edit(0, 0);
    edit.tone = ToneRecipe {
        contrast: 10,
        ..ToneRecipe::default()
    };
    edit.develop = DevelopTone {
        vibrance: 10,
        detail: Detail {
            sharpen: 40,
            ..Detail::default()
        },
        vignette: Vignette {
            amount: -20,
            ..Vignette::default()
        },
        grain: Grain {
            amount: 10,
            ..Grain::default()
        },
        ..DevelopTone::default()
    };
    edit.lens = LensRecipe {
        distortion: 10,
        ..LensRecipe::default()
    };
    edit.locals = Some(Arc::new(Locals {
        masks: vec![Arc::new(mask)],
        spots: vec![spot],
        removals: Vec::new(),
    }));
    let rig = rig();
    let mut request = request(edit);
    request.options.longest_side = Some(20);
    request.options.watermark = Some(Arc::new(Watermark {
        source: WatermarkSource::Text {
            text: "Me".to_owned(),
            white: true,
            shadow: false,
        },
        anchor: WatermarkAnchor::TopLeft,
        size: 7,
        opacity: 50,
        margin: 0,
    }));

    let exported = run(&rig, &request).expect("export");

    assert_eq!(
        exported.notes,
        [
            ExportNote::Tone,
            ExportNote::Colour,
            ExportNote::Detail,
            ExportNote::Masks,
            ExportNote::Spots,
            ExportNote::Lens,
            ExportNote::Vignette,
            ExportNote::Grain,
            ExportNote::Size,
            ExportNote::Watermark,
        ]
    );
    // Neither the longest side nor the watermark changes the file.
    assert_eq!((exported.width, exported.height), (WIDTH, HEIGHT));
    assert_eq!(Dng::read(&rig.disk, DNG).samples(), sensor().rgb);
}

#[test]
fn a_camera_profile_is_left_out_of_the_file_and_noted() {
    let mut edit = sensor_edit(0, 0);
    edit.raw.camera_profile = BlobKey::parse(&"ab".repeat(32));
    let rig = rig();

    let exported = run(&rig, &request(edit)).expect("export");

    assert_eq!(exported.notes, [ExportNote::CameraProfile]);
    assert_eq!(Dng::read(&rig.disk, DNG).samples(), sensor().rgb);
}

#[test]
fn a_photo_that_is_not_a_raw_gives_no_dng() {
    let rig = rig();
    rig.disk.add_file(JPG, b"jpeg");
    let mut request = request(ExportEdit::default());
    request.source = JPG.to_owned();

    assert_eq!(run(&rig, &request), Err(ExportFailure::NeedsRaw));

    let mut files = rig.disk.all_files();
    files.sort();
    assert_eq!(files, [PathBuf::from(RAW), PathBuf::from(JPG)]);
}

#[test]
fn a_cancel_leaves_no_file() {
    let cancel = CancelToken::new();
    let rig = rig_with(Some(cancel.clone()));

    let result = rig.exporter.export(&request(sensor_edit(0, 0)), &cancel, &|_| {});

    assert_eq!(result, Err(ExportFailure::Canceled));
    assert_eq!(rig.disk.all_files(), [PathBuf::from(RAW)]);
}

#[test]
fn a_taken_name_is_not_overwritten() {
    let rig = rig();
    rig.disk.add_file(DNG, b"keep");

    let exported = run(&rig, &request(sensor_edit(0, 0))).expect("export");

    assert_eq!(exported.path, PathBuf::from(r"C:\photos\Export\a (2).dng"));
    assert_eq!(read(&rig.disk, DNG), b"keep");
}

#[test]
fn versions_are_exported_one_dng_each_and_only_of_their_picture() {
    let rig = rig();
    let version = |id: u64, content: &[u8]| {
        let picture = identify(&mut Cursor::new(content)).expect("identity").fingerprint;
        // Without sensor development: the format alone keeps these off the shared 8-bit decode.
        let mut request = request(ExportEdit::default());
        request.version = Some(ExportVersion { id, picture });
        request
    };

    let results = rig.exporter.export_each(
        &[version(2, CONTENT), version(3, CONTENT), version(4, b"another")],
        &CancelToken::new(),
        &|_| {},
    );

    let paths: Vec<Result<PathBuf, ExportFailure>> = results
        .into_iter()
        .map(|result| result.map(|exported| exported.path))
        .collect();
    assert_eq!(
        paths,
        [
            Ok(PathBuf::from(r"C:\photos\Export\a v2.dng")),
            Ok(PathBuf::from(r"C:\photos\Export\a v3.dng")),
            Err(ExportFailure::OtherPicture),
        ]
    );
}

#[test]
fn a_chosen_folder_with_a_jpeg_of_the_name_takes_the_next_name() {
    let rig = rig();
    rig.disk.add_file(r"C:\out\a.jpg", b"another photo");
    let mut chosen = request(sensor_edit(0, 0));
    chosen.options.target.folder = Some(r"C:\out".to_owned());

    let exported = run(&rig, &chosen).expect("export");

    assert_eq!(exported.path, PathBuf::from(r"C:\out\a (2).dng"));
}

#[test]
fn the_export_folder_keeps_the_jpeg_and_the_dng_of_a_photo_together() {
    let rig = rig();
    rig.disk.add_file(r"C:\photos\Export\a.jpg", b"the exported jpeg");

    let exported = run(&rig, &request(sensor_edit(0, 0))).expect("export");

    assert_eq!(exported.path, PathBuf::from(DNG));
}
