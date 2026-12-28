//! AI noise reduction of a RAW in the RAW panel of Develop. Rust-only, no C# counterpart. A fake engine, a fake sensor
//! decoder, a fake reader of the denoised pictures and a fake clock.

use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use pr_app::coordinators::ai::{
    AI_THREAD, AiAdapter, AiDevice, AiEngine, AiError, AiFeature, AiMemory, AiNoiseRequest, AiStage, AiStateStore,
    AiUnavailable,
};
use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditSource, render_platform_image};
use pr_app::coordinators::raw_sensor::{RawSensorBackend, RawState};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::localization::ai_texts::{self, AiText};
use pr_app::localization::feature_texts::{self, FeatureText};
use pr_app::viewmodels::edit::RawField;
use pr_app::viewmodels::main::{
    AiDeps, AiNoiseView, AiOfferView, AiPanelView, AiProgressView, DEFAULT_NOISE_STRENGTH, WorkspaceStore,
};
use pr_app::workspace::builder::{Built, PanelBuilder};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::panels::{self, PanelKind, ShellSnapshot, develop, raw};
use pr_app::workspace::scene::{ItemKind, SceneItem};
use pr_core::ai::models::{DiskSpace, DownloadRequest, ModelFile, ModelStore, ModelTransport};
use pr_core::edit::blob_store::{Blob, BlobKey, BlobKind, BlobShape, BlobStore};
use pr_core::edit::recipe::{EditRecipe, RawRecipe};
use pr_core::edit::store::Fingerprint;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_core::updates::checker::{HttpError, HttpResponse};
use pr_imaging::ai::noise::tile_count;
use pr_imaging::ai::refine::Mask;
use pr_imaging::decode_types::DecodeRequest;
use pr_imaging::decoder_traits::DecodeError;
use pr_imaging::memory_headroom::MemoryInfo;
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::raw_linear::{
    CameraTag, Denoise, DenoisedError, DenoisedSource, HighlightMode, LinearImage, LinearRawDecoder,
};

use crate::camera_profile_vm::profile_file;
use crate::support::main_env::MainEnv;
use crate::support::preview_fakes::{GIB, Gate, TIMEOUT, lock};
use crate::workspace_masks::{settle, states, target};

const NOISE_MODEL: &str = "rawnind";

fn base_key() -> BlobKey {
    BlobKey::parse(&"ab".repeat(32)).expect("a key")
}

/// The store of the recipes, in memory.
#[derive(Default)]
struct Store(Mutex<Vec<(String, EditRecipe)>>);

impl EditSource for Store {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        let name = MainEnv::leaf(photo);
        let recipe = lock(&self.0)
            .iter()
            .find(|(of, _)| *of == name)
            .map(|(_, recipe)| recipe.clone())
            .unwrap_or_default();
        Ok(EditHandle {
            recipe,
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        let name = MainEnv::leaf(photo);
        let mut held = lock(&self.0);
        held.retain(|(of, _)| *of != name);
        held.push((name, handle.recipe.clone()));
        Ok(())
    }

    fn store_camera_profile(&self, _file: &Path) -> Result<BlobKey, String> {
        Ok(base_key())
    }
}

/// Sensor data of 4 x 2 grey, whatever the file; a gate holds the decodes back.
#[derive(Default)]
struct Linear(AtomicUsize, Mutex<Option<Arc<Gate>>>);

impl LinearRawDecoder for Linear {
    fn decode_linear(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        self.0.fetch_add(1, Ordering::SeqCst);
        let hold = lock(&self.1).clone();
        if let Some(gate) = hold {
            assert!(gate.wait(), "the test opens the gate");
        }
        Ok(LinearImage {
            width: 4,
            height: 2,
            rgb: vec![32_768; 4 * 2 * 3],
            scale: 1.0,
        })
    }

    fn decode_camera(
        &self,
        request: &DecodeRequest,
        highlight: HighlightMode,
        cancel: &CancelToken,
    ) -> Result<(LinearImage, CameraTag), DecodeError> {
        let camera = CameraTag {
            multipliers: [1.0; 3],
            make: "Maker".to_owned(),
            model: "Model 1".to_owned(),
        };
        Ok((self.decode_linear(request, highlight, cancel)?, camera))
    }
}

/// Every stored denoised picture can be mixed in, unless it is set to be lost.
struct Mixer(Arc<AtomicBool>);

impl DenoisedSource for Mixer {
    fn mix(
        &self,
        _noise: Denoise,
        _image: &mut LinearImage,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<(), DenoisedError> {
        if self.0.load(Ordering::SeqCst) {
            return Err(DenoisedError::Unusable("gone".to_owned()));
        }
        Ok(())
    }

    fn profile_bytes(&self, _key: BlobKey) -> Result<Vec<u8>, String> {
        Ok(profile_file())
    }
}

#[derive(Default)]
struct FakeClock(Mutex<Duration>);

impl FakeClock {
    fn advance(&self, seconds: u64) {
        *lock(&self.0) += Duration::from_secs(seconds);
    }
}

/// Tells three tiles: the first takes 5 s, each later one 2 s.
struct Engine {
    clock: Arc<FakeClock>,
    memory: Mutex<Option<AiMemory>>,
    calls: AtomicUsize,
    /// The size and highlight mode of the data of the last call.
    asked: Mutex<Option<(i32, i32, HighlightMode)>>,
    /// The model is not installed.
    missing: AtomicBool,
    /// Opened before the last tile; the call then waits for the second gate.
    hold: Mutex<Option<(Arc<Gate>, Arc<Gate>)>>,
}

impl AiEngine for Engine {
    fn availability(&self, _: AiFeature, _: &CancelToken) -> Result<(), AiUnavailable> {
        if self.missing.load(Ordering::SeqCst) {
            return Err(AiUnavailable::NotInstalled);
        }
        Ok(())
    }

    fn memory(&self) -> Option<AiMemory> {
        *lock(&self.memory)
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
        _: &PixelBuffer,
        _: &[u8],
        _: AiDevice,
        _: &CancelToken,
        _: &dyn Fn(AiStage),
    ) -> Result<PixelBuffer, AiError> {
        Err(AiError::Canceled)
    }

