//! "Select subject" and "Select sky" of the workspace Develop and the AI models panel. Rust-only, no C# counterpart.
//! A fake engine and a fake server over the real model and picture stores under a `TempRoot`.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::ai::{
    AI_THREAD, AiAdapter, AiDevice, AiEngine, AiError, AiFailure, AiFeature, AiMemory, AiNoiseRequest, AiRefusal,
    AiStage, AiStateStore, AiUnavailable,
};
use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::coordinators::export::{EXPORT_THREAD, ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::coordinators::merge::{MergeFailure, MergeRequest, MergeStage, Merged, Merger};
use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter, Rewritten, WriteReport, WriteRequest};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::localization::ai_texts::{self, AiText};
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::main::{AiDeps, MaskKind, SelectKind, WorkspaceStore};
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::WorkspaceView;
use pr_app::workspace::panels::{self, PanelKind, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SceneItem};
use pr_core::abstractions::FileSystem;
use pr_core::ai::models::{DiskSpace, DownloadRequest, ModelError, ModelFile, ModelStore, ModelTransport};
use pr_core::edit::blob_store::BlobKey;
use pr_core::edit::blob_store::BlobStore;
use pr_core::edit::local::{MAX_MASKS, PictureOrigin, Shape};
use pr_core::edit::preset::PresetValues;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_core::metadata::{Rating, Replaced, XmpChange};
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
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

use crate::support::main_env::{EnvOptions, MainEnv};
use crate::support::preview_fakes::lock;
use crate::workspace_masks::{add, settle, states, target};

const NAMES: [&str; 2] = ["a.jpg", "b.jpg"];
const DATA: &[u8] = b"model bytes";
const URL: &str = "https://github.com/owner/repo/releases/download/v1/model.onnx";
/// The worker of the downloads, listings and removals of models.
const MODEL_THREAD: &str = "PhotoReviewRs.AiModel";
const UPRIGHT: (i32, i32) = (6000, 4000);
const PREVIEW: (i32, i32) = (60, 40);

/// A 6000 x 4000 photo with a preview that has pixels.
#[derive(Debug)]
struct Grey;

impl ImageDecoder for Grey {
    fn decode(&self, _request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        let pixels = PixelBuffer::allocate(PREVIEW.0, PREVIEW.1, PixelLayout::Bgr32).expect("allocate");
        let bytes = pixels.byte_count();
        let image = DecodedImage::new(
            PlatformImage::Pixels(Arc::new(pixels)),
            PREVIEW.0,
            PREVIEW.1,
            bytes,
            DecodedImageOptions {
                downscaled: true,
                orientation: 1,
                actual_backend: DecoderBackend::Wpf,
                original_width: UPRIGHT.0,
                original_height: UPRIGHT.1,
                exif: None,
                is_degraded_fallback: false,
            },
        )
        .unwrap_or_else(|error| panic!("test image: {error}"));
        Ok(Arc::new(image))
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Ok(ImageInfo::new(UPRIGHT.0, UPRIGHT.1))
    }
}

struct Untouched;

impl EditSource for Untouched {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: EditRecipe::default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, _photo: &str, _handle: &EditHandle) -> Result<(), StoreError> {
        Ok(())
    }
}

struct NoWorkspaceFile;

impl WorkspaceStore for NoWorkspaceFile {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

struct NoExporter;

impl JpegExporter for NoExporter {
    fn export(
        &self,
        _request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        Err(ExportFailure::Canceled)
    }
}

struct NoMerger;

impl Merger for NoMerger {
    fn merge(&self, _: &MergeRequest, _: &CancelToken, _: &dyn Fn(MergeStage)) -> Result<Merged, MergeFailure> {
        Err(MergeFailure::Canceled)
    }
}

/// Has a model when its file is in the model folder; finds `found`.
struct Engine {
    store: Arc<ModelStore>,
    found: Mutex<Option<Mask>>,
    calls: AtomicUsize,
    ended: AtomicUsize,
}

impl Engine {
    fn answer(&self) -> Result<Option<Mask>, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Ok(lock(&self.found).clone())
    }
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
        self.answer()
    }

    fn sky(&self, _: &PixelBuffer, _: AiDevice, _: &CancelToken, _: &dyn Fn(AiStage)) -> Result<Option<Mask>, AiError> {
        self.answer()
    }

    fn fill(
        &self,
        _: &PixelBuffer,
        _: &[u8],
        _: AiDevice,
        _: &CancelToken,
        _: &dyn Fn(AiStage),
    ) -> Result<PixelBuffer, AiError> {
        Err(AiError::Canceled)
    }

    fn noise(&self, _: &AiNoiseRequest, _: AiDevice, _: &CancelToken, _: &dyn Fn(AiStage)) -> Result<BlobKey, AiError> {
        Err(AiError::Canceled)
    }

    fn end_worker(&self) {
        self.ended.fetch_add(1, Ordering::SeqCst);
    }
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

/// Sends the model and counts the requests.
#[derive(Default)]
struct Server(AtomicUsize);

