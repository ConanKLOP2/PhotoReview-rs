//! Rust-only: the enlargement of an export, with a fake model and over the AI engine with a fake worker. No model,
//! runtime, process or WIC call.
#![cfg(windows)]

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pr_ai::protocol::{Frame, Kind, RunRequest, Tensor, TensorData};
use pr_ai::upscale::{INPUT_SIDE, OUTPUT_SIDE};
use pr_app::coordinators::ai::{AI_STATE_FILE, AiAdapter, AiMemory};
use pr_app::coordinators::export::{
    ExportEdit, ExportFailure, ExportOptions, ExportRequest, ExportStage, Exported, JpegExporter, Upscale,
    UpscaleFailure,
};
use pr_core::abstractions::FileSystem;
use pr_core::ai::models::{FOLDER_NAME, ModelFile, ModelStore};
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::{Watermark, WatermarkAnchor, WatermarkSource};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{
    DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, ImageInfo, PlatformImage,
};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::watermark::WatermarkRaster;
use pr_platform_win::ai_process::{Outcome, WORKER_EXE};
use pr_platform_win::wic::export::ExportContent;
use pr_platform_win::wic::export_exif::ExportExif;
use pr_shell::composition::ai::{AiSystem, AiWorker, RUNTIME_FILES, WorkerAiEngine, memory_needed};
use pr_shell::composition::exporter::{Upscaler, WicJpegExporter};
use pr_test_support::{FakeFileSystem, TempRoot};

const SOURCE: &str = r"C:\photos\a.jpg";
const FIRST: &str = r"C:\photos\Export\a.jpg";
const WIDTH: usize = 5;
const HEIGHT: usize = 3;

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The byte of the decoded picture at `channel` of (x, y): all of them below white.
fn source_byte(x: usize, y: usize, channel: usize) -> u8 {
    u8::try_from(10 + x * 20 + y * 30 + channel * 5).expect("a byte")
}

fn source_picture() -> PixelBuffer {
    let width = i32::try_from(WIDTH).expect("width");
    let height = i32::try_from(HEIGHT).expect("height");
    let mut pixels = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    for (at, byte) in pixels.bytes_mut().expect("bytes").iter_mut().enumerate() {
        let (pixel, channel) = (at / 4, at % 4);
        *byte = source_byte(pixel % WIDTH, pixel / WIDTH, channel);
    }
    pixels
}

/// The colours of the source picture enlarged `factor` times by its nearest pixels.
fn nearest(factor: usize) -> Vec<u8> {
    let mut out = Vec::new();
    for y in 0..HEIGHT * factor {
        for x in 0..WIDTH * factor {
            out.extend((0..3).map(|channel| source_byte(x / factor, y / factor, channel)));
            out.push(255);
        }
    }
    out
}

struct Decoder;

impl ImageDecoder for Decoder {
    fn decode(&self, _request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        let pixels = source_picture();
        let (width, height, bytes) = (pixels.width(), pixels.height(), pixels.byte_count());
        let image = DecodedImage::new(
            PlatformImage::Pixels(Arc::new(pixels)),
            width,
            height,
            bytes,
            DecodedImageOptions::default(),
        )
        .expect("decoded image");
        Ok(Arc::new(image))
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Err(DecodeError::Canceled)
    }
}

/// A model that repeats pixels.
#[derive(Default)]
struct Repeats {
    calls: AtomicUsize,
    /// Cancelled while it works.
    cancels: Option<CancelToken>,
}

impl Upscaler for Repeats {
    fn is_installed(&self) -> bool {
        true
    }

    fn enlarge(
        &self,
        picture: &PixelBuffer,
        upscale: Upscale,
        _cancel: &CancelToken,
        progress: &dyn Fn(u8),
    ) -> Result<PixelBuffer, ExportFailure> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if let Some(cancel) = &self.cancels {
            cancel.cancel();
        }
        let factor = i32::try_from(upscale.factor()).expect("factor");
        let mut out = PixelBuffer::allocate(picture.width() * factor, picture.height() * factor, picture.layout())
            .expect("allocate");
        let factor = usize::try_from(factor).expect("factor");
        let width = usize::try_from(picture.width()).expect("width");
        let from = picture.bytes().expect("bytes");
        for (at, pixel) in out.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
            let (x, y) = (at % (width * factor), at / (width * factor));
            let source = (y / factor * width + x / factor) * 4;
            pixel.copy_from_slice(
                &from[source..source + 3]
                    .iter()
                    .copied()
                    .chain([255])
                    .collect::<Vec<_>>(),
            );
        }
        progress(100);
        Ok(out)
    }
}

