//! Rust-only: the panel scene and pointer state machine (ADR-D-2026-12-24).

use pr_app::input::primitives::{PointD, PointerButton, RectD};
use pr_app::workspace::interact::{Outcome, PointerEvent, PointerMachine};
use pr_app::workspace::scene::{GroupId, ItemKind, Scene, SceneItem, WidgetId};

fn id(index: u32) -> WidgetId {
    WidgetId { owner: 1, index }
}

fn point(x: f64, y: f64) -> PointD {
    PointD { x, y }
}

fn rect(x: f64, y: f64, width: f64, height: f64) -> RectD {
    RectD { x, y, width, height }
}

fn button() -> ItemKind {
    ItemKind::Button {
        text: "b".to_owned(),
        active: false,
    }
}

fn slider() -> ItemKind {
    ItemKind::Slider {
        value: 0.0,
        min: -1.0,
        max: 1.0,
    }
}

fn item(index: u32, r: RectD, kind: ItemKind) -> SceneItem {
    SceneItem {
        id: id(index),
        rect: r,
        kind,
        enabled: true,
    }
}

/// One 100x20 item of `kind` at the origin.
fn scene_of(kind: ItemKind) -> Scene {
    let mut scene = Scene::default();
    scene.push(item(0, rect(0.0, 0.0, 100.0, 20.0), kind));
    scene
}

fn down(clicks: u32) -> PointerEvent {
    PointerEvent::Down {
        button: PointerButton::Left,
        clicks,
        ctrl: false,
        shift: false,
    }
}

fn hit_index(scene: &Scene, x: f64, y: f64) -> Option<u32> {
    scene.hit(point(x, y)).map(|i| i.id.index)
}

#[test]
fn hit_takes_the_topmost_item_and_respects_the_group_clip() {
    let mut scene = Scene::default();
    scene.push(item(0, rect(0.0, 0.0, 10.0, 10.0), button()));
    scene.push(item(1, rect(10.0, 0.0, 10.0, 10.0), button()));
    assert_eq!(
        hit_index(&scene, 10.0, 5.0),
        Some(1),
        "a shared edge belongs to one item"
    );
    assert_eq!(hit_index(&scene, 20.0, 5.0), None);
    scene.push(item(2, rect(0.0, 0.0, 10.0, 10.0), button()));
    assert_eq!(hit_index(&scene, 5.0, 5.0), Some(2));

    scene.begin_group(GroupId(1), rect(0.0, 20.0, 50.0, 10.0), PointD::default());
    scene.push(item(3, rect(0.0, 20.0, 50.0, 40.0), button()));
    scene.end_group();
    assert_eq!(hit_index(&scene, 5.0, 25.0), Some(3));
    assert_eq!(hit_index(&scene, 5.0, 35.0), None);
}

#[test]
fn scrolled_items_move_and_nested_offsets_add_up() {
    let mut scene = Scene::default();
    scene.begin_group(GroupId(1), rect(0.0, 0.0, 100.0, 100.0), point(0.0, 30.0));
    scene.begin_group(GroupId(2), rect(0.0, 40.0, 100.0, 80.0), point(5.0, 10.0));
    scene.push(item(0, rect(5.0, 60.0, 20.0, 20.0), button()));
    scene.end_group();
    scene.push(item(1, rect(0.0, 90.0, 20.0, 10.0), button()));
    scene.end_group();
    scene.end_group();
    scene.push(item(2, rect(0.0, 200.0, 10.0, 10.0), button()));

    let placed: Vec<_> = scene.items().map(|(i, clip)| (i.rect, clip)).collect();
    assert_eq!(
        placed,
        vec![
            (rect(0.0, 20.0, 20.0, 20.0), Some(rect(0.0, 10.0, 100.0, 80.0))),
            (rect(0.0, 60.0, 20.0, 10.0), Some(rect(0.0, 0.0, 100.0, 100.0))),
            (rect(0.0, 200.0, 10.0, 10.0), None),
        ]
    );
}

#[test]
fn scroll_group_at_returns_the_innermost_group() {
    let mut scene = Scene::default();
    scene.begin_group(GroupId(1), rect(0.0, 0.0, 100.0, 100.0), PointD::default());
    scene.begin_group(GroupId(2), rect(10.0, 10.0, 20.0, 20.0), PointD::default());
    scene.end_group();
    scene.end_group();
    assert_eq!(scene.scroll_group_at(point(15.0, 15.0)), Some(GroupId(2)));
    assert_eq!(scene.scroll_group_at(point(50.0, 50.0)), Some(GroupId(1)));
    assert_eq!(scene.scroll_group_at(point(150.0, 50.0)), None);
}