    fn noise(
        &self,
        request: &AiNoiseRequest,
        _: AiDevice,
        _: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<BlobKey, AiError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        *lock(&self.asked) = Some((request.image.width, request.image.height, request.highlight));
        stage(AiStage::Working { done: 0, total: 3 });
        self.clock.advance(5);
        stage(AiStage::Working { done: 1, total: 3 });
        self.clock.advance(2);
        stage(AiStage::Working { done: 2, total: 3 });
        let hold = lock(&self.hold).clone();
        if let Some((reached, go)) = hold {
            reached.open();
            assert!(go.wait(), "the test opens the gate");
        }
        self.clock.advance(2);
        stage(AiStage::Refining);
        Ok(base_key())
    }

    fn end_worker(&self) {}
}

struct NoServer;

impl ModelTransport for NoServer {
    fn get(&self, _: &DownloadRequest, _: Duration, _: &CancelToken) -> Result<HttpResponse, HttpError> {
        panic!("no download in these tests")
    }
}

struct Space(u64);

impl DiskSpace for Space {
    fn available_bytes(&self, _folder: &Path) -> io::Result<u64> {
        Ok(self.0)
    }
}

struct NoWorkspaceFile;

impl WorkspaceStore for NoWorkspaceFile {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

pub(crate) struct Rig {
    pub(crate) env: MainEnv,
    engine: Arc<Engine>,
    linear: Arc<Linear>,
    blobs: Arc<BlobStore>,
    /// The denoised pictures cannot be read.
    lose: Arc<AtomicBool>,
}

/// Develop open on the first of `names`, with the sensor decoder and the AI tools connected.
fn rig_with(names: &[&str], stored: &[(&str, EditRecipe)], free_disk: u64) -> Rig {
    let mut env = MainEnv::new();
    let store = Arc::new(Store::default());
    for (name, recipe) in stored {
        lock(&store.0).push(((*name).to_owned(), recipe.clone()));
    }
    env.vm
        .set_develop(store as Arc<dyn EditSource>, Arc::new(render_platform_image));
    let linear = Arc::new(Linear::default());
    let lose = Arc::new(AtomicBool::new(false));
    env.vm.set_raw_sensor(RawSensorBackend {
        decoder: Arc::clone(&linear) as Arc<dyn LinearRawDecoder>,
        memory: Arc::new(|| MemoryInfo {
            total_available: 8 * GIB,
            load: 0,
        }),
        denoised: Some(Arc::new(Mixer(Arc::clone(&lose)))),
        unavailable: None,
    });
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
    let model = ModelFile {
        id: NOISE_MODEL.to_owned(),
        feature: AiFeature::Noise.model_feature().to_owned(),
        version: "1".to_owned(),
        file: format!("{NOISE_MODEL}.onnx"),
        bytes: 1,
        sha256: "0".repeat(64),
        url: Some(format!("https://github.com/example/{NOISE_MODEL}.onnx")),
        licence: "MIT".to_owned(),
        attribution: "Authors".to_owned(),
    };
    let models = Arc::new(ModelStore::new(&data, vec![model]).expect("list"));
    let blobs = Arc::new(BlobStore::new(Arc::new(PhysicalFileSystem), data.join("edit-blobs")));
    let clock = Arc::new(FakeClock::default());
    let engine = Arc::new(Engine {
        clock: Arc::clone(&clock),
        memory: Mutex::new(None),
        calls: AtomicUsize::new(0),
        asked: Mutex::new(None),
        missing: AtomicBool::new(false),
        hold: Mutex::new(None),
    });
    env.vm.set_ai(AiDeps {
        engine: Arc::clone(&engine) as Arc<dyn AiEngine>,
        state: AiStateStore::new(Arc::new(PhysicalFileSystem), data.join("ai-state.json")),
        store: models,
        blobs: Arc::clone(&blobs),
        transport: Arc::new(NoServer),
        space: Arc::new(Space(free_disk)),
    });
    let start = Instant::now();
    env.vm.set_ai_clock(Arc::new(move || start + *lock(&clock.0)));
    let (folder, _) = env.images("album", names);
    env.open(&folder);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    Rig {
        env,
        engine,
        linear,
        blobs,
        lose,
    }
}

pub(crate) fn rig() -> Rig {
    rig_with(&["a.cr3", "b.cr3"], &[], u64::MAX)
}

fn reduce(env: &mut MainEnv) {
    let (photo, epoch) = target(env);
    env.vm.reduce_noise(&photo, epoch);
    settle(env);
}

/// Runs the worker that decodes the sensor data, so that the job itself waits in the queue.
fn start_and_hold_the_job(env: &mut MainEnv) {
    let (photo, epoch) = target(env);
    env.vm.reduce_noise(&photo, epoch);
    assert!(env.runner.run_tagged(AI_THREAD), "the data is decoded on a worker");
    env.pump();
    assert_eq!(env.runner.count_of(AI_THREAD), 1, "the job is queued");
}

/// The base and strength of the noise reduction of the recipe on screen.
fn held(env: &MainEnv) -> Option<(BlobKey, u8)> {
    let recipe = env.vm.edit_recipe()?;
    let noise = recipe.ai_noise?;
    Some((noise.base, noise.strength))
}

fn note(env: &MainEnv) -> String {
    env.vm
        .ai_noise_view()
        .and_then(|view| view.status.note)
        .unwrap_or_default()
}

fn en(text: AiText) -> String {
    ai_texts::text_for("en", text)
}

#[test]
fn an_undeveloped_photo_is_developed_and_denoised_in_one_step() {
    let mut rig = rig();
    assert!(rig.env.vm.ai_noise_view().is_some_and(|view| view.turns_on_sensor));

    reduce(&mut rig.env);

    let recipe = rig.env.vm.edit_recipe().expect("open");
    assert!(recipe.raw.is_on());
    let noise = recipe.ai_noise.clone().expect("named");
    assert_eq!(
        (noise.base, noise.model.as_str(), noise.version.as_str(), noise.strength),
        (base_key(), NOISE_MODEL, "1", DEFAULT_NOISE_STRENGTH)
    );
    assert_eq!(DEFAULT_NOISE_STRENGTH, 85);
    assert_eq!(*lock(&rig.engine.asked), Some((4, 2, HighlightMode::Blend)));
    assert_eq!(states(&rig.env), 2);
    let said = note(&rig.env);
    assert!(said.contains(&en(AiText::NoiseSensorOn)), "{said}");
    assert!(!said.contains(&en(AiText::NoiseLowerSlider)), "{said}");
    assert!(
        rig.env.vm.ai_view().is_some_and(|view| view.note.is_none()),
        "not in Masks"
    );

    rig.env.vm.edit_undo();
    settle(&mut rig.env);
    assert_eq!(rig.env.vm.edit_recipe(), Some(EditRecipe::default()));
    assert_eq!(note(&rig.env), "");

    rig.env.vm.edit_redo();
    settle(&mut rig.env);
    assert_eq!(held(&rig.env), Some((base_key(), DEFAULT_NOISE_STRENGTH)));
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn the_normal_noise_slider_is_suggested_and_left_as_it_is() {
    let mut stored = EditRecipe::default();
    stored.develop.detail.noise_luminance = 40;
    let mut rig = rig_with(&["a.cr3"], &[("a.cr3", stored)], u64::MAX);

    reduce(&mut rig.env);

    assert!(note(&rig.env).contains(&en(AiText::NoiseLowerSlider)));
    let recipe = rig.env.vm.edit_recipe().expect("open");
    assert_eq!(recipe.develop.detail.noise_luminance, 40);
}

#[test]
fn the_strength_and_removal_keep_the_development_from_sensor_data() {
    let mut rig = rig();
    reduce(&mut rig.env);
    let (photo, epoch) = target(&rig.env);

    rig.env.vm.noise_set(&photo, epoch, 40);
    settle(&mut rig.env);
    assert_eq!(held(&rig.env), Some((base_key(), 40)));
    // "Make again" keeps the strength.
    reduce(&mut rig.env);
    assert_eq!(held(&rig.env), Some((base_key(), 40)));
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 2);

    rig.env.vm.noise_remove(&photo, epoch);
    settle(&mut rig.env);
    let recipe = rig.env.vm.edit_recipe().expect("open");
    assert!(recipe.ai_noise.is_none() && recipe.raw.is_on());

    rig.env.vm.edit_undo();
    settle(&mut rig.env);
    assert_eq!(held(&rig.env), Some((base_key(), 40)));
}

#[test]
fn a_cancelled_job_changes_nothing() {
    let mut rig = rig();
    start_and_hold_the_job(&mut rig.env);
    rig.env.vm.cancel_ai();
    settle(&mut rig.env);

    assert_eq!(rig.env.vm.edit_recipe(), Some(EditRecipe::default()));
    assert_eq!(note(&rig.env), "");
    assert_eq!(progress(&rig.env), None);
    assert!(!rig.env.vm.is_ai_running());
}

#[test]
fn leaving_the_photo_during_the_job_changes_neither_photo() {
    let mut rig = rig();
    start_and_hold_the_job(&mut rig.env);

    rig.env.vm.next();
    settle(&mut rig.env);

    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
    assert!(!rig.env.vm.is_ai_running());
    assert_eq!(rig.env.vm.edit_recipe(), Some(EditRecipe::default()));
    assert_eq!(states(&rig.env), 0);
    assert_eq!(progress(&rig.env), None);
}

#[test]
fn too_little_memory_or_disk_is_said_and_nothing_changes() {
    let mut rig = rig();
    *lock(&rig.engine.memory) = Some(AiMemory {
        free_ram: 1 << 20,
        free_commit: 1 << 20,
    });
    reduce(&mut rig.env);
    assert!(note(&rig.env).starts_with("Not enough memory"), "{}", note(&rig.env));
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
    assert_eq!(rig.env.vm.edit_recipe(), Some(EditRecipe::default()));
    assert_eq!(progress(&rig.env), None);

    let mut full = rig_with(&["a.cr3"], &[], 1000);
    let decodes = full.linear.0.load(Ordering::SeqCst);
    reduce(&mut full.env);
    assert!(
        note(&full.env).starts_with("Not enough disk space"),
        "{}",
        note(&full.env)
    );
    assert_eq!(
        full.linear.0.load(Ordering::SeqCst),
        decodes,
        "refused before the decode"
    );
    assert_eq!(full.engine.calls.load(Ordering::SeqCst), 0);
}

#[test]
fn the_time_is_measured_from_the_tiles_without_the_first() {
    assert_eq!(tile_count(512, 512), 1);
    assert_eq!(tile_count(513, 512), 2);
    assert_eq!(tile_count(6000, 4000), 126);
    let mut rig = rig();
    let estimate = |env: &MainEnv| env.vm.ai_noise_view().expect("a RAW").estimate;
    assert_eq!(estimate(&rig.env)[0], ai_texts::noise_time("en", None));

    let (reached, go) = (Gate::new(), Gate::new());
    *lock(&rig.engine.hold) = Some((Arc::clone(&reached), Arc::clone(&go)));
    start_and_hold_the_job(&mut rig.env);
    let runner = Arc::clone(&rig.env.runner);
    std::thread::scope(|scope| {
        scope.spawn(move || assert!(runner.run_tagged(AI_THREAD)));
        assert!(reached.wait(), "the job reaches its last tile");
        rig.env.pump();
        let shown = progress(&rig.env);
        go.open();
        let expected = AiProgressView {
            text: "Working 2/3 About 2 s left".to_owned(),
            fraction: Some(2.0 / 3.0),
            cancel: true,
        };
        assert_eq!(shown, Some(expected));
    });
    settle(&mut rig.env);

    // 2 s a tile, and the developed picture is a single tile.
    assert_eq!(estimate(&rig.env)[0], "About 2 s on this PC");
}

#[test]
fn the_new_texts_differ_in_both_languages() {
    let five = Some(Duration::from_secs(5));
    let texts = |language: &str| {
        [
            ai_texts::noise_time(language, None),
            ai_texts::noise_time(language, five),
            ai_texts::noise_left(language, Duration::from_millis(100)),
            ai_texts::noise_disk(language, 1),
            ai_texts::noise_disk_full(language, 2, 1),
            ai_texts::noise_strength(language, 85),
            ai_texts::denoised_row(language, 1),
        ]
    };
    for (english, vietnamese) in texts("en").iter().zip(&texts("vi")) {
        assert_ne!(english, vietnamese);
    }
    assert_eq!(texts("en")[2], "About 1 s left");
}

/// The items of the panel `kind` in a narrow column.
fn items(env: &MainEnv, kind: PanelKind) -> Vec<SceneItem> {
    built(env, kind).items
}

fn built(env: &MainEnv, kind: PanelKind) -> Built {
    built_in(env, kind, "en")
}

fn built_in(env: &MainEnv, kind: PanelKind, language: &str) -> Built {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 220.0,
        height: 3000.0,
    };
    let snapshot = panels::read(kind, &env.vm, &ShellSnapshot::default());
    let mut builder = PanelBuilder::new(kind.owner(), area, language);
    panels::build(&snapshot, &mut builder);
    builder.finish(false)
}

fn tip_of(built: &Built, item: &SceneItem) -> Option<String> {
    let found = built.tips.iter().find(|(id, _)| *id == item.id);
    found.map(|(_, tip)| tip.clone())
}

/// The whole texts of the wrapped lines, one for each line.
fn line_texts(built: &Built) -> Vec<String> {
    let labels = built
        .items
        .iter()
        .filter(|item| matches!(item.kind, ItemKind::Label { .. }));
    labels.filter_map(|item| tip_of(built, item)).collect()
}

fn button(items: &[SceneItem], text: AiText) -> Option<SceneItem> {
    let label = en(text);
    items
        .iter()
        .find(|item| matches!(&item.kind, ItemKind::Button { text, .. } | ItemKind::Primary { text } if *text == label))
        .cloned()
}

fn act(env: &mut MainEnv, item: &SceneItem, outcome: &Outcome) {
    let snapshot = panels::read(PanelKind::Raw, &env.vm, &ShellSnapshot::default());
    let action = panels::action(outcome, Some(item.rect), &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
    settle(env);
}

fn click(env: &mut MainEnv, text: AiText) {
    let item = button(&items(env, PanelKind::Raw), text).expect("the button");
    let outcome = Outcome::Click {
        id: item.id,
        at: PointD {
            x: item.rect.x,
            y: item.rect.y,
        },
        ctrl: false,
        shift: false,
    };
    act(env, &item, &outcome);
}

#[test]
fn the_raw_panel_runs_remakes_and_removes_the_noise_reduction() {
    let mut rig = rig();

    click(&mut rig.env, AiText::NoiseReduce);
    assert_eq!(held(&rig.env), Some((base_key(), DEFAULT_NOISE_STRENGTH)));
    assert!(button(&items(&rig.env, PanelKind::Raw), AiText::NoiseReduce).is_none());

    let (photo, epoch) = target(&rig.env);
    rig.env.vm.noise_set(&photo, epoch, 40);
    settle(&mut rig.env);
    let slider = items(&rig.env, PanelKind::Raw)
        .into_iter()
        .find(|item| matches!(item.kind, ItemKind::Slider { value, max, .. } if value == 40.0 && max == 100.0))
        .expect("the strength slider");
    act(&mut rig.env, &slider, &Outcome::DoubleClick(slider.id));
    assert_eq!(held(&rig.env), Some((base_key(), DEFAULT_NOISE_STRENGTH)));

    click(&mut rig.env, AiText::MakeAgain);
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 2);

    click(&mut rig.env, AiText::NoiseTakeOff);
    assert_eq!(held(&rig.env), None);
}

#[test]
fn a_photo_that_is_no_raw_is_refused_with_the_reason() {
    let mut rig = rig_with(&["b.jpg"], &[], u64::MAX);
    let shown = items(&rig.env, PanelKind::Raw);
    assert!(button(&shown, AiText::NoiseReduce).is_some_and(|item| !item.enabled));
    let reason = en(AiText::NoiseOnlyRaw);
    let first_word = reason.split(' ').next().expect("a word");
    assert!(
        shown
            .iter()
            .any(|item| matches!(&item.kind, ItemKind::Label { text } if text.starts_with(first_word))),
        "{shown:?}"
    );

    reduce(&mut rig.env);

    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);
    assert_eq!(rig.env.vm.edit_recipe(), Some(EditRecipe::default()));
}

#[test]
fn the_models_panel_shows_what_the_denoised_pictures_take() {
    let mut rig = rig();
    let shape = BlobShape {
        width: 2,
        height: 2,
        source_width: 2,
        source_height: 2,
    };
    let content = [7u8; 100];
    let mut source: &[u8] = &content;
    rig.blobs.put_base(shape, 100, &mut source).expect("put");
    // A mask is no denoised picture.
    let mask = Blob {
        kind: BlobKind::Mask,
        shape,
        pixels: vec![0, 64, 128, 255],
    };
    rig.blobs.put(&mask).expect("put");

    rig.env.vm.ai_models_want(true);
    settle(&mut rig.env);

    // The header of a stored picture is 32 bytes.
    assert_eq!(rig.env.vm.ai_denoised_bytes(), 132);
    let row = ai_texts::denoised_row("en", 132);
    assert!(
        items(&rig.env, PanelKind::AiModels)
            .iter()
            .any(|item| matches!(&item.kind, ItemKind::Label { text } if *text == row))
    );
}

#[test]
fn removing_the_noise_reduction_stops_make_again() {
    let mut rig = rig();
    reduce(&mut rig.env);
    start_and_hold_the_job(&mut rig.env);
    let (photo, epoch) = target(&rig.env);

    rig.env.vm.noise_remove(&photo, epoch);
    settle(&mut rig.env);

    assert_eq!(held(&rig.env), None);
    assert_eq!(states(&rig.env), 3);
    assert_eq!(note(&rig.env), "");
    assert!(!rig.env.vm.is_ai_running());
}

#[test]
fn an_undo_during_make_again_is_not_reverted() {
    let mut rig = rig();
    reduce(&mut rig.env);
    start_and_hold_the_job(&mut rig.env);

    rig.env.vm.edit_undo();
    settle(&mut rig.env);

    // Canceled: the model does not run a second time.
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 1);
    assert!(!rig.env.vm.is_ai_running());
    assert_eq!(rig.env.vm.edit_recipe(), Some(EditRecipe::default()));
    assert_eq!(note(&rig.env), "");
    // The redo is still there.
    rig.env.vm.edit_redo();
    settle(&mut rig.env);
    assert_eq!(held(&rig.env), Some((base_key(), DEFAULT_NOISE_STRENGTH)));
}

