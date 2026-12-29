//! The guided upright tool of the workspace Develop: lines drawn on the photo, "Done", its keys and what closes it.
//! Rust-only, no C# counterpart. Fake edit source, renderer and exporter; the save delay is a job the test runs.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer, photo_changed};
use pr_app::coordinators::export::{ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter};
use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::{KeyModifiers, PointD, RectD};
use pr_app::input::review_command::{ReviewCommand, ReviewCommandType};
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys, WorkspaceKeys};
use pr_app::localization::upright_texts::{self, UprightText};
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::menus::edit::EditAction;
use pr_app::viewmodels::edit::{EditParam, LookField};
use pr_app::viewmodels::main::{MaskKind, WorkspaceStore};
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::WorkspaceModule;
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SceneItem};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::settings::shortcuts::{ReviewAction, ShortcutMappings};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::render::LookError;
use pr_imaging::develop::upright::{GuideError, GuideLine};
use pr_imaging::develop::{Geometry, Perspective, RenderScale};

use crate::support::main_env::MainEnv;
use crate::support::preview_fakes::lock;

/// The size of the fake photo, and its place on screen.
const WIDTH: i32 = 6000;
const HEIGHT: i32 = 4000;
const PHOTO: RectD = RectD {
    x: 0.0,
    y: 0.0,
    width: 600.0,
    height: 400.0,
};

/// A line by its ends as fractions of the photo on screen.
type Share = ((f64, f64), (f64, f64));

/// Two lines that no tilt within the sliders straightens: both lean by 25 degrees.
const LEANING: [Share; 2] = [((0.25, 0.125), (0.4832, 0.875)), ((0.5833, 0.125), (0.8165, 0.875))];
const LEFT: Share = ((0.2, 0.15), (0.2, 0.85));
const RIGHT: Share = ((0.8, 0.15), (0.8, 0.85));

/// The edits in memory, by file name, every save, and whether the next save finds another picture.
#[derive(Default)]
struct FakeStore {
    recipes: Mutex<HashMap<String, EditRecipe>>,
    saves: Mutex<Vec<EditRecipe>>,
    changed: AtomicBool,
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
        if self.changed.swap(false, Ordering::SeqCst) {
            return Err(photo_changed());
        }
        lock(&self.saves).push(handle.recipe.clone());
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

#[derive(Default)]
struct FakeExporter {
    requests: Mutex<Vec<ExportRequest>>,
}

impl JpegExporter for FakeExporter {
    fn export(
        &self,
        request: &ExportRequest,
        _cancel: &CancelToken,
        _stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        lock(&self.requests).push(request.clone());
        Ok(Exported {
            path: PathBuf::from("Export").join("a.jpg"),
            width: 10,
            height: 10,
            bytes: 1,
            preview_only: false,
            levels16: None,
            notes: Vec::new(),
        })
    }
}

fn settle(env: &mut MainEnv) {
    env.settle();
    env.settle_until("the edit renders", |env| {
        !env.vm.presenter().is_developing() && env.vm.is_idle()
    });
}

/// Develop open on the first of two photos in the workspace layout; `recipe` is stored for it.
fn editing_with(recipe: EditRecipe) -> (MainEnv, Arc<FakeStore>) {
    let mut env = MainEnv::new();
    let store = Arc::new(FakeStore::default());
    lock(&store.recipes).insert("a.jpg".to_owned(), recipe);
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.clone()))))
    });
    env.vm.set_develop(Arc::clone(&store) as Arc<dyn EditSource>, renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    let (folder, _) = env.images("album", &["a.jpg", "b.jpg"]);
    env.open(&folder);
    env.vm.show_module(WorkspaceModule::Develop);
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    (env, store)
}

fn target(env: &MainEnv) -> (String, i64) {
    let photo = env.vm.edit_photo().expect("edit mode").to_owned();
    (photo, env.vm.workspace_revisions().folder)
}

fn toggle(env: &mut MainEnv) {
    let (photo, epoch) = target(env);
    env.vm.toggle_guided_upright(&photo, epoch);
    settle(env);
}

fn guiding_with(recipe: EditRecipe) -> (MainEnv, Arc<FakeStore>) {
    let (mut env, store) = editing_with(recipe);
    toggle(&mut env);
    assert!(env.vm.is_guiding());
    (env, store)
}

fn guiding() -> (MainEnv, Arc<FakeStore>) {
    guiding_with(EditRecipe::default())
}

fn point((x, y): (f64, f64)) -> PointD {
    PointD { x, y }
}

