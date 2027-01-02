//! Auto in the editor, for one photo and for the selected ones. Rust-only, no C# counterpart. A fake decoder gives
//! previews with real pixels; fake edit source, renderer and settings store. The expected values are what
//! `develop::auto` answers for the same pixels: its own tests say what the values are.

use std::collections::HashMap;
use std::io;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::coordinators::raw_sensor::RawSensorBackend;
use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::{KeyModifiers, PointD, RectD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter, WorkspaceKeys};
use pr_app::localization::batch_edit_texts;
use pr_app::localization::develop_texts;
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::edit::{AutoKind, EditParam};
use pr_app::viewmodels::main::{SelectKind, WorkspaceStore};
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::WorkspaceView;
use pr_app::workspace::panels::{self, PanelKind, ShellSnapshot};
use pr_app::workspace::scene::ItemKind;
use pr_core::edit::blob_store::BlobKey;
use pr_core::edit::recipe::{AiNoise, EditRecipe, RawRecipe};
use pr_core::edit::store::{EditBatch, EditTarget, EditUpdate, Fingerprint, PhotoIdentity};
use pr_core::library::json_store::StoreError;
use pr_core::model::enums::DecoderBackend;
use pr_core::settings::shortcuts::ShortcutMappings;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{
    DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, ImageInfo, PlatformImage,
};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::auto::{auto_balance, auto_tone};
use pr_imaging::develop::camera_profile::read_profile;
use pr_imaging::develop::neutral::WhiteBalance;
use pr_imaging::develop::raw_base::{make_base, make_profiled_base};
use pr_imaging::develop::render::LookError;
use pr_imaging::memory_headroom::MemoryInfo;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::raw_linear::{
    CameraTag, Denoise, DenoisedError, DenoisedSource, HighlightMode, LinearImage, LinearRawDecoder,
};

use crate::camera_profile_vm::darker_profile_file;
use crate::support::main_env::{EnvOptions, MainEnv};
use crate::support::preview_fakes::lock;

const AUTO: &str = "PhotoReviewRs.EditAuto";
const BATCH: &str = "PhotoReviewRs.BatchEdit";
const NAMES: [&str; 3] = ["a.jpg", "b.jpg", "c.jpg"];

/// What every preview shows: a dim ramp with a mild warm cast, or a saturated one without any grey.
#[derive(Debug, Clone, Copy)]
enum Scene {
    DimWarm,
    Saturated,
}

impl Scene {
    fn pixels(self) -> PixelBuffer {
        let mut pixels = PixelBuffer::allocate(300, 200, PixelLayout::Bgr32).expect("allocate");
        for (at, pixel) in pixels.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
            let level = u8::try_from(10 + (at % 300) % 81).expect("at most 90");
            let bgr = match self {
                Self::DimWarm => [level - level / 12, level, level + level / 16],
                Self::Saturated => [10, 20, 40 + level],
            };
            pixel.copy_from_slice(&[bgr[0], bgr[1], bgr[2], 255]);
        }
        pixels
    }
}

#[derive(Debug)]
struct SceneDecoder {
    scene: Scene,
    /// The file that cannot be decoded.
    broken: Option<&'static str>,
}

impl ImageDecoder for SceneDecoder {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        let name = request.path.file_name().and_then(|name| name.to_str());
        if self.broken.is_some() && name == self.broken {
            return Err(DecodeError::InvalidData {
                message: "broken".to_owned(),
            });
        }
        let pixels = self.scene.pixels();
        let bytes = pixels.byte_count();
        let image = DecodedImage::new(
            PlatformImage::Pixels(Arc::new(pixels)),
            300,
            200,
            bytes,
            DecodedImageOptions {
                downscaled: true,
                orientation: 1,
                actual_backend: DecoderBackend::Wpf,
                original_width: 6000,
                original_height: 4000,
                exif: None,
                is_degraded_fallback: false,
            },
        )
        .unwrap_or_else(|error| panic!("test image: {error}"));
        Ok(Arc::new(image))
    }

    fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
        Ok(ImageInfo::new(6000, 4000))
    }
}

