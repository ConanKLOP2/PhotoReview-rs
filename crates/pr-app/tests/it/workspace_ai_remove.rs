//! The Remove tool of the workspace Develop: paint over an object and let a model fill it. Rust-only, no C#
//! counterpart. A fake engine and a fake server over the real model and picture stores under a `TempRoot`.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pr_app::coordinators::ai::{
    AI_THREAD, AiAdapter, AiDevice, AiEngine, AiError, AiFailure, AiFeature, AiMemory, AiNoiseRequest, AiStage,
    AiStateStore, AiUnavailable,
};
use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::coordinators::raw_sensor::RawSensorBackend;
use pr_app::input::primitives::{PointD, RectD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::localization::ai_texts::{self, AiText};
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::viewmodels::main::{AiDeps, BrushValue, MaskKind, RemovalValue, WorkspaceStore, removal_raw_moved};
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SceneItem};
use pr_core::ai::models::{DiskSpace, DownloadRequest, ModelFile, ModelStore, ModelTransport};
use pr_core::edit::blob_store::{BlobKey, BlobKind, BlobStore};
use pr_core::edit::local::{BRUSH_RADIUS_MAX, LOCALS_SCALE, MAX_BRUSH_POINTS, MAX_REMOVALS, Removal};
use pr_core::edit::recipe::{AiNoise, EditRecipe, RawRecipe};
use pr_core::edit::store::Fingerprint;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_core::model::enums::DecoderBackend;
use pr_core::session::store::Sha256;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_core::updates::checker::{HttpBody, HttpError, HttpResponse};
use pr_imaging::ai::refine::Mask;
use pr_imaging::decode_types::{
    DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, ImageInfo, PlatformImage,
};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use pr_imaging::memory_headroom::MemoryInfo;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::raw_linear::{Denoise, DenoisedError, DenoisedSource, HighlightMode, LinearImage, LinearRawDecoder};

use crate::support::main_env::{EnvOptions, MainEnv};
use crate::support::preview_fakes::{GIB, TIMEOUT, lock};
use crate::workspace_masks::{settle, states, target};

const NAMES: [&str; 2] = ["a.jpg", "b.jpg"];
const DATA: &[u8] = b"model bytes";
const URL: &str = "https://github.com/owner/repo/releases/download/v1/model.onnx";
const SMALL: (i32, i32) = (400, 300);

/// A photo of `original` size whose preview on screen is `preview`. A full decode gives the whole photo, or (`whole`
/// false) fails.
#[derive(Debug)]
struct Grey {
    preview: (i32, i32),
    original: (i32, i32),
    whole: bool,
}

impl ImageDecoder for Grey {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        let size = match (request.is_downscale_requested(), self.whole) {
            (true, _) => self.preview,
            (false, true) => self.original,
            (false, false) => {
                return Err(DecodeError::OutOfMemory {
                    message: "no full picture".to_owned(),
                });
            }
        };
        let pixels = PixelBuffer::allocate(size.0, size.1, PixelLayout::Bgr32).expect("allocate");
        let bytes = pixels.byte_count();
        let image = DecodedImage::new(
            PlatformImage::Pixels(Arc::new(pixels)),
            size.0,
            size.1,
            bytes,
            DecodedImageOptions {
                downscaled: size != self.original,
                orientation: 1,
                actual_backend: DecoderBackend::Wpf,
                original_width: self.original.0,
                original_height: self.original.1,
                exif: None,
                is_degraded_fallback: false,
            },
        )
        .unwrap_or_else(|error| panic!("test image: {error}"));
        Ok(Arc::new(image))
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Ok(ImageInfo::new(self.original.0, self.original.1))
    }
}

/// The edits in memory, by file name; every file holds the picture `picture`.
#[derive(Default)]
struct Edits {
    recipes: Mutex<HashMap<String, EditRecipe>>,
    picture: AtomicU8,
}

fn picture_of(byte: u8) -> Fingerprint {
    Fingerprint {
        hash: [byte; 32],
        length: 1,
    }
}

impl EditSource for Edits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        let recipe = lock(&self.recipes).get(&MainEnv::leaf(photo)).cloned();
        Ok(EditHandle {
            recipe: recipe.unwrap_or_default(),
            fingerprint: picture_of(self.picture.load(Ordering::SeqCst)),
        })
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        lock(&self.recipes).insert(MainEnv::leaf(photo), handle.recipe.clone());
        Ok(())
    }
}

/// Grey sensor data of `SMALL` size, whatever the file.
struct Linear;

impl LinearRawDecoder for Linear {
    fn decode_linear(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        let pixels = usize::try_from(SMALL.0 * SMALL.1).expect("pixels");
        Ok(LinearImage {
            width: SMALL.0,
            height: SMALL.1,
            rgb: vec![32_768; pixels * 3],
            scale: 1.0,
        })
    }
}

/// Every denoised picture mixes in and changes nothing.
struct Mixer;

impl DenoisedSource for Mixer {
    fn mix(
        &self,
        _noise: Denoise,
        _image: &mut LinearImage,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<(), DenoisedError> {
        Ok(())
    }
}

struct NoWorkspaceFile;

impl WorkspaceStore for NoWorkspaceFile {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

/// Fills what is painted with one green value.
struct Engine {
    store: Arc<ModelStore>,
    green: AtomicU8,
    fails: AtomicBool,
    calls: AtomicUsize,
    /// The pixel in the middle of each picture the model got.
    seen: Mutex<Vec<[u8; 3]>>,
}

impl AiEngine for Engine {
    fn availability(&self, feature: AiFeature, _: &CancelToken) -> Result<(), AiUnavailable> {
        let installed = self
            .store
            .models()
            .iter()
            .find(|model| model.feature == feature.model_feature())
            .is_some_and(|model| self.store.folder().join(&model.file).is_file());
        if installed {
            Ok(())
        } else {
            Err(AiUnavailable::NotInstalled)
        }
    }

