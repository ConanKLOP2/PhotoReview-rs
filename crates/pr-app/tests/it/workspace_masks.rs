//! The mask tool of the workspace Develop: its keys, its panel and the handles on the photo. Rust-only, no C#
//! counterpart. Fake edit source, renderer and settings store; the Recycle Bin is the fake of the fixture.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::{KeyModifiers, PointD, RectD};
use pr_app::input::review_command::{ReviewCommand, ReviewCommandType};
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys, WorkspaceKeys};
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::viewmodels::main::{MASK_PARAMS, MaskDrag, MaskKind, MaskValue, WorkspaceStore};
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::WorkspaceView;
use pr_app::workspace::panels::mask_overlay::{self, MaskHandle, dragged_shape, handle_on_screen, handle_position};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SceneItem, WidgetId};
use pr_core::edit::local::{MAX_MASKS, MaskTone, Point, Shape};
use pr_core::edit::recipe::{CropRecipe, EditRecipe, Geometry};
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::settings::shortcuts::{ReviewAction, ShortcutMappings};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::render::LookError;

use crate::support::main_env::MainEnv;
use crate::support::preview_fakes::lock;

const NAMES: [&str; 3] = ["a.jpg", "b.jpg", "c.jpg"];
const NONE: KeyModifiers = KeyModifiers::NONE;
const SHIFT: KeyModifiers = KeyModifiers::SHIFT;
const CTRL: KeyModifiers = KeyModifiers::CONTROL;
/// The image area a panel is built in, and the photo in it.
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

/// The edits in memory, by file name.
#[derive(Default)]
struct FakeStore {
    recipes: Mutex<HashMap<String, EditRecipe>>,
}

impl EditSource for FakeStore {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: lock(&self.recipes)
                .get(&MainEnv::leaf(photo))
                .cloned()
                .unwrap_or_default(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        lock(&self.recipes).insert(MainEnv::leaf(photo), handle.recipe.clone());
        Ok(())
    }
}

struct NoWorkspaceFile;

impl WorkspaceStore for NoWorkspaceFile {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

pub(crate) fn settle(env: &mut MainEnv) {
    env.settle();
    env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
}

/// Develop open on the first of three photos in the workspace, its recipe read.
pub(crate) fn editing() -> MainEnv {
    let mut env = MainEnv::new();
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
    });
    env.vm
        .set_develop(Arc::new(FakeStore::default()) as Arc<dyn EditSource>, renderer);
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

pub(crate) fn target(env: &MainEnv) -> (String, i64) {
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    (photo, env.vm.workspace_revisions().folder)
}

pub(crate) fn add(env: &mut MainEnv, kind: MaskKind) {
    let (photo, epoch) = target(env);
    env.vm.add_mask(&photo, epoch, kind);
    settle(env);
}

fn masking() -> MainEnv {
    let mut env = editing();
    add(&mut env, MaskKind::Linear);
    assert!(env.vm.is_masking());
    env
}

pub(crate) fn states(env: &MainEnv) -> usize {
    env.vm.edit_history().map_or(0, |(states, _)| states.len())
}

fn router_with(shortcuts: &ShortcutMappings, actions: &[ReviewAction]) -> ShortcutRouter {
    ShortcutRouter::from_settings(shortcuts, actions)
}

fn router() -> ShortcutRouter {
    router_with(
        &ShortcutMappings::default(),
        &ReviewAction::defaults(&|n| format!("Action {n}"), "Backup"),
    )
}

fn mask_state() -> RouteState {
    RouteState {
        workspace: WorkspaceKeys::Mask,
        rating_enabled: true,
        collections_enabled: true,
        survey: SurveyKeys::Closed,
        is_edit_mode: true,
        ..RouteState::new(false, true)
    }
}

fn press(router: &ShortcutRouter, key: KeyId, modifiers: KeyModifiers) -> Option<ReviewCommand> {
    router.try_resolve(key, KeyId::NONE, modifiers, mask_state())
}