const FINGERPRINT: Fingerprint = Fingerprint {
    hash: [0; 32],
    length: 1,
};

/// The edits in memory, by file name.
#[derive(Default)]
struct Edits {
    recipes: Mutex<HashMap<String, EditRecipe>>,
    writes: AtomicUsize,
}

impl Edits {
    fn recipe(&self, name: &str) -> EditRecipe {
        lock(&self.recipes).get(name).cloned().unwrap_or_default()
    }

    fn set(&self, name: &str, recipe: EditRecipe) {
        lock(&self.recipes).insert(name.to_owned(), recipe);
    }
}

impl EditSource for Edits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: self.recipe(&MainEnv::leaf(photo)),
            fingerprint: FINGERPRINT,
        })
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        self.set(&MainEnv::leaf(photo), handle.recipe.clone());
        Ok(())
    }

    fn identity(&self, _photo: &str) -> io::Result<PhotoIdentity> {
        Ok(PhotoIdentity {
            fingerprint: FINGERPRINT,
            jpeg: true,
        })
    }

    fn update_many(
        &self,
        targets: &[EditTarget],
        change: &dyn Fn(&EditTarget, &EditRecipe) -> Option<EditRecipe>,
    ) -> Result<EditBatch, StoreError> {
        self.writes.fetch_add(1, Ordering::SeqCst);
        let mut batch = EditBatch::default();
        for target in targets {
            let name = MainEnv::leaf(&target.path);
            let before = self.recipe(&name);
            if let Some(after) = change(target, &before)
                && after != before
            {
                self.set(&name, after.clone());
                batch.updates.push(EditUpdate {
                    target: target.clone(),
                    before,
                    after,
                });
            }
        }
        Ok(batch)
    }
}

struct NoWorkspaceFile;

impl WorkspaceStore for NoWorkspaceFile {
    fn save(&self, _value: &WorkspaceSettings) -> io::Result<()> {
        Ok(())
    }
}

fn settle(env: &mut MainEnv) {
    env.settle();
    env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
}

/// The workspace over three photos with these previews and stored edits.
fn opened(scene: Scene, broken: Option<&'static str>, edits: &Arc<Edits>) -> MainEnv {
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(SceneDecoder { scene, broken }),
        ..EnvOptions::default()
    });
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
    });
    env.vm.set_develop(Arc::clone(edits) as Arc<dyn EditSource>, renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let (folder, _) = env.images("album", &NAMES);
    env.open(&folder);
    env
}

/// Develop open on the first photo, its recipe read.
fn editing(scene: Scene, stored: EditRecipe) -> (MainEnv, Arc<Edits>) {
    let edits = Arc::new(Edits::default());
    edits.set("a.jpg", stored);
    let mut env = opened(scene, None, &edits);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    (env, edits)
}

fn target(env: &MainEnv) -> (String, i64) {
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    (photo, env.vm.workspace_revisions().folder)
}

fn ask(env: &mut MainEnv, kind: AutoKind) {
    let (photo, epoch) = target(env);
    env.vm.auto_adjust(&photo, epoch, kind);
}

fn states(env: &MainEnv) -> usize {
    env.vm.edit_history().map_or(0, |(states, _)| states.len())
}

/// A stored edit with values Auto must leave alone.
fn stored() -> EditRecipe {
    let mut recipe = EditRecipe {
        temperature: 7,
        tint: -3,
        ..EditRecipe::default()
    };
    recipe.develop.presence.clarity = 12;
    recipe.develop.detail.sharpen = 20;
    recipe
}

/// `recipe` with the light and colour `develop::auto` gives for the dim scene.
fn toned(recipe: &EditRecipe) -> EditRecipe {
    let tone = auto_tone(&Scene::DimWarm.pixels(), &EditLook::of(recipe), &CancelToken::new()).expect("measured");
    let mut after = recipe.clone();
    after.exposure = tone.exposure;
    after.contrast = tone.contrast;
    after.develop.highlights = tone.highlights;
    after.develop.shadows = tone.shadows;
    after.develop.whites = tone.whites;
    after.develop.blacks = tone.blacks;
    after.develop.vibrance = tone.vibrance;
    after.develop.saturation = tone.saturation;
    after
}