#[test]
fn make_again_keeps_the_strength_chosen_while_it_runs() {
    let mut rig = rig();
    reduce(&mut rig.env);
    start_and_hold_the_job(&mut rig.env);
    let (photo, epoch) = target(&rig.env);

    // Held while the job ends.
    rig.env.vm.noise_drag(&photo, epoch, 40);
    // A held slider is never idle.
    rig.env
        .settle_holding("the job and the renders", &["PhotoReviewRs.EditDelay"], |_| false);
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 2);
    rig.env.vm.edit_drag_end();
    settle(&mut rig.env);

    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 2);
    assert_eq!(held(&rig.env), Some((base_key(), 40)));
    assert_eq!(states(&rig.env), 3);
    rig.env.vm.edit_undo();
    settle(&mut rig.env);
    assert_eq!(held(&rig.env), Some((base_key(), DEFAULT_NOISE_STRENGTH)));
}

#[test]
fn sensor_development_switched_off_during_make_again_stays_off() {
    let mut rig = rig();
    reduce(&mut rig.env);
    start_and_hold_the_job(&mut rig.env);
    let (photo, epoch) = target(&rig.env);

    rig.env.vm.raw_toggle(&photo, epoch);
    settle(&mut rig.env);

    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 2);
    let recipe = rig.env.vm.edit_recipe().expect("open");
    assert!(!recipe.raw.is_on());
    assert_eq!(held(&rig.env), Some((base_key(), DEFAULT_NOISE_STRENGTH)));
    // The first run and the switch; the end of the job adds no step.
    assert_eq!(states(&rig.env), 3);
    let said = note(&rig.env);
    assert!(!said.contains(&en(AiText::NoiseSensorOn)), "{said}");
}