#[test]
fn the_mask_tool_takes_the_keys_that_would_delete_or_rate() {
    let router = router();
    let cases = [
        (KeyId::OEM_OPEN_BRACKETS, CTRL | SHIFT, None),
        (KeyId::OEM_CLOSE_BRACKETS, CTRL | SHIFT, None),
        (KeyId::DELETE, NONE, Some(ReviewCommand::MASK_NO_RECYCLE)),
        (KeyId::BACK, NONE, Some(ReviewCommand::MASK_DELETE)),
        (KeyId::BACK, SHIFT, None),
        (KeyId::ENTER, NONE, Some(ReviewCommand::WORKSPACE_ESCAPE)),
        (KeyId::ESCAPE, NONE, Some(ReviewCommand::WORKSPACE_ESCAPE)),
        (KeyId::O, NONE, Some(ReviewCommand::MASK_OVERLAY)),
        (KeyId::X, NONE, Some(ReviewCommand::MASK_NO_RATING)),
        (KeyId::X, SHIFT, Some(ReviewCommand::MASK_NO_RATING)),
        (KeyId::P, NONE, Some(ReviewCommand::MASK_NO_RATING)),
        (KeyId::U, NONE, Some(ReviewCommand::MASK_NO_RATING)),
        (KeyId::D0, NONE, Some(ReviewCommand::MASK_NO_RATING)),
        (KeyId::D1, NONE, Some(ReviewCommand::MASK_NO_RATING)),
        (KeyId::D5, SHIFT, Some(ReviewCommand::MASK_NO_RATING)),
        (KeyId::D9, NONE, Some(ReviewCommand::MASK_NO_RATING)),
        (KeyId::K, CTRL, None),
        (KeyId::UP, NONE, None),
        (KeyId::UP, SHIFT, None),
        (KeyId::DOWN, NONE, None),
        (KeyId::DOWN, SHIFT, None),
        (KeyId::OEM_OPEN_BRACKETS, NONE, Some(ReviewCommand::MASK_SMALLER)),
        (KeyId::OEM_OPEN_BRACKETS, SHIFT, None),
        (KeyId::OEM_CLOSE_BRACKETS, NONE, Some(ReviewCommand::MASK_LARGER)),
        (KeyId::OEM_CLOSE_BRACKETS, SHIFT, None),
        (KeyId::OEM_CLOSE_BRACKETS, CTRL, Some(ReviewCommand::edit_turn(1))),
        (KeyId::Z, CTRL, Some(ReviewCommand::EDIT_UNDO)),
        (KeyId::M, NONE, Some(ReviewCommand::move_to_folder(false))),
        (KeyId::F2, NONE, Some(ReviewCommand::RENAME_FILE)),
        (KeyId::F3, NONE, Some(ReviewCommand::action(1))),
        (KeyId::R, NONE, Some(ReviewCommand::TOGGLE_CROP)),
    ];
    for (key, modifiers, expected) in cases {
        assert_eq!(press(&router, key, modifiers), expected, "{key:?} {modifiers:?}");
    }
    for key in (0..=172).filter_map(KeyId::from_value) {
        for bits in 0..16_u8 {
            if let Some(command) = press(&router, key, KeyModifiers(bits)) {
                assert!(
                    !matches!(
                        command.kind,
                        ReviewCommandType::Recycle
                            | ReviewCommandType::SetRating
                            | ReviewCommandType::SetFlag
                            | ReviewCommandType::SetLabel
                            | ReviewCommandType::Undo
                    ),
                    "{key:?} {bits} {command:?}"
                );
            }
        }
    }
}

#[test]
fn whatever_is_bound_to_recycle_is_refused_in_the_mask_tool() {
    let rebound = ShortcutMappings {
        send_to_recycle_bin: "B".to_owned(),
        ..ShortcutMappings::default()
    };
    let mut actions = ReviewAction::defaults(&|n| format!("Action {n}"), "Backup");
    actions[1].shortcut = "B".to_owned();
    actions[2].shortcut = "O".to_owned();
    let router = router_with(&rebound, &actions);

    assert_eq!(press(&router, KeyId::B, NONE), Some(ReviewCommand::MASK_NO_RECYCLE));
    // An action of the user keeps its key.
    assert_eq!(press(&router, KeyId::O, NONE), Some(ReviewCommand::action(2)));
}

#[test]
fn delete_and_backspace_never_reach_the_recycle_bin() {
    let mut env = masking();
    add(&mut env, MaskKind::Radial);
    let router = router();
    assert_eq!(env.vm.workspace_keys(), WorkspaceKeys::Mask);

    for (key, refusal) in [
        (KeyId::DELETE, WorkspaceText::MaskNoRecycle),
        (KeyId::X, WorkspaceText::MaskNoRating),
        (KeyId::D1, WorkspaceText::MaskNoRating),
    ] {
        if let Some(command) = press(&router, key, NONE) {
            env.vm.apply_workspace_command(command);
        }
        settle(&mut env);
        assert_eq!(
            env.vm.status_text(),
            workspace_texts::text_for("en", refusal),
            "{key:?}"
        );
    }
    assert_eq!(env.vm.masks().len(), 2);

    env.vm.apply_workspace_command(ReviewCommand::MASK_DELETE);
    settle(&mut env);
    assert_eq!(env.vm.masks().len(), 1);
    assert!(matches!(env.vm.masks()[0].shape, Shape::Linear { .. }));
    assert_eq!(env.vm.mask_tool().map(|tool| tool.selected), Some(0));
    env.vm.apply_workspace_command(ReviewCommand::MASK_DELETE);
    env.vm.apply_workspace_command(ReviewCommand::MASK_DELETE);
    settle(&mut env);

    assert!(env.vm.masks().is_empty());
    assert_eq!(env.vm.edit_recipe().and_then(|recipe| recipe.locals), None);
    assert!(env.vm.is_masking(), "the tool stays open");
    assert!(env.bin.recycled().is_empty());
}

#[test]
fn a_new_mask_is_one_history_step_and_named_a_local_edit() {
    let mut env = editing();
    assert_eq!(states(&env), 0);
    add(&mut env, MaskKind::Linear);

    assert_eq!(states(&env), 2);
    let PanelSnapshot::History(history) = panels::read(PanelKind::History, &env.vm, &ShellSnapshot::default()) else {
        panic!("the history");
    };
    assert_eq!(history.rows[0].text, "Local edit");

    env.vm.edit_undo();
    settle(&mut env);
    assert!(env.vm.masks().is_empty());
}