#[test]
fn auto_sets_light_and_colour_in_one_step_and_one_undo_takes_them_back() {
    let (mut env, _) = editing(Scene::DimWarm, stored());
    let wanted = toned(&stored());
    assert!(wanted.exposure > 0, "the dim scene is brightened");

    ask(&mut env, AutoKind::Tone);
    settle(&mut env);

    assert_eq!(env.vm.edit_recipe(), Some(wanted));
    assert_eq!(states(&env), 2);
    env.vm.edit_undo();
    settle(&mut env);
    assert_eq!(env.vm.edit_recipe(), Some(stored()));
}

#[test]
fn a_second_auto_adds_no_step() {
    let (mut env, _) = editing(Scene::DimWarm, stored());
    ask(&mut env, AutoKind::Tone);
    settle(&mut env);
    let first = env.vm.edit_recipe();

    ask(&mut env, AutoKind::Tone);
    settle(&mut env);

    assert_eq!(env.vm.edit_recipe(), first);
    assert_eq!(states(&env), 2);
}

#[test]
fn auto_white_balance_sets_temperature_and_tint_only() {
    let (mut env, _) = editing(Scene::DimWarm, EditRecipe::default());
    let balance = auto_balance(&Scene::DimWarm.pixels(), &EditLook::default(), &CancelToken::new())
        .expect("measured")
        .expect("a grey");
    assert_ne!(
        balance,
        WhiteBalance {
            temperature: 0,
            tint: 0
        }
    );

    ask(&mut env, AutoKind::Balance);
    settle(&mut env);

    let wanted = EditRecipe {
        temperature: balance.temperature,
        tint: balance.tint,
        ..EditRecipe::default()
    };
    assert_eq!(env.vm.edit_recipe(), Some(wanted));
    assert_eq!(states(&env), 2);
}

#[test]
fn without_a_trustworthy_grey_the_white_balance_stays_and_it_is_said() {
    let (mut env, _) = editing(Scene::Saturated, stored());

    ask(&mut env, AutoKind::Balance);
    settle(&mut env);

    assert_eq!(env.vm.edit_recipe(), Some(stored()));
    assert_eq!(states(&env), 0);
    assert_eq!(
        env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::AutoNoGrey)
    );
}

#[test]
fn an_answer_for_a_photo_left_behind_is_dropped() {
    let (mut env, edits) = editing(Scene::DimWarm, EditRecipe::default());
    ask(&mut env, AutoKind::Tone);
    env.vm.next();
    env.settle_holding("the next photo", &[AUTO], |env| {
        env.vm.edit_photo().is_some_and(|photo| MainEnv::leaf(photo) == "b.jpg") && env.vm.edit_recipe().is_some()
    });

    assert!(env.runner.run_tagged(AUTO));
    settle(&mut env);

    assert_eq!(env.vm.edit_recipe(), Some(EditRecipe::default()));
    assert_eq!(edits.recipe("a.jpg"), EditRecipe::default());
    assert_eq!(edits.recipe("b.jpg"), EditRecipe::default());
}

#[test]
fn a_measuring_auto_says_so_and_a_dropped_answer_is_said() {
    let (mut env, _) = editing(Scene::DimWarm, EditRecipe::default());
    ask(&mut env, AutoKind::Tone);
    assert_eq!(env.vm.status_text(), develop_texts::auto_measuring("en"));
    let (photo, epoch) = target(&env);
    env.vm.edit_set(&photo, epoch, EditParam::Contrast, 33);

    settle(&mut env);

    assert_eq!(env.vm.status_text(), develop_texts::auto_discarded("en"));
}

#[test]
fn the_measuring_line_goes_when_the_values_arrive() {
    let (mut env, _) = editing(Scene::DimWarm, EditRecipe::default());
    ask(&mut env, AutoKind::Tone);

    settle(&mut env);

    assert_ne!(env.vm.status_text(), develop_texts::auto_measuring("en"));
}