    fn memory(&self) -> Option<AiMemory> {
        None
    }

    fn adapter(&self, _: &CancelToken) -> Option<AiAdapter> {
        None
    }

    fn subject(
        &self,
        _: &PixelBuffer,
        _: AiDevice,
        _: &CancelToken,
        _: &dyn Fn(AiStage),
    ) -> Result<Option<Mask>, AiError> {
        Err(AiError::Canceled)
    }

    fn sky(&self, _: &PixelBuffer, _: AiDevice, _: &CancelToken, _: &dyn Fn(AiStage)) -> Result<Option<Mask>, AiError> {
        Err(AiError::Canceled)
    }

    fn fill(
        &self,
        picture: &PixelBuffer,
        painted: &[u8],
        _: AiDevice,
        _: &CancelToken,
        _: &dyn Fn(AiStage),
    ) -> Result<PixelBuffer, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.fails.load(Ordering::SeqCst) {
            return Err(AiError::Failed("no".to_owned()));
        }
        let mut filled = PixelBuffer::allocate(picture.width(), picture.height(), picture.layout()).expect("allocate");
        let source = picture.bytes().expect("bytes");
        let middle = source.len() / 2 + usize::try_from(picture.width()).expect("width") * 2;
        lock(&self.seen).push([source[middle], source[middle + 1], source[middle + 2]]);
        let green = self.green.load(Ordering::SeqCst);
        let bytes = filled.bytes_mut().expect("bytes");
        bytes.copy_from_slice(source);
        for (pixel, &mask) in bytes.chunks_exact_mut(4).zip(painted) {
            if mask >= 128 {
                pixel[..3].copy_from_slice(&[10, green, 30]);
            }
        }
        Ok(filled)
    }

    fn noise(&self, _: &AiNoiseRequest, _: AiDevice, _: &CancelToken, _: &dyn Fn(AiStage)) -> Result<BlobKey, AiError> {
        Err(AiError::Canceled)
    }

    fn end_worker(&self) {}
}

struct Body(bool);

impl HttpBody for Body {
    fn read(&mut self, buffer: &mut [u8]) -> Result<usize, HttpError> {
        if std::mem::replace(&mut self.0, true) {
            return Ok(0);
        }
        buffer[..DATA.len()].copy_from_slice(DATA);
        Ok(DATA.len())
    }
}

struct Server;

impl ModelTransport for Server {
    fn get(&self, _: &DownloadRequest, _: Duration, _: &CancelToken) -> Result<HttpResponse, HttpError> {
        Ok(HttpResponse {
            status: 200,
            headers: Vec::new(),
            content_length: None,
            body: Box::new(Body(false)),
        })
    }
}

struct Roomy;

impl DiskSpace for Roomy {
    fn available_bytes(&self, _folder: &Path) -> io::Result<u64> {
        Ok(u64::MAX)
    }
}

fn model() -> ModelFile {
    let mut hasher = Sha256::new();
    hasher.update(DATA);
    ModelFile {
        id: "erase".to_owned(),
        feature: AiFeature::Fill.model_feature().to_owned(),
        version: "1".to_owned(),
        file: "erase.onnx".to_owned(),
        bytes: DATA.len() as u64,
        sha256: hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect(),
        url: Some(URL.to_owned()),
        licence: "Apache-2.0".to_owned(),
        attribution: "The authors".to_owned(),
    }
}

pub(crate) struct Rig {
    pub(crate) env: MainEnv,
    engine: Arc<Engine>,
    edits: Arc<Edits>,
}

/// Develop open on the first photo with the AI tools connected and the Remove tool open.
fn rig_with(preview: (i32, i32), original: (i32, i32), installed: bool) -> Rig {
    rig_of(
        Grey {
            preview,
            original,
            whole: true,
        },
        installed,
    )
}

fn rig_of(decoder: Grey, installed: bool) -> Rig {
    rig_from(decoder, installed, NAMES, None)
}

/// As [`rig_of`], over the photos `names`; `raw` is the stored edit of the first, developed from sensor data.
fn rig_from(decoder: Grey, installed: bool, names: [&str; 2], raw: Option<EditRecipe>) -> Rig {
    let edits = Arc::new(Edits::default());
    let sensor = raw.map(|recipe| {
        lock(&edits.recipes).insert(names[0].to_owned(), recipe);
        let decoder: Arc<dyn LinearRawDecoder> = Arc::new(Linear);
        let mixer: Arc<dyn DenoisedSource> = Arc::new(Mixer);
        (decoder, Some(mixer))
    });
    let source = Arc::clone(&edits) as Arc<dyn EditSource>;
    Rig {
        edits,
        ..rig_on(decoder, installed, source, names, sensor)
    }
}

type SensorParts = (Arc<dyn LinearRawDecoder>, Option<Arc<dyn DenoisedSource>>);

fn rig_on(
    decoder: Grey,
    installed: bool,
    edits: Arc<dyn EditSource>,
    names: [&str; 2],
    sensor: Option<SensorParts>,
) -> Rig {
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(decoder),
        ..EnvOptions::default()
    });
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
    });
    env.vm.set_develop(edits, renderer);
    if let Some((decoder, denoised)) = sensor {
        env.vm.set_raw_sensor(RawSensorBackend {
            decoder,
            memory: Arc::new(|| MemoryInfo {
                total_available: 8 * GIB,
                load: 0,
            }),
            denoised,
            unavailable: None,
        });
    }
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let data: PathBuf = env.root.join("ai");
    let store = Arc::new(ModelStore::new(&data, vec![model()]).expect("list"));
    if installed {
        std::fs::create_dir_all(store.folder()).expect("folder");
        std::fs::write(store.folder().join("erase.onnx"), DATA).expect("model");
    }
    let engine = Arc::new(Engine {
        store: Arc::clone(&store),
        green: AtomicU8::new(200),
        fails: AtomicBool::new(false),
        calls: AtomicUsize::new(0),
        seen: Mutex::default(),
    });
    env.vm.set_ai(AiDeps {
        engine: Arc::clone(&engine) as Arc<dyn AiEngine>,
        state: AiStateStore::new(Arc::new(PhysicalFileSystem), data.join("ai-state.json")),
        store,
        blobs: Arc::new(BlobStore::new(Arc::new(PhysicalFileSystem), data.join("edit-blobs"))),
        transport: Arc::new(Server),
        space: Arc::new(Roomy),
    });
    let (folder, _) = env.images("album", &names);
    env.open(&folder);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    let (photo, epoch) = target(&env);
    env.vm.toggle_removal_tool(&photo, epoch);
    settle(&mut env);
    assert!(env.vm.is_removing());
    Rig {
        env,
        engine,
        edits: Arc::default(),
    }
}

