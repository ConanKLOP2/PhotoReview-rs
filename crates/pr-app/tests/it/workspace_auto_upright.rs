//! The automatic upright of the workspace Develop: its three buttons, one history step, what changes nothing, and
//! answers that come too late. Rust-only, no C# counterpart. A fake decoder gives previews with real pixels; which
//! values the lines ask for is what `pr_imaging`'s own tests say.

use std::sync::Arc;
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::primitives::{PointD, RectD};
use pr_app::localization::upright_texts::{self, UprightText};
use pr_app::viewmodels::edit::{AutoKind, EditParam};
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::WorkspaceModule;
use pr_app::workspace::panels::{self, PanelKind, ShellSnapshot};
use pr_app::workspace::scene::ItemKind;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::model::enums::DecoderBackend;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{
    DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, ImageInfo, PlatformImage,
};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::auto_upright::AutoUprightMode;
use pr_imaging::develop::render::LookError;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

use crate::support::main_env::{EnvOptions, MainEnv};

const AUTO: &str = "PhotoReviewRs.EditAuto";

/// `tilted.jpg` shows a grid that leans by 3 degrees, `level.jpg` the same grid level, every other file nothing.
#[derive(Debug)]
struct GridDecoder;

fn grid(tilt: Option<f64>) -> PixelBuffer {
    let mut pixels = PixelBuffer::allocate(600, 400, PixelLayout::Bgr32).expect("allocate");
    let (sin, cos) = tilt.unwrap_or(0.0).to_radians().sin_cos();
    for (at, pixel) in pixels.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let (x, y) = ((at % 600) as f64 - 300.0, (at / 600) as f64 - 200.0);
        // Where the pixel lies in the level grid.
        let (u, v) = (x * cos + y * sin, y * cos - x * sin);
        let inside = u.abs() < 260.0 && v.abs() < 170.0;
        let post = [-200.0, -90.0, 10.0, 130.0, 220.0]
            .iter()
            .any(|bar| (u - bar).abs() < 7.0);
        let floor = [-120.0, -30.0, 60.0, 130.0].iter().any(|bar| (v - bar).abs() < 7.0);
        let grey = if tilt.is_some() && inside && (post || floor) {
            60
        } else {
            200
        };
        pixel.copy_from_slice(&[grey, grey, grey, 255]);
    }
    pixels
}

impl ImageDecoder for GridDecoder {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        let tilt = match request.path.file_name().and_then(|name| name.to_str()) {
            Some("tilted.jpg") => Some(-3.0),
            Some("level.jpg") => Some(0.0),
            _ => None,
        };
        let pixels = grid(tilt);
        let bytes = pixels.byte_count();
        let image = DecodedImage::new(
            PlatformImage::Pixels(Arc::new(pixels)),
            600,
            400,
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

/// Every photo starts with the same stored edit.
struct Edits(EditRecipe);

impl EditSource for Edits {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: self.0.clone(),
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
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

fn settle(env: &mut MainEnv) {
    env.settle();
    env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
}

/// A stored edit with values the automatic upright leaves alone.
fn stored() -> EditRecipe {
    let mut recipe = EditRecipe {
        contrast: 12,
        ..EditRecipe::default()
    };
    recipe.geometry.perspective.scale = 10;
    recipe.geometry.perspective.offset_x = 5;
    recipe
}

/// Develop open on the first of `names` in the workspace layout.
fn editing(names: &[&str]) -> MainEnv {
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(GridDecoder),
        ..EnvOptions::default()
    });
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.clone()))))
    });
    env.vm.set_develop(Arc::new(Edits(stored())), renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let (folder, _) = env.images("album", names);
    env.open(&folder);
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    assert_eq!(env.vm.edit_recipe(), Some(stored()));
    env
}

fn target(env: &MainEnv) -> (String, i64) {
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    (photo, env.vm.workspace_revisions().folder)
}

fn ask(env: &mut MainEnv, mode: AutoUprightMode) {
    let (photo, epoch) = target(env);
    env.vm.auto_adjust(&photo, epoch, AutoKind::Upright(mode));
}

fn states(env: &MainEnv) -> usize {
    env.vm.edit_history().map_or(0, |(states, _)| states.len())
}

fn said(text: UprightText) -> String {
    upright_texts::text_for("en", text)
}