#[test]
fn an_edit_made_meanwhile_drops_the_answer() {
    let (mut env, _) = editing(Scene::DimWarm, EditRecipe::default());
    ask(&mut env, AutoKind::Tone);
    let (photo, epoch) = target(&env);
    env.vm.edit_set(&photo, epoch, EditParam::Contrast, 33);

    settle(&mut env);

    let wanted = EditRecipe {
        contrast: 33,
        ..EditRecipe::default()
    };
    assert_eq!(env.vm.edit_recipe(), Some(wanted));
}

#[test]
fn a_second_auto_is_refused_while_one_is_measured() {
    let (mut env, _) = editing(Scene::DimWarm, EditRecipe::default());
    ask(&mut env, AutoKind::Tone);

    ask(&mut env, AutoKind::Balance);

    assert_eq!(env.runner.count_of(AUTO), 1);
    settle(&mut env);
    assert_eq!(env.vm.edit_recipe(), Some(toned(&EditRecipe::default())));
}

#[test]
fn the_two_buttons_of_the_panel_run_auto() {
    let (mut env, _) = editing(Scene::DimWarm, EditRecipe::default());
    for label in ["Auto", "Auto white balance"] {
        let shown = panels::read(PanelKind::Develop, &env.vm, &ShellSnapshot::default());
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: 280.0,
            height: 2000.0,
        };
        let mut builder = PanelBuilder::new(PanelKind::Develop.owner(), area, "en");
        panels::build(&shown, &mut builder);
        let button = builder
            .finish(false)
            .items
            .into_iter()
            .find(|item| matches!(&item.kind, ItemKind::Button { text, .. } if text == label))
            .expect(label);
        let click = Outcome::Click {
            id: button.id,
            at: PointD {
                x: button.rect.x + button.rect.width / 2.0,
                y: button.rect.y + button.rect.height / 2.0,
            },
            ctrl: false,
            shift: false,
        };
        let action = panels::action(&click, Some(button.rect), &shown).expect(label);
        panels::apply(&mut env.vm, &action);
        assert_eq!(env.runner.count_of(AUTO), 1, "{label}");
        settle(&mut env);
    }
    assert_eq!(states(&env), 3);
}

#[test]
fn ctrl_u_is_auto_in_the_workspace_only() {
    let router = ShortcutRouter::from_settings(&ShortcutMappings::default(), &[]);
    let press = |workspace: WorkspaceKeys| {
        let state = RouteState {
            workspace,
            ..RouteState::new(false, true)
        };
        router.try_resolve(KeyId::U, KeyId::NONE, KeyModifiers::CONTROL, state)
    };
    for keys in [WorkspaceKeys::Develop, WorkspaceKeys::Loupe, WorkspaceKeys::Grid] {
        assert_eq!(press(keys), Some(ReviewCommand::AUTO_TONE), "{keys:?}");
    }
    assert_eq!(press(WorkspaceKeys::Off), None);
}

/// The grid with the three photos selected.
fn selected(broken: Option<&'static str>) -> (MainEnv, Arc<Edits>) {
    let edits = Arc::new(Edits::default());
    edits.set("a.jpg", stored());
    let mut env = opened(Scene::DimWarm, broken, &edits);
    env.vm.show_view(WorkspaceView::Grid);
    env.settle();
    let epoch = env.vm.folder_load_epoch();
    let third = env.vm.catalog().paths()[2].clone();
    env.vm.select_photo(&third, epoch, SelectKind::Range);
    env.settle();
    assert_eq!(env.vm.selected_count(), 3);
    (env, edits)
}

fn choose_auto(env: &mut MainEnv) {
    let state = env.vm.edit_menu_state().expect("a quick edit menu");
    env.vm
        .apply_edit_action(&state.photo, state.folder_epoch, &EditAction::Auto);
}