pub(crate) fn rig() -> Rig {
    rig_with(SMALL, SMALL, true)
}

fn dab(env: &mut MainEnv, x: f64, y: f64) {
    let (photo, epoch) = target(env);
    env.vm.dab_brush(&photo, epoch, PointD { x, y });
    settle(env);
}

fn remove(env: &mut MainEnv) {
    let (photo, epoch) = target(env);
    env.vm.remove_painted(&photo, epoch);
    settle(env);
}

fn remove_at(env: &mut MainEnv, x: f64, y: f64) {
    dab(env, x, y);
    remove(env);
}

/// Runs the worker that prepares the picture, so that the job itself waits in the queue.
fn start_and_hold_the_job(env: &mut MainEnv) {
    let (photo, epoch) = target(env);
    env.vm.remove_painted(&photo, epoch);
    assert!(env.runner.run_tagged(AI_THREAD), "the picture is prepared on a worker");
    env.pump();
    assert_eq!(env.runner.count_of(AI_THREAD), 1, "the job is queued");
}

fn note(env: &MainEnv) -> Option<String> {
    env.vm.ai_view().and_then(|view| view.note)
}

fn said(text: AiText) -> Option<String> {
    Some(ai_texts::text_for("en", text))
}

/// The pixel of the patch of `removal` over the pixel `(x, y)` of a photo of `SMALL` size, blue first, with its alpha.
fn patch_pixel(removal: &Removal, x: i32, y: i32) -> [u8; 4] {
    let blob = removal.pixels.as_deref().expect("loaded");
    assert_eq!(blob.kind, BlobKind::Patch);
    let edge = |value: i32, side: i32| (value * side + LOCALS_SCALE / 2) / LOCALS_SCALE;
    let (from, to) = removal.area;
    let (left, top) = (edge(from.x, SMALL.0), edge(from.y, SMALL.1));
    let width = edge(to.x, SMALL.0) - left;
    assert_eq!(u32::try_from(width), Ok(blob.shape.width), "not reduced");
    let at = usize::try_from(((y - top) * width + (x - left)) * 4).expect("inside the patch");
    blob.pixels[at..at + 4].try_into().expect("a pixel")
}

#[test]
fn painting_and_erasing_change_no_edit() {
    let mut rig = rig();
    dab(&mut rig.env, 0.5, 0.5);
    rig.env.vm.toggle_brush_erase();
    dab(&mut rig.env, 0.5, 0.5);

    let erased: Vec<bool> = rig.env.vm.painted_strokes().iter().map(|stroke| stroke.erase).collect();
    assert_eq!(erased, [false, true]);
    assert_eq!(states(&rig.env), 0);

    rig.env.vm.clear_painted();
    assert!(rig.env.vm.painted_strokes().is_empty());
}

#[test]
fn a_removal_is_one_step_with_the_filled_patch_and_undo_takes_it() {
    let mut rig = rig();
    remove_at(&mut rig.env, 0.5, 0.5);

    let removals = rig.env.vm.removals();
    assert_eq!(removals.len(), 1);
    assert_eq!(
        (removals[0].on, removals[0].opacity, removals[0].feather),
        (true, 100, 0)
    );
    assert_eq!(patch_pixel(&removals[0], 200, 150), [10, 200, 30, 255]);
    // Around the hole the patch has no alpha.
    let corner = &removals[0].pixels.as_deref().expect("loaded").pixels[..4];
    assert_eq!(corner[3], 0);
    assert!(rig.env.vm.painted_strokes().is_empty());
    assert_eq!(states(&rig.env), 2);

    rig.env.vm.edit_undo();
    settle(&mut rig.env);
    assert!(rig.env.vm.removals().is_empty());
}

#[test]
fn a_patch_names_the_picture_it_was_made_from_also_after_make_again() {
    let mut rig = rig();
    remove_at(&mut rig.env, 0.5, 0.5);
    let made = rig.env.vm.removals()[0].made;
    assert_eq!((made.of, made.noise), (Some(picture_of(0)), None));

    // The file holds another picture when Develop is opened again.
    rig.edits.picture.store(1, Ordering::SeqCst);
    rig.env.vm.toggle_edit_mode();
    settle(&mut rig.env);
    rig.env.vm.toggle_edit_mode();
    settle(&mut rig.env);
    let (photo, epoch) = target(&rig.env);
    rig.env.vm.toggle_removal_tool(&photo, epoch);
    settle(&mut rig.env);
    assert_eq!(rig.env.vm.removals()[0].made.of, Some(picture_of(0)));

    rig.env.vm.remake_removal(&photo, epoch, 0);
    settle(&mut rig.env);
    assert_eq!(rig.env.vm.removals()[0].made.of, Some(picture_of(1)));
}