#[test]
fn press_and_release_on_the_same_item_clicks_with_the_ctrl_of_the_press() {
    let scene = scene_of(button());
    let mut machine = PointerMachine::default();
    let press = PointerEvent::Down {
        button: PointerButton::Left,
        clicks: 1,
        ctrl: true,
        shift: false,
    };
    assert_eq!(machine.handle(&scene, press, point(5.0, 5.0)), Outcome::Pressed(id(0)));
    assert_eq!(machine.pressed(), Some(id(0)));
    assert_eq!(
        machine.handle(&scene, PointerEvent::Up, point(6.0, 6.0)),
        Outcome::Click {
            id: id(0),
            at: point(6.0, 6.0),
            ctrl: true,
            shift: false,
        }
    );
    assert_eq!(machine.pressed(), None);

    machine.handle(&scene, down(1), point(5.0, 5.0));
    assert_eq!(
        machine.handle(&scene, PointerEvent::Up, point(500.0, 5.0)),
        Outcome::None
    );
    assert_eq!(machine.pressed(), None);
}

#[test]
fn disabled_and_label_items_give_nothing() {
    let mut disabled = item(0, rect(0.0, 0.0, 100.0, 20.0), button());
    disabled.enabled = false;
    let mut scene = Scene::default();
    scene.push(disabled);
    let label = scene_of(ItemKind::Label { text: "l".to_owned() });
    for scene in [&scene, &label] {
        let mut machine = PointerMachine::default();
        assert_eq!(machine.handle(scene, down(1), point(5.0, 5.0)), Outcome::None);
        assert_eq!(machine.handle(scene, PointerEvent::Up, point(5.0, 5.0)), Outcome::None);
    }
}

#[test]
fn slider_drag_starts_past_the_threshold_and_ends_with_drag_end() {
    let scene = scene_of(slider());
    let mut machine = PointerMachine::default();
    machine.handle(&scene, down(1), point(10.0, 5.0));
    assert_eq!(
        machine.handle(&scene, PointerEvent::Move, point(13.0, 8.0)),
        Outcome::None
    );
    assert_eq!(
        machine.handle(&scene, PointerEvent::Move, point(14.0, 5.0)),
        Outcome::Drag {
            id: id(0),
            from: point(10.0, 5.0),
            at: point(14.0, 5.0)
        }
    );
    // Once dragging, coming back to the start still drags.
    assert!(matches!(
        machine.handle(&scene, PointerEvent::Move, point(10.0, 5.0)),
        Outcome::Drag { .. }
    ));
    assert_eq!(
        machine.handle(&scene, PointerEvent::Up, point(300.0, 90.0)),
        Outcome::DragEnd {
            id: id(0),
            at: point(300.0, 90.0)
        }
    );
}

#[test]
fn cancel_in_a_drag_reports_drag_cancel_and_the_next_up_is_nothing() {
    let scene = scene_of(slider());
    let mut machine = PointerMachine::default();
    machine.handle(&scene, down(1), point(10.0, 5.0));
    machine.handle(&scene, PointerEvent::Move, point(30.0, 5.0));
    assert_eq!(
        machine.handle(&scene, PointerEvent::Cancel, point(30.0, 5.0)),
        Outcome::DragCancel(id(0))
    );
    assert_eq!(
        machine.handle(&scene, PointerEvent::Up, point(30.0, 5.0)),
        Outcome::None
    );

    machine.handle(&scene, down(1), point(10.0, 5.0));
    assert_eq!(
        machine.handle(&scene, PointerEvent::Cancel, point(10.0, 5.0)),
        Outcome::None
    );
    assert_eq!(machine.pressed(), None);
}

#[test]
fn double_click_on_a_slider_or_thumbnail_and_no_click_on_its_release() {
    let thumbnail = ItemKind::Thumbnail {
        path: "a.jpg".to_owned(),
        selected: false,
        current: false,
        marked: false,
    };
    for kind in [slider(), thumbnail] {
        let scene = scene_of(kind);
        let mut machine = PointerMachine::default();
        machine.handle(&scene, down(1), point(5.0, 5.0));
        machine.handle(&scene, PointerEvent::Up, point(5.0, 5.0));
        assert_eq!(
            machine.handle(&scene, down(2), point(5.0, 5.0)),
            Outcome::DoubleClick(id(0))
        );
        assert_eq!(machine.handle(&scene, PointerEvent::Up, point(5.0, 5.0)), Outcome::None);
    }
    let scene = scene_of(button());
    let mut machine = PointerMachine::default();
    machine.handle(&scene, down(2), point(5.0, 5.0));
    assert_eq!(
        machine.handle(&scene, PointerEvent::Up, point(5.0, 5.0)),
        Outcome::Click {
            id: id(0),
            at: point(5.0, 5.0),
            ctrl: false,
            shift: false,
        }
    );
}