/// Draws `line` as one press, drag and release.
fn draw(env: &mut MainEnv, line: Share) {
    let (photo, epoch) = target(env);
    env.vm.guide_drag(&photo, epoch, None, point(line.0), point(line.1));
    env.vm.guide_drag_end();
    settle(env);
}

fn lines(env: &MainEnv) -> Vec<GuideLine> {
    env.vm.guide_lines((WIDTH, HEIGHT))
}

fn recipe(env: &MainEnv) -> EditRecipe {
    env.vm.edit_recipe().expect("a recipe")
}

fn states(env: &MainEnv) -> usize {
    env.vm.edit_history().map_or(0, |(states, _)| states.len())
}

fn line_text(text: UprightText) -> String {
    upright_texts::text_for("en", text)
}

fn finish(env: &mut MainEnv) {
    env.vm.finish_guided_upright();
    settle(env);
}

fn tilted() -> EditRecipe {
    let mut recipe = EditRecipe::default();
    recipe.geometry.straighten = 200;
    recipe.geometry.perspective = Perspective {
        vertical: 500,
        scale: 20,
        offset_x: 5,
        ..Perspective::default()
    };
    recipe
}

/// Two uprights of a picture made with a vertical tilt of 12 degrees and an angle of 3, as fractions of the photo.
fn keystoned() -> [Share; 2] {
    let truth = EditLook {
        geometry: Geometry {
            straighten: 300,
            perspective: Perspective {
                vertical: 1200,
                ..Perspective::default()
            },
            ..Geometry::default()
        },
        ..EditLook::default()
    };
    let (width, height) = truth.size(WIDTH, HEIGHT);
    let at = |x: f64, y: f64| {
        let (x, y) = truth.source_point(x * f64::from(width - 1), y * f64::from(height - 1), WIDTH, HEIGHT);
        ((x + 0.5) / f64::from(WIDTH), (y + 0.5) / f64::from(HEIGHT))
    };
    [(at(0.2, 0.15), at(0.2, 0.85)), (at(0.8, 0.15), at(0.8, 0.85))]
}

/// The look on screen has no perspective, no angle and no crop.
fn shows_uncorrected(env: &MainEnv) -> bool {
    env.vm.presenter().display_look().is_some_and(|look| {
        look.geometry.perspective == Perspective::default() && look.geometry.straighten == 0 && look.crop.is_none()
    })
}

#[test]
fn two_lines_and_done_write_one_step_and_undo_restores() {
    let (mut env, store) = guiding_with(tilted());
    assert_eq!(env.vm.status_text(), line_text(UprightText::Hint));
    for line in keystoned() {
        draw(&mut env, line);
    }
    assert_eq!(env.vm.status_text(), line_text(UprightText::Count(2)));
    assert_eq!(recipe(&env), tilted(), "nothing before Done");
    assert!(lock(&store.saves).is_empty());

    finish(&mut env);

    assert!(!env.vm.is_guiding());
    assert!(env.vm.presenter().display_look().is_none());
    let done = recipe(&env);
    let values = done.geometry.perspective;
    assert!((i32::from(values.vertical) - 1200).abs() <= 50, "{values:?}");
    assert!(i32::from(values.horizontal).abs() <= 100, "{values:?}");
    assert!((done.geometry.straighten - 300).abs() <= 20, "{done:?}");
    assert_eq!((values.scale, values.offset_x, values.aspect), (20, 5, 0));
    assert_eq!(states(&env), 2);
    assert_eq!(lock(&store.saves).last(), Some(&done));

    env.vm.edit_undo();
    settle(&mut env);
    assert_eq!(recipe(&env), tilted());
}

#[test]
fn escape_and_the_button_close_without_a_change() {
    let (mut env, store) = guiding_with(tilted());
    for line in keystoned() {
        draw(&mut env, line);
    }

    env.vm.apply_workspace_command(ReviewCommand::WORKSPACE_ESCAPE);
    settle(&mut env);

    assert!(!env.vm.is_guiding() && env.vm.is_edit_mode());
    assert_eq!(recipe(&env), tilted());
    assert_eq!(states(&env), 0);
    assert!(lock(&store.saves).is_empty());
    assert!(env.vm.presenter().display_look().is_none());

    toggle(&mut env);
    assert_eq!(lines(&env).len(), 2, "the lines stay for the session");
    toggle(&mut env);
    assert!(!env.vm.is_guiding());
}