#[test]
fn a_patch_names_the_noise_reduction_that_showed() {
    let base = BlobKey::parse(&"ab".repeat(32)).expect("a key");
    let noisy = EditRecipe {
        raw: RawRecipe {
            source: 1,
            ..RawRecipe::default()
        },
        ai_noise: Some(Arc::new(AiNoise {
            base,
            model: "m".to_owned(),
            version: "1".to_owned(),
            strength: 60,
        })),
        ..EditRecipe::default()
    };
    let decoder = Grey {
        preview: SMALL,
        original: SMALL,
        whole: true,
    };
    let mut rig = rig_from(decoder, true, ["a.cr3", "b.cr3"], Some(noisy));

    remove_at(&mut rig.env, 0.5, 0.5);

    assert_eq!(rig.env.vm.removals().len(), 1, "{:?}", note(&rig.env));
    assert_eq!(rig.env.vm.removals()[0].made.noise, Some((base, 60)));
    assert!(!rig.env.vm.removal_is_stale(0));

    let (photo, epoch) = target(&rig.env);
    rig.env.vm.noise_set(&photo, epoch, 30);
    settle(&mut rig.env);
    assert!(rig.env.vm.removal_is_stale(0));

    rig.env.vm.noise_set(&photo, epoch, 60);
    settle(&mut rig.env);
    assert!(!rig.env.vm.removal_is_stale(0));

    rig.env.vm.noise_remove(&photo, epoch);
    settle(&mut rig.env);
    assert!(rig.env.vm.removal_is_stale(0));
}

#[test]
fn a_patch_without_its_pixels_asks_to_be_made_again() {
    let mut first = rig();
    remove_at(&mut first.env, 0.5, 0.5);
    let mut recipe = first.env.vm.edit_recipe().expect("a recipe");
    recipe.locals = recipe.locals.map(|locals| locals.for_picture(picture_of(1)));
    drop(first);
    let decoder = Grey {
        preview: SMALL,
        original: SMALL,
        whole: true,
    };

    let rig = rig_from(decoder, true, NAMES, Some(recipe));

    assert!(rig.env.vm.removals()[0].pixels.is_none());
    assert!(rig.env.vm.removal_is_stale(0));
}

#[test]
fn a_painting_that_was_erased_starts_no_job() {
    let mut rig = rig();
    dab(&mut rig.env, 0.5, 0.5);
    rig.env.vm.toggle_brush_erase();
    rig.env.vm.set_brush_value(BrushValue::Size, 8_000);
    dab(&mut rig.env, 0.5, 0.5);
    remove(&mut rig.env);

    assert_eq!(note(&rig.env), said(AiText::NothingPainted));
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn cancel_keeps_the_painting() {
    let mut rig = rig();
    dab(&mut rig.env, 0.5, 0.5);
    start_and_hold_the_job(&mut rig.env);
    rig.env.vm.cancel_ai();
    settle(&mut rig.env);

    assert!(rig.env.vm.removals().is_empty());
    assert_eq!(rig.env.vm.painted_strokes().len(), 1);
    assert!(!rig.env.vm.is_ai_running());
}

#[test]
fn a_failed_job_keeps_the_painting() {
    let mut rig = rig();
    rig.engine.fails.store(true, Ordering::SeqCst);
    remove_at(&mut rig.env, 0.5, 0.5);

    assert!(rig.env.vm.removals().is_empty());
    assert_eq!(rig.env.vm.painted_strokes().len(), 1);
    let failure = AiFailure::Model(AiError::Failed("no".to_owned()));
    assert_eq!(note(&rig.env), ai_texts::failure_text("en", &failure));
}

#[test]
fn leaving_the_photo_cancels_the_job_and_drops_the_painting() {
    let mut rig = rig();
    dab(&mut rig.env, 0.5, 0.5);
    start_and_hold_the_job(&mut rig.env);
    rig.env.vm.next();
    settle(&mut rig.env);

    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
    assert!(!rig.env.vm.is_ai_running());
    rig.env.vm.previous();
    settle(&mut rig.env);
    assert!(rig.env.vm.painted_strokes().is_empty());
    assert!(rig.env.vm.removals().is_empty());
}

#[test]
fn more_than_forty_percent_of_the_photo_is_refused_before_the_job() {
    let mut rig = rig();
    rig.env.vm.set_brush_value(BrushValue::Size, BRUSH_RADIUS_MAX);
    // Two circles of 100 pixels radius: 52 % of 400 x 300.
    dab(&mut rig.env, 0.25, 0.5);
    dab(&mut rig.env, 0.75, 0.5);
    remove(&mut rig.env);

    assert_eq!(note(&rig.env), said(AiText::RemoveTooLarge));
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
    assert_eq!(rig.env.vm.painted_strokes().len(), 2);
}

#[test]
fn a_photo_shown_from_a_smaller_preview_is_filled_from_the_full_picture() {
    let mut rig = rig_with((40, 30), SMALL, true);
    let deadline = Instant::now() + TIMEOUT;
    while !rig.env.vm.presenter().zoom_detail().is_showing_original() {
        assert!(Instant::now() < deadline, "the original was not shown in time");
        rig.env.vm.presenter().wait_for_event(Duration::from_millis(20));
        rig.env.settle();
    }
    remove_at(&mut rig.env, 0.5, 0.5);

    assert_eq!(rig.env.vm.removals().len(), 1);
    assert_eq!(patch_pixel(&rig.env.vm.removals()[0], 200, 150), [10, 200, 30, 255]);
}

#[test]
fn a_preview_smaller_than_the_photo_is_not_filled() {
    let mut rig = rig_of(
        Grey {
            preview: (40, 30),
            original: SMALL,
            whole: false,
        },
        true,
    );
    remove_at(&mut rig.env, 0.5, 0.5);

    assert_eq!(note(&rig.env), said(AiText::NotFullSize));
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn a_seventeenth_removal_is_refused() {
    let mut rig = rig();
    rig.env.vm.set_brush_value(BrushValue::Size, 1_000);
    for at in 0..MAX_REMOVALS {
        remove_at(&mut rig.env, 0.1 + 0.05 * at as f64, 0.5);
    }
    assert_eq!(rig.env.vm.removals().len(), MAX_REMOVALS);

    remove_at(&mut rig.env, 0.5, 0.2);

    assert_eq!(rig.env.vm.removals().len(), MAX_REMOVALS);
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), MAX_REMOVALS);
    assert_eq!(note(&rig.env), said(AiText::RemoveTooMany));
}

