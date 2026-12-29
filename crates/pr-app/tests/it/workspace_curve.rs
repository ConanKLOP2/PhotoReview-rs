//! The Tone curve panel of Develop with points drawn by the mouse. Rust-only, no C# counterpart. Fake edit source and
//! renderer; the save delay is a job the test runs.

use crate::support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::develop::{EditAnswer, EditHandle, EditLook, EditSource, ToneRenderer};
use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::{KeyModifiers, PointD, PointerButton, RectD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::input::shortcut_router::ShortcutRouter;
use pr_app::localization::curve_texts::{self, CurveText};
use pr_app::viewmodels::edit::{CurveChannel, CurvePoint, EditParam};
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::{Outcome, PointerEvent, PointerMachine};
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot, curve};
use pr_app::workspace::scene::{ItemKind, Scene, SceneItem};
use pr_core::edit::recipe::{Curves, DevelopTone, EditRecipe, PointCurve};
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::lut::curve_points;
use pr_imaging::develop::render::LookError;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

const DELAY: &str = "PhotoReviewRs.EditDelay";
const ENDS: [CurvePoint; 2] = [(0, 0), (10_000, 10_000)];
/// The older curve with 40 at 25 %, as points.
const OLDER: [CurvePoint; 5] = [(0, 0), (2500, 2980), (5000, 5000), (7500, 7500), (10_000, 10_000)];

/// Every photo starts with `recipe`; the recipes of the saves, in order.
#[derive(Default)]
struct FakeStore {
    recipe: EditRecipe,
    saves: Mutex<Vec<EditRecipe>>,
}

impl EditSource for FakeStore {
    fn lookup(&self, _photo: &str) -> EditAnswer {
        EditAnswer::Unchanged
    }

    fn reset(&self) {}

    fn open(&self, _photo: &str) -> Result<EditHandle, String> {
        Ok(EditHandle {
            recipe: self.recipe.clone(),
            fingerprint: Fingerprint {
                hash: [0; 32],
                length: 1,
            },
        })
    }

