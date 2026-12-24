//! The navigator and the zoom buttons of the workspace (`docs/WORKSPACE-PLAN.md`, W14). Rust-only, no C# counterpart.
//! Hand-made rectangles and temporary photos.

use crate::support;

use std::sync::Arc;

use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::viewmodels::main::WorkspaceStore;
use pr_app::workspace::builder::{Built, PanelBuilder};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::WorkspaceView;
use pr_app::workspace::panels::{PanelKind, ShellSnapshot, navigator};
use pr_app::workspace::scene::{ItemKind, Scene, WidgetId};
use pr_app::workspace::toolbar::zoom;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use support::main_env::MainEnv;

struct NoStore;

impl WorkspaceStore for NoStore {
    fn save(&self, _value: &WorkspaceSettings) -> std::io::Result<()> {
        Ok(())
    }
}

/// The workspace layout with `names` opened; nothing is opened for an empty list.
fn env(names: &[&str]) -> MainEnv {
    let mut env = MainEnv::new();
    env.vm.set_workspace_store(
        Arc::new(NoStore),
        WorkspaceSettings {
            layout: LayoutChoice::Workspace,
            ..WorkspaceSettings::default()
        },
    );
    if !names.is_empty() {
        let (folder, _) = env.images("album", names);
        env.open(&folder);
    }
    env
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> RectD {
    RectD { x, y, width, height }
}

fn point(x: f64, y: f64) -> PointD {
    PointD { x, y }
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() < 1e-9
}

const VIEWPORT: SizeD = SizeD {
    width: 600.0,
    height: 400.0,
};

/// A 1200 x 800 photo scrolled to the middle horizontally and a quarter of the way down.
fn zoomed() -> navigator::Snapshot {
    navigator::Snapshot {
        shown: true,
        photo: rect(-300.0, -100.0, 1200.0, 800.0),
        offset: point(300.0, 100.0),
        viewport: VIEWPORT,
    }
}

fn fitted() -> navigator::Snapshot {
    navigator::Snapshot {
        shown: true,
        photo: rect(0.0, 0.0, 600.0, 400.0),
        offset: point(0.0, 0.0),
        viewport: VIEWPORT,
    }
}

fn built_navigator(snapshot: &navigator::Snapshot) -> Built {
    let mut builder = PanelBuilder::new(PanelKind::Navigator.owner(), rect(0.0, 0.0, 250.0, 600.0), "en");
    navigator::build(snapshot, &mut builder);
    builder.finish(false)
}

fn navigator_id(index: u32) -> WidgetId {
    WidgetId {
        owner: PanelKind::Navigator.owner(),
        index,
    }
}

#[test]
fn fit_and_a_photo_smaller_than_the_centre_have_no_frame() {
    for photo in [
        rect(0.0, 0.0, 600.0, 400.0),
        rect(200.0, 150.0, 200.0, 100.0),
        rect(-0.4, 0.0, 600.8, 400.0),
    ] {
        assert_eq!(navigator::visible_part(photo, VIEWPORT), None, "{photo:?}");
    }
}

#[test]
fn the_frame_is_the_visible_share_of_the_photo() {
    let check = |photo, expected: RectD| {
        let part = navigator::visible_part(photo, VIEWPORT).expect("part");
        assert!(
            close(part.x, expected.x)
                && close(part.y, expected.y)
                && close(part.width, expected.width)
                && close(part.height, expected.height),
            "{photo:?}: {part:?}"
        );
    };
    check(rect(-300.0, 100.0, 1200.0, 200.0), rect(0.25, 0.0, 0.5, 1.0));
    check(rect(200.0, -100.0, 200.0, 800.0), rect(0.0, 0.125, 1.0, 0.5));
    check(rect(-300.0, -100.0, 1200.0, 800.0), rect(0.25, 0.125, 0.5, 0.5));
}

#[test]
fn a_position_maps_back_to_the_offset_that_centres_it() {
    let snapshot = zoomed();
    let part = navigator::visible_part(snapshot.photo, snapshot.viewport).expect("part");
    let centre = point(part.x + part.width / 2.0, part.y + part.height / 2.0);

    let target = navigator::scroll_target(&snapshot, centre);

    assert!(close(target.x, 300.0) && close(target.y, 100.0), "{target:?}");
}

#[test]
fn scrolling_is_clamped_to_the_photo() {
    let snapshot = navigator::Snapshot {
        shown: true,
        photo: rect(0.0, 100.0, 1000.0, 200.0),
        offset: point(0.0, 0.0),
        viewport: VIEWPORT,
    };
    assert_eq!(navigator::scroll_target(&snapshot, point(0.0, 0.0)), point(0.0, 0.0));
    assert_eq!(navigator::scroll_target(&snapshot, point(1.0, 1.0)), point(400.0, 0.0));
}

#[test]
fn zero_or_not_finite_sizes_give_nothing() {
    for photo in [
        rect(0.0, 0.0, 0.0, 800.0),
        rect(0.0, 0.0, 1200.0, f64::NAN),
        rect(f64::NAN, 0.0, 1200.0, 800.0),
        rect(0.0, 0.0, f64::INFINITY, 800.0),
    ] {
        assert_eq!(navigator::visible_part(photo, VIEWPORT), None, "{photo:?}");
    }
    let flat = SizeD {
        width: 600.0,
        height: 0.0,
    };
    assert_eq!(navigator::visible_part(zoomed().photo, flat), None);
}

#[test]
fn the_picture_keeps_the_aspect_of_the_photo() {
    let row = rect(8.0, 10.0, 200.0, 150.0);

    let wide = navigator::picture_rect(row, rect(0.0, 0.0, 3000.0, 2000.0));
    assert!(close(wide.x, 8.0) && close(wide.width, 200.0));
    assert!(close(wide.height, 400.0 / 3.0) && close(wide.y, 10.0 + (150.0 - 400.0 / 3.0) / 2.0));

    let tall = navigator::picture_rect(row, rect(0.0, 0.0, 1000.0, 2000.0));
    assert!(close(tall.width, 75.0) && close(tall.height, 150.0));
    assert!(close(tall.x, 70.5) && close(tall.y, 10.0));

    assert_eq!(navigator::picture_rect(row, RectD::default()), row);
}

#[test]
fn the_outline_lies_under_the_drag_area_and_a_click_inside_the_frame_hits_the_picture() {
    let built = built_navigator(&zoomed());
    let frame = built
        .items
        .iter()
        .find(|item| item.id == navigator_id(navigator::FRAME_INDEX))
        .expect("frame")
        .rect;
    let mut scene = Scene::default();
    for item in built.items {
        scene.push(item);
    }

    let hit = scene
        .hit(point(frame.x + frame.width / 2.0, frame.y + frame.height / 2.0))
        .expect("hit");

    assert_eq!(hit.id, navigator_id(navigator::PICTURE_INDEX));
    assert!(matches!(hit.kind, ItemKind::DragArea));
}

#[test]
fn click_drag_and_drag_end_scroll() {
    let snapshot = zoomed();
    let item = rect(10.0, 20.0, 200.0, 100.0);
    let id = navigator_id(navigator::PICTURE_INDEX);
    let at = point(110.0, 70.0);
    let outcomes = [
        Outcome::Click {
            id,
            at,
            ctrl: false,
            shift: false,
        },
        Outcome::Drag { id, from: at, at },
        Outcome::DragEnd { id, at },
    ];
    for outcome in outcomes {
        assert_eq!(
            navigator::action(&outcome, Some(item), &snapshot),
            Some(navigator::Action::Scroll(point(300.0, 200.0))),
            "{outcome:?}"
        );
        assert_eq!(navigator::action(&outcome, Some(item), &fitted()), None);
        assert_eq!(navigator::action(&outcome, None, &snapshot), None);
    }

    // Outside the picture: clamped to its edge.
    let outside = Outcome::Click {
        id,
        at: point(-50.0, 500.0),
        ctrl: false,
        shift: false,
    };
    assert_eq!(
        navigator::action(&outside, Some(item), &snapshot),
        Some(navigator::Action::Scroll(point(0.0, 400.0)))
    );

    let other = navigator_id(navigator::FRAME_INDEX);
    for outcome in [
        Outcome::Context { id, at },
        Outcome::DragCancel(id),
        Outcome::DoubleClick(id),
        Outcome::Click {
            id: other,
            at,
            ctrl: false,
            shift: false,
        },
    ] {
        assert_eq!(navigator::action(&outcome, Some(item), &snapshot), None, "{outcome:?}");
    }
}

#[test]
fn navigator_shows_one_photo_only() {
    let shell = ShellSnapshot {
        photo: zoomed().photo,
        viewport_offset: zoomed().offset,
        viewport_extent: VIEWPORT,
        ..ShellSnapshot::default()
    };
    assert!(!navigator::read(&env(&[]).vm, &shell).shown);

    let mut env = env(&["a.jpg", "b.jpg", "c.jpg"]);
    assert_eq!(navigator::read(&env.vm, &shell), zoomed());

    // While the size is unknown the row keeps its height and takes no pointer.
    let known = built_navigator(&zoomed());
    let unknown = built_navigator(&navigator::read(&env.vm, &ShellSnapshot::default()));
    assert!((known.height - unknown.height).abs() < 1e-9);
    assert!(
        unknown
            .items
            .iter()
            .any(|item| matches!(item.kind, ItemKind::DragArea) && !item.enabled)
    );

    env.vm.show_view(WorkspaceView::Survey);
    env.settle();
    assert_eq!(navigator::read(&env.vm, &shell), navigator::Snapshot::default());

    env.vm.show_view(WorkspaceView::Grid);
    env.settle();
    assert!(!navigator::read(&env.vm, &shell).shown);
    assert!(built_navigator(&navigator::Snapshot::default()).items.is_empty());
}

#[test]
fn zoom_buttons_follow_the_viewer() {
    let shell = ShellSnapshot::default();
    let empty = zoom::read(&env(&[]).vm, &shell);
    assert!(zoom::width(&empty) == 0.0, "{empty:?}");

    let mut env = env(&["a.jpg", "b.jpg", "c.jpg"]);
    let marks = |env: &MainEnv| {
        let snapshot = zoom::read(&env.vm, &ShellSnapshot::default());
        assert!(snapshot.shown && zoom::width(&snapshot) > 0.0);
        (snapshot.fit, snapshot.actual)
    };
    assert_eq!(marks(&env), (true, false));

    env.vm.zoom_actual_size();
    assert_eq!(marks(&env), (false, true));

    env.vm.zoom_in();
    assert_eq!(marks(&env), (false, false));

    assert!(zoom::read(&env.vm, &shell).enabled);
    env.vm.show_view(WorkspaceView::Survey);
    env.settle();
    assert_eq!(marks(&env), (false, false));
    assert!(!zoom::read(&env.vm, &shell).enabled, "a survey cell does not zoom");

    env.vm.show_view(WorkspaceView::Grid);
    env.settle();
    assert!(zoom::width(&zoom::read(&env.vm, &shell)) == 0.0);
}

#[test]
fn each_zoom_button_asks_for_its_command() {
    let snapshot = zoom::Snapshot {
        shown: true,
        enabled: true,
        fit: true,
        actual: false,
    };
    let owner = PanelKind::ToolZoom.owner();
    let area = rect(100.0, 600.0, zoom::width(&snapshot), 36.0);
    let mut builder = PanelBuilder::new(owner, area, "en");
    zoom::build(&snapshot, &mut builder);
    let built = builder.finish(false);

    assert_eq!(built.items.len(), 4);
    for item in &built.items {
        assert!(
            item.rect.x >= area.x && item.rect.right() <= area.right() + 1e-9,
            "{item:?}"
        );
    }
    assert!(matches!(built.items[1].kind, ItemKind::Button { active: true, .. }));

    let commands = [
        ReviewCommand::ZOOM_OUT,
        ReviewCommand::TOGGLE_FIT,
        ReviewCommand::ZOOM_ACTUAL_SIZE,
        ReviewCommand::ZOOM_IN,
    ];
    for (item, command) in built.items.iter().zip(commands) {
        let click = Outcome::Click {
            id: item.id,
            at: point(0.0, 0.0),
            ctrl: false,
            shift: false,
        };
        assert_eq!(
            zoom::action(&click, Some(item.rect), &snapshot),
            Some(zoom::Action(command))
        );
        assert_eq!(
            zoom::action(&Outcome::DoubleClick(item.id), Some(item.rect), &snapshot),
            None
        );
    }
}

#[test]
fn disabled_zoom_buttons_take_no_click() {
    let snapshot = zoom::Snapshot {
        shown: true,
        ..zoom::Snapshot::default()
    };
    let area = rect(100.0, 600.0, zoom::width(&snapshot), 36.0);
    let mut builder = PanelBuilder::new(PanelKind::ToolZoom.owner(), area, "en");
    zoom::build(&snapshot, &mut builder);
    let built = builder.finish(false);

    assert_eq!(built.items.len(), 4);
    for item in &built.items {
        assert!(!item.enabled, "{item:?}");
        let click = Outcome::Click {
            id: item.id,
            at: point(0.0, 0.0),
            ctrl: false,
            shift: false,
        };
        assert_eq!(zoom::action(&click, Some(item.rect), &snapshot), None);
    }
}

#[test]
fn apply_changes_nothing() {
    let mut env = env(&["a.jpg"]);

    let scroll = navigator::Action::Scroll(point(10.0, 10.0));
    assert!(navigator::apply(&mut env.vm, &scroll).is_empty());
    assert!(zoom::apply(&mut env.vm, &zoom::Action(ReviewCommand::ZOOM_IN)).is_empty());
}