#[test]
fn the_painting_stops_at_the_point_limit() {
    let mut rig = rig();
    let (photo, epoch) = target(&rig.env);
    let (a, b) = (PointD { x: 0.2, y: 0.2 }, PointD { x: 0.8, y: 0.8 });
    let to: Vec<PointD> = (0..MAX_BRUSH_POINTS + 10)
        .map(|at| if at % 2 == 0 { b } else { a })
        .collect();
    rig.env.vm.paint_brush(&photo, epoch, a, &to);
    rig.env.vm.mask_drag_end();

    let points: usize = rig
        .env
        .vm
        .painted_strokes()
        .iter()
        .map(|stroke| stroke.points.len())
        .sum();
    assert_eq!(points, MAX_BRUSH_POINTS);
    assert_eq!(
        rig.env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::BrushFull)
    );
}

#[test]
fn deleting_an_earlier_removal_marks_the_later_ones_over_it() {
    let mut rig = rig();
    remove_at(&mut rig.env, 0.5, 0.5);
    remove_at(&mut rig.env, 0.55, 0.5);
    remove_at(&mut rig.env, 0.1, 0.1);
    // The second job got the picture with the first removal applied.
    assert_eq!(*lock(&rig.engine.seen).get(1).expect("two jobs"), [10, 200, 30]);
    assert!((0..3).all(|at| !rig.env.vm.removal_is_stale(at)));

    let (photo, epoch) = target(&rig.env);
    rig.env.vm.delete_removal(&photo, epoch, 0);
    settle(&mut rig.env);

    assert_eq!(rig.env.vm.removals().len(), 2);
    assert!(rig.env.vm.removal_is_stale(0));
    assert!(!rig.env.vm.removal_is_stale(1));

    rig.env.vm.edit_undo();
    settle(&mut rig.env);
    assert_eq!(rig.env.vm.removals().len(), 3);
    assert!((0..3).all(|at| !rig.env.vm.removal_is_stale(at)));
}

#[test]
fn make_again_replaces_the_patch_and_keeps_the_rest() {
    let mut rig = rig();
    remove_at(&mut rig.env, 0.5, 0.5);
    let (photo, epoch) = target(&rig.env);
    rig.env
        .vm
        .set_removal_value(&photo, epoch, 0, RemovalValue::Opacity, 50, false);
    rig.env.vm.toggle_removal(&photo, epoch, 0);
    settle(&mut rig.env);
    let before = rig.env.vm.removals()[0].clone();
    let steps = states(&rig.env);
    rig.engine.green.store(90, Ordering::SeqCst);

    rig.env.vm.remake_removal(&photo, epoch, 0);
    settle(&mut rig.env);

    let after = rig.env.vm.removals();
    assert_eq!(after.len(), 1);
    assert_eq!((after[0].on, after[0].opacity), (false, 50));
    assert_ne!(after[0].patch, before.patch);
    assert_eq!(patch_pixel(&after[0], 200, 150), [10, 90, 30, 255]);
    assert_eq!(states(&rig.env), steps + 1);
}

#[test]
fn a_missing_model_is_asked_about_and_the_removal_follows_the_download() {
    let mut rig = rig_with(SMALL, SMALL, false);
    remove_at(&mut rig.env, 0.5, 0.5);
    assert!(rig.env.vm.ai_view().is_some_and(|view| view.offer.is_some()));
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);

    rig.env.vm.ai_download();
    settle(&mut rig.env);

    assert_eq!(rig.env.vm.removals().len(), 1);
}

#[test]
fn raw_values_far_from_those_of_the_patch_ask_for_make_again() {
    let made = RawRecipe {
        source: 1,
        ..RawRecipe::default()
    };
    let with = |exposure, recovery| RawRecipe {
        exposure,
        recovery,
        ..made
    };
    assert!(!removal_raw_moved(made, with(100, 0)));
    assert!(!removal_raw_moved(made, with(-100, 0)));
    assert!(removal_raw_moved(made, with(101, 0)));
    assert!(removal_raw_moved(made, with(-101, 0)));
    assert!(removal_raw_moved(made, with(0, 1)));
    assert!(!removal_raw_moved(with(0, 20), with(0, 60)));
    assert!(removal_raw_moved(made, RawRecipe::default()));
    let profiled = RawRecipe {
        camera_profile: BlobKey::parse(&"ab".repeat(32)),
        ..made
    };
    assert!(removal_raw_moved(made, profiled));
    assert!(removal_raw_moved(profiled, made));
}

fn warnings(env: &MainEnv) -> Vec<AiText> {
    match panels::read(PanelKind::Removal, &env.vm, &ShellSnapshot::default()) {
        PanelSnapshot::Removal(snapshot) => snapshot.tool.expect("the tool is open").warnings,
        other => panic!("not the removal panel: {other:?}"),
    }
}

#[test]
fn a_very_small_painting_names_the_spot_tool() {
    let mut rig = rig();
    dab(&mut rig.env, 0.5, 0.5);
    assert!(warnings(&rig.env).is_empty());

    rig.env.vm.clear_painted();
    // 2 pixels radius on a long side of 400.
    rig.env.vm.set_brush_value(BrushValue::Size, 500);
    dab(&mut rig.env, 0.5, 0.5);
    assert_eq!(warnings(&rig.env), [AiText::RemoveUseSpot]);
}

#[test]
fn a_hole_enlarged_more_than_threefold_is_said_to_look_soft() {
    // The painting alone: no job reads this large picture.
    let mut rig = rig_with((4000, 3000), (4000, 3000), true);
    rig.env.vm.set_brush_value(BrushValue::Size, BRUSH_RADIUS_MAX);
    dab(&mut rig.env, 0.5, 0.5);

    assert_eq!(warnings(&rig.env), [AiText::RemoveSoft]);
}