#[test]
fn a_slider_drag_of_a_mask_is_one_history_step_and_stays_in_range() {
    let mut env = masking();
    let before = states(&env);
    let (photo, epoch) = target(&env);
    for value in [10, 20, 999] {
        env.vm.set_mask_value(&photo, epoch, 0, MaskValue::Tone(0), value, true);
    }
    env.vm.edit_drag_end();
    settle(&mut env);

    assert_eq!(states(&env), before + 1);
    assert_eq!(env.vm.masks()[0].tone.exposure, 200);
    assert_eq!(
        env.vm.edit_recipe().map(|recipe| recipe.exposure),
        Some(0),
        "not the photo's"
    );

    env.vm.invert_mask(&photo, epoch, 0);
    env.vm.toggle_mask(&photo, epoch, 0);
    settle(&mut env);
    assert!(env.vm.masks()[0].invert && !env.vm.masks()[0].on);
    assert_eq!(states(&env), before + 3);
}

#[test]
fn the_ninth_mask_is_refused() {
    let mut env = editing();
    for _ in 0..MAX_MASKS {
        add(&mut env, MaskKind::Radial);
    }
    let before = states(&env);
    add(&mut env, MaskKind::Linear);

    assert_eq!(env.vm.masks().len(), MAX_MASKS);
    assert_eq!(states(&env), before);
    assert_eq!(
        env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::MasksFull)
    );
}

#[test]
fn a_command_for_another_photo_or_folder_load_is_refused() {
    let mut env = masking();
    let (photo, epoch) = target(&env);
    env.vm.add_mask("other.jpg", epoch, MaskKind::Radial);
    env.vm.add_mask(&photo, epoch + 1, MaskKind::Radial);
    env.vm.delete_mask("other.jpg", epoch, 0);
    env.vm
        .set_mask_value(&photo, epoch + 1, 0, MaskValue::Tone(0), 50, false);
    env.vm.invert_mask("other.jpg", epoch, 0);
    settle(&mut env);

    assert_eq!(env.vm.masks().len(), 1);
    assert_eq!(env.vm.masks()[0].tone.exposure, 0);
    assert!(!env.vm.masks()[0].invert);
}

#[test]
fn escape_closes_the_tool_before_it_leaves_develop() {
    let mut env = masking();
    env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    settle(&mut env);
    assert!(!env.vm.is_masking());
    assert_eq!(env.vm.workspace_keys(), WorkspaceKeys::Develop);
    assert_eq!(env.vm.masks().len(), 1, "the mask stays");

    env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    settle(&mut env);
    assert!(!env.vm.is_edit_mode());
}

#[test]
fn another_photo_view_layout_or_the_crop_frame_closes_the_tool() {
    let mut env = masking();
    env.vm.toggle_crop();
    settle(&mut env);
    assert!(env.vm.is_cropping() && !env.vm.is_masking());
    let (photo, epoch) = target(&env);
    env.vm.select_mask(&photo, epoch, 0);
    settle(&mut env);
    assert!(env.vm.is_masking() && !env.vm.is_cropping());

    env.vm.step_by(1);
    settle(&mut env);
    assert!(!env.vm.is_masking());
    assert!(env.vm.masks().is_empty(), "the next photo has none");

    let leaves: [fn(&mut MainEnv); 3] = [
        |env| {
            env.vm.show_view(WorkspaceView::Grid);
        },
        |env| {
            env.vm.show_view(WorkspaceView::Compare);
        },
        |env| {
            env.vm.switch_layout();
        },
    ];
    for leave in leaves {
        let mut env = masking();
        leave(&mut env);
        settle(&mut env);
        assert!(!env.vm.is_masking());
        assert_ne!(env.vm.workspace_keys(), WorkspaceKeys::Mask);
    }
}

#[test]
fn the_overlay_key_hides_and_shows_the_red_picture() {
    let mut env = masking();
    let frame = overlay_frame(&env).expect("a frame");
    let picture = frame.picture.expect("a picture");
    // 6000 x 4000 in at most 512; full at the top of a gradient, nothing at the bottom.
    assert_eq!((picture.0.width(), picture.0.height()), (512, 341));
    assert_eq!(&picture.0.get_row(0).expect("a row")[..4], &[0, 0, 128, 128]);
    assert_eq!(&picture.0.get_row(340).expect("a row")[..4], &[0, 0, 0, 0]);
    let again = overlay_frame(&env).and_then(|frame| frame.picture).expect("a picture");
    assert_eq!(picture, again, "kept while nothing moved");

    env.vm.apply_workspace_command(ReviewCommand::MASK_OVERLAY);
    settle(&mut env);
    let hidden = overlay_frame(&env).expect("a frame");
    assert_eq!(hidden.picture, None);
    assert!(!hidden.handles.is_empty());
}

pub(crate) fn overlay_snapshot(env: &MainEnv) -> PanelSnapshot {
    let shell = ShellSnapshot {
        photo: PHOTO,
        ..ShellSnapshot::default()
    };
    panels::read(PanelKind::MaskOverlay, &env.vm, &shell)
}