impl ModelTransport for Server {
    fn get(&self, _: &DownloadRequest, _: Duration, _: &CancelToken) -> Result<HttpResponse, HttpError> {
        self.0.fetch_add(1, Ordering::SeqCst);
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

fn model(id: &str, feature: AiFeature) -> ModelFile {
    let mut hasher = Sha256::new();
    hasher.update(DATA);
    ModelFile {
        id: id.to_owned(),
        feature: feature.model_feature().to_owned(),
        version: "1".to_owned(),
        file: format!("{id}.onnx"),
        bytes: DATA.len() as u64,
        sha256: hasher.finalize().iter().map(|byte| format!("{byte:02x}")).collect(),
        url: Some(URL.to_owned()),
        licence: "Apache-2.0".to_owned(),
        attribution: "The authors of a model with a very long name and an even longer list of credits".to_owned(),
    }
}

struct Rig {
    env: MainEnv,
    engine: Arc<Engine>,
    server: Arc<Server>,
    store: Arc<ModelStore>,
}

/// Develop open on the first photo with the AI tools connected; `installed`: both model files are there.
fn rig(installed: bool) -> Rig {
    rig_listing(installed, Some(URL))
}

/// As [`rig`], with `url` as the address the list gives for both models.
fn rig_listing(installed: bool, url: Option<&str>) -> Rig {
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(Grey),
        ..EnvOptions::default()
    });
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
    });
    env.vm.set_develop(Arc::new(Untouched) as Arc<dyn EditSource>, renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let data = env.root.join("ai");
    let mut models = vec![model("subject", AiFeature::Subject), model("sky", AiFeature::Sky)];
    for model in &mut models {
        model.url = url.map(str::to_owned);
    }
    let store = Arc::new(ModelStore::new(&data, models.clone()).expect("list"));
    if installed {
        std::fs::create_dir_all(store.folder()).expect("folder");
        for model in &models {
            std::fs::write(store.folder().join(&model.file), DATA).expect("model");
        }
    }
    let engine = Arc::new(Engine {
        store: Arc::clone(&store),
        found: Mutex::new(Some(Mask {
            width: 3,
            height: 2,
            data: vec![0, 128, 255, 255, 128, 0],
        })),
        calls: AtomicUsize::new(0),
        ended: AtomicUsize::new(0),
    });
    let server = Arc::new(Server::default());
    env.vm.set_ai(AiDeps {
        engine: Arc::clone(&engine) as Arc<dyn AiEngine>,
        state: AiStateStore::new(Arc::new(PhysicalFileSystem), data.join("ai-state.json")),
        store: Arc::clone(&store),
        blobs: Arc::new(BlobStore::new(Arc::new(PhysicalFileSystem), data.join("edit-blobs"))),
        transport: Arc::clone(&server) as Arc<dyn ModelTransport>,
        space: Arc::new(Roomy),
    });
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    Rig {
        env,
        engine,
        server,
        store,
    }
}

fn select(env: &mut MainEnv, origin: PictureOrigin) {
    let (photo, epoch) = target(env);
    env.vm.select_ai_mask(&photo, epoch, origin);
    settle(env);
}

/// Runs the worker that prepares the picture, so that the job itself waits in the queue.
fn start_and_hold_the_job(env: &mut MainEnv, origin: PictureOrigin) {
    let (photo, epoch) = target(env);
    env.vm.select_ai_mask(&photo, epoch, origin);
    assert!(env.runner.run_tagged(AI_THREAD), "the picture is prepared on a worker");
    env.pump();
    assert_eq!(env.runner.count_of(AI_THREAD), 1, "the job is queued");
}

fn picture_of(env: &MainEnv, index: usize) -> (PictureOrigin, (u32, u32)) {
    match &env.vm.masks()[index].shape {
        Shape::Picture(picture) => {
            assert!(picture.pixels.is_some(), "the mask is drawn at once");
            (picture.origin, picture.frame)
        }
        other => panic!("not a picture mask: {other:?}"),
    }
}

fn note(env: &MainEnv) -> Option<String> {
    env.vm.ai_view().and_then(|view| view.note)
}

#[test]
fn nothing_is_fetched_before_the_download_is_agreed_to() {
    let mut rig = rig(false);
    select(&mut rig.env, PictureOrigin::Subject);

    let offer = rig.env.vm.ai_view().and_then(|view| view.offer).expect("asked");
    assert!(offer.download);
    for part in ["subject", "github.com", "0.0 MB", "Apache-2.0"] {
        assert!(
            offer.lines.iter().any(|line| line.contains(part)),
            "{part}: {:?}",
            offer.lines
        );
    }
    assert_eq!(rig.server.0.load(Ordering::SeqCst), 0);
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);

    rig.env.vm.ai_download();
    settle(&mut rig.env);

    assert_eq!(rig.server.0.load(Ordering::SeqCst), 1);
    // The job the user asked for follows.
    assert_eq!(picture_of(&rig.env, 0), (PictureOrigin::Subject, (6000, 4000)));
}

#[test]
fn a_cancelled_question_fetches_nothing() {
    let mut rig = rig(false);
    select(&mut rig.env, PictureOrigin::Sky);
    rig.env.vm.cancel_ai();
    rig.env.vm.ai_download();
    settle(&mut rig.env);

    assert!(rig.env.vm.ai_view().is_some_and(|view| view.offer.is_none()));
    assert_eq!(rig.server.0.load(Ordering::SeqCst), 0);
    assert!(rig.env.vm.masks().is_empty());
}

#[test]
fn a_model_from_a_file_needs_no_server() {
    let mut rig = rig(false);
    let file: PathBuf = rig.env.root.join("brought.onnx");
    std::fs::write(&file, DATA).expect("file");
    *lock(&rig.env.dialog.picked_file) = Some(file);
    select(&mut rig.env, PictureOrigin::Sky);

    rig.env.vm.ai_install_from_file();
    settle(&mut rig.env);

    assert_eq!(rig.server.0.load(Ordering::SeqCst), 0);
    assert_eq!(picture_of(&rig.env, 0).0, PictureOrigin::Sky);
}

#[test]
fn the_mask_is_one_selected_step_with_the_overlay() {
    let mut rig = rig(true);
    let before = states(&rig.env);
    select(&mut rig.env, PictureOrigin::Subject);

    assert_eq!(rig.env.vm.masks().len(), 1);
    let tool = rig.env.vm.mask_tool().expect("the tool opens");
    assert!(tool.selected == 0 && tool.overlay && !tool.fresh);
    assert_eq!(states(&rig.env), before.max(1) + 1);

    rig.env.vm.edit_undo();
    settle(&mut rig.env);
    assert!(rig.env.vm.masks().is_empty());
}