#[test]
fn an_error_keeps_the_tool_and_done_without_a_line_closes_it() {
    let (mut env, store) = guiding();
    draw(&mut env, LEFT);
    finish(&mut env);
    assert!(env.vm.is_guiding());
    assert_eq!(env.vm.status_text(), line_text(UprightText::Error(GuideError::TooFew)));

    env.vm.remove_last_guide();
    for line in LEANING {
        draw(&mut env, line);
    }
    let refused = line_text(UprightText::Error(GuideError::OutOfRange));
    assert_eq!(env.vm.status_text(), refused);
    finish(&mut env);
    assert!(env.vm.is_guiding());
    assert_eq!(env.vm.status_text(), refused);
    assert_eq!(states(&env), 0);
    assert!(lock(&store.saves).is_empty());

    let (photo, epoch) = target(&env);
    env.vm.clear_guides(&photo, epoch);
    finish(&mut env);
    assert!(!env.vm.is_guiding());
    assert_eq!(recipe(&env), EditRecipe::default());
}

#[test]
fn a_change_under_the_lines_keeps_the_photo_uncorrected_and_the_lines_in_place() {
    let (mut env, store) = guiding_with(tilted());
    draw(&mut env, LEFT);
    let kept = lines(&env);
    assert!(shows_uncorrected(&env));
    let check = |env: &MainEnv, what: &str| {
        assert!(env.vm.is_guiding(), "{what}");
        assert!(shows_uncorrected(env), "{what}");
        assert!(!env.vm.is_before_shown(), "{what}");
        assert!(env.vm.guide_frame().is_some(), "{what}");
        assert_eq!(lines(env), kept, "{what}");
    };

    let (photo, epoch) = target(&env);
    env.vm.edit_drag(&photo, epoch, EditParam::Exposure, 40);
    env.vm.edit_drag_end();
    settle(&mut env);
    check(&env, "a slider");

    env.vm.look_set(&photo, epoch, LookField::PerspVertical, 900);
    settle(&mut env);
    check(&env, "a perspective slider");

    env.vm.edit_turn(&photo, epoch, 1);
    settle(&mut env);
    check(&env, "a turn");

    env.vm.edit_undo();
    settle(&mut env);
    check(&env, "an undo");

    env.vm.apply_edit_action(&photo, epoch, &EditAction::Copy);
    env.vm.edit_reset_all(&photo, epoch);
    env.vm.apply_edit_action(&photo, epoch, &EditAction::Paste);
    settle(&mut env);
    check(&env, "a paste");

    // The save finds another picture at the path: the recipe is read anew.
    store.changed.store(true, Ordering::SeqCst);
    env.vm.edit_drag(&photo, epoch, EditParam::Exposure, -40);
    env.vm.edit_drag_end();
    settle(&mut env);
    assert!(!store.changed.load(Ordering::SeqCst), "the save ran");
    check(&env, "a reread");
}