pub(crate) fn overlay_frame(env: &MainEnv) -> Option<mask_overlay::Frame> {
    match overlay_snapshot(env) {
        PanelSnapshot::MaskOverlay(snapshot) => snapshot.frame,
        _ => None,
    }
}

pub(crate) fn overlay_items(snapshot: &PanelSnapshot) -> Vec<SceneItem> {
    let mut builder = PanelBuilder::new(PanelKind::MaskOverlay.owner(), AREA, "en");
    panels::build(snapshot, &mut builder);
    builder.finish(false).items
}

/// A drag of the item `id` from `from` to `to`, and its release.
fn pull(env: &mut MainEnv, snapshot: &PanelSnapshot, id: WidgetId, from: PointD, to: PointD) {
    let item = overlay_items(snapshot)
        .into_iter()
        .find(|item| item.id == id)
        .map(|item| item.rect);
    for outcome in [Outcome::Drag { id, from, at: to }, Outcome::DragEnd { id, at: to }] {
        let action = panels::action(&outcome, item, snapshot).expect("an action");
        panels::apply(&mut env.vm, &action);
    }
    settle(env);
}

fn near(a: i32, b: i32) -> bool {
    (a - b).abs() <= 1
}

fn assert_linear(env: &MainEnv, from: (i32, i32), to: (i32, i32)) {
    let Shape::Linear { from: a, to: b } = env.vm.masks()[0].shape else {
        panic!("a gradient");
    };
    assert!(near(a.x, from.0) && near(a.y, from.1), "{a:?}");
    assert!(near(b.x, to.0) && near(b.y, to.1), "{b:?}");
}

#[test]
fn a_drag_on_the_photo_places_a_new_mask_once_and_a_handle_moves_it() {
    let mut env = masking();
    let before = states(&env);
    let snapshot = overlay_snapshot(&env);
    let items = overlay_items(&snapshot);
    let photo = items[0].rect;
    assert_eq!(
        photo,
        RectD {
            x: AREA.x + PHOTO.x,
            y: AREA.y + PHOTO.y,
            width: PHOTO.width,
            height: PHOTO.height,
        }
    );
    assert!(items.iter().all(|item| matches!(item.kind, ItemKind::DragArea)));
    let at = |x: f64, y: f64| PointD {
        x: photo.x + x * photo.width,
        y: photo.y + y * photo.height,
    };

    pull(&mut env, &snapshot, items[0].id, at(0.25, 0.25), at(0.75, 0.5));
    assert_linear(&env, (25_000, 25_000), (75_000, 50_000));
    assert_eq!(states(&env), before + 1);

    // Placed: the photo takes no more.
    let snapshot = overlay_snapshot(&env);
    let items = overlay_items(&snapshot);
    pull(&mut env, &snapshot, items[0].id, at(0.0, 0.0), at(1.0, 1.0));
    assert_linear(&env, (25_000, 25_000), (75_000, 50_000));

    // The middle handle lies last, above the two ends.
    let middle = items[3].clone();
    let from = PointD {
        x: middle.rect.x + middle.rect.width / 2.0,
        y: middle.rect.y + middle.rect.height / 2.0,
    };
    let to = PointD {
        x: from.x + 0.1 * photo.width,
        y: from.y - 0.1 * photo.height,
    };
    pull(&mut env, &snapshot, middle.id, from, to);
    assert_linear(&env, (35_000, 15_000), (85_000, 40_000));
    assert_eq!(states(&env), before + 2);
}

#[test]
fn a_drag_after_the_undo_of_an_add_leaves_the_older_mask_alone() {
    let mut env = masking();
    add(&mut env, MaskKind::Radial);
    env.vm.edit_undo();
    settle(&mut env);
    assert_takes_no_placing(&mut env);
}

#[test]
fn the_undo_of_a_delete_brings_no_mask_back_to_be_placed() {
    let mut env = masking();
    add(&mut env, MaskKind::Radial);
    let (photo, epoch) = target(&env);
    env.vm.delete_mask(&photo, epoch, 1);
    settle(&mut env);
    add(&mut env, MaskKind::Radial);
    // The add, then the delete: the older mask is back under the index of the added one.
    env.vm.edit_undo();
    settle(&mut env);
    env.vm.edit_undo();
    settle(&mut env);
    assert_eq!(env.vm.masks().len(), 2);
    assert_takes_no_placing(&mut env);
}

fn assert_takes_no_placing(env: &mut MainEnv) {
    assert!(env.vm.mask_frame().is_some());
    assert!(env.vm.mask_tool().is_some_and(|tool| !tool.fresh));
    let before = env.vm.masks();
    let (photo, epoch) = target(env);
    env.vm.drag_mask(
        &photo,
        epoch,
        MaskDrag::Place {
            from: PointD { x: 0.1, y: 0.1 },
            to: PointD { x: 0.9, y: 0.9 },
        },
    );
    settle(env);

    assert_eq!(env.vm.masks(), before);
}

