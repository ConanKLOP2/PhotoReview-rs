//! The brush of the mask tool: strokes, their limits, the wheel and the keys, the panel and the red picture. Rust-only,
//! no C# counterpart. The fakes are those of `workspace_masks`. A held press is never settled: with one the view model
//! is not idle.

use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::{KeyModifiers, PointD, PointerButton, RectD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys, WorkspaceKeys};
use pr_app::localization::workspace_texts::{self, WorkspaceText};
use pr_app::viewmodels::main::{BrushValue, MAX_BRUSH_STROKES, MaskKind};
use pr_app::workspace::builder::PanelBuilder;
use pr_app::workspace::interact::{Outcome, PointerEvent, PointerMachine};
use pr_app::workspace::layout::WorkspaceView;
use pr_app::workspace::panels::{self, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, Scene, SceneItem};
use pr_core::edit::local::{BRUSH_RADIUS_MAX, BRUSH_RADIUS_MIN, MAX_BRUSH_POINTS, Shape, Stroke};
use pr_core::settings::shortcuts::{ReviewAction, ShortcutMappings};

use crate::support::main_env::MainEnv;
use crate::workspace_masks::{add, editing, overlay_frame, overlay_items, overlay_snapshot, settle, states, target};

const PANEL: RectD = RectD {
    x: 0.0,
    y: 0.0,
    width: 300.0,
    height: 2000.0,
};

fn painting() -> MainEnv {
    let mut env = editing();
    add(&mut env, MaskKind::Brush);
    assert!(env.vm.is_masking());
    env
}

/// The strokes of the first mask.
fn strokes(env: &MainEnv) -> Vec<Stroke> {
    let masks = env.vm.masks();
    let Shape::Brush { strokes } = &masks[0].shape else {
        panic!("a brush mask");
    };
    strokes.iter().map(|stroke| stroke.as_ref().clone()).collect()
}

fn at(x: f64, y: f64) -> PointD {
    PointD { x, y }
}

/// The stored points of a stroke are the given fractions, one part either way.
fn assert_points(stroke: &Stroke, expected: &[(i32, i32)]) {
    let near = stroke.points.len() == expected.len()
        && stroke
            .points
            .iter()
            .zip(expected)
            .all(|(point, &(x, y))| (point.x - x).abs() <= 1 && (point.y - y).abs() <= 1);
    assert!(near, "{:?}, expected {expected:?}", stroke.points);
}

fn paint(env: &mut MainEnv, from: PointD, to: &[PointD]) {
    let (photo, epoch) = target(env);
    env.vm.paint_brush(&photo, epoch, from, to);
}

fn dab(env: &mut MainEnv, place: PointD) {
    let (photo, epoch) = target(env);
    env.vm.dab_brush(&photo, epoch, place);
}

/// The item of the photo.
fn area_of(snapshot: &PanelSnapshot) -> SceneItem {
    let items = overlay_items(snapshot);
    assert_eq!(items.len(), 1, "a brush has no handles");
    assert!(matches!(items[0].kind, ItemKind::PaintArea));
    items[0].clone()
}

fn within(rect: RectD, share: PointD) -> PointD {
    at(rect.x + share.x * rect.width, rect.y + share.y * rect.height)
}

#[test]
fn every_position_of_a_frame_reaches_the_stroke_and_the_press_is_one_step() {
    let mut env = painting();
    let before = states(&env);
    let snapshot = overlay_snapshot(&env);
    let area = area_of(&snapshot);
    let from = within(area.rect, at(0.1, 0.5));
    let drag = |x: f64| Outcome::Drag {
        id: area.id,
        from,
        at: within(area.rect, at(x, 0.5)),
    };
    let action = |outcome: &Outcome| panels::action(outcome, Some(area.rect), &snapshot).expect("an action");

    // Two moves of one frame, handed over together.
    let mut scene = Scene::default();
    scene.push(area.clone());
    assert!(scene.paints(area.id));
    let moves = [(drag(0.3), Some(area.rect)), (drag(0.5), Some(area.rect))];
    let frame = panels::frame_action(&moves, &snapshot).expect("an action");
    panels::apply(&mut env.vm, &frame);
    // The next frame, then the release.
    panels::apply(&mut env.vm, &action(&drag(0.9)));
    assert_eq!(states(&env), before, "no step while the button is held");
    let end = Outcome::DragEnd {
        id: area.id,
        at: within(area.rect, at(0.9, 0.5)),
    };
    panels::apply(&mut env.vm, &action(&end));
    settle(&mut env);

    let painted = strokes(&env);
    assert_eq!(painted.len(), 1);
    assert_points(
        &painted[0],
        &[(10_000, 50_000), (30_000, 50_000), (50_000, 50_000), (90_000, 50_000)],
    );
    let stroke = &painted[0];
    assert_eq!(
        (stroke.radius, stroke.hardness, stroke.flow, stroke.erase),
        (5_000, 50, 100, false)
    );
    assert_eq!(states(&env), before + 1);

    env.vm.edit_undo();
    settle(&mut env);
    assert!(strokes(&env).is_empty());
}