#[test]
fn an_undo_takes_back_the_question_of_make_again() {
    let mut rig = rig();
    reduce(&mut rig.env);
    rig.engine.missing.store(true, Ordering::SeqCst);
    reduce(&mut rig.env);
    let offered = |env: &MainEnv| env.vm.ai_noise_view().is_some_and(|view| view.status.offer.is_some());
    assert!(offered(&rig.env));

    rig.env.vm.edit_undo();
    settle(&mut rig.env);

    assert!(!offered(&rig.env));
}

#[test]
fn make_again_brings_back_a_lost_denoised_picture() {
    let mut rig = rig();
    rig.lose.store(true, Ordering::SeqCst);
    reduce(&mut rig.env);
    let failed = |env: &MainEnv| {
        let state = env.vm.raw_panel_info().and_then(|info| info.state);
        matches!(state, Some(RawState::Failed(_)))
    };
    assert!(failed(&rig.env));
    // The picture on screen is not denoised.
    assert_eq!(note(&rig.env), "");
    assert_eq!(progress(&rig.env), None);

    rig.lose.store(false, Ordering::SeqCst);
    reduce(&mut rig.env);

    assert!(!failed(&rig.env));
    assert_eq!(states(&rig.env), 2);
}

/// The texts of the rows of the History panel, the newest first.
fn history_rows(env: &MainEnv) -> Vec<String> {
    items(env, PanelKind::History)
        .into_iter()
        .filter_map(|item| match item.kind {
            ItemKind::Button { text, .. } => Some(text),
            _ => None,
        })
        .collect()
}