#[test]
fn before_after_in_mid_drag_ends_the_press() {
    let mut env = masking();
    let before = states(&env);
    let snapshot = overlay_snapshot(&env);
    // The photo, then the two ends and the middle.
    let middle = overlay_items(&snapshot)[3].clone();
    let from = PointD {
        x: middle.rect.x + middle.rect.width / 2.0,
        y: middle.rect.y + middle.rect.height / 2.0,
    };
    let drag = |env: &mut MainEnv, by: f64| {
        let at = PointD {
            x: from.x + by,
            y: from.y,
        };
        let outcome = Outcome::Drag {
            id: middle.id,
            from,
            at,
        };
        let action = panels::action(&outcome, Some(middle.rect), &snapshot).expect("an action");
        panels::apply(&mut env.vm, &action);
        // Not `settle`: with a held handle the view model is never idle.
        env.runner.run_all();
        env.pump();
    };
    drag(&mut env, 60.0);
    let moved = env.vm.masks();

    env.vm.toggle_before_after();
    settle(&mut env);
    assert!(env.vm.is_before_shown());
    env.vm.toggle_before_after();
    settle(&mut env);
    assert!(env.vm.mask_frame().is_some());
    drag(&mut env, 120.0);

    assert_eq!(env.vm.masks(), moved);
    assert_eq!(states(&env), before + 1);
}

#[test]
fn an_item_of_an_older_list_does_nothing() {
    let mut env = masking();
    let stale = overlay_snapshot(&env);
    let items = overlay_items(&stale);
    add(&mut env, MaskKind::Radial);
    let before = env.vm.masks();

    // The photo area: a drag that would place the new mask.
    let photo = items[0].rect;
    let at = |share: f64| PointD {
        x: photo.x + share * photo.width,
        y: photo.y + share * photo.height,
    };
    let outcome = Outcome::Drag {
        id: items[0].id,
        from: at(0.1),
        at: at(0.3),
    };
    let action = panels::action(&outcome, Some(photo), &stale).expect("an action");
    panels::apply(&mut env.vm, &action);
    settle(&mut env);

    assert_eq!(env.vm.masks(), before);
}

#[test]
fn a_frame_that_does_not_match_the_recipe_takes_no_drag() {
    let mut env = masking();
    let (photo, epoch) = target(&env);
    env.vm.edit_turn(&photo, epoch, 1);
    // The turned picture is not on screen yet.
    assert!(env.vm.mask_frame().is_none());
    let before = env.vm.masks();
    env.vm.drag_mask(
        &photo,
        epoch,
        MaskDrag::Place {
            from: PointD { x: 0.1, y: 0.1 },
            to: PointD { x: 0.9, y: 0.9 },
        },
    );
    assert_eq!(env.vm.masks(), before);

    settle(&mut env);
    assert!(env.vm.mask_frame().is_some());
}

fn shown(look: &EditLook, size: (i32, i32), shape: &Shape, handle: MaskHandle) -> (f64, f64) {
    let at = handle_position(shape, handle, size).expect("a handle");
    let (width, height) = look.size(size.0, size.1);
    let (x, y) = look.shown_point(at.0, at.1, size.0, size.1);
    ((x + 0.5) / f64::from(width), (y + 0.5) / f64::from(height))
}