/// A white pixel for a watermark, and the sizes it was asked for.
#[derive(Default)]
struct Raster(Arc<Mutex<Vec<(i32, i32)>>>);

impl WatermarkRaster for Raster {
    fn raster(&self, _mark: &Watermark, width: i32, height: i32) -> Result<PixelBuffer, String> {
        lock(&self.0).push((width, height));
        let mut pixel = PixelBuffer::allocate(1, 1, PixelLayout::Pbgra32).expect("allocate");
        pixel.bytes_mut().expect("bytes").fill(u8::MAX);
        Ok(pixel)
    }
}

/// The size and pixels of each picture handed to the encoder.
type Encoded = Arc<Mutex<Vec<((i32, i32), Vec<u8>)>>>;

fn exporter(disk: &Arc<FakeFileSystem>) -> (WicJpegExporter, Encoded) {
    let encoded = Encoded::default();
    let seen = Arc::clone(&encoded);
    let exporter = WicJpegExporter::new(
        disk.clone(),
        Arc::new(Decoder),
        Box::new(|_: &str, _: &CancelToken| None),
        Box::new(|_: &str| None),
    )
    .with_encoder(Box::new(
        move |pixels: Arc<PixelBuffer>, _: &ExportOptions, _: &ExportExif, _: &CancelToken| {
            let size = (pixels.width(), pixels.height());
            lock(&seen).push((size, pixels.bytes().expect("bytes").to_vec()));
            let content: Box<dyn ExportContent> = Box::new(vec![0xFF_u8, 0xD8, 0xFF, 0xD9]);
            Ok(content)
        },
    ));
    (exporter, encoded)
}

fn disk() -> Arc<FakeFileSystem> {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(SOURCE, b"original");
    disk
}

fn request(upscale: Upscale) -> ExportRequest {
    ExportRequest {
        source: SOURCE.to_owned(),
        edit: ExportEdit::default(),
        options: ExportOptions {
            upscale: Some(upscale),
            ..ExportOptions::default()
        },
        version: None,
        number: 1,
    }
}

fn run(exporter: &WicJpegExporter, request: &ExportRequest) -> Result<Exported, ExportFailure> {
    exporter.export(request, &CancelToken::new(), &|_| {})
}

#[test]
fn an_export_is_enlarged_before_it_is_encoded() {
    for upscale in Upscale::ALL {
        let disk = disk();
        let (exporter, encoded) = exporter(&disk);
        let exporter = exporter.with_upscaler(Arc::new(Repeats::default()));
        let stages = Mutex::new(Vec::new());

        let exported = exporter
            .export(&request(upscale), &CancelToken::new(), &|stage| {
                lock(&stages).push(stage)
            })
            .expect("export");

        let factor = usize::try_from(upscale.factor()).expect("factor");
        let size = (
            i32::try_from(WIDTH * factor).expect("width"),
            i32::try_from(HEIGHT * factor).expect("height"),
        );
        assert_eq!((exported.width, exported.height), size);
        assert_eq!(*lock(&encoded), [(size, nearest(factor))]);
        assert_eq!(
            *lock(&stages),
            [
                ExportStage::Reading,
                ExportStage::Processing,
                ExportStage::Enlarging { upscale, percent: 0 },
                ExportStage::Enlarging { upscale, percent: 100 },
                ExportStage::Writing,
            ]
        );
    }
}