fn thumbnail(path: &str) -> ItemKind {
    ItemKind::Thumbnail {
        path: path.to_owned(),
        selected: false,
        current: false,
        marked: false,
    }
}

/// Press and release at `at`; returns both answers.
fn press_release(machine: &mut PointerMachine, scene: &Scene, clicks: u32, ctrl: bool, x: f64) -> (Outcome, Outcome) {
    let press = PointerEvent::Down {
        button: PointerButton::Left,
        clicks,
        ctrl,
        shift: false,
    };
    (
        machine.handle(scene, press, point(x, 5.0)),
        machine.handle(scene, PointerEvent::Up, point(x, 5.0)),
    )
}

#[test]
fn fast_second_ctrl_click_is_a_click_not_a_double_click() {
    let scene = scene_of(thumbnail("a.jpg"));
    let mut machine = PointerMachine::default();
    let click = (
        Outcome::Pressed(id(0)),
        Outcome::Click {
            id: id(0),
            at: point(5.0, 5.0),
            ctrl: true,
            shift: false,
        },
    );
    assert_eq!(press_release(&mut machine, &scene, 1, true, 5.0), click);
    assert_eq!(press_release(&mut machine, &scene, 2, true, 5.0), click);
    // A plain press right after a Ctrl+click is not the second half of a double click either.
    assert_eq!(
        press_release(&mut machine, &scene, 3, false, 5.0).0,
        Outcome::Pressed(id(0))
    );
}

#[test]
fn shift_click_carries_shift_and_is_never_part_of_a_double_click() {
    let scene = scene_of(thumbnail("a.jpg"));
    let mut machine = PointerMachine::default();
    let shift_press = |clicks| PointerEvent::Down {
        button: PointerButton::Left,
        clicks,
        ctrl: false,
        shift: true,
    };
    let shift_click = Outcome::Click {
        id: id(0),
        at: point(5.0, 5.0),
        ctrl: false,
        shift: true,
    };
    for clicks in [1, 2] {
        assert_eq!(
            machine.handle(&scene, shift_press(clicks), point(5.0, 5.0)),
            Outcome::Pressed(id(0))
        );
        assert_eq!(machine.handle(&scene, PointerEvent::Up, point(5.0, 5.0)), shift_click);
    }
    // Neither a plain press after a Shift+click nor a Shift press after a plain click is a double click.
    assert_eq!(
        press_release(&mut machine, &scene, 3, false, 5.0).0,
        Outcome::Pressed(id(0))
    );
    assert_eq!(
        machine.handle(&scene, shift_press(4), point(5.0, 5.0)),
        Outcome::Pressed(id(0))
    );
}

#[test]
fn double_click_needs_the_click_before_it_on_the_same_photo() {
    let mut two = Scene::default();
    two.push(item(0, rect(0.0, 0.0, 10.0, 10.0), thumbnail("a.jpg")));
    two.push(item(1, rect(10.0, 0.0, 10.0, 10.0), thumbnail("b.jpg")));
    let mut machine = PointerMachine::default();
    // Across the shared edge of two cells.
    press_release(&mut machine, &two, 1, false, 9.0);
    assert_eq!(
        press_release(&mut machine, &two, 2, false, 10.0),
        (
            Outcome::Pressed(id(1)),
            Outcome::Click {
                id: id(1),
                at: point(10.0, 5.0),
                ctrl: false,
                shift: false,
            }
        )
    );
    // The same id now shows another photo.
    let mut machine = PointerMachine::default();
    press_release(&mut machine, &scene_of(thumbnail("a.jpg")), 1, false, 5.0);
    let rebuilt = scene_of(thumbnail("b.jpg"));
    assert_eq!(
        press_release(&mut machine, &rebuilt, 2, false, 5.0).0,
        Outcome::Pressed(id(0))
    );
    // A press on nothing in between ends the chain.
    press_release(&mut machine, &rebuilt, 1, false, 500.0);
    assert_eq!(
        press_release(&mut machine, &rebuilt, 3, false, 5.0).0,
        Outcome::Pressed(id(0))
    );
}