#[test]
fn a_dragged_handle_follows_the_pointer_under_turns_crop_and_straighten() {
    let size = (6000, 4000);
    let shape = Shape::Linear {
        from: Point { x: 40_000, y: 40_000 },
        to: Point { x: 60_000, y: 60_000 },
    };
    for turns in 0..4 {
        for straighten in [0, 700] {
            for crop in [
                None,
                Some(CropRecipe {
                    ratio_width: 1,
                    ratio_height: 1,
                    ..CropRecipe::default()
                }),
            ] {
                let look = EditLook::of(&EditRecipe {
                    geometry: Geometry {
                        turns,
                        straighten,
                        ..Geometry::default()
                    },
                    crop,
                    ..EditRecipe::default()
                });
                for handle in [MaskHandle::From, MaskHandle::To, MaskHandle::Middle] {
                    let drag = MaskDrag::Handle(handle, PointD { x: 0.05, y: -0.1 });
                    let next = dragged_shape(&shape, drag, &look, size);
                    let was = shown(&look, size, &shape, handle);
                    let is = shown(&look, size, &next, handle);
                    assert!(
                        (is.0 - was.0 - 0.05).abs() < 1e-3 && (is.1 - was.1 + 0.1).abs() < 1e-3,
                        "{turns} {straighten} {crop:?} {handle:?}: {was:?} {is:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn the_radius_and_turn_handles_change_their_own_value() {
    let size = (6000, 4000);
    let look = EditLook::default();
    let shape = Shape::Radial {
        center: Point { x: 50_000, y: 50_000 },
        rx: 25_000,
        ry: 18_000,
        angle: 0,
        feather: 50,
    };
    let after = |handle, x, y| dragged_shape(&shape, MaskDrag::Handle(handle, PointD { x, y }), &look, size);
    let parts = |shape: Shape| match shape {
        Shape::Radial { rx, ry, angle, .. } => (rx, ry, angle),
        _ => panic!("a radial mask"),
    };

    // 600 px more than 1500, and 400 px more than 1080, of a long side of 6000.
    assert_eq!(parts(after(MaskHandle::Right, 0.1, 0.0)), (35_000, 18_000, 0));
    assert_eq!(parts(after(MaskHandle::Top, 0.0, -0.1)), (25_000, 24_667, 0));
    // The turning handle starts 1560 px above the centre; dragged to 1560 px right of it, a quarter turn.
    assert_eq!(parts(after(MaskHandle::Turn, 0.26, 0.39)), (25_000, 18_000, 9_000));
}

#[test]
fn the_centre_handle_lies_above_the_radius_handles() {
    let env = {
        let mut env = editing();
        add(&mut env, MaskKind::Radial);
        env
    };
    let frame = overlay_frame(&env).expect("a frame");
    let handles: Vec<MaskHandle> = frame.handles.iter().map(|(handle, _)| *handle).collect();
    // A later item is hit first.
    assert_eq!(
        handles,
        [
            MaskHandle::Left,
            MaskHandle::Right,
            MaskHandle::Top,
            MaskHandle::Bottom,
            MaskHandle::Center,
            MaskHandle::Turn,
        ]
    );
    let items = overlay_items(&overlay_snapshot(&env));
    assert_eq!(items.len(), 1 + handles.len());
}

#[test]
fn a_mask_flatter_than_a_grip_is_still_moved_by_its_centre() {
    let mut env = editing();
    add(&mut env, MaskKind::Radial);
    let (photo, epoch) = target(&env);
    env.vm.drag_mask(
        &photo,
        epoch,
        MaskDrag::Place {
            from: PointD { x: 0.5, y: 0.5 },
            to: PointD { x: 0.7, y: 0.5 },
        },
    );
    env.vm.mask_drag_end();
    settle(&mut env);
    let radial = |env: &MainEnv| match env.vm.masks()[0].shape {
        Shape::Radial { center, rx, ry, .. } => (center, rx, ry),
        _ => panic!("a radial mask"),
    };
    let (center, rx, ry) = radial(&env);

    let snapshot = overlay_snapshot(&env);
    let press = PointD {
        x: AREA.x + PHOTO.x + 0.5 * PHOTO.width,
        y: AREA.y + PHOTO.y + 0.5 * PHOTO.height,
    };
    let hit = overlay_items(&snapshot)
        .into_iter()
        .rev()
        .find(|item| {
            (item.rect.x..=item.rect.right()).contains(&press.x)
                && (item.rect.y..=item.rect.bottom()).contains(&press.y)
        })
        .expect("an item under the centre");
    let to = PointD {
        x: press.x + 0.1 * PHOTO.width,
        y: press.y,
    };
    pull(&mut env, &snapshot, hit.id, press, to);

    let (moved, new_rx, new_ry) = radial(&env);
    assert!(near(moved.x, center.x + 10_000) && near(moved.y, center.y), "{moved:?}");
    assert_eq!((new_rx, new_ry), (rx, ry));
}

#[test]
fn the_turn_handle_stays_on_the_photo() {
    let size = (6000, 4000);
    let look = EditLook::default();
    let radial = |y: i32, ry: i32| Shape::Radial {
        center: Point { x: 50_000, y },
        rx: 25_000,
        ry,
        angle: 0,
        feather: 50,
    };
    let turn = |shape: &Shape| handle_on_screen(shape, MaskHandle::Turn, &look, size).expect("a handle");
    let near_share = |at: PointD, x: f64, y: f64| (at.x - x).abs() < 1e-6 && (at.y - y).abs() < 1e-6;

    // 1800 px of radius and 480 px of arm do not fit in the 2000 px above or below: 1320 px up, inside the ring.
    let large = radial(50_000, 30_000);
    assert!(near_share(turn(&large), 0.5, 0.17), "{:?}", turn(&large));
    let by = PointD { x: 0.22, y: 0.33 };
    let turned = dragged_shape(&large, MaskDrag::Handle(MaskHandle::Turn, by), &look, size);
    assert!(matches!(turned, Shape::Radial { angle: 9_000, .. }), "{turned:?}");

    // A centre 200 px under the top edge: the other end of the axis.
    let high = radial(5_000, 18_000);
    assert!(near_share(turn(&high), 0.5, 0.44), "{:?}", turn(&high));
}

#[test]
fn the_panel_adds_selects_and_deletes_masks() {
    let mut env = editing();
    let click = |env: &mut MainEnv, label: &str| {
        let snapshot = panels::read(PanelKind::Masks, &env.vm, &ShellSnapshot::default());
        let mut builder = PanelBuilder::new(PanelKind::Masks.owner(), AREA, "en");
        panels::build(&snapshot, &mut builder);
        let item = builder
            .finish(false)
            .items
            .into_iter()
            .find(|item| {
                matches!(&item.kind, ItemKind::Button { text, .. } | ItemKind::Check { text, .. } if text == label)
            })
            .unwrap_or_else(|| panic!("no item {label}"));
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
    };

    click(&mut env, "Add radial");
    assert!(env.vm.is_masking());
    click(&mut env, "Invert");
    assert!(env.vm.masks()[0].invert);
    click(&mut env, "Done");
    assert!(!env.vm.is_masking());
    click(&mut env, "Radial 1");
    assert!(env.vm.is_masking());
    click(&mut env, "Delete");
    assert!(env.vm.masks().is_empty());
}

#[test]
fn the_mask_texts_are_in_both_languages() {
    for text in [
        WorkspaceText::PanelMasks,
        WorkspaceText::AddLinear,
        WorkspaceText::AddRadial,
        WorkspaceText::MaskOn,
        WorkspaceText::MaskDelete,
        WorkspaceText::MaskInvert,
        WorkspaceText::MaskFeather,
        WorkspaceText::MaskShowOverlay,
        WorkspaceText::MaskDone,
        WorkspaceText::MasksFull,
        WorkspaceText::MaskNoRecycle,
        WorkspaceText::SpotNoRecycle,
        WorkspaceText::MaskNoRating,
        WorkspaceText::LocalEdit,
    ] {
        let (en, vi) = (
            workspace_texts::text_for("en", text),
            workspace_texts::text_for("vi", text),
        );
        assert!(!en.is_empty() && !vi.is_empty() && en != vi, "{text:?}");
    }
    assert_eq!(workspace_texts::mask_name("en", false, 2), "Gradient 2");
    assert_eq!(workspace_texts::mask_name("vi", true, 1), "Vùng tròn 1");
}

#[test]
fn sharpness_noise_and_local_contrast_of_a_mask_go_both_ways_and_are_in_the_panel() {
    let mut env = masking();
    let (photo, epoch) = target(&env);
    for (at, to) in [(9, -999), (10, 999), (11, -30), (12, -40)] {
        env.vm.set_mask_value(&photo, epoch, 0, MaskValue::Tone(at), to, false);
    }
    settle(&mut env);

    let tone = env.vm.masks()[0].tone;
    assert_eq!(
        (tone.sharpness, tone.noise, tone.clarity, tone.texture),
        (-100, 100, -30, -40)
    );
    let snapshot = panels::read(PanelKind::Masks, &env.vm, &ShellSnapshot::default());
    let mut builder = PanelBuilder::new(PanelKind::Masks.owner(), AREA, "en");
    panels::build(&snapshot, &mut builder);
    let items = builder.finish(false).items;
    let has = |label: &str| {
        items
            .iter()
            .any(|item| matches!(&item.kind, ItemKind::Label { text } if text == label))
    };
    for label in [
        "Sharpening -100",
        "Noise reduction 100",
        "Local contrast -30",
        "Surface detail -40",
    ] {
        assert!(has(label), "{label}");
    }
    let lowest = items
        .iter()
        .filter(|item| matches!(&item.kind, ItemKind::Slider { min, .. } if *min == -100.0))
        .count();
    // Every slider but exposure (-200) goes down to -100.
    assert_eq!(lowest, 12);
    // The codes of the slider labels and of the sliders are 16 apart.
    const { assert!(MASK_PARAMS.len() <= 16) };
}

#[test]
fn a_mask_of_the_whole_photo_has_no_handles_and_no_drag_moves_it() {
    assert!(MaskHandle::of(&Shape::All).is_empty());
    let size = (6000, 4000);
    let look = EditLook::default();
    for handle in MaskHandle::ALL {
        assert_eq!(handle_position(&Shape::All, handle, size), None);
        assert_eq!(
            mask_overlay::moved_handle(&Shape::All, handle, (10.0, 20.0), size),
            Shape::All
        );
    }
    let place = MaskDrag::Place {
        from: PointD { x: 0.1, y: 0.2 },
        to: PointD { x: 0.8, y: 0.9 },
    };
    assert_eq!(dragged_shape(&Shape::All, place, &look, size), Shape::All);
}

/// Every label and button of the panel `kind`.
fn panel_texts(env: &MainEnv, kind: PanelKind) -> Vec<String> {
    let snapshot = panels::read(kind, &env.vm, &ShellSnapshot::default());
    let mut builder = PanelBuilder::new(kind.owner(), AREA, "en");
    panels::build(&snapshot, &mut builder);
    let items = builder.finish(false).items;
    items
        .into_iter()
        .filter_map(|item| match item.kind {
            ItemKind::Button { text, .. } | ItemKind::Label { text } => Some(text),
            _ => None,
        })
        .collect()
}

fn click_retouch(env: &mut MainEnv, label: &str) {
    let snapshot = panels::read(PanelKind::Retouch, &env.vm, &ShellSnapshot::default());
    let mut builder = PanelBuilder::new(PanelKind::Retouch.owner(), AREA, "en");
    panels::build(&snapshot, &mut builder);
    let item = builder
        .finish(false)
        .items
        .into_iter()
        .find(|item| matches!(&item.kind, ItemKind::Button { text, .. } if text == label))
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
fn each_portrait_button_adds_a_brush_mask_with_its_values_as_one_step() {
    let none = MaskTone::default();
    let cases = [
        (
            "Soften skin",
            MaskTone {
                texture: -70,
                clarity: -15,
                ..none
            },
            3_000,
        ),
        (
            "Whiten teeth",
            MaskTone {
                saturation: -40,
                exposure: 20,
                ..none
            },
            600,
        ),
        (
            "Brighten eyes",
            MaskTone {
                exposure: 30,
                clarity: 20,
                sharpness: 20,
                ..none
            },
            600,
        ),
        (
            "Red eye",
            MaskTone {
                saturation: -100,
                exposure: -100,
                ..none
            },
            600,
        ),
    ];
    let hint = workspace_texts::text_for("en", WorkspaceText::PortraitHint);
    for (label, tone, radius) in cases {
        let mut env = editing();
        click_retouch(&mut env, label);

        let masks = env.vm.masks();
        assert_eq!(masks.len(), 1, "{label}");
        assert!(matches!(&masks[0].shape, Shape::Brush { strokes } if strokes.is_empty()));
        assert_eq!(masks[0].tone, tone, "{label}");
        assert_eq!(
            env.vm.brush().map(|brush| (brush.radius, brush.softness, brush.flow)),
            Some((radius, 50, 100)),
            "{label}"
        );
        assert_eq!(states(&env), 2, "{label}");
        assert!(panel_texts(&env, PanelKind::Retouch).contains(&hint), "{label}");

        env.vm.edit_undo();
        settle(&mut env);
        assert!(env.vm.masks().is_empty(), "{label}");
        assert!(!panel_texts(&env, PanelKind::Retouch).contains(&hint), "{label}");
    }
}

#[test]
fn a_brush_without_those_values_has_no_pointer_to_the_masks_panel() {
    let mut env = editing();
    add(&mut env, MaskKind::Brush);

    let hint = workspace_texts::text_for("en", WorkspaceText::PortraitHint);
    assert!(!panel_texts(&env, PanelKind::Retouch).contains(&hint));
}

#[test]
fn a_portrait_brush_is_red_only_during_its_stroke() {
    let red = |env: &MainEnv| overlay_frame(env).expect("a frame").picture.is_some();
    let mut env = editing();
    add(&mut env, MaskKind::SoftSkin);
    assert!(!red(&env));

    let (photo, epoch) = target(&env);
    let at = |x: f64| PointD { x, y: 0.5 };
    env.vm.paint_brush(&photo, epoch, at(0.3), &[at(0.4), at(0.6)]);
    assert!(red(&env));
    env.vm.mask_drag_end();
    settle(&mut env);
    assert!(!red(&env), "its effect is to be seen");

    env.vm.apply_workspace_command(ReviewCommand::MASK_OVERLAY);
    assert!(red(&env), "asked for");
    env.vm.apply_workspace_command(ReviewCommand::MASK_OVERLAY);

    add(&mut env, MaskKind::Linear);
    assert!(red(&env), "another mask is red again");

    env.vm.apply_workspace_command(ReviewCommand::MASK_OVERLAY);
    add(&mut env, MaskKind::Linear);
    assert!(!red(&env), "switched off by the user");
}

#[test]
fn a_new_brush_paints_also_when_erase_was_left_on() {
    for kind in [MaskKind::Brush, MaskKind::SoftSkin, MaskKind::Teeth] {
        let mut env = editing();
        add(&mut env, MaskKind::Brush);
        env.vm.toggle_brush_erase();
        assert!(env.vm.brush().is_some_and(|brush| brush.erase));

        add(&mut env, kind);

        assert!(env.vm.brush().is_some_and(|brush| !brush.erase), "{kind:?}");
    }
}

#[test]
fn hidden_rings_of_the_spot_tool_do_not_hide_the_red_of_a_mask() {
    let mut env = editing();
    let (photo, epoch) = target(&env);
    env.vm.toggle_spot_tool(&photo, epoch);
    env.vm.apply_workspace_command(ReviewCommand::MASK_OVERLAY);
    assert_eq!(env.vm.mask_tool().map(|tool| tool.overlay), Some(false));

    add(&mut env, MaskKind::Brush);

    assert_eq!(env.vm.mask_tool().map(|tool| tool.overlay), Some(true));
}

#[test]
fn the_remove_tool_shows_what_is_painted_whatever_was_hidden_before() {
    let mut env = editing();
    let (photo, epoch) = target(&env);
    env.vm.toggle_spot_tool(&photo, epoch);
    env.vm.apply_workspace_command(ReviewCommand::MASK_OVERLAY);
    env.vm.toggle_removal_tool(&photo, epoch);
    assert_eq!(env.vm.mask_tool().map(|tool| tool.overlay), Some(true));
    env.vm.close_masks();

    // A portrait brush hides its red by itself.
    add(&mut env, MaskKind::SoftSkin);
    env.vm.toggle_removal_tool(&photo, epoch);
    assert_eq!(env.vm.mask_tool().map(|tool| tool.overlay), Some(true));
}

#[test]
fn the_portrait_brush_texts_are_in_both_languages() {
    for text in [
        WorkspaceText::SoftSkin,
        WorkspaceText::SoftSkinTip,
        WorkspaceText::WhitenTeeth,
        WorkspaceText::BrightenEyes,
        WorkspaceText::RedEye,
        WorkspaceText::PortraitHint,
    ] {
        let (en, vi) = (
            workspace_texts::text_for("en", text),
            workspace_texts::text_for("vi", text),
        );
        assert!(!en.is_empty() && !vi.is_empty() && en != vi, "{text:?}");
    }
}