#[test]
fn the_watermark_is_drawn_on_the_enlarged_picture() {
    let disk = disk();
    let (exporter, encoded) = exporter(&disk);
    let raster = Raster::default();
    let sizes = Arc::clone(&raster.0);
    let exporter = exporter
        .with_upscaler(Arc::new(Repeats::default()))
        .with_raster(Box::new(raster));
    let mut marked = request(Upscale::X2);
    marked.options.watermark = Some(Arc::new(Watermark {
        source: WatermarkSource::Image {
            path: r"C:\logos\me.png".to_owned(),
        },
        anchor: WatermarkAnchor::BottomRight,
        size: 20,
        opacity: 60,
        margin: 0,
    }));

    run(&exporter, &marked).expect("export");

    assert_eq!(*lock(&sizes), [(10, 6)]);
    let encoded = lock(&encoded);
    let changed = encoded[0]
        .1
        .chunks_exact(4)
        .zip(nearest(2).chunks_exact(4))
        .filter(|(drawn, plain)| drawn != plain)
        .count();
    // One pixel: a mark drawn before the enlargement would have become four.
    assert_eq!(changed, 1);
}

#[test]
fn an_export_that_is_never_enlarged_does_not_ask_the_model() {
    let disk = disk();
    let (exporter, encoded) = exporter(&disk);
    let model = Arc::new(Repeats::default());
    let exporter = exporter.with_upscaler(model.clone());
    let mut sized = request(Upscale::X4);
    sized.options.longest_side = Some(16);
    let mut deep = request(Upscale::X4);
    deep.options.format = ExportFormat::Png16;

    for request in [sized, deep] {
        run(&exporter, &request).expect("export");
    }

    assert_eq!(model.calls.load(Ordering::SeqCst), 0);
    assert!(lock(&encoded).iter().all(|(size, _)| *size == (5, 3)));
}

#[test]
fn without_a_model_or_with_a_cancel_no_file_is_made() {
    let disk = disk();
    let (without, encoded) = exporter(&disk);
    assert!(!without.can_enlarge());
    assert_eq!(
        run(&without, &request(Upscale::X2)),
        Err(ExportFailure::Upscale(UpscaleFailure::NotInstalled))
    );

    let cancel = CancelToken::new();
    let (exporter, _) = exporter(&disk);
    let exporter = exporter.with_upscaler(Arc::new(Repeats {
        cancels: Some(cancel.clone()),
        ..Repeats::default()
    }));
    assert!(exporter.can_enlarge());
    let canceled = exporter.export(&request(Upscale::X2), &cancel, &|_| {});

    assert_eq!(canceled, Err(ExportFailure::Canceled));
    assert!(!disk.file_exists(Path::new(FIRST)));
    assert!(lock(&encoded).is_empty());
}

#[test]
fn every_picture_of_one_photo_is_enlarged_by_itself() {
    let disk = disk();
    let (exporter, encoded) = exporter(&disk);
    let exporter = exporter.with_upscaler(Arc::new(Repeats::default()));
    let requests = [request(Upscale::X2), request(Upscale::X4)];

    let results = exporter.export_each(&requests, &CancelToken::new(), &|_| {});

    assert!(results.iter().all(Result::is_ok), "{results:?}");
    let sizes: Vec<(i32, i32)> = lock(&encoded).iter().map(|(size, _)| *size).collect();
    assert_eq!(sizes, [(10, 6), (20, 12)]);
}

// ---- the engine ----

type Seen = Arc<Mutex<Vec<RunRequest>>>;

/// What a request for the graphics card ends in.
#[derive(Clone, Default)]
enum OnCard {
    #[default]
    Answers,
    Ends(Outcome),
    /// An answer that is not a number.
    Nonsense,
    /// The export is cancelled while the card is lost.
    Cancels(CancelToken),
}

/// Answers each tile with its pixels repeated four times each way.
struct Worker(Seen, OnCard);