#[test]
fn nothing_found_adds_nothing() {
    let mut rig = rig(true);
    *lock(&rig.engine.found) = None;
    select(&mut rig.env, PictureOrigin::Sky);

    assert!(rig.env.vm.masks().is_empty());
    assert_eq!(note(&rig.env), Some(ai_texts::text_for("en", AiText::NothingSky)));
    assert_eq!(states(&rig.env), 0);
    assert!(bar_and_cancel(&rig.env, "en").is_none());
}

#[test]
fn a_cancelled_job_adds_nothing() {
    let mut rig = rig(true);
    start_and_hold_the_job(&mut rig.env, PictureOrigin::Subject);
    rig.env.vm.cancel_ai();
    settle(&mut rig.env);

    assert!(rig.env.vm.masks().is_empty());
    assert_eq!(note(&rig.env), None);
    assert!(!rig.env.vm.is_ai_running());
    assert!(bar_and_cancel(&rig.env, "en").is_none());
}

#[test]
fn a_reset_ends_the_job_so_nothing_comes_back_onto_the_photo() {
    for button in [false, true] {
        let mut rig = rig(true);
        start_and_hold_the_job(&mut rig.env, PictureOrigin::Subject);
        if button {
            let (photo, epoch) = target(&rig.env);
            rig.env.vm.edit_reset_all(&photo, epoch);
        } else {
            rig.env.vm.edit_reset(true);
        }
        settle(&mut rig.env);

        assert!(rig.env.vm.masks().is_empty(), "button {button}");
        assert_eq!(rig.env.vm.edit_recipe(), Some(EditRecipe::default()));
        assert_eq!(note(&rig.env), None);
        assert!(!rig.env.vm.is_ai_running());
    }
}

#[test]
fn a_job_asked_in_the_workspace_adds_its_mask_after_a_change_to_classic() {
    let mut rig = rig(true);
    start_and_hold_the_job(&mut rig.env, PictureOrigin::Subject);
    rig.env.vm.switch_layout();
    settle(&mut rig.env);

    assert_eq!(rig.env.vm.masks().len(), 1);
    assert!(rig.env.vm.mask_tool().is_none(), "Classic has no mask tool");
}

#[test]
fn leaving_the_photo_cancels_the_job() {
    let mut rig = rig(true);
    start_and_hold_the_job(&mut rig.env, PictureOrigin::Subject);
    rig.env.vm.next();
    settle(&mut rig.env);

    assert!(rig.env.vm.masks().is_empty());
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
    assert!(!rig.env.vm.is_ai_running());
    assert!(bar_and_cancel(&rig.env, "en").is_none());
}

#[test]
fn a_ninth_mask_is_refused_before_the_job() {
    let mut rig = rig(true);
    for _ in 0..MAX_MASKS {
        add(&mut rig.env, MaskKind::Linear);
    }
    select(&mut rig.env, PictureOrigin::Subject);

    assert_eq!(rig.env.vm.masks().len(), MAX_MASKS);
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
    assert_eq!(
        rig.env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::MasksFull)
    );
}

#[test]
fn make_again_replaces_the_picture_and_keeps_the_rest() {
    let mut rig = rig(true);
    select(&mut rig.env, PictureOrigin::Subject);
    let (photo, epoch) = target(&rig.env);
    rig.env.vm.invert_mask(&photo, epoch, 0);
    settle(&mut rig.env);
    let before = rig.env.vm.masks()[0].clone();
    let steps = states(&rig.env);
    *lock(&rig.engine.found) = Some(Mask {
        width: 2,
        height: 1,
        data: vec![255, 0],
    });

    rig.env.vm.remake_ai_mask(&photo, epoch, 0);
    settle(&mut rig.env);

    let after = rig.env.vm.masks()[0].clone();
    assert_eq!(rig.env.vm.masks().len(), 1);
    assert!(after.invert);
    assert_ne!(after.shape, before.shape);
    assert_eq!(states(&rig.env), steps + 1);
}

#[test]
fn no_export_starts_while_a_job_runs() {
    let mut rig = rig(true);
    rig.env.vm.set_exporter(Arc::new(NoExporter));
    start_and_hold_the_job(&mut rig.env, PictureOrigin::Subject);

    rig.env.vm.export_current();

    assert_eq!(rig.env.vm.status_text(), ai_texts::text_for("en", AiText::ExportWaits));
    assert_eq!(rig.env.runner.count_of(EXPORT_THREAD), 0);
    settle(&mut rig.env);
}

#[test]
fn the_worker_ends_when_the_window_closes() {
    let mut rig = rig(true);
    select(&mut rig.env, PictureOrigin::Subject);
    let before = rig.engine.ended.load(Ordering::SeqCst);

    rig.env.vm.close_session();

    assert!(rig.engine.ended.load(Ordering::SeqCst) > before);
}

#[test]
fn an_installed_model_is_listed_and_removed_after_a_question() {
    let mut rig = rig(true);
    rig.env.vm.ai_models_want(true);
    settle(&mut rig.env);
    let ids: Vec<&str> = rig.env.vm.ai_models().iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["subject", "sky"]);

    rig.env.vm.ai_remove_model("sky");
    settle(&mut rig.env);

    assert!(!rig.store.folder().join("sky.onnx").exists());
    assert!(rig.store.folder().join("subject.onnx").exists());
    let asked = lock(&rig.env.dialog.confirmations).clone();
    assert!(
        asked
            .last()
            .is_some_and(|(_, text)| text.contains("Existing edits keep working"))
    );
}

/// The items of the Masks panel in a narrow column, in `language`.
fn panel(env: &MainEnv, language: &str) -> (RectD, Vec<SceneItem>) {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 220.0,
        height: 3000.0,
    };
    let snapshot = panels::read(PanelKind::Masks, &env.vm, &ShellSnapshot::default());
    let mut builder = PanelBuilder::new(PanelKind::Masks.owner(), area, language);
    panels::build(&snapshot, &mut builder);
    (area, builder.finish(false).items)
}