/// A tool by name, how it is opened and whether it is open.
type Other = (&'static str, fn(&mut MainEnv), fn(&MainEnv) -> bool);

#[test]
fn the_tool_and_the_other_tools_close_each_other() {
    let others: [Other; 4] = [
        (
            "crop",
            |env| {
                env.vm.toggle_crop();
            },
            |env| env.vm.is_cropping(),
        ),
        (
            "masks",
            |env| {
                let (photo, epoch) = target(env);
                env.vm.add_mask(&photo, epoch, MaskKind::Linear);
            },
            |env| env.vm.is_masking(),
        ),
        (
            "picker",
            |env| {
                let (photo, epoch) = target(env);
                env.vm.toggle_neutral_pick(&photo, epoch);
            },
            |env| env.vm.is_picking_neutral(),
        ),
        (
            "before",
            |env| {
                env.vm.set_before_after(true);
            },
            |env| env.vm.is_before_shown(),
        ),
    ];
    for (name, open, is_open) in others {
        let (mut env, _) = guiding();
        open(&mut env);
        settle(&mut env);
        assert!(is_open(&env), "{name}");
        assert!(!env.vm.is_guiding(), "{name}");
        assert_ne!(env.vm.workspace_keys(), WorkspaceKeys::Upright, "{name}");

        toggle(&mut env);
        assert!(env.vm.is_guiding(), "{name}");
        assert!(!is_open(&env), "{name}");
        assert_eq!(env.vm.workspace_keys(), WorkspaceKeys::Upright, "{name}");
    }

    let (mut env, _) = guiding();
    env.vm.switch_layout();
    settle(&mut env);
    assert!(!env.vm.is_guiding(), "Classic");
}

#[test]
fn another_photo_drops_the_lines() {
    let (mut env, _) = guiding();
    draw(&mut env, LEFT);
    env.vm.next();
    settle(&mut env);
    assert!(!env.vm.is_guiding());

    toggle(&mut env);
    assert!(lines(&env).is_empty());
}

fn state() -> RouteState {
    RouteState {
        workspace: WorkspaceKeys::Upright,
        rating_enabled: true,
        collections_enabled: true,
        survey: SurveyKeys::Closed,
        is_edit_mode: true,
        ..RouteState::new(false, true)
    }
}

fn router_with(shortcuts: &ShortcutMappings) -> ShortcutRouter {
    ShortcutRouter::from_settings(shortcuts, &ReviewAction::defaults(&|n| format!("Action {n}"), "Backup"))
}

#[test]
fn the_keys_of_the_tool_never_delete_or_rate_a_photo() {
    let router = router_with(&ShortcutMappings::default());
    let press = |router: &ShortcutRouter, key, modifiers| router.try_resolve(key, KeyId::NONE, modifiers, state());
    for (key, modifiers, expected) in [
        (KeyId::DELETE, KeyModifiers::NONE, Some(ReviewCommand::GUIDE_DELETE)),
        (KeyId::BACK, KeyModifiers::NONE, Some(ReviewCommand::GUIDE_DELETE)),
        (KeyId::BACK, KeyModifiers::SHIFT, None),
        (KeyId::ENTER, KeyModifiers::NONE, Some(ReviewCommand::GUIDE_DONE)),
        (KeyId::ESCAPE, KeyModifiers::NONE, Some(ReviewCommand::WORKSPACE_ESCAPE)),
        (KeyId::X, KeyModifiers::NONE, Some(ReviewCommand::GUIDE_NO_RATING)),
        (KeyId::D5, KeyModifiers::SHIFT, Some(ReviewCommand::GUIDE_NO_RATING)),
        (KeyId::Z, KeyModifiers::CONTROL, Some(ReviewCommand::EDIT_UNDO)),
        (KeyId::K, KeyModifiers::CONTROL, None),
    ] {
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
    let rebound = router_with(&ShortcutMappings {
        send_to_recycle_bin: "B".to_owned(),
        ..ShortcutMappings::default()
    });
    assert_eq!(
        press(&rebound, KeyId::B, KeyModifiers::NONE),
        Some(ReviewCommand::GUIDE_DELETE)
    );
}

#[test]
fn delete_removes_the_last_line_and_enter_is_done() {
    let (mut env, _) = guiding();
    for line in [LEFT, RIGHT] {
        draw(&mut env, line);
    }
    let first = lines(&env)[0];

    env.vm.apply_workspace_command(ReviewCommand::GUIDE_DELETE);
    settle(&mut env);
    assert_eq!(lines(&env), [first]);
    env.vm.apply_workspace_command(ReviewCommand::GUIDE_NO_RATING);
    settle(&mut env);
    assert_eq!(
        env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::MaskNoRating)
    );
    for _ in 0..2 {
        env.vm.apply_workspace_command(ReviewCommand::GUIDE_DELETE);
    }
    settle(&mut env);
    assert!(lines(&env).is_empty());
    assert!(env.bin.recycled().is_empty());
    assert_eq!(env.vm.edit_photo().map(MainEnv::leaf).as_deref(), Some("a.jpg"));

    env.vm.apply_workspace_command(ReviewCommand::GUIDE_DONE);
    settle(&mut env);
    assert!(!env.vm.is_guiding());
}

fn read(env: &MainEnv, kind: PanelKind) -> PanelSnapshot {
    let shell = ShellSnapshot {
        photo: PHOTO,
        ..ShellSnapshot::default()
    };
    panels::read(kind, &env.vm, &shell)
}

fn items(kind: PanelKind, snapshot: &PanelSnapshot, language: &str) -> Vec<SceneItem> {
    let mut builder = PanelBuilder::new(kind.owner(), PHOTO, language);
    panels::build(snapshot, &mut builder);
    builder.finish(false).items
}

fn send(env: &mut MainEnv, snapshot: &PanelSnapshot, outcome: Outcome, rect: RectD) -> bool {
    let Some(action) = panels::action(&outcome, Some(rect), snapshot) else {
        return false;
    };
    panels::apply(&mut env.vm, &action);
    settle(env);
    true
}

/// A press at `from` that moves to `to` (viewport DIP) and is released.
fn pointer(env: &mut MainEnv, from: (f64, f64), to: (f64, f64)) {
    let shown = read(env, PanelKind::UprightGuides);
    let item = items(PanelKind::UprightGuides, &shown, "en").remove(0);
    let drag = Outcome::Drag {
        id: item.id,
        from: point(from),
        at: point(to),
    };
    send(env, &shown, drag, item.rect);
    let shown = read(env, PanelKind::UprightGuides);
    let end = Outcome::DragEnd {
        id: item.id,
        at: point(to),
    };
    send(env, &shown, end, item.rect);
}

fn near(a: (f64, f64), b: (f64, f64)) -> bool {
    (a.0 - b.0).abs() < 2.0 && (a.1 - b.1).abs() < 2.0
}

#[test]
fn a_press_draws_a_line_or_moves_an_end_and_keeps_at_most_four() {
    let (mut env, _) = guiding();
    pointer(&mut env, (120.0, 60.0), (120.0, 340.0));
    let drawn = lines(&env);
    assert_eq!(drawn.len(), 1);
    // Ten pixels of the photo to one DIP.
    assert!(near(drawn[0].from, (1199.5, 599.5)), "{drawn:?}");
    assert!(near(drawn[0].to, (1199.5, 3399.5)), "{drawn:?}");

    // Within 12 DIP of the second end.
    pointer(&mut env, (125.0, 335.0), (150.0, 340.0));
    let moved = lines(&env);
    assert_eq!(moved.len(), 1);
    assert_eq!(moved[0].from, drawn[0].from);
    assert!(near(moved[0].to, (1499.5, 3399.5)), "{moved:?}");

    // 20 DIP is less than 5 % of the long side.
    pointer(&mut env, (300.0, 100.0), (300.0, 120.0));
    assert_eq!(lines(&env).len(), 1);

    for x in [250.0, 350.0, 450.0, 550.0] {
        pointer(&mut env, (x, 60.0), (x, 340.0));
    }
    assert_eq!(lines(&env).len(), 4);
    let PanelSnapshot::UprightGuides(snapshot) = read(&env, PanelKind::UprightGuides) else {
        panic!("the guides");
    };
    assert_eq!(snapshot.frame.expect("a frame").lines.len(), 4);
}

#[test]
fn a_release_without_a_frame_after_a_turn_still_ends_the_drag() {
    let (mut env, _) = guiding();
    let shown = read(&env, PanelKind::UprightGuides);
    let item = items(PanelKind::UprightGuides, &shown, "en").remove(0);
    let drag = Outcome::Drag {
        id: item.id,
        from: PointD { x: 120.0, y: 60.0 },
        at: PointD { x: 120.0, y: 340.0 },
    };
    assert!(send(&mut env, &shown, drag, item.rect));
    let (photo, epoch) = target(&env);
    env.vm.edit_turn(&photo, epoch, 1);
    settle(&mut env);

    // No place for the photo: no frame, as while the turned picture is not there yet.
    let shown = panels::read(PanelKind::UprightGuides, &env.vm, &ShellSnapshot::default());
    assert!(matches!(&shown, PanelSnapshot::UprightGuides(snapshot) if snapshot.frame.is_none()));
    let end = Outcome::DragEnd {
        id: item.id,
        at: PointD { x: 120.0, y: 340.0 },
    };
    assert!(send(&mut env, &shown, end, item.rect));

    pointer(&mut env, (300.0, 60.0), (300.0, 340.0));
    assert_eq!(lines(&env).len(), 2);
}

#[test]
fn a_short_line_still_held_is_dropped_when_the_tool_closes() {
    let (mut env, _) = guiding();
    let (photo, epoch) = target(&env);
    // 2 % of the height.
    env.vm
        .guide_drag(&photo, epoch, None, point((0.5, 0.5)), point((0.5, 0.52)));
    assert_eq!(lines(&env).len(), 1);

    toggle(&mut env);
    toggle(&mut env);

    assert!(lines(&env).is_empty());
}

#[test]
fn a_press_on_a_picture_of_before_a_removed_line_does_nothing() {
    let (mut env, _) = guiding();
    draw(&mut env, LEFT);
    let shown = read(&env, PanelKind::UprightGuides);
    let item = items(PanelKind::UprightGuides, &shown, "en").remove(0);
    env.vm.remove_last_guide();
    settle(&mut env);

    let drag = Outcome::Drag {
        id: item.id,
        from: PointD { x: 300.0, y: 60.0 },
        at: PointD { x: 300.0, y: 340.0 },
    };
    send(&mut env, &shown, drag, item.rect);

    assert!(lines(&env).is_empty());
    let (photo, epoch) = target(&env);
    env.vm
        .guide_drag("other.jpg", epoch, None, point(LEFT.0), point(LEFT.1));
    env.vm.guide_drag(&photo, epoch + 1, None, point(LEFT.0), point(LEFT.1));
    assert!(lines(&env).is_empty());
}

#[test]
fn lines_lie_on_their_place_of_a_turned_and_of_a_lens_corrected_photo() {
    let mut turned = EditRecipe::default();
    turned.geometry.turns = 1;
    let mut corrected = EditRecipe::default();
    corrected.lens.distortion = -40;
    for start in [turned, corrected] {
        let (mut env, _) = guiding_with(start.clone());
        draw(&mut env, LEFT);

        let look = EditLook::of(&start);
        let (width, height) = look.size(WIDTH, HEIGHT);
        let (x, y) = look.source_point(
            LEFT.0.0 * f64::from(width) - 0.5,
            LEFT.0.1 * f64::from(height) - 0.5,
            WIDTH,
            HEIGHT,
        );
        assert!(near(lines(&env)[0].from, (x, y)), "{start:?}");
        let PanelSnapshot::UprightGuides(snapshot) = read(&env, PanelKind::UprightGuides) else {
            panic!("the guides");
        };
        let (from, _) = snapshot.frame.expect("a frame").lines[0];
        assert!(
            (from.x - LEFT.0.0).abs() < 0.001 && (from.y - LEFT.0.1).abs() < 0.001,
            "{from:?}"
        );
    }
}

#[test]
fn the_buttons_of_the_panel_open_clear_and_finish() {
    let (mut env, _) = editing_with(EditRecipe::default());
    let buttons = |env: &MainEnv, language: &str| -> Vec<(SceneItem, String, bool)> {
        items(PanelKind::Perspective, &read(env, PanelKind::Perspective), language)
            .into_iter()
            .filter_map(|item| match item.kind.clone() {
                ItemKind::Button { text, active } => Some((item, text, active)),
                _ => None,
            })
            .collect()
    };
    let click = |env: &mut MainEnv, label: &str| {
        let (item, ..) = buttons(env, "en")
            .into_iter()
            .find(|(_, text, _)| text == label)
            .expect("a button");
        let shown = read(env, PanelKind::Perspective);
        let outcome = Outcome::Click {
            id: item.id,
            at: PointD { x: 0.0, y: 0.0 },
            ctrl: false,
            shift: false,
        };
        assert!(send(env, &shown, outcome, item.rect), "{label}");
    };
    let names = |env: &MainEnv, language: &str| -> Vec<(String, bool)> {
        buttons(env, language)
            .into_iter()
            .map(|(_, text, active)| (text, active))
            .collect()
    };
    let automatic = |texts: [&str; 3]| texts.map(|text| (text.to_owned(), false));
    assert_eq!(
        names(&env, "en"),
        [
            automatic(["Auto level", "Auto vertical", "Auto full"]).as_slice(),
            &[("Guided upright".to_owned(), false)],
        ]
        .concat()
    );

    click(&mut env, "Guided upright");
    assert!(env.vm.is_guiding());
    assert_eq!(
        names(&env, "vi"),
        [
            automatic(["Tự cân ngang", "Tự dựng đứng", "Tự chỉnh cả hai"]).as_slice(),
            &[
                ("Kẻ đường dẫn".to_owned(), true),
                ("Xong".to_owned(), false),
                ("Xóa đường".to_owned(), false),
            ],
        ]
        .concat()
    );
    draw(&mut env, LEFT);
    click(&mut env, "Clear lines");
    assert!(lines(&env).is_empty());
    click(&mut env, "Done");
    assert!(!env.vm.is_guiding());
}

#[test]
fn an_export_while_the_tool_is_open_has_the_recipe() {
    let (mut env, _) = guiding_with(tilted());
    let exporter = Arc::new(FakeExporter::default());
    env.vm.set_exporter(exporter.clone());
    draw(&mut env, LEFT);

    env.vm.export_current();
    settle(&mut env);

    let edits: Vec<EditLook> = lock(&exporter.requests)
        .iter()
        .map(|request| request.edit.clone())
        .collect();
    assert_eq!(edits, [EditLook::of(&tilted())]);
}