impl AiWorker for Worker {
    fn run(&mut self, request: &Frame, _limit: Duration) -> Outcome {
        let asked: RunRequest = serde_json::from_str(&request.text).expect("a run request");
        let on_card = !asked.cpu;
        lock(&self.0).push(asked);
        if on_card {
            match &self.1 {
                OnCard::Answers | OnCard::Nonsense => {}
                OnCard::Ends(outcome) => return outcome.clone(),
                OnCard::Cancels(cancel) => {
                    cancel.cancel();
                    return Outcome::DeviceLost;
                }
            }
        }
        let TensorData::F32(data) = &request.tensors[0].data else {
            return Outcome::Failed("not floats".to_owned());
        };
        let mut out = Vec::with_capacity(3 * OUTPUT_SIDE * OUTPUT_SIDE);
        for plane in data.chunks_exact(INPUT_SIDE * INPUT_SIDE) {
            for y in 0..OUTPUT_SIDE {
                for x in 0..OUTPUT_SIDE {
                    out.push(plane[y / 4 * INPUT_SIDE + x / 4]);
                }
            }
        }
        if on_card && matches!(self.1, OnCard::Nonsense) {
            out.fill(f32::NAN);
        }
        let side = u32::try_from(OUTPUT_SIDE).expect("side");
        Outcome::Done(Frame {
            kind: Kind::Output,
            text: "out".to_owned(),
            tensors: vec![Tensor {
                shape: vec![1, 3, side, side],
                data: TensorData::F32(out),
            }],
        })
    }

    fn is_alive(&self) -> bool {
        true
    }

    fn canceller(&self) -> Box<dyn Fn() + Send> {
        Box::new(|| {})
    }
}

struct Rig {
    engine: WorkerAiEngine,
    seen: Seen,
    started: Arc<AtomicUsize>,
    // Removed last.
    root: TempRoot,
}

fn card() -> AiAdapter {
    AiAdapter {
        name: "card".to_owned(),
        driver: "1".to_owned(),
    }
}

fn rig(installed: bool, free: u64) -> Rig {
    rig_with(installed, free, None, OnCard::Answers)
}

fn rig_with(installed: bool, free: u64, adapter: Option<AiAdapter>, on_card: OnCard) -> Rig {
    let root = TempRoot::new("ai-upscale");
    let model = ModelFile {
        id: "upscale".to_owned(),
        feature: "upscale".to_owned(),
        version: "1".to_owned(),
        file: "upscale.onnx".to_owned(),
        bytes: 5,
        sha256: "0".repeat(64),
        url: None,
        licence: "l".to_owned(),
        attribution: "a".to_owned(),
    };
    let store = ModelStore::new(root.path(), vec![model]).expect("list");
    for name in RUNTIME_FILES.iter().chain([&WORKER_EXE]) {
        std::fs::write(root.path().join(name), b"x").expect("write");
    }
    if installed {
        let folder = root.path().join(FOLDER_NAME);
        std::fs::create_dir_all(&folder).expect("folder");
        std::fs::write(folder.join("upscale.onnx"), b"model").expect("write");
    }
    let seen = Seen::default();
    let started = Arc::new(AtomicUsize::new(0));
    let (log, count) = (seen.clone(), started.clone());
    let system = AiSystem {
        build: 19_045,
        memory: Box::new(move || {
            Some(AiMemory {
                free_ram: free,
                free_commit: u64::MAX,
            })
        }),
        disk: Box::new(|_| None),
        adapter: Box::new(move |_: &CancelToken| adapter.clone()),
        start: Box::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            Ok(Box::new(Worker(log.clone(), on_card.clone())) as Box<dyn AiWorker>)
        }),
        threads: 3,
    };
    Rig {
        engine: WorkerAiEngine::new(root.path().to_path_buf(), store, system),
        seen,
        started,
        root,
    }
}

fn enlarge(rig: &Rig) -> Result<Vec<u8>, ExportFailure> {
    rig.engine
        .enlarge(&source_picture(), Upscale::X2, &CancelToken::new(), &|_| {})
        .map(|picture| picture.bytes().expect("bytes").to_vec())
}

#[test]
fn without_an_adapter_the_engine_asks_the_processor_and_ends_its_worker_after_each_picture() {
    let rig = rig(true, u64::MAX);
    assert!(rig.engine.is_installed());

    assert_eq!(enlarge(&rig), Ok(nearest(2)));
    assert_eq!(enlarge(&rig), Ok(nearest(2)));

    assert_eq!(rig.started.load(Ordering::SeqCst), 2);
    let seen = lock(&rig.seen);
    assert_eq!(seen.len(), 2);
    assert!(seen[0].cpu);
    assert_eq!(seen[0].inputs, ["input"]);
}