#[test]
fn the_history_names_the_noise_reduction_and_its_strength() {
    let mut rig = rig();
    reduce(&mut rig.env);
    let (photo, epoch) = target(&rig.env);
    rig.env.vm.noise_set(&photo, epoch, 40);
    settle(&mut rig.env);
    rig.env.vm.noise_remove(&photo, epoch);
    settle(&mut rig.env);

    let rows = history_rows(&rig.env);

    // The newest first; the last one is the start.
    let named = en(AiText::NoiseReduce);
    assert_eq!(rows.len(), 4, "{rows:?}");
    assert_eq!(rows[..3], [named.clone(), ai_texts::noise_strength("en", 40), named]);
}

#[test]
fn a_download_left_behind_is_shown_with_the_masks() {
    let mut rig = rig();
    rig.engine.missing.store(true, Ordering::SeqCst);
    reduce(&mut rig.env);
    // The transfer stays queued: it is never run.
    rig.env.vm.ai_download();
    let masks = |env: &MainEnv| env.vm.ai_view().expect("connected").progress;
    assert_eq!(masks(&rig.env), None);

    rig.env.vm.toggle_edit_mode();

    assert!(masks(&rig.env).is_some());
}

#[test]
fn an_idle_raw_shows_the_button_above_its_only_line() {
    let rig = rig();
    let estimate = rig.env.vm.ai_noise_view().expect("a RAW").estimate;
    assert_eq!(estimate.len(), 2, "the time and the disk space");

    let built = built(&rig.env, PanelKind::Raw);
    let run = button(&built.items, AiText::NoiseReduce).expect("the button");
    assert!(matches!(run.kind, ItemKind::Primary { .. }) && run.enabled);
    let lines = line_texts(&built);
    assert!(
        !lines.is_empty() && lines.iter().all(|line| *line == estimate[0]),
        "{lines:?}"
    );
    let labels = built
        .items
        .iter()
        .filter(|item| matches!(item.kind, ItemKind::Label { .. }));
    for label in labels {
        assert!(label.rect.y >= run.rect.y + run.rect.height, "{label:?}");
    }
    let about = [
        en(AiText::NoiseStrongOnly),
        en(AiText::NoiseSensorToo),
        estimate[1].clone(),
    ];
    assert_eq!(tip_of(&built, &run), Some(about.join(". ")));
}