/// Clicks the button of the Perspective panel labelled `label`.
fn click(env: &mut MainEnv, label: &str) {
    let shown = panels::read(PanelKind::Perspective, &env.vm, &ShellSnapshot::default());
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 280.0,
        height: 2000.0,
    };
    let mut builder = PanelBuilder::new(PanelKind::Perspective.owner(), area, "en");
    panels::build(&shown, &mut builder);
    let button = builder
        .finish(false)
        .items
        .into_iter()
        .find(|item| matches!(&item.kind, ItemKind::Button { text, .. } if text == label))
        .expect(label);
    let action = panels::action(
        &Outcome::Click {
            id: button.id,
            at: PointD { x: 0.0, y: 0.0 },
            ctrl: false,
            shift: false,
        },
        Some(button.rect),
        &shown,
    )
    .expect("an action");
    panels::apply(&mut env.vm, &action);
}

#[test]
fn the_level_button_sets_the_straighten_angle_in_one_step_and_undo_takes_it_back() {
    let mut env = editing(&["tilted.jpg"]);

    click(&mut env, "Auto level");
    settle(&mut env);

    let after = env.vm.edit_recipe().expect("a recipe");
    assert!((after.geometry.straighten - 300).abs() <= 30, "{after:?}");
    let mut wanted = stored();
    wanted.geometry.straighten = after.geometry.straighten;
    assert_eq!(after, wanted);
    assert_eq!(states(&env), 2);

    env.vm.edit_undo();
    settle(&mut env);
    assert_eq!(env.vm.edit_recipe(), Some(stored()));
}

#[test]
fn vertical_and_full_level_a_leaning_grid_and_keep_the_other_values() {
    for label in ["Auto vertical", "Auto full"] {
        let mut env = editing(&["tilted.jpg"]);

        click(&mut env, label);
        settle(&mut env);

        let after = env.vm.edit_recipe().expect("a recipe");
        assert!((after.geometry.straighten - 300).abs() <= 40, "{label}: {after:?}");
        let values = after.geometry.perspective;
        assert_eq!((values.scale, values.offset_x, after.contrast), (10, 5, 12), "{label}");
        assert_eq!(states(&env), 2, "{label}");
    }
}

#[test]
fn a_picture_without_lines_and_a_straight_one_change_nothing_and_it_is_said() {
    for (name, text) in [
        ("blank.jpg", UprightText::AutoWeak),
        ("level.jpg", UprightText::AutoStraight),
    ] {
        for mode in [AutoUprightMode::Level, AutoUprightMode::Vertical, AutoUprightMode::Full] {
            let mut env = editing(&[name]);

            ask(&mut env, mode);
            settle(&mut env);

            assert_eq!(env.vm.edit_recipe(), Some(stored()), "{name} {mode:?}");
            assert_eq!(states(&env), 0, "{name} {mode:?}");
            assert_eq!(env.vm.status_text(), said(text), "{name} {mode:?}");
        }
    }
}

#[test]
fn an_answer_for_a_photo_left_behind_is_dropped() {
    let mut env = editing(&["tilted.jpg", "tilted2.jpg"]);
    ask(&mut env, AutoUprightMode::Level);
    env.vm.next();
    env.settle_holding("the next photo", &[AUTO], |env| {
        env.vm
            .edit_photo()
            .is_some_and(|photo| MainEnv::leaf(photo) == "tilted2.jpg")
            && env.vm.edit_recipe().is_some()
    });

    assert!(env.runner.run_tagged(AUTO));
    settle(&mut env);

    assert_eq!(env.vm.edit_recipe(), Some(stored()));
    assert_eq!(states(&env), 0);
    env.vm.previous();
    settle(&mut env);
    assert_eq!(env.vm.edit_recipe(), Some(stored()));
}

#[test]
fn an_edit_made_meanwhile_drops_the_answer_and_a_second_one_waits() {
    let mut env = editing(&["tilted.jpg"]);
    ask(&mut env, AutoUprightMode::Level);
    ask(&mut env, AutoUprightMode::Full);
    assert_eq!(env.runner.count_of(AUTO), 1);
    let (photo, epoch) = target(&env);
    env.vm.edit_set(&photo, epoch, EditParam::Contrast, 33);

    settle(&mut env);

    let after = env.vm.edit_recipe().expect("a recipe");
    assert_eq!((after.contrast, after.geometry.straighten), (33, 0));
}

#[test]
fn an_automatic_upright_closes_the_guided_tool() {
    let mut env = editing(&["tilted.jpg"]);
    let (photo, epoch) = target(&env);
    env.vm.toggle_guided_upright(&photo, epoch);
    settle(&mut env);
    assert!(env.vm.is_guiding());

    ask(&mut env, AutoUprightMode::Level);
    settle(&mut env);

    assert!(!env.vm.is_guiding());
    assert!(env.vm.presenter().display_look().is_none());
    assert_ne!(env.vm.edit_recipe().expect("a recipe").geometry.straighten, 0);
}