    fn save(&self, _photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        lock(&self.saves).push(handle.recipe.clone());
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

/// Edit mode on the first of two photos in `layout`, its recipe read.
fn editing_in(layout: LayoutChoice, recipe: EditRecipe) -> (MainEnv, Arc<FakeStore>) {
    let mut env = MainEnv::new();
    let store = Arc::new(FakeStore {
        recipe,
        saves: Mutex::default(),
    });
    let renderer: ToneRenderer = Arc::new(|_: &PlatformImage, look: &EditLook, _: RenderScale, _: &CancelToken| {
        Ok::<_, LookError>(Some(PlatformImage::Opaque(Arc::new(look.tone))))
    });
    env.vm.set_develop(Arc::clone(&store) as Arc<dyn EditSource>, renderer);
    env.vm
        .set_edit_delay(Arc::new(|_: Duration, cancel: &CancelToken| !cancel.is_canceled()));
    env.vm.set_workspace_store(
        Arc::new(NoWorkspaceFile),
        WorkspaceSettings {
            layout,
            ..WorkspaceSettings::default()
        },
    );
    let (folder, _) = env.images("album", &["a.jpg", "b.jpg"]);
    env.open(&folder);
    env.vm.toggle_edit_mode();
    settle(&mut env);
    assert!(env.vm.edit_recipe().is_some());
    (env, store)
}

fn editing(recipe: EditRecipe) -> (MainEnv, Arc<FakeStore>) {
    editing_in(LayoutChoice::Workspace, recipe)
}

fn curve_of(points: &[CurvePoint]) -> PointCurve {
    PointCurve(points.to_vec())
}

fn recipe_with(curve: [i32; 3], curves: Curves) -> EditRecipe {
    EditRecipe {
        develop: DevelopTone {
            curve,
            curves: (curves != Curves::default()).then(|| Arc::new(curves)),
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    }
}

fn older() -> EditRecipe {
    recipe_with([40, 0, 0], Curves::default())
}

fn all_channels(points: &[CurvePoint]) -> EditRecipe {
    recipe_with(
        [0; 3],
        Curves {
            all: curve_of(points),
            ..Curves::default()
        },
    )
}

fn recipe(env: &MainEnv) -> EditRecipe {
    env.vm.edit_recipe().expect("a recipe")
}

fn stored(env: &MainEnv) -> Curves {
    recipe(env).develop.curves.as_deref().cloned().unwrap_or_default()
}

/// The number of history states and the current one; `None` without a step.
fn steps(env: &MainEnv) -> Option<(usize, usize)> {
    env.vm.edit_history().map(|(states, at)| (states.len(), at))
}

fn snapshot(env: &MainEnv) -> PanelSnapshot {
    panels::read(PanelKind::Curve, &env.vm, &ShellSnapshot::default())
}

fn state(env: &MainEnv) -> curve::Snapshot {
    match snapshot(env) {
        PanelSnapshot::Curve(snapshot) => snapshot,
        other => panic!("not the curve panel: {other:?}"),
    }
}

fn items(snapshot: &PanelSnapshot, language: &str) -> Vec<SceneItem> {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 250.0,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(PanelKind::Curve.owner(), area, language);
    panels::build(snapshot, &mut builder);
    builder.finish(false).items
}

fn graph(snapshot: &PanelSnapshot) -> SceneItem {
    items(snapshot, "en")
        .into_iter()
        .find(|item| matches!(item.kind, ItemKind::CurveEditor { .. }))
        .expect("the graph")
}

fn samples(env: &MainEnv) -> [f32; 256] {
    *state(env).samples.expect("samples")
}

fn texts(env: &MainEnv, language: &str) -> Vec<String> {
    items(&snapshot(env), language)
        .into_iter()
        .filter_map(|item| match item.kind {
            ItemKind::Button { text, .. } | ItemKind::Label { text } => Some(text),
            _ => None,
        })
        .collect()
}

/// The place of the point `(input, output)` on the graph `item`.
fn place(item: &SceneItem, (input, output): CurvePoint) -> PointD {
    let plot = curve::plot(item.rect);
    PointD {
        x: plot.x + f64::from(input) / 10_000.0 * plot.width,
        y: plot.y + (1.0 - f64::from(output) / 10_000.0) * plot.height,
    }
}

fn send(env: &mut MainEnv, snapshot: &PanelSnapshot, outcome: Outcome, rect: RectD) -> bool {
    let Some(action) = panels::action(&outcome, Some(rect), snapshot) else {
        return false;
    };
    panels::apply(&mut env.vm, &action);
    true
}

fn click(env: &mut MainEnv, point: CurvePoint) {
    let shown = snapshot(env);
    let item = graph(&shown);
    let outcome = Outcome::Click {
        id: item.id,
        at: place(&item, point),
        ctrl: false,
        shift: false,
    };
    assert!(send(env, &shown, outcome, item.rect));
}

fn right_click(env: &mut MainEnv, point: CurvePoint) {
    let shown = snapshot(env);
    let item = graph(&shown);
    let outcome = Outcome::Context {
        id: item.id,
        at: place(&item, point),
    };
    assert!(send(env, &shown, outcome, item.rect));
}

/// One move of the press at `from`, over the graph of `shown`.
fn drag(env: &mut MainEnv, shown: &PanelSnapshot, from: CurvePoint, to: CurvePoint) {
    let item = graph(shown);
    let outcome = Outcome::Drag {
        id: item.id,
        from: place(&item, from),
        at: place(&item, to),
    };
    assert!(send(env, shown, outcome, item.rect));
}

fn release(env: &mut MainEnv, shown: &PanelSnapshot, at: CurvePoint) {
    let item = graph(shown);
    let outcome = Outcome::DragEnd {
        id: item.id,
        at: place(&item, at),
    };
    assert!(send(env, shown, outcome, item.rect));
}

/// Clicks the button whose text starts with `name`.
fn press(env: &mut MainEnv, name: &str) {
    let shown = snapshot(env);
    let item = items(&shown, "en")
        .into_iter()
        .find(|item| matches!(&item.kind, ItemKind::Button { text, .. } if text.starts_with(name)))
        .expect("the button");
    let outcome = Outcome::Click {
        id: item.id,
        at: PointD {
            x: item.rect.x + 1.0,
            y: item.rect.y + 1.0,
        },
        ctrl: false,
        shift: false,
    };
    assert!(send(env, &shown, outcome, item.rect));
}

#[test]
fn a_click_adds_a_point_and_selects_it_as_one_step() {
    let (mut env, _) = editing(EditRecipe::default());
    assert_eq!(state(&env).points, ENDS);

    click(&mut env, (2500, 7500));

    assert_eq!(recipe(&env), all_channels(&[(0, 0), (2500, 7500), (10_000, 10_000)]));
    assert_eq!(state(&env).selected, Some(1));
    assert_eq!(steps(&env), Some((2, 1)));
    assert!(texts(&env, "en").contains(&"Input 64  Output 191".to_owned()));
    assert!(texts(&env, "vi").contains(&"Vào 64  Ra 191".to_owned()));

    // Selecting another point changes nothing.
    click(&mut env, (0, 0));
    assert_eq!(state(&env).selected, Some(0));
    assert_eq!(steps(&env), Some((2, 1)));
    assert!(!texts(&env, "en").contains(&"Delete point".to_owned()), "an end stays");
}

#[test]
fn a_point_over_the_limit_or_above_another_input_is_refused() {
    let (mut env, _) = editing(EditRecipe::default());
    for step in 1..=14_u16 {
        click(&mut env, (600 * step, 600 * step));
    }
    assert_eq!(stored(&env).all.0.len(), 16);
    let full = recipe(&env);
    let history = steps(&env);

    click(&mut env, (9200, 5000));

    assert_eq!(recipe(&env), full);
    assert_eq!(steps(&env), history);

    let (mut env, _) = editing(all_channels(&[(0, 0), (600, 600), (10_000, 10_000)]));
    click(&mut env, (620, 9000));
    assert_eq!(recipe(&env), all_channels(&[(0, 0), (600, 600), (10_000, 10_000)]));
    assert_eq!(steps(&env), None);
}

#[test]
fn a_drag_adds_one_point_however_many_moves_it_has() {
    let plain: &[CurvePoint] = &[(0, 0), (4800, 9000), (10_000, 10_000)];
    let converted: &[CurvePoint] = &[
        (0, 0),
        (2500, 2980),
        (4800, 9000),
        (5000, 5000),
        (7500, 7500),
        (10_000, 10_000),
    ];
    for (start, expected) in [(EditRecipe::default(), plain), (older(), converted)] {
        let (mut env, _) = editing(start);
        let shown = snapshot(&env);
        for to in [(4100, 8100), (4500, 8500)] {
            drag(&mut env, &shown, (4000, 8000), to);
        }
        assert_eq!(env.runner.count_of(DELAY), 0, "held");
        assert_eq!(steps(&env), None, "no step before the end");

        // The release is not where the last move was: its position counts.
        release(&mut env, &shown, (4800, 9000));

        assert_eq!(recipe(&env), all_channels(expected));
        assert_eq!(steps(&env), Some((2, 1)));
        assert_eq!(env.runner.count_of(DELAY), 1);
    }
}

#[test]
fn a_drag_of_the_curve_ends_when_its_panel_is_hidden() {
    let (mut env, _) = editing(EditRecipe::default());
    let shown = snapshot(&env);
    drag(&mut env, &shown, (4000, 8000), (4500, 8500));
    env.vm.want_panels(&[PanelKind::Curve]);
    assert_eq!(env.runner.count_of(DELAY), 0, "still held");

    env.vm.want_panels(&[PanelKind::Develop]);
    assert_eq!(env.runner.count_of(DELAY), 1);
    // The press still held is stale: it would miss the moved point and add another.
    drag(&mut env, &shown, (4000, 8000), (5000, 9000));

    assert_eq!(recipe(&env), all_channels(&[(0, 0), (4500, 8500), (10_000, 10_000)]));
    assert_eq!(steps(&env), Some((2, 1)));
}

#[test]
fn a_window_that_waits_to_close_takes_no_more_moves() {
    let (mut env, store) = editing(older());
    let shown = snapshot(&env);
    drag(&mut env, &shown, (4000, 8000), (4100, 8100));
    let moved = recipe(&env);
    assert_eq!(moved.develop.curves.as_ref().map(|curves| curves.all.0.len()), Some(6));

    assert!(env.vm.defer_close_for_file_action());
    drag(&mut env, &shown, (4000, 8000), (4500, 8500));
    let fresh = snapshot(&env);
    drag(&mut env, &fresh, (4000, 8000), (4800, 9000));
    drag(&mut env, &fresh, (4000, 8000), (4900, 9500));

    assert_eq!(recipe(&env), moved);
    env.vm.show_close_deferred_status();
    settle(&mut env);
    assert_eq!(*lock(&store.saves), [moved]);
}

#[test]
fn the_held_point_stays_between_its_neighbours() {
    let start = [(0, 0), (3000, 3000), (6000, 6000), (10_000, 10_000)];
    let (mut env, _) = editing(all_channels(&start));
    let shown = snapshot(&env);

    drag(&mut env, &shown, (3000, 3000), (9000, 4000));
    assert_eq!(
        stored(&env).all.0,
        [(0, 0), (5960, 4000), (6000, 6000), (10_000, 10_000)]
    );
    // The same press still holds the second point.
    drag(&mut env, &shown, (3000, 3000), (0, 9000));
    assert_eq!(stored(&env).all.0, [(0, 0), (40, 9000), (6000, 6000), (10_000, 10_000)]);
    release(&mut env, &shown, (0, 9000));
    assert_eq!(steps(&env), Some((2, 1)));

    // The ends move too, up to their neighbour.
    let (mut env, _) = editing(all_channels(&start));
    let shown = snapshot(&env);
    drag(&mut env, &shown, (10_000, 10_000), (2000, 5000));
    release(&mut env, &shown, (2000, 5000));
    assert_eq!(stored(&env).all.0, [(0, 0), (3000, 3000), (6000, 6000), (6040, 5000)]);
    let shown = snapshot(&env);
    drag(&mut env, &shown, (0, 0), (9000, 1000));
    release(&mut env, &shown, (9000, 1000));
    assert_eq!(
        stored(&env).all.0,
        [(2960, 1000), (3000, 3000), (6000, 6000), (6040, 5000)]
    );
}

#[test]
fn a_cancelled_drag_leaves_no_step_and_no_selection() {
    let (mut env, _) = editing(EditRecipe::default());
    let shown = snapshot(&env);
    drag(&mut env, &shown, (4000, 8000), (4500, 8500));

    assert!(env.vm.edit_drag_cancel().is_some());

    assert_eq!(recipe(&env), EditRecipe::default());
    assert_eq!(steps(&env), None);
    assert_eq!(state(&env).selected, None);
    // The press still held is stale.
    drag(&mut env, &shown, (4000, 8000), (5000, 9000));
    assert_eq!(recipe(&env), EditRecipe::default());
}

#[test]
fn a_right_click_or_the_button_deletes_an_inner_point_only() {
    let start = [(0, 0), (3000, 3000), (6000, 6000), (10_000, 10_000)];
    let (mut env, _) = editing(all_channels(&start));

    right_click(&mut env, (0, 0));
    right_click(&mut env, (10_000, 10_000));
    right_click(&mut env, (4500, 9000));
    assert_eq!(steps(&env), None);

    right_click(&mut env, (3000, 3000));
    assert_eq!(stored(&env).all.0, [(0, 0), (6000, 6000), (10_000, 10_000)]);
    assert_eq!(steps(&env), Some((2, 1)));

    click(&mut env, (6000, 6000));
    press(&mut env, "Delete point");
    assert_eq!(recipe(&env), EditRecipe::default(), "the two ends alone are no curve");
    assert_eq!(steps(&env), Some((3, 2)));
}

#[test]
fn selecting_and_changing_tabs_keep_an_older_curve() {
    let (mut env, _) = editing(older());
    assert_eq!(state(&env).points, OLDER);
    assert_eq!(samples(&env), curve_points([40, 0, 0]));

    click(&mut env, (2500, 2980));
    assert_eq!(state(&env).selected, Some(1));
    press(&mut env, "Blue");
    assert_eq!(state(&env).points, ENDS);
    assert_eq!(state(&env).selected, None);
    press(&mut env, "All");

    assert_eq!(recipe(&env), older());
    assert_eq!(steps(&env), None);

    // The first change of the curve turns the older one into points.
    click(&mut env, (2500, 2980));
    press(&mut env, "Delete point");
    assert_eq!(
        recipe(&env),
        all_channels(&[(0, 0), (5000, 5000), (7500, 7500), (10_000, 10_000)])
    );
}

#[test]
fn a_tab_edits_its_channel_only() {
    let (mut env, _) = editing(EditRecipe::default());
    press(&mut env, "Red");

    click(&mut env, (5000, 7000));

    let expected = recipe_with(
        [0; 3],
        Curves {
            red: curve_of(&[(0, 0), (5000, 7000), (10_000, 10_000)]),
            ..Curves::default()
        },
    );
    assert_eq!(recipe(&env), expected);
    assert_eq!(state(&env).channel, CurveChannel::Red);
    assert_eq!(texts(&env, "en")[..4], ["All", "Red •", "Green", "Blue"]);
    assert_eq!(texts(&env, "vi")[..4], ["Chung", "Đỏ •", "Lục", "Lam"]);
}

#[test]
fn the_resets_take_one_channel_or_every_curve() {
    let red = curve_of(&[(0, 0), (5000, 6000), (10_000, 10_000)]);
    let start = recipe_with(
        [40, 0, 0],
        Curves {
            red: red.clone(),
            ..Curves::default()
        },
    );
    let (mut env, _) = editing(start);

    press(&mut env, "Reset channel");
    assert_eq!(
        recipe(&env),
        recipe_with(
            [0; 3],
            Curves {
                red,
                ..Curves::default()
            }
        )
    );
    env.vm.edit_undo();

    press(&mut env, "Reset curve");
    assert_eq!(recipe(&env), EditRecipe::default());
}

#[test]
fn a_command_of_another_photo_and_before_are_safe() {
    let (mut env, _) = editing(EditRecipe::default());
    let old = snapshot(&env);
    env.vm.next();
    settle(&mut env);
    drag(&mut env, &old, (4000, 8000), (4500, 8500));
    assert_eq!(recipe(&env), EditRecipe::default());

    let (mut env, _) = editing(older());
    env.vm.set_before_after(true);
    assert_eq!(state(&env).points, ENDS);
    assert_eq!(samples(&env), curve_points([0; 3]));
}

#[test]
fn before_leaves_the_hidden_points_to_the_pointer_alone() {
    let start = all_channels(&[(0, 0), (3000, 6000), (10_000, 10_000)]);
    let (mut env, _) = editing(start.clone());
    env.vm.set_before_after(true);

    right_click(&mut env, (3000, 6000));
    click(&mut env, (3000, 6000));
    let shown = snapshot(&env);
    drag(&mut env, &shown, (3000, 6000), (4000, 7000));
    release(&mut env, &shown, (4000, 7000));

    assert!(env.vm.is_before_shown());
    assert_eq!(recipe(&env), start);
    assert_eq!(steps(&env), None);
    assert_eq!(env.vm.curve_selection(), None);
}

#[test]
fn the_end_points_can_be_pressed_all_around() {
    let (env, _) = editing(EditRecipe::default());
    let shown = snapshot(&env);
    let graph = graph(&shown);
    let mut scene = Scene::default();
    for item in items(&shown, "en") {
        scene.push(item);
    }
    for end in ENDS {
        let centre = place(&graph, end);
        // The corners of the larger square of a selected point.
        for (across, down) in [(0.0, 0.0), (-5.0, -5.0), (5.0, -5.0), (-5.0, 5.0), (5.0, 5.0)] {
            let at = PointD {
                x: centre.x + across,
                y: centre.y + down,
            };
            assert_eq!(scene.hit(at).map(|item| item.id), Some(graph.id), "{end:?} {at:?}");
        }
    }
}

#[test]
fn drawn_points_are_named_in_the_history() {
    let (mut env, _) = editing(EditRecipe::default());
    click(&mut env, (2500, 7500));

    let history = panels::read(PanelKind::History, &env.vm, &ShellSnapshot::default());

    let PanelSnapshot::History(history) = history else {
        panic!("not the history panel");
    };
    assert_eq!(history.rows[0].text, "Tone curve");
}

#[test]
fn the_classic_layout_names_drawn_points_and_leaves_them() {
    let start = all_channels(&[(0, 0), (2500, 7500), (10_000, 10_000)]);
    let (mut env, store) = editing_in(LayoutChoice::Classic, start.clone());
    for _ in 0..4 {
        env.vm.edit_select_group(1);
    }
    assert_eq!(env.vm.edit_param(), Some(EditParam::CurveLow));
    assert_eq!(env.vm.status_text(), "Edit: Curve 25%: points");
    let rows = env.vm.overlay_model().edit_panel.expect("panel").rows;
    assert!(rows.contains(&"▸ Curve 25%: points".to_owned()), "{rows:?}");

    env.vm.edit_adjust(1, false);
    env.vm.edit_reset(false);

    assert_eq!(recipe(&env), start);
    assert_eq!(steps(&env), None);
    assert!(lock(&store.saves).is_empty());

    // The workspace has no row for the value.
    env.vm.switch_layout();
    assert_eq!(env.vm.edit_param(), Some(EditParam::Exposure));
}

#[test]
fn the_items_lie_inside_the_panel_apart_from_each_other() {
    let (mut env, _) = editing(EditRecipe::default());
    click(&mut env, (2500, 7500));
    for language in ["en", "vi"] {
        let items = items(&snapshot(&env), language);
        // The header, four tabs, the graph, the values, the two resets and the delete button.
        assert_eq!(items.len(), 10, "{language}");
        for (at, item) in items.iter().enumerate() {
            let rect = item.rect;
            assert!(rect.x >= 0.0 && rect.right() <= 250.0, "{rect:?}");
            for other in &items[at + 1..] {
                let apart = rect.right() <= other.rect.x
                    || other.rect.right() <= rect.x
                    || rect.bottom() <= other.rect.y
                    || other.rect.bottom() <= rect.y;
                assert!(apart, "{rect:?} {:?}", other.rect);
            }
        }
        let graph = graph(&snapshot(&env));
        assert_eq!((graph.rect.width, graph.rect.height), (220.0, 220.0));
        assert!(graph.kind.is_interactive() && graph.kind.drags() && graph.kind.takes_double_click());
    }
}

/// What the Delete key does now, as the shell routes it.
fn delete_key(env: &MainEnv) -> Option<ReviewCommand> {
    let settings = env.vm.settings();
    ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions).try_resolve(
        KeyId::DELETE,
        KeyId::NONE,
        KeyModifiers::NONE,
        env.vm.route_state(),
    )
}

#[test]
fn delete_removes_the_selected_point_and_not_the_photo() {
    let (mut env, _) = editing(EditRecipe::default());
    assert_eq!(delete_key(&env), Some(ReviewCommand::RECYCLE));
    click(&mut env, (2500, 7500));

    assert_eq!(delete_key(&env), Some(ReviewCommand::CURVE_DELETE));
    env.vm.apply_workspace_command(ReviewCommand::CURVE_DELETE);
    settle(&mut env);

    assert_eq!(recipe(&env), EditRecipe::default());
    assert_eq!(steps(&env), Some((3, 2)));
    assert!(env.bin.recycled().is_empty());
    // Nothing is selected now: the key is the file's again.
    assert_eq!(delete_key(&env), Some(ReviewCommand::RECYCLE));
}

#[test]
fn delete_on_an_end_point_keeps_it_and_says_so() {
    let start = all_channels(&[(0, 0), (3000, 6000), (10_000, 10_000)]);
    let (mut env, _) = editing(start.clone());
    click(&mut env, (10_000, 10_000));

    assert_eq!(delete_key(&env), Some(ReviewCommand::CURVE_DELETE));
    env.vm.apply_workspace_command(ReviewCommand::CURVE_DELETE);
    settle(&mut env);

    assert_eq!(
        env.vm.status_text(),
        curve_texts::text_for("en", CurveText::EndPointStays)
    );
    assert_eq!(recipe(&env), start);
    assert_eq!(steps(&env), None);
    assert!(env.bin.recycled().is_empty());
}

#[test]
fn another_control_or_a_hidden_panel_gives_delete_back_to_the_photo() {
    let start = all_channels(&[(0, 0), (3000, 6000), (10_000, 10_000)]);
    let (mut env, _) = editing(start);

    click(&mut env, (3000, 6000));
    press(&mut env, "Red");
    assert_eq!(delete_key(&env), Some(ReviewCommand::RECYCLE));
    press(&mut env, "All");

    click(&mut env, (3000, 6000));
    let target = state(&env).target.expect("a target");
    env.vm
        .edit_set(&target.photo, target.folder_epoch, EditParam::Exposure, 50);
    settle(&mut env);
    assert_eq!(env.vm.curve_selection(), None);
    assert_eq!(delete_key(&env), Some(ReviewCommand::RECYCLE));

    // Before shows no point; the edit again does.
    click(&mut env, (3000, 6000));
    env.vm.set_before_after(true);
    assert_eq!(delete_key(&env), Some(ReviewCommand::RECYCLE));
    env.vm.set_before_after(false);
    assert_eq!(delete_key(&env), Some(ReviewCommand::CURVE_DELETE));
    // An end point lies on the neutral curve of Before too, and is not marked there.
    click(&mut env, (10_000, 10_000));
    env.vm.set_before_after(true);
    assert_eq!(state(&env).selected, None);
    assert_eq!(delete_key(&env), Some(ReviewCommand::RECYCLE));
    env.vm.set_before_after(false);
    assert_eq!(state(&env).selected, Some(2));

    env.vm.want_panels(&[PanelKind::Curve]);
    assert_eq!(delete_key(&env), Some(ReviewCommand::CURVE_DELETE));
    env.vm.want_panels(&[PanelKind::Develop]);
    assert_eq!(state(&env).selected, None);
    assert_eq!(delete_key(&env), Some(ReviewCommand::RECYCLE));
}

#[test]
fn a_step_that_changes_nothing_still_redraws_the_graph_without_the_mark() {
    let start = all_channels(&[(0, 0), (3000, 6000), (10_000, 10_000)]);
    let (mut env, _) = editing(start.clone());

    // Exposure is neutral: its reset leaves the recipe and the status line as they are.
    click(&mut env, (10_000, 10_000));
    let changes = env.vm.apply_edit_command(ReviewCommand::edit_reset(false));
    assert!(changes.metadata && changes.workspace, "{changes:?}");
    assert_eq!(state(&env).selected, None);
    assert_eq!(delete_key(&env), Some(ReviewCommand::RECYCLE));
    assert_eq!(recipe(&env), start);
    assert_eq!(steps(&env), None);

    // A step past the limit, and a slider put where it is already.
    let target = state(&env).target.expect("a target");
    env.vm
        .edit_set(&target.photo, target.folder_epoch, EditParam::Exposure, i32::MAX);
    settle(&mut env);
    let limit = recipe(&env);
    click(&mut env, (3000, 6000));
    let changes = env.vm.edit_adjust(1, false);
    assert!(changes.metadata && changes.workspace, "{changes:?}");
    assert_eq!(env.vm.curve_selection(), None);

    click(&mut env, (3000, 6000));
    let changes = env
        .vm
        .edit_set(&target.photo, target.folder_epoch, EditParam::Exposure, i32::MAX);
    assert!(changes.metadata && changes.workspace, "{changes:?}");
    assert_eq!(env.vm.curve_selection(), None);
    assert_eq!(recipe(&env), limit);
}

fn double_click(env: &mut MainEnv) {
    let shown = snapshot(env);
    let item = graph(&shown);
    assert!(send(env, &shown, Outcome::DoubleClick(item.id), item.rect));
}

#[test]
fn a_double_click_on_the_graph_resets_the_shown_channel_and_can_be_undone() {
    let red = curve_of(&[(0, 0), (5000, 6000), (10_000, 10_000)]);
    let start = recipe_with(
        [40, 0, 0],
        Curves {
            red: red.clone(),
            ..Curves::default()
        },
    );
    let (mut env, _) = editing(start.clone());

    double_click(&mut env);
    let without_all = recipe_with(
        [0; 3],
        Curves {
            red,
            ..Curves::default()
        },
    );
    assert_eq!(recipe(&env), without_all, "the other channel stays");
    assert_eq!(steps(&env), Some((2, 1)));
    env.vm.edit_undo();
    assert_eq!(recipe(&env), start);

    // Nothing to reset: no step of its own.
    env.vm.edit_redo();
    double_click(&mut env);
    assert_eq!(steps(&env), Some((2, 1)));
}

#[test]
fn a_double_click_during_before_leaves_the_curve() {
    let (mut env, _) = editing(older());
    env.vm.toggle_before_after();
    settle(&mut env);
    double_click(&mut env);
    assert_eq!(recipe(&env), older());
    assert_eq!(steps(&env), None);
}

/// The two clicks of a double click as the window reports them: the first one adds a point, the second resets.
#[test]
fn the_pointer_machine_makes_a_double_click_of_two_presses_on_the_graph() {
    let (mut env, _) = editing(EditRecipe::default());
    let mut machine = PointerMachine::default();
    for clicks in [1, 2] {
        let shown = snapshot(&env);
        let item = graph(&shown);
        let at = place(&item, (2500, 7500));
        let mut scene = Scene::default();
        scene.push(item.clone());
        let down = PointerEvent::Down {
            button: PointerButton::Left,
            clicks,
            ctrl: false,
            shift: false,
        };
        let pressed = machine.handle(&scene, down, at);
        if clicks == 1 {
            let released = machine.handle(&scene, PointerEvent::Up, at);
            assert!(send(&mut env, &shown, released, item.rect));
            assert_eq!(state(&env).points.len(), 3);
        } else {
            assert_eq!(pressed, Outcome::DoubleClick(item.id));
            assert!(send(&mut env, &shown, pressed, item.rect));
        }
    }
    assert_eq!(recipe(&env), EditRecipe::default());
    // The point of the first click keeps its step, as the value of a first click on a slider does.
    assert_eq!(steps(&env), Some((3, 2)));
}