#[test]
fn a_reduced_raw_has_no_hint_and_take_off_stays_while_it_is_made_again() {
    let mut rig = rig();
    reduce(&mut rig.env);
    let estimate = rig.env.vm.ai_noise_view().expect("a RAW").estimate;

    let shown = built(&rig.env, PanelKind::Raw);
    let again = button(&shown.items, AiText::MakeAgain).expect("make again");
    let off = button(&shown.items, AiText::NoiseTakeOff).expect("take off");
    assert!(again.enabled);
    let about = [en(AiText::NoiseStrongOnly), estimate[1].clone(), estimate[0].clone()].join(". ");
    assert_eq!(tip_of(&shown, &again), Some(about));
    let hints = [en(AiText::NoiseStrongOnly), estimate[0].clone(), estimate[1].clone()];
    assert!(line_texts(&shown).iter().all(|line| !hints.contains(line)));

    start_and_hold_the_job(&mut rig.env);
    let busy = built(&rig.env, PanelKind::Raw);
    let again = button(&busy.items, AiText::MakeAgain).expect("make again");
    assert!(!again.enabled);
    let held = button(&busy.items, AiText::NoiseTakeOff).expect("take off");
    assert_eq!(held.rect, off.rect);
}

#[test]
fn the_state_line_moves_neither_the_sensor_sliders_nor_the_panels_below() {
    let shown = |state: Option<String>, developing: bool| {
        let snapshot = raw::Snapshot {
            content: Some(raw::Content::Switch {
                target: develop::Target {
                    photo: "a.cr3".to_owned(),
                    folder_epoch: 1,
                    gesture: 1,
                },
                text: "switch".to_owned(),
                on: true,
                enabled: true,
                tip: "tip".to_owned(),
                reason: None,
                state,
                developing,
                rows: RawField::ALL.into_iter().map(|_| ("row".to_owned(), 0)).collect(),
                noise: None,
                profile: None,
            }),
        };
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 220.0,
            height: 3000.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::Raw.owner(), area, "en");
        raw::build(&snapshot, &mut builder);
        builder.finish(false)
    };
    let sliders = |built: &Built| -> Vec<RectD> {
        let sliders = built
            .items
            .iter()
            .filter(|item| matches!(item.kind, ItemKind::Slider { .. }));
        sliders.map(|item| item.rect).collect()
    };
    let state = "a state long enough to be wrapped into more than one line of the panel".to_owned();

    let without = shown(None, false);
    let short = shown(Some("short".to_owned()), false);
    let long = shown(Some(state.clone()), false);
    // Without the AI tools the state has a bar of its own, above it and in the same room.
    let developing = shown(Some(feature_texts::text_for("en", FeatureText::RawDeveloping)), true);
    assert_eq!(bars(&developing), [None]);
    assert!(bars(&short).is_empty());
    assert_eq!(developing.height, without.height);
    assert_eq!(sliders(&developing), sliders(&without));
    let is_bar = |item: &&SceneItem| matches!(item.kind, ItemKind::Progress { .. });
    let bar = developing.items.iter().find(is_bar).expect("the bar").rect;
    let below = developing.items.iter().filter(|item| item.rect.y > bar.y);
    assert_eq!(below.count(), line_texts(&developing).len());

    assert_eq!(sliders(&long).len(), RawField::ALL.len());
    assert_eq!(sliders(&long), sliders(&without));
    // The panels below start where this one ends.
    assert_eq!(short.height, without.height);
    assert_eq!(long.height, without.height);
    assert_eq!(line_texts(&without), Vec::<String>::new());
    assert_eq!(line_texts(&short), ["short"]);
    assert!(line_texts(&long).len() > 1);
}

#[test]
fn the_question_about_the_noise_model_keeps_the_warning_above_it() {
    let mut rig = rig();
    rig.engine.missing.store(true, Ordering::SeqCst);
    reduce(&mut rig.env);

    let built = built(&rig.env, PanelKind::Raw);

    let download = button(&built.items, AiText::Download).expect("the question");
    let warning = en(AiText::NoiseStrongOnly);
    let lines: Vec<&SceneItem> = built
        .items
        .iter()
        .filter(|item| tip_of(&built, item).as_ref() == Some(&warning))
        .collect();
    assert!(!lines.is_empty());
    assert!(lines.iter().all(|line| line.rect.y < download.rect.y), "{lines:?}");
}

#[test]
fn no_two_items_of_the_raw_panel_share_a_code() {
    let long = "a text long enough to be wrapped into all of its three lines in a narrow panel".to_owned();
    let offer = AiOfferView {
        lines: vec![long.clone(); 7],
        download: true,
    };
    // Each case: the reason, the strength and the question or the progress.
    for (reason, strength, asked) in [
        (None, Some(50), true),
        (Some(long.clone()), Some(50), true),
        (None, None, false),
        (None, None, true),
    ] {
        let snapshot = raw::Snapshot {
            content: Some(raw::Content::Switch {
                target: develop::Target {
                    photo: "a.cr3".to_owned(),
                    folder_epoch: 1,
                    gesture: 1,
                },
                text: "switch".to_owned(),
                on: true,
                enabled: true,
                tip: "tip".to_owned(),
                reason,
                state: Some(long.clone()),
                developing: true,
                rows: RawField::ALL.into_iter().map(|_| ("row".to_owned(), 0)).collect(),
                noise: Some(Box::new(AiNoiseView {
                    strength,
                    estimate: vec![long.clone(), long.clone()],
                    turns_on_sensor: true,
                    status: AiPanelView {
                        offer: asked.then(|| offer.clone()),
                        progress: (!asked).then(|| AiProgressView {
                            text: long.clone(),
                            fraction: None,
                            cancel: true,
                        }),
                        note: Some(long.clone()),
                    },
                })),
                profile: Some(Box::new(raw::CameraProfileRows {
                    choose: "choose".to_owned(),
                    none: Some("none".to_owned()),
                    name: Some(long.clone()),
                    copyright: Some(long.clone()),
                    note: Some(long.clone()),
                })),
            }),
        };
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 220.0,
            height: 3000.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::Raw.owner(), area, "en");
        raw::build(&snapshot, &mut builder);
        let items = builder.finish(false).items;
        let mut seen = std::collections::HashSet::new();
        for item in &items {
            assert!(seen.insert(item.id.index), "{item:?}");
        }
    }
}