#[test]
fn auto_for_the_selection_writes_once_reports_the_failed_photo_and_one_undo_takes_it_back() {
    let (mut env, edits) = selected(Some("c.jpg"));

    choose_auto(&mut env);
    env.settle();

    assert_eq!(
        lock(&env.dialog.confirmations).clone(),
        [(
            batch_edit_texts::auto_title("en"),
            batch_edit_texts::confirm_auto("en", 3)
        )]
    );
    assert_eq!(edits.writes.load(Ordering::SeqCst), 1);
    assert_eq!(edits.recipe("a.jpg"), toned(&stored()));
    assert_eq!(edits.recipe("b.jpg"), toned(&EditRecipe::default()));
    assert_eq!(edits.recipe("c.jpg"), EditRecipe::default());
    assert_eq!(env.vm.status_text(), batch_edit_texts::summary("en", 2, 0, 1));
    assert_eq!(lock(&env.dialog.errors).len(), 1);

    env.vm.undo();
    env.settle();

    assert_eq!(edits.recipe("a.jpg"), stored());
    assert_eq!(edits.recipe("b.jpg"), EditRecipe::default());
}

#[test]
fn a_cancelled_auto_of_the_selection_writes_nothing() {
    let (mut env, edits) = selected(None);
    choose_auto(&mut env);
    assert_eq!(env.runner.count_of(BATCH), 1);
    assert_eq!(env.vm.status_text(), batch_edit_texts::measuring("en", 1, 3));

    assert!(env.vm.cancel_batch());
    env.settle();

    assert_eq!(edits.writes.load(Ordering::SeqCst), 0);
    assert_eq!(edits.recipe("a.jpg"), stored());
    assert_eq!(env.vm.status_text(), batch_edit_texts::stopped("en"));
}

#[test]
fn a_window_close_stops_an_auto_of_the_selection() {
    let (mut env, edits) = selected(None);
    choose_auto(&mut env);
    assert!(env.vm.defer_close_for_file_action());

    env.vm.show_close_deferred_status();
    env.settle();

    assert_eq!(edits.writes.load(Ordering::SeqCst), 0);
    assert_eq!(edits.recipe("a.jpg"), stored());
    assert!(!env.vm.is_file_action_in_progress());
}

/// A dim grey ramp of sensor data.
fn ramp() -> LinearImage {
    LinearImage {
        width: 64,
        height: 2,
        rgb: (0..64 * 2 * 3).map(|at: u16| 1_000 + (at / 3 % 64) * 48).collect(),
        scale: 1.0,
    }
}

struct Ramp;

impl LinearRawDecoder for Ramp {
    fn decode_linear(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        Ok(ramp())
    }

    fn decode_camera(
        &self,
        _request: &DecodeRequest,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<(LinearImage, CameraTag), DecodeError> {
        Ok((ramp(), ramp_camera()))
    }
}

fn ramp_camera() -> CameraTag {
    CameraTag {
        multipliers: [1.0; 3],
        make: "Maker".to_owned(),
        model: "Model 1".to_owned(),
    }
}

/// Makes the data four times as light; the picture of strength 13 is lost.
#[derive(Default)]
struct Brighter(Mutex<Vec<u8>>);

impl DenoisedSource for Brighter {
    fn mix(
        &self,
        noise: Denoise,
        image: &mut LinearImage,
        _highlight: HighlightMode,
        _cancel: &CancelToken,
    ) -> Result<(), DenoisedError> {
        lock(&self.0).push(noise.strength);
        if noise.strength == 13 {
            return Err(DenoisedError::Unusable("gone".to_owned()));
        }
        for sample in &mut image.rgb {
            *sample = sample.saturating_mul(4);
        }
        Ok(())
    }