#[test]
fn a_click_is_a_stroke_of_one_point_and_each_press_a_stroke_of_its_own() {
    let mut env = painting();
    let before = states(&env);
    let snapshot = overlay_snapshot(&env);
    let area = area_of(&snapshot);
    let click = Outcome::Click {
        id: area.id,
        at: within(area.rect, at(0.25, 0.75)),
        ctrl: false,
        shift: false,
    };
    let action = panels::action(&click, Some(area.rect), &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
    settle(&mut env);
    dab(&mut env, at(0.5, 0.5));
    settle(&mut env);

    let painted = strokes(&env);
    assert_eq!(painted.len(), 2);
    assert_points(&painted[0], &[(25_000, 75_000)]);
    assert_points(&painted[1], &[(50_000, 50_000)]);
    assert_eq!(states(&env), before + 2);
}

#[test]
fn a_stroke_ends_on_its_photo_when_the_photo_changes() {
    let mut env = painting();
    let before = states(&env);
    let snapshot = overlay_snapshot(&env);
    let area = area_of(&snapshot);
    let drag = Outcome::Drag {
        id: area.id,
        from: within(area.rect, at(0.2, 0.2)),
        at: within(area.rect, at(0.4, 0.2)),
    };
    let action = panels::action(&drag, Some(area.rect), &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);

    env.vm.step_by(1);
    settle(&mut env);
    // What is left of the press does nothing on the next photo.
    panels::apply(&mut env.vm, &action);
    settle(&mut env);
    assert!(env.vm.masks().is_empty());

    env.vm.step_by(-1);
    settle(&mut env);
    let painted = strokes(&env);
    assert_eq!(painted.len(), 1);
    assert_points(&painted[0], &[(20_000, 20_000), (40_000, 20_000)]);
    assert_eq!(states(&env), before + 1);
}

#[test]
fn painting_stops_at_the_most_points_with_a_message_and_keeps_them() {
    let mut env = painting();
    env.vm.set_brush_value(BrushValue::Size, BRUSH_RADIUS_MIN);
    // To and fro: every position is far from the one before it.
    let zigzag: Vec<PointD> = (0..MAX_BRUSH_POINTS + 10)
        .map(|index| at(if index % 2 == 0 { 0.9 } else { 0.1 }, 0.5))
        .collect();

    paint(&mut env, at(0.1, 0.5), &zigzag);
    let full = workspace_texts::text_for("en", WorkspaceText::BrushFull);
    assert_eq!(env.vm.status_text(), full);
    assert_eq!(strokes(&env)[0].points.len(), MAX_BRUSH_POINTS);
    env.vm.mask_drag_end();
    let after = states(&env);

    dab(&mut env, at(0.5, 0.2));

    assert_eq!(env.vm.status_text(), full);
    assert_eq!(strokes(&env).len(), 1);
    assert_eq!(strokes(&env)[0].points.len(), MAX_BRUSH_POINTS);
    assert_eq!(states(&env), after, "nothing added, no step");
    let locals = env.vm.edit_recipe().and_then(|recipe| recipe.locals).expect("locals");
    assert!(locals.encode().is_ok(), "a full brush can be stored");
}

#[test]
fn the_most_strokes_can_be_stored_and_no_further_one_is_taken() {
    let mut env = painting();
    for index in 0..=MAX_BRUSH_STROKES {
        dab(&mut env, at(if index % 2 == 0 { 0.9 } else { 0.1 }, 0.5));
    }

    assert_eq!(strokes(&env).len(), MAX_BRUSH_STROKES);
    assert_eq!(
        env.vm.status_text(),
        workspace_texts::text_for("en", WorkspaceText::BrushFull)
    );
    let locals = env.vm.edit_recipe().and_then(|recipe| recipe.locals).expect("locals");
    assert!(locals.encode().is_ok());
}

#[test]
fn the_wheel_over_the_photo_sizes_the_brush_but_not_while_painting() {
    let mut env = painting();
    let snapshot = overlay_snapshot(&env);
    let area = area_of(&snapshot);
    let mut scene = Scene::default();
    scene.push(area.clone());
    let place = within(area.rect, at(0.5, 0.5));
    let wheel = |delta| PointerEvent::Wheel { delta, ctrl: false };
    let mut machine = PointerMachine::default();

    let mut turned_back = PointerMachine::default();
    assert_eq!(turned_back.handle(&scene, wheel(60), place), Outcome::None);
    assert_eq!(turned_back.handle(&scene, wheel(-60), place), Outcome::None);
    let back = turned_back.handle(&scene, wheel(-60), place);
    assert_eq!(back, Outcome::BrushSize { id: area.id, steps: -1 });

    // Half notches add up; a turn back drops the half.
    assert_eq!(machine.handle(&scene, wheel(60), place), Outcome::None);
    assert_eq!(machine.handle(&scene, wheel(-60), place), Outcome::None);
    assert_eq!(machine.handle(&scene, wheel(60), place), Outcome::None);
    let turned = machine.handle(&scene, wheel(60), place);
    assert_eq!(turned, Outcome::BrushSize { id: area.id, steps: 1 });

    let action = panels::action(&turned, Some(area.rect), &snapshot).expect("an action");
    panels::apply(&mut env.vm, &action);
    assert_eq!(env.vm.brush().map(|brush| brush.radius), Some(5_625));
    env.vm.resize_brush(-1);
    assert_eq!(env.vm.brush().map(|brush| brush.radius), Some(4_922));

    let down = PointerEvent::Down {
        button: PointerButton::Left,
        clicks: 1,
        ctrl: false,
        shift: false,
    };
    machine.handle(&scene, down, place);
    assert_eq!(machine.handle(&scene, wheel(120), place), Outcome::None);
}

#[test]
fn e_erases_and_the_brackets_size_the_brush_and_without_one_e_keeps_its_meaning() {
    let router = ShortcutRouter::from_settings(
        &ShortcutMappings::default(),
        &ReviewAction::defaults(&|n| format!("Action {n}"), "Backup"),
    );
    let state = RouteState {
        workspace: WorkspaceKeys::Mask,
        rating_enabled: true,
        collections_enabled: true,
        survey: SurveyKeys::Closed,
        is_edit_mode: true,
        ..RouteState::new(false, true)
    };
    let press = |key| router.try_resolve(key, KeyId::NONE, KeyModifiers::NONE, state);
    assert_eq!(press(KeyId::E), Some(ReviewCommand::MASK_ERASE));
    assert_eq!(press(KeyId::X), Some(ReviewCommand::MASK_NO_RATING));

    let mut env = painting();
    env.vm.apply_workspace_command(ReviewCommand::MASK_ERASE);
    env.vm.apply_workspace_command(ReviewCommand::MASK_LARGER);
    dab(&mut env, at(0.5, 0.5));
    settle(&mut env);
    let stroke = &strokes(&env)[0];
    assert_eq!((stroke.erase, stroke.radius), (true, 5_625));
    env.vm.apply_workspace_command(ReviewCommand::MASK_ERASE);
    assert_eq!(env.vm.brush().map(|brush| brush.erase), Some(false));

    add(&mut env, MaskKind::Linear);
    assert_eq!(env.vm.brush(), None);
    env.vm.apply_workspace_command(ReviewCommand::MASK_ERASE);
    settle(&mut env);
    assert!(!env.vm.is_masking());
    assert_eq!(env.vm.workspace_chrome().view, WorkspaceView::Loupe);
    assert!(env.vm.edit_photo().is_none());
}

#[test]
fn the_panel_adds_a_brush_and_sets_what_the_next_stroke_is_like() {
    let mut env = editing();
    let find = |env: &MainEnv, wanted: &dyn Fn(&ItemKind) -> bool| {
        let snapshot = panels::read(PanelKind::Masks, &env.vm, &ShellSnapshot::default());
        let mut builder = PanelBuilder::new(PanelKind::Masks.owner(), PANEL, "en");
        panels::build(&snapshot, &mut builder);
        let item = builder.finish(false).items.into_iter().find(|item| wanted(&item.kind));
        (snapshot, item.expect("an item"))
    };
    let click = |env: &mut MainEnv, label: &str| {
        let (snapshot, item) = find(
            env,
            &|kind| matches!(kind, ItemKind::Button { text, .. } | ItemKind::Check { text, .. } if text == label),
        );
        let outcome = Outcome::Click {
            id: item.id,
            at: at(item.rect.x, item.rect.y),
            ctrl: false,
            shift: false,
        };
        let action = panels::action(&outcome, Some(item.rect), &snapshot).expect("an action");
        panels::apply(&mut env.vm, &action);
        settle(env);
    };

    click(&mut env, "Add brush");
    assert!(env.vm.mask_tool().is_some_and(|tool| !tool.fresh));
    click(&mut env, "Erase (E)");
    assert_eq!(env.vm.brush().map(|brush| brush.erase), Some(true));
    // The check of the list row and the row of the name are there.
    click(&mut env, "Brush 1");
    let (_, size) = find(
        &env,
        &|kind| matches!(kind, ItemKind::Label { text } if text == "Size ([ ], wheel): 5.0 %"),
    );
    assert!(size.enabled);

    // The sliders: each follows its label.
    let slide = |env: &mut MainEnv, label: &str, outcome: &dyn Fn(&SceneItem) -> Outcome| {
        let snapshot = panels::read(PanelKind::Masks, &env.vm, &ShellSnapshot::default());
        let mut builder = PanelBuilder::new(PanelKind::Masks.owner(), PANEL, "en");
        panels::build(&snapshot, &mut builder);
        let items = builder.finish(false).items;
        let at_label = items
            .iter()
            .position(|item| matches!(&item.kind, ItemKind::Label { text } if text.starts_with(label)))
            .expect("the label");
        let item = &items[at_label + 1];
        assert!(matches!(item.kind, ItemKind::Slider { .. }), "{label}");
        let action = panels::action(&outcome(item), Some(item.rect), &snapshot).expect("an action");
        panels::apply(&mut env.vm, &action);
        settle(env);
    };
    let click_at = |item: &SceneItem, share: f64| Outcome::Click {
        id: item.id,
        at: within(item.rect, at(share, 0.5)),
        ctrl: false,
        shift: false,
    };
    let left = |item: &SceneItem| click_at(item, 0.0);
    let right = |item: &SceneItem| click_at(item, 1.0);
    let reset = |item: &SceneItem| Outcome::DoubleClick(item.id);
    let values = |env: &MainEnv| {
        let brush = env.vm.brush().expect("a brush");
        (brush.radius, brush.softness, brush.flow)
    };

    slide(&mut env, "Size (", &right);
    slide(&mut env, "Softness ", &right);
    slide(&mut env, "Flow ", &left);
    assert_eq!(values(&env), (BRUSH_RADIUS_MAX, 100, 1));
    // The next stroke is painted with them.
    dab(&mut env, at(0.5, 0.5));
    settle(&mut env);
    let stroke = &strokes(&env)[0];
    assert_eq!((stroke.radius, stroke.hardness, stroke.flow), (BRUSH_RADIUS_MAX, 0, 1));
    slide(&mut env, "Size (", &reset);
    slide(&mut env, "Softness ", &reset);
    slide(&mut env, "Flow ", &reset);
    assert_eq!(values(&env), (5_000, 50, 100));

    env.vm.set_brush_value(BrushValue::Size, i32::MAX);
    env.vm.set_brush_value(BrushValue::Softness, -5);
    env.vm.set_brush_value(BrushValue::Flow, 0);
    let brush = env.vm.brush().expect("a brush");
    assert_eq!((brush.radius, brush.softness, brush.flow), (BRUSH_RADIUS_MAX, 0, 1));
}

/// The largest alpha of the red picture.
fn reddest(env: &MainEnv) -> u8 {
    let picture = overlay_frame(env).and_then(|frame| frame.picture).expect("a picture");
    (0..picture.0.height())
        .flat_map(|y| {
            picture
                .0
                .get_row(y)
                .expect("a row")
                .chunks_exact(4)
                .map(|pixel| pixel[3])
        })
        .max()
        .unwrap_or(0)
}

#[test]
fn the_red_picture_follows_painting_and_erasing() {
    let mut env = painting();
    assert_eq!(reddest(&env), 0);
    env.vm.set_brush_value(BrushValue::Size, BRUSH_RADIUS_MAX);

    paint(&mut env, at(0.1, 0.5), &[at(0.9, 0.5)]);
    assert!(reddest(&env) > 0);
    env.vm.mask_drag_end();

    env.vm.set_brush_value(BrushValue::Softness, 0);
    env.vm.toggle_brush_erase();
    paint(&mut env, at(0.1, 0.5), &[at(0.9, 0.5)]);
    assert_eq!(reddest(&env), 0);
    env.vm.mask_drag_end();
}

#[test]
fn the_brush_texts_are_in_both_languages() {
    for text in [
        WorkspaceText::AddBrush,
        WorkspaceText::BrushErase,
        WorkspaceText::BrushSize,
        WorkspaceText::BrushSoftness,
        WorkspaceText::BrushFlow,
        WorkspaceText::BrushFull,
    ] {
        let (en, vi) = (
            workspace_texts::text_for("en", text),
            workspace_texts::text_for("vi", text),
        );
        assert!(!en.is_empty() && !vi.is_empty() && en != vi, "{text:?}");
    }
    assert_eq!(workspace_texts::brush_name("en", 1), "Brush 1");
    assert_eq!(workspace_texts::brush_name("vi", 2), "Cọ 2");
}