fn panel(env: &MainEnv, language: &str) -> (RectD, PanelSnapshot, Vec<SceneItem>) {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 220.0,
        height: 3000.0,
    };
    let snapshot = panels::read(PanelKind::Removal, &env.vm, &ShellSnapshot::default());
    let mut builder = PanelBuilder::new(PanelKind::Removal.owner(), area, language);
    panels::build(&snapshot, &mut builder);
    (area, snapshot, builder.finish(false).items)
}

fn click(env: &mut MainEnv, label: &str) {
    let (_, snapshot, items) = panel(env, "en");
    let item = items
        .into_iter()
        .find(|item| matches!(&item.kind, ItemKind::Button { text, .. } | ItemKind::Primary { text } if text == label))
        .unwrap_or_else(|| panic!("no button {label}"));
    let outcome = Outcome::Click {
        id: item.id,
        at: PointD {
            x: item.rect.x,
            y: item.rect.y,
        },
        ctrl: false,
        shift: false,
    };
    let action = panels::action(&outcome, Some(item.rect), &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
    settle(env);
}

#[test]
fn the_panel_removes_what_is_painted_and_stays_without_overlap() {
    let mut rig = rig();
    dab(&mut rig.env, 0.5, 0.5);
    click(&mut rig.env, &ai_texts::text_for("en", AiText::RemoveRun));
    assert_eq!(rig.env.vm.removals().len(), 1);
    dab(&mut rig.env, 0.5, 0.5);

    for language in ["en", "vi"] {
        let (area, _, items) = panel(&rig.env, language);
        for text in [
            AiText::RemoveTool,
            AiText::ClearPaint,
            AiText::RemoveRun,
            AiText::MakeAgain,
        ] {
            let label = ai_texts::text_for(language, text);
            let found = items
                .iter()
                .any(|item| matches!(&item.kind, ItemKind::Button { text, .. } | ItemKind::Primary { text } if *text == label));
            assert!(found, "{language}: {label}");
        }
        for (at, item) in items.iter().enumerate() {
            let rect = item.rect;
            assert!(rect.x >= area.x && rect.right() <= area.right(), "{language}: {item:?}");
            for other in &items[at + 1..] {
                let apart = rect.right() <= other.rect.x
                    || other.rect.right() <= rect.x
                    || rect.y + rect.height <= other.rect.y
                    || other.rect.y + other.rect.height <= rect.y;
                assert!(apart, "{language}: {item:?} over {other:?}");
            }
        }
    }

    click(&mut rig.env, &ai_texts::text_for("en", AiText::RemoveTool));
    assert!(!rig.env.vm.is_removing());
}

#[test]
fn the_remove_tool_keeps_one_short_hint_and_the_wait_on_its_buttons() {
    let mut rig = rig();
    dab(&mut rig.env, 0.5, 0.5);
    // 220 DIP of panel leave 34 characters a line.
    for (language, lines) in [("en", 2), ("vi", 1)] {
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 220.0,
            height: 3000.0,
        };
        let snapshot = panels::read(PanelKind::Removal, &rig.env.vm, &ShellSnapshot::default());
        let mut builder = PanelBuilder::new(PanelKind::Removal.owner(), area, language);
        panels::build(&snapshot, &mut builder);
        let built = builder.finish(false);
        let tips: HashMap<_, _> = built.tips.into_iter().collect();
        let tip = |item: &SceneItem| tips.get(&item.id).cloned();
        let hint = Some(ai_texts::text_for(language, AiText::RemoveHint));
        let wait = Some(ai_texts::text_for(language, AiText::RemoveWait));

        let of_text: Vec<Option<String>> = built
            .items
            .iter()
            .filter(|item| matches!(item.kind, ItemKind::Label { .. }))
            .map(tip)
            .filter(Option::is_some)
            .collect();
        assert_eq!(of_text, vec![hint; lines], "{language}");

        let label = ai_texts::text_for(language, AiText::RemoveRun);
        let run = built
            .items
            .iter()
            .find(|item| matches!(&item.kind, ItemKind::Primary { text } if *text == label))
            .expect("the main button");
        assert_eq!(tip(run), wait, "{language}");
        let label = ai_texts::text_for(language, AiText::RemoveTool);
        let tool = built
            .items
            .iter()
            .find(|item| matches!(&item.kind, ItemKind::Button { text, .. } if *text == label))
            .expect("the button of the tool");
        assert_eq!(tip(tool), wait, "{language}");
        let primary = built
            .items
            .iter()
            .filter(|item| matches!(item.kind, ItemKind::Primary { .. }))
            .count();
        assert_eq!(primary, 1, "{language}");
    }
}

#[test]
fn the_remove_panel_shows_and_hides_the_painting_and_closes_the_tool() {
    let mut rig = rig();
    dab(&mut rig.env, 0.5, 0.5);
    let shown = |env: &MainEnv| env.vm.mask_tool().map(|tool| tool.overlay);
    assert_eq!(shown(&rig.env), Some(true));

    let label = ai_texts::text_for("en", AiText::ShowPaint);
    let (_, snapshot, items) = panel(&rig.env, "en");
    let item = items
        .iter()
        .find(|item| matches!(&item.kind, ItemKind::Check { text, .. } if *text == label))
        .expect("the check of the painting");
    let outcome = Outcome::Click {
        id: item.id,
        at: PointD {
            x: item.rect.x,
            y: item.rect.y,
        },
        ctrl: false,
        shift: false,
    };
    let action = panels::action(&outcome, Some(item.rect), &snapshot).expect("an action");
    panels::apply(&mut rig.env.vm, &action);
    settle(&mut rig.env);
    assert_eq!(shown(&rig.env), Some(false));

    click(&mut rig.env, &workspace_texts::text_for("en", WorkspaceText::MaskDone));
    assert!(!rig.env.vm.is_removing());
}