#[test]
fn ctrl_wheel_rest_is_dropped_on_reversal_and_on_another_group() {
    let mut scene = Scene::default();
    scene.begin_group(GroupId(1), rect(0.0, 0.0, 10.0, 10.0), PointD::default());
    scene.end_group();
    scene.begin_group(GroupId(2), rect(10.0, 0.0, 10.0, 10.0), PointD::default());
    scene.end_group();
    let mut machine = PointerMachine::default();
    let wheel = |delta| PointerEvent::Wheel { delta, ctrl: true };
    let (first, second) = (point(5.0, 5.0), point(15.0, 5.0));
    assert_eq!(machine.handle(&scene, wheel(60), first), Outcome::None);
    assert_eq!(
        machine.handle(&scene, wheel(-120), first),
        Outcome::Resize {
            group: GroupId(1),
            steps: -1
        }
    );
    assert_eq!(machine.handle(&scene, wheel(100), first), Outcome::None);
    assert_eq!(machine.handle(&scene, wheel(20), second), Outcome::None);
}

#[test]
fn right_click_gives_context_on_release() {
    let scene = scene_of(button());
    let mut machine = PointerMachine::default();
    let press = PointerEvent::Down {
        button: PointerButton::Right,
        clicks: 1,
        ctrl: false,
        shift: false,
    };
    assert_eq!(machine.handle(&scene, press, point(5.0, 5.0)), Outcome::None);
    assert_eq!(
        machine.handle(&scene, PointerEvent::Up, point(5.0, 5.0)),
        Outcome::Context {
            id: id(0),
            at: point(5.0, 5.0)
        }
    );
}

#[test]
fn second_button_while_pressed_is_ignored() {
    let scene = scene_of(button());
    let mut machine = PointerMachine::default();
    machine.handle(&scene, down(1), point(5.0, 5.0));
    let right = PointerEvent::Down {
        button: PointerButton::Right,
        clicks: 1,
        ctrl: false,
        shift: false,
    };
    assert_eq!(machine.handle(&scene, right, point(5.0, 5.0)), Outcome::None);
    assert!(matches!(
        machine.handle(&scene, PointerEvent::Up, point(5.0, 5.0)),
        Outcome::Click { .. }
    ));
}

#[test]
fn wheel_over_nested_groups_scrolls_the_innermost() {
    let mut scene = Scene::default();
    scene.begin_group(GroupId(1), rect(0.0, 0.0, 100.0, 100.0), PointD::default());
    scene.begin_group(GroupId(2), rect(0.0, 0.0, 50.0, 50.0), PointD::default());
    scene.push(item(0, rect(0.0, 0.0, 20.0, 20.0), button()));
    let mut machine = PointerMachine::default();
    let wheel = |delta| PointerEvent::Wheel { delta, ctrl: false };
    assert_eq!(
        machine.handle(&scene, wheel(-120), point(10.0, 10.0)),
        Outcome::Scroll {
            group: GroupId(2),
            delta: 48.0
        }
    );
    assert_eq!(
        machine.handle(&scene, wheel(60), point(70.0, 70.0)),
        Outcome::Scroll {
            group: GroupId(1),
            delta: -24.0
        }
    );
    assert_eq!(machine.handle(&scene, wheel(120), point(200.0, 10.0)), Outcome::None);
    machine.handle(&scene, down(1), point(10.0, 10.0));
    assert_eq!(machine.handle(&scene, wheel(120), point(10.0, 10.0)), Outcome::None);
}

#[test]
fn ctrl_wheel_accumulates_small_deltas_into_steps() {
    let mut scene = Scene::default();
    scene.begin_group(GroupId(3), rect(0.0, 0.0, 100.0, 100.0), PointD::default());
    let mut machine = PointerMachine::default();
    let wheel = |delta| PointerEvent::Wheel { delta, ctrl: true };
    let at = point(1.0, 1.0);
    assert_eq!(machine.handle(&scene, wheel(40), at), Outcome::None);
    assert_eq!(machine.handle(&scene, wheel(40), at), Outcome::None);
    assert_eq!(
        machine.handle(&scene, wheel(40), at),
        Outcome::Resize {
            group: GroupId(3),
            steps: 1
        }
    );
    assert_eq!(
        machine.handle(&scene, wheel(-240), at),
        Outcome::Resize {
            group: GroupId(3),
            steps: -2
        }
    );
    machine.handle(&scene, wheel(100), at);
    assert!(matches!(
        machine.handle(&scene, wheel(i32::MAX), at),
        Outcome::Resize { .. }
    ));
}
