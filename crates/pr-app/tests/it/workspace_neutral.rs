//! The neutral point picker of the workspace Develop: its button, the click on the photo, its keys and what closes it.
//! Rust-only, no C# counterpart. A fake decoder gives a preview of three bands; fake edit source, renderer and settings
//! store.

use std::sync::Arc;
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::{KeyModifiers, PointD, RectD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys, WorkspaceKeys};
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::viewmodels::main::{MaskKind, WorkspaceStore};
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SceneItem};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::model::enums::DecoderBackend;
use pr_core::settings::shortcuts::{ReviewAction, ShortcutMappings};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{
    DecodeRequest, DecodedImage, DecodedImageOptions, DecodedImageView, ImageInfo, PlatformImage,
};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

use crate::support::main_env::{EnvOptions, MainEnv};

const NAMES: [&str; 2] = ["a.jpg", "b.jpg"];
/// Where the warm grey, the white and the black band of the preview are, as fractions of the photo.
const GREY: PointD = PointD { x: 0.1, y: 0.5 };
const WHITE: PointD = PointD { x: 0.5, y: 0.5 };
const BLACK: PointD = PointD { x: 0.9, y: 0.5 };
const AREA: RectD = RectD {
    x: 100.0,
    y: 40.0,
    width: 700.0,
    height: 500.0,
};
const PHOTO: RectD = RectD {
    x: 50.0,
    y: 50.0,
    width: 600.0,
    height: 400.0,
};

/// A 6000 x 4000 photo whose preview is 300 x 200: thirds of (124, 118, 108), white and black.
#[derive(Debug)]
struct BandsDecoder;

impl ImageDecoder for BandsDecoder {
    fn decode(&self, _request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        let mut pixels = PixelBuffer::allocate(300, 200, PixelLayout::Bgr32).expect("allocate");
        for (at, pixel) in pixels.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
            pixel.copy_from_slice(match (at % 300) / 100 {
                0 => &[108, 118, 124, 255],
                1 => &[255, 255, 255, 255],
                _ => &[0, 0, 0, 255],
            });
        }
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

/// No photo has a stored edit.
struct NoEdits;

impl EditSource for NoEdits {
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

/// Develop open on the first of two photos in the workspace, its recipe read.
fn editing() -> MainEnv {
    let mut env = MainEnv::with_options(EnvOptions {
        decoder: Arc::new(BandsDecoder),
        ..EnvOptions::default()
    });
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
    });
    env.vm.set_develop(Arc::new(NoEdits) as Arc<dyn EditSource>, renderer);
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
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    env
}

fn target(env: &MainEnv) -> (String, i64) {
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    (photo, env.vm.workspace_revisions().folder)
}

fn toggle(env: &mut MainEnv) {
    let (photo, epoch) = target(env);
    env.vm.toggle_neutral_pick(&photo, epoch);
    settle(env);
}

fn picking() -> MainEnv {
    let mut env = editing();
    toggle(&mut env);
    assert!(env.vm.is_picking_neutral());
    env
}

fn click(env: &mut MainEnv, at: PointD) {
    let (photo, epoch) = target(env);
    env.vm.pick_neutral(&photo, epoch, at);
    settle(env);
}

fn balance(env: &MainEnv) -> Option<(i32, i32)> {
    env.vm.edit_recipe().map(|recipe| (recipe.temperature, recipe.tint))
}

fn states(env: &MainEnv) -> usize {
    env.vm.edit_history().map_or(0, |(states, _)| states.len())
}

fn text(text: WorkspaceText) -> String {
    workspace_texts::text_for("en", text)
}

#[test]
fn a_click_on_grey_sets_the_white_balance_as_one_step_and_closes_the_picker() {
    let mut env = picking();
    assert_eq!(env.vm.status_text(), text(WorkspaceText::PickNeutralHint));

    click(&mut env, GREY);

    assert_eq!(balance(&env), Some((-43, 20)));
    assert_eq!(states(&env), 2);
    assert!(!env.vm.is_picking_neutral());
    assert_eq!(env.vm.workspace_keys(), WorkspaceKeys::Develop);
    env.vm.edit_undo();
    settle(&mut env);
    assert_eq!(balance(&env), Some((0, 0)));
}

#[test]
fn a_clipped_or_black_spot_is_refused_and_the_picker_stays_open() {
    for (at, refusal) in [
        (WHITE, WorkspaceText::NeutralClipped),
        (BLACK, WorkspaceText::NeutralTooDark),
    ] {
        let mut env = picking();
        click(&mut env, at);

        assert_eq!(env.vm.status_text(), text(refusal));
        assert_eq!(balance(&env), Some((0, 0)));
        assert_eq!(states(&env), 0);
        assert!(env.vm.is_picking_neutral());
    }
}

#[test]
fn a_click_without_the_picker_off_the_photo_or_for_another_one_does_nothing() {
    let mut env = editing();
    click(&mut env, GREY);
    assert_eq!(balance(&env), Some((0, 0)));

    toggle(&mut env);
    click(&mut env, PointD { x: 1.1, y: 0.5 });
    let (photo, epoch) = target(&env);
    env.vm.pick_neutral("other.jpg", epoch, GREY);
    env.vm.pick_neutral(&photo, epoch + 1, GREY);
    settle(&mut env);

    assert_eq!(balance(&env), Some((0, 0)));
    assert_eq!(states(&env), 0);
    assert!(env.vm.is_picking_neutral());
}