#[test]
fn the_recycle_key_is_refused_in_the_words_of_the_remove_tool() {
    let mut rig = rig();
    rig.env.vm.apply_workspace_command(ReviewCommand::MASK_NO_RECYCLE);
    settle(&mut rig.env);
    assert_eq!(
        rig.env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::RemoveNoRecycle)
    );
}

#[test]
fn a_removal_asked_in_the_workspace_arrives_after_a_change_to_classic() {
    let mut rig = rig();
    dab(&mut rig.env, 0.5, 0.5);
    start_and_hold_the_job(&mut rig.env);
    rig.env.vm.switch_layout();
    settle(&mut rig.env);

    assert_eq!(rig.env.vm.removals().len(), 1);
    assert!(rig.env.vm.mask_tool().is_none());
}

#[test]
fn a_reset_ends_the_removal_that_is_still_being_made() {
    let mut rig = rig();
    dab(&mut rig.env, 0.5, 0.5);
    start_and_hold_the_job(&mut rig.env);
    rig.env.vm.edit_reset(true);
    settle(&mut rig.env);

    assert!(rig.env.vm.removals().is_empty());
    assert!(!rig.env.vm.is_ai_running());
    // The painting is no part of the edit.
    assert_eq!(rig.env.vm.painted_strokes().len(), 1);
}

#[test]
fn a_job_that_answers_during_a_stroke_leaves_the_stroke_to_go_on() {
    let mut rig = rig();
    dab(&mut rig.env, 0.25, 0.25);
    start_and_hold_the_job(&mut rig.env);
    let (photo, epoch) = target(&rig.env);
    let (from, to) = (PointD { x: 0.6, y: 0.6 }, PointD { x: 0.7, y: 0.6 });
    rig.env.vm.paint_brush(&photo, epoch, from, &[]);
    let press = rig.env.vm.edit_gesture();
    rig.env.settle();

    assert_eq!(rig.env.vm.removals().len(), 1);
    assert_eq!(rig.env.vm.edit_gesture(), press, "the press is still taken");
    rig.env.vm.paint_brush(&photo, epoch, from, &[to]);
    rig.env.vm.mask_drag_end();
    assert_eq!(rig.env.vm.painted_strokes().len(), 1);
    assert_eq!(rig.env.vm.painted_strokes()[0].points.len(), 2);

    dab(&mut rig.env, 0.2, 0.8);
    assert_eq!(rig.env.vm.painted_strokes().len(), 2);
}

#[test]
fn a_job_that_answers_during_a_slider_drag_leaves_the_drag_to_go_on() {
    let mut rig = rig();
    remove_at(&mut rig.env, 0.25, 0.25);
    dab(&mut rig.env, 0.7, 0.7);
    start_and_hold_the_job(&mut rig.env);
    let (photo, epoch) = target(&rig.env);
    rig.env
        .vm
        .set_removal_value(&photo, epoch, 0, RemovalValue::Opacity, 60, true);
    let press = rig.env.vm.edit_gesture();
    // Not `settle`: the held drag keeps the edit unsaved.
    rig.env
        .settle_until("the removal is added", |env| env.vm.removals().len() == 2);

    assert_eq!(rig.env.vm.removals().len(), 2);
    assert_eq!(rig.env.vm.edit_gesture(), press, "the press is still taken");
    assert_eq!(rig.env.vm.mask_tool().map(|tool| tool.selected), Some(0));
    rig.env
        .vm
        .set_removal_value(&photo, epoch, 0, RemovalValue::Opacity, 40, true);
    rig.env.vm.edit_drag_end();
    settle(&mut rig.env);
    assert_eq!(rig.env.vm.removals()[0].opacity, 40);
    assert_eq!(rig.env.vm.removals().len(), 2);
}

#[test]
fn a_stroke_whose_press_was_retired_is_not_continued() {
    let mut rig = rig();
    remove_at(&mut rig.env, 0.5, 0.5);
    let (photo, epoch) = target(&rig.env);
    rig.env.vm.paint_brush(&photo, epoch, PointD { x: 0.2, y: 0.2 }, &[]);
    let press = rig.env.vm.edit_gesture();
    // A key deletes a removal while the brush is held: the stroke is not ended, only its press.
    rig.env.vm.delete_removal(&photo, epoch, 0);
    settle(&mut rig.env);
    assert_ne!(rig.env.vm.edit_gesture(), press);
    dab(&mut rig.env, 0.8, 0.8);

    assert_eq!(rig.env.vm.painted_strokes().len(), 2);
}

#[test]
fn a_removal_under_the_new_one_deleted_during_the_job_marks_it() {
    let mut rig = rig();
    remove_at(&mut rig.env, 0.5, 0.5);
    dab(&mut rig.env, 0.55, 0.5);
    start_and_hold_the_job(&mut rig.env);
    let (photo, epoch) = target(&rig.env);
    rig.env.vm.delete_removal(&photo, epoch, 0);
    settle(&mut rig.env);

    assert_eq!(rig.env.vm.removals().len(), 1);
    assert!(rig.env.vm.removal_is_stale(0));
}

#[test]
fn the_old_patch_brought_back_by_undo_is_stale_again() {
    let mut rig = rig();
    remove_at(&mut rig.env, 0.5, 0.5);
    remove_at(&mut rig.env, 0.55, 0.5);
    let (photo, epoch) = target(&rig.env);
    rig.env.vm.delete_removal(&photo, epoch, 0);
    settle(&mut rig.env);
    rig.engine.green.store(90, Ordering::SeqCst);
    rig.env.vm.remake_removal(&photo, epoch, 0);
    settle(&mut rig.env);
    assert!(!rig.env.vm.removal_is_stale(0));

    rig.env.vm.edit_undo();
    settle(&mut rig.env);

    assert_eq!(rig.env.vm.removals().len(), 1);
    assert!(rig.env.vm.removal_is_stale(0));
}