#[test]
fn the_question_about_the_noise_model_has_the_counted_lines() {
    let mut rig = rig();
    rig.engine.missing.store(true, Ordering::SeqCst);
    reduce(&mut rig.env);

    let offer = rig.env.vm.ai_noise_view().and_then(|view| view.status.offer);
    // The codes of the RAW panel count on it.
    assert_eq!(offer.map(|offer| offer.lines.len()), Some(7));
}

fn progress(env: &MainEnv) -> Option<AiProgressView> {
    env.vm.ai_noise_view().and_then(|view| view.status.progress)
}

/// The shares the bars of the panel show.
fn bars(built: &Built) -> Vec<Option<f32>> {
    let shares = built.items.iter().filter_map(|item| match item.kind {
        ItemKind::Progress { fraction } => Some(fraction),
        _ => None,
    });
    shares.collect()
}

/// The rectangle of Cancel in the RAW panel, in both languages; there is one bar above it.
fn cancel_rects(env: &MainEnv) -> Vec<RectD> {
    ["en", "vi"]
        .into_iter()
        .map(|language| {
            let shown = built_in(env, PanelKind::Raw, language);
            assert_eq!(bars(&shown).len(), 1, "{language}");
            let label = ai_texts::text_for(language, AiText::Cancel);
            let found = shown
                .items
                .iter()
                .find(|item| matches!(&item.kind, ItemKind::Button { text, .. } if *text == label));
            found.expect("Cancel").rect
        })
        .collect()
}

/// Runs the job to its end with the development of its picture held at the gate.
fn end_the_job_and_hold_the_rebuild(rig: &mut Rig) -> Arc<Gate> {
    start_and_hold_the_job(&mut rig.env);
    let gate = Gate::new();
    *lock(&rig.linear.1) = Some(Arc::clone(&gate));
    assert!(rig.env.runner.run_tagged(AI_THREAD), "the job");
    rig.env.pump();
    gate
}

/// The live render develops on a thread of its own and tells of it until it has the sensor data.
fn wait_for_the_development(env: &MainEnv) {
    let deadline = Instant::now() + TIMEOUT;
    while env.vm.raw_panel_info().is_some_and(|info| info.state.is_some()) {
        assert!(Instant::now() < deadline, "the development");
        std::thread::yield_now();
    }
}

fn rebuilding() -> AiProgressView {
    AiProgressView {
        text: en(AiText::Rebuilding),
        fraction: None,
        cancel: false,
    }
}

/// The height of the RAW panel as it is, its rebuild left out.
fn height_without_the_rebuild(env: &MainEnv) -> f64 {
    let mut snapshot = raw::read(&env.vm, &ShellSnapshot::default());
    if let Some(raw::Content::Switch { noise: Some(noise), .. }) = &mut snapshot.content {
        noise.status.progress = None;
    }
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 220.0,
        height: 3000.0,
    };
    let mut builder = PanelBuilder::new(PanelKind::Raw.owner(), area, "en");
    raw::build(&snapshot, &mut builder);
    builder.finish(false).height
}

#[test]
fn cancel_stays_in_one_place_through_the_stages_of_a_job() {
    let mut rig = rig();
    let (reached, go) = (Gate::new(), Gate::new());
    *lock(&rig.engine.hold) = Some((Arc::clone(&reached), Arc::clone(&go)));

    let (photo, epoch) = target(&rig.env);
    rig.env.vm.reduce_noise(&photo, epoch);
    let preparing = cancel_rects(&rig.env);
    assert_eq!(progress(&rig.env).and_then(|shown| shown.fraction), None);
    assert!(rig.env.runner.run_tagged(AI_THREAD), "the data is decoded");
    rig.env.pump();
    assert_eq!(cancel_rects(&rig.env), preparing);

    let runner = Arc::clone(&rig.env.runner);
    std::thread::scope(|scope| {
        scope.spawn(move || assert!(runner.run_tagged(AI_THREAD)));
        assert!(reached.wait(), "the job reaches its last tile");
        rig.env.pump();
        let working = cancel_rects(&rig.env);
        go.open();
        assert_eq!(working, preparing);
    });
    settle(&mut rig.env);

    assert_eq!(progress(&rig.env), None);
    assert!(bars(&built(&rig.env, PanelKind::Raw)).is_empty());
}

#[test]
fn the_rebuild_after_the_job_has_a_bar_and_holds_the_note_back() {
    let mut rig = rig();
    let gate = end_the_job_and_hold_the_rebuild(&mut rig);

    assert_eq!(progress(&rig.env), Some(rebuilding()));
    assert_eq!(note(&rig.env), "");
    let shown = built(&rig.env, PanelKind::Raw);
    assert_eq!(bars(&shown), [None]);
    assert!(button(&shown.items, AiText::Cancel).is_none());
    // A run would be refused.
    assert!(button(&shown.items, AiText::MakeAgain).is_some_and(|item| !item.enabled));
    // The state line would say the same.
    let developing = feature_texts::text_for("en", FeatureText::RawDeveloping);
    assert!(!line_texts(&shown).contains(&developing));
    // The bar takes no room of its own: nothing below the panel moves when it goes.
    assert_eq!(shown.height, height_without_the_rebuild(&rig.env));

    // The data is decoded and kept, the picture not taken over yet.
    gate.open();
    wait_for_the_development(&rig.env);
    assert_eq!(progress(&rig.env), Some(rebuilding()));
    assert_eq!(note(&rig.env), "");
    settle(&mut rig.env);

    assert_eq!(progress(&rig.env), None);
    assert!(bars(&built(&rig.env, PanelKind::Raw)).is_empty());
    let said = note(&rig.env);
    assert_eq!(said.matches(&en(AiText::NoiseDone)).count(), 1, "{said}");
}