#[test]
fn a_missing_model_or_too_little_memory_is_said_before_a_worker_starts() {
    let missing = rig(false, u64::MAX);
    assert!(!missing.engine.is_installed());
    assert_eq!(
        enlarge(&missing),
        Err(ExportFailure::Upscale(UpscaleFailure::NotInstalled))
    );

    let full = rig(true, memory_needed(10, 6) - 1);
    assert_eq!(enlarge(&full), Err(ExportFailure::Upscale(UpscaleFailure::Memory)));

    assert_eq!(missing.started.load(Ordering::SeqCst), 0);
    assert_eq!(full.started.load(Ordering::SeqCst), 0);
}

/// For each request since the last call, whether it was for the processor.
fn processors(rig: &Rig) -> Vec<bool> {
    lock(&rig.seen).drain(..).map(|request| request.cpu).collect()
}

#[test]
fn a_known_card_enlarges() {
    let rig = rig_with(true, u64::MAX, Some(card()), OnCard::Answers);

    assert_eq!(enlarge(&rig), Ok(nearest(2)));

    assert_eq!(processors(&rig), [false]);
}

#[test]
fn a_picture_that_fails_on_the_card_is_made_on_the_processor_and_a_lost_card_is_not_asked_again() {
    // A lost device and a timeout are first asked again in a new worker.
    for (on_card, attempts) in [
        (OnCard::Ends(Outcome::DeviceLost), 2),
        (OnCard::Ends(Outcome::TimedOut), 2),
        (OnCard::Ends(Outcome::Crashed(1)), 1),
        (OnCard::Nonsense, 1),
    ] {
        let rig = rig_with(true, u64::MAX, Some(card()), on_card);
        let mut expected = vec![false; attempts];
        expected.push(true);

        assert_eq!(enlarge(&rig), Ok(nearest(2)));
        assert_eq!(processors(&rig), expected);

        assert_eq!(enlarge(&rig), Ok(nearest(2)));
        assert_eq!(processors(&rig), [true]);
        // The state of noise reduction is left as it was.
        assert!(!rig.root.path().join(AI_STATE_FILE).exists());
    }
}

#[test]
fn another_failure_on_the_card_is_not_remembered() {
    let rig = rig_with(true, u64::MAX, Some(card()), OnCard::Ends(Outcome::OutOfMemory));

    for _ in 0..2 {
        assert_eq!(enlarge(&rig), Ok(nearest(2)));
        assert_eq!(processors(&rig), [false, true]);
    }
}

#[test]
fn a_cancel_or_a_damaged_model_does_not_go_to_the_processor() {
    let cancel = CancelToken::new();
    let canceled = rig_with(true, u64::MAX, Some(card()), OnCard::Cancels(cancel.clone()));
    let result = canceled
        .engine
        .enlarge(&source_picture(), Upscale::X2, &cancel, &|_| {});
    assert!(matches!(result, Err(ExportFailure::Canceled)));
    assert_eq!(processors(&canceled), [false]);

    let damaged = rig_with(true, u64::MAX, Some(card()), OnCard::Ends(Outcome::ModelRefused));
    assert!(matches!(
        enlarge(&damaged),
        Err(ExportFailure::Upscale(UpscaleFailure::Model(_)))
    ));
    assert_eq!(processors(&damaged), [false]);
}

#[test]
fn a_card_noted_as_unusable_is_not_used() {
    let rig = rig_with(true, u64::MAX, Some(card()), OnCard::Answers);
    let state = rig.root.path().join(AI_STATE_FILE);
    let noted = r#"{"unusable":[{"adapter":"card","driver":"1"}]}"#;
    std::fs::write(&state, noted).expect("write");

    assert_eq!(enlarge(&rig), Ok(nearest(2)));

    assert_eq!(processors(&rig), [true]);
    assert_eq!(std::fs::read_to_string(&state).expect("read"), noted);
}