#[test]
fn the_masks_panel_selects_no_mask_in_the_remove_tool() {
    let mut rig = rig();
    let (photo, epoch) = target(&rig.env);
    rig.env.vm.add_mask(&photo, epoch, MaskKind::Radial);
    settle(&mut rig.env);
    rig.env.vm.toggle_removal_tool(&photo, epoch);
    settle(&mut rig.env);
    assert!(rig.env.vm.is_removing());

    match panels::read(PanelKind::Masks, &rig.env.vm, &ShellSnapshot::default()) {
        PanelSnapshot::Masks(snapshot) => {
            assert_eq!(snapshot.rows.len(), 1);
            assert!(!snapshot.rows[0].selected);
            assert!(snapshot.selected.is_none());
            // The overlay check and "Done" are in the Remove panel.
            assert!(snapshot.overlay.is_none());
        }
        other => panic!("not the masks panel: {other:?}"),
    }
}

/// Sensor data of the size of a photo of `SMALL` size.
struct Sensor;

impl LinearRawDecoder for Sensor {
    fn decode_linear(&self, _: &DecodeRequest, _: HighlightMode, _: &CancelToken) -> Result<LinearImage, DecodeError> {
        Ok(LinearImage {
            width: SMALL.0,
            height: SMALL.1,
            rgb: vec![32_768; 400 * 300 * 3],
            scale: 1.0,
        })
    }
}

/// Every photo is developed from its sensor data.
struct FromSensor;

fn from_sensor() -> EditRecipe {
    EditRecipe {
        raw: RawRecipe {
            source: 1,
            ..RawRecipe::default()
        },
        ..EditRecipe::default()
    }
}

impl EditSource for FromSensor {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Edit(EditLook::of(&from_sensor()))
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: from_sensor(),
            fingerprint: picture_of(0),
        })
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

#[test]
fn a_fitted_raw_from_sensor_data_is_filled_from_the_whole_sensor() {
    // Four times the pixels of this preview are far fewer than the sensor has.
    let decoder = Grey {
        preview: (40, 30),
        original: SMALL,
        whole: true,
    };
    let mut rig = rig_on(
        decoder,
        true,
        Arc::new(FromSensor),
        ["a.cr3", "b.cr3"],
        Some((Arc::new(Sensor), None)),
    );

    remove_at(&mut rig.env, 0.5, 0.5);

    assert_eq!(rig.env.vm.removals().len(), 1, "{:?}", note(&rig.env));
    assert_eq!(patch_pixel(&rig.env.vm.removals()[0], 200, 150), [10, 200, 30, 255]);

    rig.engine.green.store(90, Ordering::SeqCst);
    let (photo, epoch) = target(&rig.env);
    rig.env.vm.remake_removal(&photo, epoch, 0);
    settle(&mut rig.env);
    assert_eq!(patch_pixel(&rig.env.vm.removals()[0], 200, 150), [10, 90, 30, 255]);
}

#[test]
fn a_removal_that_arrives_over_the_crop_frame_leaves_it_open() {
    let mut rig = rig();
    dab(&mut rig.env, 0.5, 0.5);
    start_and_hold_the_job(&mut rig.env);
    rig.env.vm.toggle_crop();
    assert!(rig.env.vm.is_cropping());
    let press = rig.env.vm.edit_gesture();

    settle(&mut rig.env);

    assert_eq!(rig.env.vm.removals().len(), 1);
    assert!(rig.env.vm.is_cropping());
    assert_eq!(rig.env.vm.edit_gesture(), press, "a held handle stays valid");
}

#[test]
fn clearing_the_painting_stops_the_removal_that_was_asked_for() {
    let mut rig = rig();
    dab(&mut rig.env, 0.5, 0.5);
    start_and_hold_the_job(&mut rig.env);
    rig.env.vm.clear_painted();
    settle(&mut rig.env);

    assert!(rig.env.vm.removals().is_empty());
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn clearing_the_painting_during_the_download_keeps_the_download_alone() {
    let mut rig = rig_with(SMALL, SMALL, false);
    remove_at(&mut rig.env, 0.5, 0.5);
    rig.env.vm.ai_download();
    rig.env.vm.clear_painted();
    settle(&mut rig.env);

    assert!(rig.env.vm.removals().is_empty());
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
    // The model came: the next removal starts at once.
    remove_at(&mut rig.env, 0.5, 0.5);
    assert_eq!(rig.env.vm.removals().len(), 1);
}

#[test]
fn undo_takes_painted_strokes_back_before_any_edit_step() {
    let mut rig = rig();
    remove_at(&mut rig.env, 0.5, 0.5);
    dab(&mut rig.env, 0.2, 0.2);
    dab(&mut rig.env, 0.8, 0.8);
    let painted = |env: &MainEnv| env.vm.painted_strokes().len();

    rig.env.vm.edit_undo();
    assert_eq!((painted(&rig.env), rig.env.vm.removals().len()), (1, 1));
    rig.env.vm.edit_redo();
    assert_eq!(painted(&rig.env), 2);
    rig.env.vm.edit_undo();
    rig.env.vm.edit_undo();
    assert_eq!((painted(&rig.env), states(&rig.env)), (0, 2));

    rig.env.vm.edit_undo();
    settle(&mut rig.env);
    assert!(rig.env.vm.removals().is_empty());
    rig.env.vm.edit_redo();
    settle(&mut rig.env);
    assert_eq!((painted(&rig.env), rig.env.vm.removals().len()), (0, 1));
}

#[test]
fn undoing_a_stroke_that_was_sent_stops_its_removal() {
    let mut rig = rig();
    dab(&mut rig.env, 0.5, 0.5);
    start_and_hold_the_job(&mut rig.env);
    rig.env.vm.edit_undo();
    settle(&mut rig.env);

    assert!(rig.env.vm.removals().is_empty());
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
}