#[test]
fn a_developed_photo_holds_the_note_back_until_the_denoised_picture_is_up() {
    let mut rig = rig();
    let (photo, epoch) = target(&rig.env);
    rig.env.vm.raw_toggle(&photo, epoch);
    settle(&mut rig.env);

    // Held, so that the render cannot be taken over in the pump that ends the job.
    let gate = end_the_job_and_hold_the_rebuild(&mut rig);
    assert_eq!(progress(&rig.env), Some(rebuilding()));
    assert_eq!(note(&rig.env), "");

    gate.open();
    wait_for_the_development(&rig.env);
    assert_eq!(progress(&rig.env), Some(rebuilding()));
    assert_eq!(note(&rig.env), "");

    settle(&mut rig.env);

    assert_eq!(progress(&rig.env), None);
    let said = note(&rig.env);
    assert_eq!(said.matches(&en(AiText::NoiseDone)).count(), 1, "{said}");
}

#[test]
fn a_tool_that_shows_its_own_look_keeps_the_bar_until_the_denoised_picture_is_up() {
    // The crop frame is open when the job ends; Before/After is pressed during the rebuild.
    for before_after in [false, true] {
        let mut rig = rig();
        let (photo, epoch) = target(&rig.env);
        rig.env.vm.raw_toggle(&photo, epoch);
        settle(&mut rig.env);

        start_and_hold_the_job(&mut rig.env);
        if !before_after {
            rig.env.vm.toggle_crop();
            assert!(rig.env.vm.is_cropping());
        }
        let gate = Gate::new();
        *lock(&rig.linear.1) = Some(Arc::clone(&gate));
        assert!(rig.env.runner.run_tagged(AI_THREAD), "the job");
        rig.env.pump();
        if before_after {
            rig.env.vm.set_before_after(true);
            assert!(rig.env.vm.is_before_shown());
        }

        assert_eq!(progress(&rig.env), Some(rebuilding()), "{before_after}");
        assert_eq!(note(&rig.env), "", "{before_after}");

        gate.open();
        settle(&mut rig.env);

        assert_eq!(progress(&rig.env), None, "{before_after}");
        let said = note(&rig.env);
        assert_eq!(said.matches(&en(AiText::NoiseDone)).count(), 1, "{said}");
    }
}

#[test]
fn a_refusal_during_the_rebuild_is_said_at_once() {
    let mut rig = rig();
    let gate = end_the_job_and_hold_the_rebuild(&mut rig);

    let (photo, epoch) = target(&rig.env);
    rig.env.vm.reduce_noise(&photo, epoch);

    assert_eq!(note(&rig.env), en(AiText::Developing));
    gate.open();
    settle(&mut rig.env);
}

#[test]
fn an_undo_during_the_rebuild_leaves_neither_bar_nor_note() {
    let mut rig = rig();
    let gate = end_the_job_and_hold_the_rebuild(&mut rig);
    assert!(progress(&rig.env).is_some());

    rig.env.vm.edit_undo();

    assert_eq!(progress(&rig.env), None);
    assert_eq!(note(&rig.env), "");
    gate.open();
    settle(&mut rig.env);
    assert_eq!(progress(&rig.env), None);
    assert_eq!(note(&rig.env), "");
}

fn developed() -> EditRecipe {
    EditRecipe {
        raw: RawRecipe {
            source: 1,
            ..RawRecipe::default()
        },
        ..EditRecipe::default()
    }
}

#[test]
fn noise_reduction_with_a_camera_profile_asks_and_then_starts() {
    let mut recipe = developed();
    recipe.raw.camera_profile = Some(base_key());
    let mut rig = rig_with(&["a.cr3"], &[("a.cr3", recipe.clone())], u64::MAX);
    let (photo, epoch) = target(&rig.env);
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.env.vm.reduce_noise_without_profile(&photo, epoch);
    settle(&mut rig.env);

    assert_eq!(rig.env.vm.edit_recipe(), Some(recipe));
    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 0);

    rig.env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    rig.env.vm.reduce_noise_without_profile(&photo, epoch);
    settle(&mut rig.env);

    assert_eq!(rig.engine.calls.load(Ordering::SeqCst), 1);
    assert_eq!(held(&rig.env), Some((base_key(), DEFAULT_NOISE_STRENGTH)));
    assert_eq!(rig.env.vm.edit_recipe().expect("open").raw.camera_profile, None);
    assert_eq!(history_rows(&rig.env).first(), Some(&en(AiText::NoiseReduce)));
}

#[test]
fn a_camera_profile_chosen_while_the_noise_is_reduced_asks_first() {
    let mut rig = rig_with(&["a.cr3"], &[("a.cr3", developed())], u64::MAX);
    start_and_hold_the_job(&mut rig.env);
    let (photo, epoch) = target(&rig.env);
    *lock(&rig.env.dialog.picked_file) = Some("chosen.dcp".into());
    rig.env.dialog.confirm_answer.store(false, Ordering::SeqCst);

    rig.env.vm.camera_profile_choose(&photo, epoch);

    assert_eq!(lock(&rig.env.dialog.confirmations).len(), 1);
    assert!(rig.env.vm.is_ai_running(), "the job goes on");

    rig.env.dialog.confirm_answer.store(true, Ordering::SeqCst);
    rig.env.vm.camera_profile_choose(&photo, epoch);
    settle(&mut rig.env);

    let recipe = rig.env.vm.edit_recipe().expect("open");
    assert_eq!(recipe.raw.camera_profile, Some(base_key()));
    assert!(recipe.ai_noise.is_none());
}