#[test]
fn a_spot_read_after_the_picker_closed_changes_nothing() {
    let mut env = picking();
    let (photo, epoch) = target(&env);
    env.vm.pick_neutral(&photo, epoch, GREY);
    env.vm.close_neutral_pick();
    settle(&mut env);

    assert_eq!(balance(&env), Some((0, 0)));
    assert_eq!(states(&env), 0);
}

#[test]
fn escape_enter_and_the_button_close_the_picker() {
    let router = ShortcutRouter::from_settings(
        &ShortcutMappings::default(),
        &ReviewAction::defaults(&|n| format!("Action {n}"), "Backup"),
    );
    let state = RouteState {
        workspace: WorkspaceKeys::Pick,
        rating_enabled: true,
        collections_enabled: true,
        survey: SurveyKeys::Closed,
        is_edit_mode: true,
        ..RouteState::new(false, true)
    };
    for (key, expected) in [
        (KeyId::ENTER, ReviewCommand::WORKSPACE_ESCAPE),
        (KeyId::ESCAPE, ReviewCommand::WORKSPACE_ESCAPE),
        (KeyId::Z, ReviewCommand::EDIT_UNDO),
    ] {
        let modifiers = if key == KeyId::Z {
            KeyModifiers::CONTROL
        } else {
            KeyModifiers::NONE
        };
        assert_eq!(
            router.try_resolve(key, KeyId::NONE, modifiers, state),
            Some(expected),
            "{key:?}"
        );
    }

    let mut env = picking();
    assert_eq!(env.vm.workspace_keys(), WorkspaceKeys::Pick);
    env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    settle(&mut env);
    assert!(!env.vm.is_picking_neutral() && env.vm.is_edit_mode());

    toggle(&mut env);
    toggle(&mut env);
    assert!(!env.vm.is_picking_neutral());
}

#[test]
fn another_photo_tool_or_layout_closes_the_picker() {
    let leaves: [fn(&mut MainEnv); 4] = [
        |env| {
            env.vm.step_by(1);
        },
        |env| {
            env.vm.toggle_crop();
        },
        |env| {
            let (photo, epoch) = target(env);
            env.vm.add_mask(&photo, epoch, MaskKind::Linear);
        },
        |env| {
            env.vm.switch_layout();
        },
    ];
    for leave in leaves {
        let mut env = picking();
        leave(&mut env);
        settle(&mut env);
        assert!(!env.vm.is_picking_neutral());
        assert_ne!(env.vm.workspace_keys(), WorkspaceKeys::Pick);
        assert_ne!(env.vm.status_text(), text(WorkspaceText::PickNeutralHint));
    }

    let mut env = editing();
    env.vm.toggle_crop();
    settle(&mut env);
    toggle(&mut env);
    assert!(env.vm.is_picking_neutral() && !env.vm.is_cropping());
}

#[test]
fn selecting_a_mask_closes_the_picker_and_its_hint() {
    let mut env = editing();
    let (photo, epoch) = target(&env);
    env.vm.add_mask(&photo, epoch, MaskKind::Linear);
    settle(&mut env);
    toggle(&mut env);
    assert!(env.vm.is_picking_neutral() && !env.vm.is_masking());
    assert_eq!(env.vm.status_text(), text(WorkspaceText::PickNeutralHint));

    env.vm.select_mask(&photo, epoch, 0);
    settle(&mut env);

    assert!(!env.vm.is_picking_neutral() && env.vm.is_masking());
    assert_ne!(env.vm.status_text(), text(WorkspaceText::PickNeutralHint));
}

fn items(kind: PanelKind, snapshot: &PanelSnapshot) -> Vec<SceneItem> {
    let mut builder = PanelBuilder::new(kind.owner(), AREA, "en");
    panels::build(snapshot, &mut builder);
    builder.finish(false).items
}

/// A click in the middle of `item`, or at the fraction `at` of it.
fn press(env: &mut MainEnv, snapshot: &PanelSnapshot, item: &SceneItem, at: PointD) {
    let outcome = Outcome::Click {
        id: item.id,
        at: PointD {
            x: item.rect.x + at.x * item.rect.width,
            y: item.rect.y + at.y * item.rect.height,
        },
        ctrl: false,
        shift: false,
    };
    let action = panels::action(&outcome, Some(item.rect), snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
    settle(env);
}

#[test]
fn the_button_opens_the_picker_and_the_photo_takes_the_click() {
    let mut env = editing();
    let shell = ShellSnapshot {
        photo: PHOTO,
        ..ShellSnapshot::default()
    };
    let closed = panels::read(PanelKind::NeutralPick, &env.vm, &shell);
    assert!(items(PanelKind::NeutralPick, &closed).is_empty());

    let develop = panels::read(PanelKind::Develop, &env.vm, &shell);
    let button = items(PanelKind::Develop, &develop)
        .into_iter()
        .find(|item| matches!(&item.kind, ItemKind::Button { text, .. } if text == "Pick neutral point"))
        .expect("the button");
    press(&mut env, &develop, &button, PointD { x: 0.5, y: 0.5 });
    assert!(env.vm.is_picking_neutral());
    assert!(env.vm.workspace_frame_info().picking);

    let open = panels::read(PanelKind::NeutralPick, &env.vm, &shell);
    let area = items(PanelKind::NeutralPick, &open);
    assert_eq!(area.len(), 1);
    assert_eq!(
        area[0].rect,
        RectD {
            x: AREA.x + PHOTO.x,
            y: AREA.y + PHOTO.y,
            width: PHOTO.width,
            height: PHOTO.height,
        }
    );
    press(&mut env, &open, &area[0], GREY);

    assert_eq!(balance(&env), Some((-43, 20)));
    assert!(!env.vm.workspace_frame_info().picking);
}