    fn profile_bytes(&self, _key: BlobKey) -> Result<Vec<u8>, String> {
        Ok(darker_profile_file())
    }
}

fn sensor_recipe() -> EditRecipe {
    EditRecipe {
        raw: RawRecipe {
            source: 1,
            ..RawRecipe::default()
        },
        ..EditRecipe::default()
    }
}

/// The workspace grid with three RAW photos of [`Ramp`] data selected.
fn raws_selected(edits: &Arc<Edits>, source: &Arc<Brighter>) -> MainEnv {
    let names = ["a.cr3", "b.cr3", "c.cr3"];
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(SceneDecoder {
            scene: Scene::DimWarm,
            broken: None,
        }),
        ..EnvOptions::default()
    });
    let renderer: ToneRenderer =
        Arc::new(|_: &PlatformImage, _: &EditLook, _: RenderScale, _: &CancelToken| Ok::<_, LookError>(None));
    env.vm.set_develop(Arc::clone(edits) as Arc<dyn EditSource>, renderer);
    env.vm.set_raw_sensor(RawSensorBackend {
        decoder: Arc::new(Ramp),
        memory: Arc::new(|| MemoryInfo {
            total_available: 1 << 33,
            load: 0,
        }),
        denoised: Some(Arc::clone(source) as Arc<dyn DenoisedSource>),
        unavailable: None,
    });
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let (folder, _) = env.images("album", &names);
    env.open(&folder);
    env.vm.show_view(WorkspaceView::Grid);
    env.settle();
    let epoch = env.vm.folder_load_epoch();
    let third = env.vm.catalog().paths()[2].clone();
    env.vm.select_photo(&third, epoch, SelectKind::Range);
    env.settle();
    env
}

#[test]
fn auto_for_the_selection_measures_a_photo_with_a_camera_profile_through_it() {
    let mut profiled = sensor_recipe();
    profiled.raw.camera_profile = BlobKey::parse(&"ab".repeat(32));
    let edits = Arc::new(Edits::default());
    edits.set("a.cr3", profiled.clone());
    edits.set("b.cr3", sensor_recipe());
    edits.set("c.cr3", sensor_recipe());
    let mut env = raws_selected(&edits, &Arc::new(Brighter::default()));

    choose_auto(&mut env);
    env.settle();

    let profile = read_profile(&darker_profile_file()).expect("profile");
    let base = make_profiled_base(&ramp(), &ramp_camera(), &profiled.raw, &profile, i64::MAX).expect("base");
    let through = auto_tone(&base, &EditLook::of(&profiled), &CancelToken::new()).expect("measured");
    let base = make_base(&ramp(), &sensor_recipe().raw, i64::MAX).expect("base");
    let without = auto_tone(&base, &EditLook::of(&sensor_recipe()), &CancelToken::new()).expect("measured");
    assert_ne!(through.exposure, without.exposure, "the two can be told apart");
    assert_eq!(edits.recipe("a.cr3").exposure, through.exposure);
    assert_eq!(edits.recipe("b.cr3").exposure, without.exposure);
}

#[test]
fn auto_for_the_selection_measures_the_denoised_data_and_nothing_without_it() {
    let plain = sensor_recipe();
    let denoised = |strength: u8| EditRecipe {
        ai_noise: Some(Arc::new(AiNoise {
            base: BlobKey::parse(&"ab".repeat(32)).expect("key"),
            model: "rawnind".to_owned(),
            version: "1".to_owned(),
            strength,
        })),
        ..plain.clone()
    };
    let edits = Arc::new(Edits::default());
    edits.set("a.cr3", denoised(100));
    edits.set("b.cr3", denoised(13));
    edits.set("c.cr3", plain.clone());
    let source = Arc::new(Brighter::default());
    let mut env = raws_selected(&edits, &source);

    choose_auto(&mut env);
    env.settle();

    let measured = |image: LinearImage, recipe: &EditRecipe| {
        let base = make_base(&image, &recipe.raw, i64::MAX).expect("base");
        auto_tone(&base, &EditLook::of(recipe), &CancelToken::new()).expect("measured")
    };
    let mut bright = ramp();
    for sample in &mut bright.rgb {
        *sample *= 4;
    }
    let expected = measured(bright, &plain);
    assert_ne!(expected, measured(ramp(), &plain), "the two can be told apart");
    assert_eq!(edits.recipe("a.cr3").exposure, expected.exposure);
    assert_eq!(edits.recipe("b.cr3"), denoised(13));
    assert_eq!(edits.recipe("c.cr3").exposure, measured(ramp(), &plain).exposure);
    let mut mixed = lock(&source.0).clone();
    mixed.sort_unstable();
    // The render of the photo on screen mixes too: which strengths were asked for is what counts here.
    mixed.dedup();
    assert_eq!(mixed, [13, 100]);
    assert_eq!(env.vm.status_text(), batch_edit_texts::summary("en", 2, 0, 1));
}