#[test]
fn the_question_with_long_texts_stays_inside_the_panel_without_overlap() {
    let mut rig = rig(false);
    select(&mut rig.env, PictureOrigin::Subject);
    for language in ["en", "vi"] {
        let (area, items) = panel(&rig.env, language);
        for text in [AiText::Download, AiText::InstallFromFile, AiText::Cancel] {
            let label = ai_texts::text_for(language, text);
            let found = items.iter().any(|item| match &item.kind {
                ItemKind::Primary { text: found } => text == AiText::Download && *found == label,
                ItemKind::Button { text: found, .. } => text != AiText::Download && *found == label,
                _ => false,
            });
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
}

#[test]
fn the_three_removals_have_labels_of_their_own() {
    for language in ["en", "vi"] {
        let [run, noise, model] = [AiText::RemoveRun, AiText::NoiseTakeOff, AiText::ModelDelete]
            .map(|text| ai_texts::text_for(language, text));
        assert!(run != noise && noise != model && run != model, "{language}");
    }
}

#[test]
fn every_refusal_and_text_is_there_in_both_languages() {
    let same_in_both = |english: String, vietnamese: String| {
        assert!(!english.is_empty() && !vietnamese.is_empty());
        assert_ne!(english, vietnamese);
    };
    for text in AiText::ALL {
        same_in_both(ai_texts::text_for("en", text), ai_texts::text_for("vi", text));
    }
    for refusal in [AiRefusal::Busy, AiRefusal::AppBusy, AiRefusal::Closed] {
        same_in_both(
            ai_texts::refusal_text("en", refusal),
            ai_texts::refusal_text("vi", refusal),
        );
    }
    let errors = [
        AiError::DeviceLost,
        AiError::Crashed,
        AiError::TimedOut,
        AiError::NotFinite,
        AiError::OutOfMemory,
        AiError::ModelDamaged,
        AiError::Failed("detail".to_owned()),
    ];
    let failures = errors.into_iter().map(AiFailure::Model).chain([
        AiFailure::Unavailable(AiUnavailable::OldWindows),
        AiFailure::Unavailable(AiUnavailable::FilesMissing),
        AiFailure::Unavailable(AiUnavailable::NotInstalled),
        AiFailure::NotEnoughMemory { needed: 2, free: 1 },
    ]);
    for failure in failures {
        let text = |language| ai_texts::failure_text(language, &failure).expect("said");
        same_in_both(text("en"), text("vi"));
    }
    let refused = [
        ModelError::UnknownModel,
        ModelError::NoAddress,
        ModelError::NoConsent,
        ModelError::RefusedAddress,
        ModelError::TooManyRedirects,
        ModelError::Status(500),
        ModelError::DiskFull {
            needed: 2,
            available: 1,
        },
        ModelError::Incomplete { got: 1, expected: 2 },
        ModelError::TooLarge,
        ModelError::Damaged,
        ModelError::NotInstalled,
        ModelError::NotPlain(PathBuf::from("m.onnx")),
        ModelError::Io(io::Error::other("disk")),
    ];
    for error in refused {
        let text = |language| ai_texts::model_error_text(language, &error).expect("said");
        same_in_both(text("en"), text("vi"));
    }
    assert_eq!(ai_texts::failure_text("en", &AiFailure::Model(AiError::Canceled)), None);
    assert_eq!(ai_texts::model_error_text("en", &ModelError::Canceled), None);
}

/// The second photo selected with the first, in the grid.
fn select_both(env: &mut MainEnv) {
    env.vm.show_view(WorkspaceView::Grid);
    let second = env.vm.catalog().paths()[1].clone();
    let epoch = env.vm.folder_load_epoch();
    env.vm.select_photo(&second, epoch, SelectKind::Range);
    assert_eq!(env.vm.selected_count(), 2);
}

fn items_of(env: &MainEnv, kind: PanelKind) -> Vec<SceneItem> {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 220.0,
        height: 3000.0,
    };
    let snapshot = panels::read(kind, &env.vm, &ShellSnapshot::default());
    let mut builder = PanelBuilder::new(kind.owner(), area, "en");
    panels::build(&snapshot, &mut builder);
    builder.finish(false).items
}

/// A click on the button number `nth` of the panel that says `text`.
fn click(env: &mut MainEnv, kind: PanelKind, text: AiText, nth: usize) {
    let label = ai_texts::text_for("en", text);
    let item = items_of(env, kind)
        .into_iter()
        .filter(
            |item| matches!(&item.kind, ItemKind::Button { text, .. } | ItemKind::Primary { text } if *text == label),
        )
        .nth(nth)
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
    let snapshot = panels::read(kind, &env.vm, &ShellSnapshot::default());
    let action = panels::action(&outcome, Some(item.rect), &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
}

#[test]
fn make_again_takes_the_clicked_one_of_two_masks_with_one_picture() {
    let mut rig = rig(true);
    select(&mut rig.env, PictureOrigin::Subject);
    select(&mut rig.env, PictureOrigin::Subject);
    let before = rig.env.vm.masks();
    assert_eq!(before.len(), 2);
    assert_eq!(before[0].shape, before[1].shape);
    *lock(&rig.engine.found) = Some(Mask {
        width: 2,
        height: 1,
        data: vec![255, 0],
    });

    let (photo, epoch) = target(&rig.env);
    rig.env.vm.remake_ai_mask(&photo, epoch, 1);
    settle(&mut rig.env);

    let after = rig.env.vm.masks();
    assert_eq!(after[0].shape, before[0].shape);
    assert_ne!(after[1].shape, before[1].shape);
    assert_eq!(rig.env.vm.mask_tool().map(|tool| tool.selected), Some(1));
}

#[test]
fn a_cancel_after_the_download_has_finished_starts_no_job() {
    let mut rig = rig(false);
    select(&mut rig.env, PictureOrigin::Subject);
    rig.env.vm.ai_download();
    assert!(rig.env.runner.run_tagged(MODEL_THREAD), "the download");

    rig.env.vm.cancel_ai();
    settle(&mut rig.env);

    assert_eq!(rig.server.0.load(Ordering::SeqCst), 1);
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
    assert!(rig.env.vm.masks().is_empty());
}

#[test]
fn the_models_panel_keeps_its_header_while_the_list_is_out_of_date() {
    let mut rig = rig(false);
    std::fs::create_dir_all(rig.store.folder()).expect("folder");
    std::fs::write(rig.store.folder().join("subject.onnx"), DATA).expect("model");
    rig.env.vm.ai_models_want(true);
    settle(&mut rig.env);
    select(&mut rig.env, PictureOrigin::Sky);
    rig.env.vm.ai_download();
    assert!(rig.env.runner.run_tagged(MODEL_THREAD), "the download");
    // A closed section is not asked for its list again.
    rig.env.pump();

    let items = items_of(&rig.env, PanelKind::AiModels);
    assert!(items.iter().any(|item| matches!(item.kind, ItemKind::Header { .. })));

    settle(&mut rig.env);
    let ids: Vec<&str> = rig.env.vm.ai_models().iter().map(|model| model.id.as_str()).collect();
    assert_eq!(ids, ["subject", "sky"]);
}

#[test]
fn no_job_starts_while_an_export_runs() {
    let mut rig = rig(true);
    rig.env.vm.set_exporter(Arc::new(NoExporter));
    rig.env.vm.export_current();
    assert!(rig.env.vm.is_exporting());
    let (photo, epoch) = target(&rig.env);

    rig.env.vm.select_ai_mask(&photo, epoch, PictureOrigin::Subject);

    assert_eq!(note(&rig.env), Some(ai_texts::refusal_text("en", AiRefusal::AppBusy)));
    assert_eq!(rig.env.runner.count_of(AI_THREAD), 0);
    settle(&mut rig.env);
}

#[test]
fn no_blend_and_no_export_of_a_selection_starts_while_a_job_winds_down() {
    let mut rig = rig(true);
    rig.env.vm.set_exporter(Arc::new(NoExporter));
    rig.env.vm.set_merger(Arc::new(NoMerger));
    start_and_hold_the_job(&mut rig.env, PictureOrigin::Subject);
    let waits = ai_texts::text_for("en", AiText::ExportWaits);

    rig.env.vm.merge_selection();
    assert_eq!(rig.env.vm.status_text(), waits);
    assert!(!rig.env.vm.is_merging());

    select_both(&mut rig.env);
    rig.env.vm.export_current();
    assert_eq!(rig.env.vm.status_text(), waits);
    assert!(!rig.env.vm.is_exporting());
    settle(&mut rig.env);
}

#[test]
fn an_idle_worker_ends_before_an_export_a_blend_and_in_low_resource_mode() {
    let mut rig = rig(true);
    rig.env.vm.set_exporter(Arc::new(NoExporter));
    rig.env.vm.set_merger(Arc::new(NoMerger));
    select(&mut rig.env, PictureOrigin::Subject);
    let ended = |rig: &Rig| rig.engine.ended.load(Ordering::SeqCst);

    let before = ended(&rig);
    rig.env.vm.export_current();
    assert!(ended(&rig) > before, "export");
    settle(&mut rig.env);

    select_both(&mut rig.env);
    settle(&mut rig.env);
    let before = ended(&rig);
    rig.env.vm.merge_selection();
    settle(&mut rig.env);
    assert!(ended(&rig) > before, "blend");

    let before = ended(&rig);
    rig.env.vm.toggle_low_resource();
    assert!(ended(&rig) > before, "low resource");
    settle(&mut rig.env);
}

#[test]
fn the_buttons_of_the_masks_panel_do_what_they_say() {
    let mut rig = rig(false);
    let offered = |rig: &Rig| rig.env.vm.ai_view().and_then(|view| view.offer);

    click(&mut rig.env, PanelKind::Masks, AiText::SelectSky, 0);
    settle(&mut rig.env);
    assert!(offered(&rig).is_some_and(|offer| offer.lines.iter().any(|line| line.contains("sky"))));
    click(&mut rig.env, PanelKind::Masks, AiText::Cancel, 0);
    assert!(offered(&rig).is_none());

    click(&mut rig.env, PanelKind::Masks, AiText::SelectSubject, 0);
    settle(&mut rig.env);
    click(&mut rig.env, PanelKind::Masks, AiText::Download, 0);
    settle(&mut rig.env);
    assert_eq!(rig.server.0.load(Ordering::SeqCst), 1);
    assert_eq!(picture_of(&rig.env, 0).0, PictureOrigin::Subject);

    let before = rig.env.vm.masks()[0].shape.clone();
    *lock(&rig.engine.found) = Some(Mask {
        width: 2,
        height: 1,
        data: vec![255, 0],
    });
    click(&mut rig.env, PanelKind::Masks, AiText::MakeAgain, 0);
    settle(&mut rig.env);
    assert_eq!(rig.env.vm.masks().len(), 1);
    assert_ne!(rig.env.vm.masks()[0].shape, before);

    let file: PathBuf = rig.env.root.join("brought.onnx");
    std::fs::write(&file, DATA).expect("file");
    *lock(&rig.env.dialog.picked_file) = Some(file);
    click(&mut rig.env, PanelKind::Masks, AiText::SelectSky, 0);
    settle(&mut rig.env);
    click(&mut rig.env, PanelKind::Masks, AiText::InstallFromFile, 0);
    settle(&mut rig.env);
    assert_eq!(rig.server.0.load(Ordering::SeqCst), 1);
    assert_eq!(picture_of(&rig.env, 1).0, PictureOrigin::Sky);
}

#[test]
fn the_cancel_button_of_a_running_job_stops_it() {
    let mut rig = rig(true);
    click(&mut rig.env, PanelKind::Masks, AiText::SelectSubject, 0);
    assert!(rig.env.runner.run_tagged(AI_THREAD), "the picture is prepared");
    rig.env.pump();

    click(&mut rig.env, PanelKind::Masks, AiText::Cancel, 0);
    settle(&mut rig.env);

    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
    assert!(rig.env.vm.masks().is_empty());
}

#[test]
fn the_remove_button_removes_the_model_of_its_row() {
    let mut rig = rig(true);
    rig.env.vm.ai_models_want(true);
    settle(&mut rig.env);

    click(&mut rig.env, PanelKind::AiModels, AiText::ModelDelete, 1);
    settle(&mut rig.env);

    assert!(!rig.store.folder().join("sky.onnx").exists());
    assert!(rig.store.folder().join("subject.onnx").exists());
}

const BATCH_THREAD: &str = "PhotoReviewRs.BatchEdit";

fn preset() -> EditAction {
    EditAction::ApplyPreset(PresetValues {
        temperature: 25,
        ..PresetValues::default()
    })
}

fn apply_to_selection(env: &mut MainEnv) {
    let state = env.vm.edit_menu_state().expect("a quick edit menu");
    env.vm.apply_edit_action(&state.photo, state.folder_epoch, &preset());
}

#[test]
fn a_change_of_many_photos_does_not_start_while_an_ai_job_runs() {
    let mut rig = rig(true);
    start_and_hold_the_job(&mut rig.env, PictureOrigin::Subject);
    select_both(&mut rig.env);

    apply_to_selection(&mut rig.env);

    assert!(lock(&rig.env.dialog.confirmations).is_empty());
    assert_eq!(rig.env.runner.count_of(BATCH_THREAD), 0);
    settle(&mut rig.env);
}

#[test]
fn no_job_starts_while_many_photos_are_written() {
    let mut rig = rig(true);
    select_both(&mut rig.env);
    apply_to_selection(&mut rig.env);
    assert_eq!(rig.env.runner.count_of(BATCH_THREAD), 1);
    rig.env.vm.toggle_edit_mode();
    rig.env.settle_holding("the recipe is read", &[BATCH_THREAD], |env| {
        env.vm.edit_recipe().is_some()
    });
    let (photo, epoch) = target(&rig.env);

    rig.env.vm.select_ai_mask(&photo, epoch, PictureOrigin::Subject);

    assert_eq!(note(&rig.env), Some(ai_texts::refusal_text("en", AiRefusal::AppBusy)));
    assert_eq!(rig.env.runner.count_of(AI_THREAD), 0);
    settle(&mut rig.env);
}

#[test]
fn a_mask_that_arrives_in_the_remove_tool_leaves_the_tool_and_its_brush() {
    let mut rig = rig(true);
    start_and_hold_the_job(&mut rig.env, PictureOrigin::Subject);
    let (photo, epoch) = target(&rig.env);
    rig.env.vm.toggle_removal_tool(&photo, epoch);
    rig.env.settle_holding("the tool is open", &[AI_THREAD], |_| false);
    rig.env.vm.paint_brush(&photo, epoch, PointD { x: 0.5, y: 0.5 }, &[]);
    let press = rig.env.vm.edit_gesture();

    settle(&mut rig.env);

    assert_eq!(rig.env.vm.masks().len(), 1);
    assert!(rig.env.vm.is_removing());
    assert_eq!(rig.env.vm.edit_gesture(), press, "the press is still taken");
    assert_eq!(rig.env.vm.painted_strokes().len(), 1);
    assert_eq!(note(&rig.env), Some(ai_texts::text_for("en", AiText::MaskAdded)));
}

#[test]
fn a_mask_that_arrives_over_the_crop_frame_leaves_it_open() {
    let mut rig = rig(true);
    start_and_hold_the_job(&mut rig.env, PictureOrigin::Subject);
    rig.env.vm.toggle_crop();
    assert!(rig.env.vm.is_cropping());

    settle(&mut rig.env);

    assert_eq!(rig.env.vm.masks().len(), 1);
    assert!(rig.env.vm.is_cropping());
    assert!(!rig.env.vm.is_masking());
}

#[test]
fn a_mask_that_arrives_in_guided_upright_leaves_it_open() {
    let mut rig = rig(true);
    start_and_hold_the_job(&mut rig.env, PictureOrigin::Subject);
    let (photo, epoch) = target(&rig.env);
    rig.env.vm.toggle_guided_upright(&photo, epoch);
    assert!(rig.env.vm.is_guiding());

    settle(&mut rig.env);

    assert_eq!(rig.env.vm.masks().len(), 1);
    assert!(rig.env.vm.is_guiding());
    assert!(!rig.env.vm.is_masking());
}

#[test]
fn a_mask_that_arrives_over_the_neutral_picker_leaves_it_open() {
    let mut rig = rig(true);
    start_and_hold_the_job(&mut rig.env, PictureOrigin::Subject);
    let (photo, epoch) = target(&rig.env);
    rig.env.vm.toggle_neutral_pick(&photo, epoch);
    assert!(rig.env.vm.is_picking_neutral());

    settle(&mut rig.env);

    assert_eq!(rig.env.vm.masks().len(), 1);
    assert!(rig.env.vm.is_picking_neutral());
    assert!(!rig.env.vm.is_masking());
}

/// Writes a rating into the photo itself: the file grows, its pixels stay.
struct IntoThePhoto;

fn append_a_byte(path: &str) {
    let mut bytes = std::fs::read(path).expect("read");
    bytes.push(0);
    std::fs::write(path, bytes).expect("write");
}

impl MetadataWriter for IntoThePhoto {
    fn write(&self, _: &str, _: &XmpChange, _: Option<&XmpChange>) -> Result<Replaced, MetadataFailure> {
        Ok(Replaced::Nothing)
    }

    fn write_places(&self, photo: &str, _: &WriteRequest<'_>) -> WriteReport {
        let stat = || PhysicalFileSystem.get_file_stat(Path::new(photo)).expect("stat");
        let before = stat();
        append_a_byte(photo);
        WriteReport {
            sidecar: Some(Ok(Replaced::Nothing)),
            jpeg: None,
            rewritten: Some(Rewritten {
                path: photo.to_owned(),
                before,
                after: stat(),
            }),
        }
    }
}

#[test]
fn a_rating_written_into_the_photo_during_the_job_keeps_the_result() {
    let mut rig = rig(true);
    rig.env.vm.set_metadata_writer(Arc::new(IntoThePhoto), true);
    start_and_hold_the_job(&mut rig.env, PictureOrigin::Subject);
    let (photo, _) = target(&rig.env);
    let length = std::fs::metadata(&photo).expect("photo").len();

    rig.env
        .vm
        .apply_metadata(XmpChange::Rating(Rating::new(3).expect("stars")), false);
    rig.env.settle_holding("the rating is written", &[AI_THREAD], |_| false);
    assert_eq!(std::fs::metadata(&photo).expect("photo").len(), length + 1);
    settle(&mut rig.env);

    assert_eq!(rig.env.vm.masks().len(), 1);
}

#[test]
fn a_photo_changed_by_another_program_during_the_job_is_said() {
    let mut rig = rig(true);
    start_and_hold_the_job(&mut rig.env, PictureOrigin::Subject);
    let (photo, _) = target(&rig.env);
    append_a_byte(&photo);

    settle(&mut rig.env);

    assert!(rig.env.vm.masks().is_empty());
    assert_eq!(note(&rig.env), Some(ai_texts::text_for("en", AiText::PhotoChanged)));
}

/// The share the bar of the Masks panel shows and the rectangle of its Cancel; `None` without a bar.
fn bar_and_cancel(env: &MainEnv, language: &str) -> Option<(Option<f32>, RectD)> {
    let (_, items) = panel(env, language);
    let share = items.iter().find_map(|item| match item.kind {
        ItemKind::Progress { fraction } => Some(fraction),
        _ => None,
    })?;
    let label = ai_texts::text_for(language, AiText::Cancel);
    let cancel = items
        .iter()
        .find(|item| matches!(&item.kind, ItemKind::Button { text, .. } if *text == label))?;
    Some((share, cancel.rect))
}

#[test]
fn a_download_and_the_job_after_it_keep_cancel_in_one_place() {
    for language in ["en", "vi"] {
        let mut rig = rig(false);
        select(&mut rig.env, PictureOrigin::Subject);
        rig.env.vm.ai_download();
        let (share, place) = bar_and_cancel(&rig.env, language).expect("the download");
        assert_eq!(share, Some(0.0), "{language}");

        assert!(rig.env.runner.run_tagged(MODEL_THREAD), "the download");
        rig.env.pump();
        assert_eq!(bar_and_cancel(&rig.env, language), Some((None, place)), "{language}");
        assert!(rig.env.runner.run_tagged(AI_THREAD), "the picture is prepared");
        rig.env.pump();
        assert_eq!(bar_and_cancel(&rig.env, language), Some((None, place)), "{language}");

        settle(&mut rig.env);
        assert!(bar_and_cancel(&rig.env, language).is_none(), "{language}");
    }
}

/// The AI models panel after the folder was looked at.
fn listed(mut rig: Rig) -> Rig {
    rig.env.vm.ai_models_want(true);
    settle(&mut rig.env);
    rig
}

fn labels(items: &[SceneItem], text: &str) -> usize {
    items
        .iter()
        .filter(|item| matches!(&item.kind, ItemKind::Label { text: found } if found == text))
        .count()
}

fn buttons(items: &[SceneItem], text: &str) -> usize {
    items
        .iter()
        .filter(|item| matches!(&item.kind, ItemKind::Button { text: found, .. } if found == text))
        .count()
}

#[test]
fn every_listed_model_shows_its_state_and_buttons_in_both_languages() {
    let rig = listed(rig(false));
    for language in ["en", "vi"] {
        let snapshot = panels::read(PanelKind::AiModels, &rig.env.vm, &ShellSnapshot::default());
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 220.0,
            height: 3000.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::AiModels.owner(), area, language);
        panels::build(&snapshot, &mut builder);
        let items = builder.finish(false).items;
        let text = |text| ai_texts::text_for(language, text);
        assert_eq!(labels(&items, &text(AiText::ModelMissing)), 2, "{language}");
        assert_eq!(buttons(&items, &text(AiText::Download)), 2, "{language}");
        assert_eq!(buttons(&items, &text(AiText::InstallFromFile)), 2, "{language}");
        assert_eq!(buttons(&items, &text(AiText::ModelDelete)), 0, "{language}");
    }
}

#[test]
fn a_no_to_the_question_of_the_panel_downloads_nothing() {
    let mut rig = listed(rig(false));
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    click(&mut rig.env, PanelKind::AiModels, AiText::Download, 0);
    settle(&mut rig.env);

    assert_eq!(rig.server.0.load(Ordering::SeqCst), 0);
    assert!(!rig.store.folder().join("subject.onnx").exists());
    let asked = lock(&rig.env.dialog.confirmations).clone();
    let (_, question) = asked.last().expect("asked");
    for part in [
        "subject",
        "github.com",
        "0.0 MB",
        "Apache-2.0",
        "The authors of a model",
    ] {
        assert!(question.contains(part), "{part}: {question}");
    }
}

#[test]
fn a_download_of_the_panel_installs_the_model_and_starts_no_job() {
    let mut rig = listed(rig(false));

    click(&mut rig.env, PanelKind::AiModels, AiText::Download, 0);
    settle(&mut rig.env);

    assert_eq!(rig.server.0.load(Ordering::SeqCst), 1);
    assert!(rig.store.folder().join("subject.onnx").exists());
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
    assert!(rig.env.vm.masks().is_empty());
    let items = items_of(&rig.env, PanelKind::AiModels);
    assert_eq!(labels(&items, &ai_texts::text_for("en", AiText::ModelInstalled)), 1);
    assert_eq!(buttons(&items, &ai_texts::text_for("en", AiText::ModelDelete)), 1);
}

#[test]
fn a_download_of_the_panel_drops_the_question_about_another_model() {
    let mut rig = listed(rig(false));
    select(&mut rig.env, PictureOrigin::Subject);
    assert!(rig.env.vm.ai_view().is_some_and(|view| view.offer.is_some()));

    // The second row of the panel: sky.
    click(&mut rig.env, PanelKind::AiModels, AiText::Download, 1);

    assert!(rig.env.vm.ai_view().is_some_and(|view| view.offer.is_none()));
    let (_, items) = panel(&rig.env, "en");
    assert_eq!(buttons(&items, &ai_texts::text_for("en", AiText::Cancel)), 1);
    settle(&mut rig.env);
    assert!(rig.store.folder().join("sky.onnx").exists());
    assert!(!rig.store.folder().join("subject.onnx").exists());
}

#[test]
fn a_file_with_another_hash_is_said_in_the_panel() {
    let mut rig = listed(rig(false));
    let file: PathBuf = rig.env.root.join("brought.onnx");
    std::fs::write(&file, b"other bytes").expect("file");
    *lock(&rig.env.dialog.picked_file) = Some(file);

    click(&mut rig.env, PanelKind::AiModels, AiText::InstallFromFile, 0);
    settle(&mut rig.env);

    assert!(!rig.store.folder().join("subject.onnx").exists());
    let said = ai_texts::model_error_text("en", &ModelError::Damaged);
    assert_eq!(rig.env.vm.ai_fetch_error().map(str::to_owned), said);
}

#[test]
fn a_model_without_an_address_only_takes_a_file() {
    let mut rig = listed(rig_listing(false, None));
    let items = items_of(&rig.env, PanelKind::AiModels);
    assert_eq!(buttons(&items, &ai_texts::text_for("en", AiText::Download)), 0);
    assert_eq!(buttons(&items, &ai_texts::text_for("en", AiText::InstallFromFile)), 2);

    rig.env.vm.ai_download_model("subject");

    assert!(lock(&rig.env.dialog.confirmations).is_empty());
    assert_eq!(rig.env.runner.count_of(MODEL_THREAD), 0);
}

#[test]
fn the_cancel_of_the_panel_stops_its_download() {
    let mut rig = listed(rig(false));
    click(&mut rig.env, PanelKind::AiModels, AiText::Download, 0);
    assert!(rig.env.vm.ai_fetch_view().is_some());

    click(&mut rig.env, PanelKind::AiModels, AiText::Cancel, 0);
    settle(&mut rig.env);

    assert_eq!(rig.server.0.load(Ordering::SeqCst), 0);
    assert!(!rig.store.folder().join("subject.onnx").exists());
    assert!(rig.env.vm.ai_fetch_view().is_none());
    assert_eq!(rig.env.vm.ai_fetch_error(), None);
}

#[test]
fn a_reservation_keeps_jobs_exports_blends_and_removals_out() {
    let mut rig = listed(rig(true));
    rig.env.vm.set_exporter(Arc::new(NoExporter));
    rig.env.vm.set_merger(Arc::new(NoMerger));
    let held = rig.env.vm.reserve_ai(AiFeature::Upscale).expect("free");

    let (photo, epoch) = target(&rig.env);
    rig.env.vm.select_ai_mask(&photo, epoch, PictureOrigin::Subject);
    assert_eq!(note(&rig.env), Some(ai_texts::refusal_text("en", AiRefusal::Busy)));
    assert_eq!(rig.env.runner.count_of(AI_THREAD), 0);

    rig.env.vm.ai_remove_model("sky");
    assert_eq!(rig.env.vm.status_text(), ai_texts::refusal_text("en", AiRefusal::Busy));
    assert!(lock(&rig.env.dialog.confirmations).is_empty());

    select_both(&mut rig.env);
    let waits = ai_texts::text_for("en", AiText::ExportWaits);
    rig.env.vm.merge_selection();
    assert_eq!(rig.env.vm.status_text(), waits);
    assert!(!rig.env.vm.is_merging());
    rig.env.vm.export_current();
    assert_eq!(rig.env.vm.status_text(), waits);
    assert!(!rig.env.vm.is_exporting());

    drop(held);
    assert!(!rig.env.vm.is_ai_running());
    settle(&mut rig.env);
}

#[test]
fn no_reservation_and_no_removal_while_an_export_runs() {
    let mut rig = listed(rig(true));
    rig.env.vm.set_exporter(Arc::new(NoExporter));
    rig.env.vm.export_current();
    assert!(rig.env.vm.is_exporting());

    assert!(rig.env.vm.reserve_ai(AiFeature::Upscale).is_none());
    rig.env.vm.ai_remove_model("sky");
    assert_eq!(
        rig.env.vm.status_text(),
        ai_texts::refusal_text("en", AiRefusal::AppBusy)
    );
    assert!(lock(&rig.env.dialog.confirmations).is_empty());

    settle(&mut rig.env);
    assert!(rig.store.folder().join("sky.onnx").exists());
}

#[test]
fn no_reservation_while_a_blend_runs() {
    let mut rig = rig(true);
    rig.env.vm.set_merger(Arc::new(NoMerger));
    select_both(&mut rig.env);
    settle(&mut rig.env);
    rig.env.vm.merge_selection();
    assert!(rig.env.vm.is_merging());

    assert!(rig.env.vm.reserve_ai(AiFeature::Upscale).is_none());

    settle(&mut rig.env);
}
