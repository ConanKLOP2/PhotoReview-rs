//! Rust-only (Lightroom C3): wheel, drag and zoom commands over the Compare view go to the shared compare view, never to
//! the single view's `ViewerState`. Fakes only (`common/shell_input_dispatch_fixture.rs`).
#![cfg(windows)]

#[path = "common/shell_input_dispatch_fixture.rs"]
mod fixture;
#[path = "common/viewing_fakes.rs"]
mod viewing_fakes;

use fixture::{Rig, RigOptions};
use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::{PointD, RectD};
use pr_app::input::review_command::ReviewCommand;
use pr_app::viewmodels::compare_view::{CompareGesture, CompareRequest};
use pr_platform_win::shell_input::native::MK_LBUTTON;
use pr_platform_win::shell_viewing::compare::{CompareSide, layout};
use pr_platform_win::win32::messages::{WM_CAPTURECHANGED, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MOUSEMOVE, WM_MOUSEWHEEL};

const MKL: usize = MK_LBUTTON as usize;

fn compare_rig() -> Rig {
    let rig = Rig::new();
    rig.host.is_compare_visible.set(true);
    rig
}

fn requests(rig: &Rig) -> Vec<CompareRequest> {
    rig.host.compare_requests.borrow().clone()
}

fn gestures(rig: &Rig) -> Vec<CompareGesture> {
    requests(rig).iter().map(|request| request.gesture).collect()
}

/// A screen-pixel point in the middle of a cell (the fake window maps screen to client one to one at 100 %).
fn middle(rig: &Rig, side: CompareSide) -> (i32, i32) {
    let client = rig.window.client_size.get();
    let size = pr_app::input::primitives::SizeD {
        width: client.width,
        height: client.height,
    };
    let content = layout::content_above(size, side, rig.host.compare_bottom.get());
    (
        (content.x + content.width / 2.0) as i32,
        (content.y + content.height / 2.0) as i32,
    )
}

#[test]
fn zoom_commands_go_to_the_compare_view_and_leave_the_single_view_alone() {
    let rig = compare_rig();
    let zoom = rig.viewer.borrow().zoom();
    let fit = rig.viewer.borrow().is_fit();

    for command in [
        ReviewCommand::ZOOM_IN,
        ReviewCommand::ZOOM_OUT,
        ReviewCommand::ZOOM_ACTUAL_SIZE,
        ReviewCommand::TOGGLE_FIT,
        ReviewCommand::FIT_HEIGHT,
    ] {
        rig.input.execute(command);
    }
    rig.input.set_click_zoom_level(200);
    rig.input.apply_fit();
    rig.drain();

    assert_eq!(
        gestures(&rig),
        [
            CompareGesture::ZoomIn,
            CompareGesture::ZoomOut,
            CompareGesture::ActualSize,
            CompareGesture::Fit,
            CompareGesture::FitHeight,
            CompareGesture::Level(200),
            CompareGesture::Fit,
        ]
    );
    // Both cells are given, and the commands work through the selected one.
    assert!(requests(&rig).iter().all(|request| request.acting.is_none()));
    assert!(requests(&rig)[0].contents[0].x < requests(&rig)[0].contents[1].x);
    assert_eq!(rig.viewer.borrow().zoom(), zoom);
    assert_eq!(rig.viewer.borrow().is_fit(), fit);
    assert!(rig.host.commands.borrow().is_empty());
}

#[test]
fn basic_mode_has_no_compare_zoom_wheel_or_drag() {
    let rig = compare_rig();
    rig.host.basic.set(true);
    rig.host.compare_pannable.set(true);
    let (x, y) = middle(&rig, CompareSide::Right);

    rig.wheel(WM_MOUSEWHEEL, 120, x, y, true);
    for command in [
        ReviewCommand::ZOOM_IN,
        ReviewCommand::TOGGLE_FIT,
        ReviewCommand::FIT_HEIGHT,
    ] {
        rig.input.execute(command);
    }
    // The zoom entries of the menu.
    rig.input.apply_fit();
    rig.input.set_click_zoom_level(200);
    rig.mouse(WM_LBUTTONDOWN, x, y, MKL);
    rig.mouse(WM_MOUSEMOVE, x + 80, y + 40, MKL);
    rig.mouse(WM_LBUTTONUP, x + 80, y + 40, 0);
    rig.drain();

    assert_eq!(gestures(&rig), []);
    // The press still chooses the cell, as before.
    assert_eq!(rig.host.compare_selections.borrow().len(), 1);
}

#[test]
fn the_wheel_zooms_through_the_cell_under_the_cursor() {
    let rig = compare_rig();
    let zoom = rig.viewer.borrow().zoom();
    let (x, y) = middle(&rig, CompareSide::Right);

    rig.wheel(WM_MOUSEWHEEL, 120, x, y, true);
    rig.wheel(WM_MOUSEWHEEL, -120, x, y, true);

    assert_eq!(gestures(&rig), [CompareGesture::ZoomIn, CompareGesture::ZoomOut]);
    for request in requests(&rig) {
        assert_eq!(request.acting, Some(1));
        assert_eq!(
            request.anchor,
            Some(PointD {
                x: f64::from(x),
                y: f64::from(y)
            })
        );
    }
    assert_eq!(rig.viewer.borrow().zoom(), zoom);
    assert_eq!(rig.host.nexts.get() + rig.host.previouses.get(), 0);
}

// Rust-only (image area): the compare cells are laid out in the area, so the same spot of a cell gives the same request.
#[test]
fn with_an_image_area_the_wheel_request_is_the_one_of_a_window_of_the_area_size() {
    let plain = Rig::with(RigOptions {
        client_width: 600.0,
        client_height: 400.0,
        ..RigOptions::default()
    });
    let moved = Rig::with(RigOptions {
        area: Some(RectD {
            x: 200.0,
            y: 100.0,
            width: 600.0,
            height: 400.0,
        }),
        ..RigOptions::default()
    });
    for rig in [&plain, &moved] {
        rig.host.is_compare_visible.set(true);
    }
    let (x, y) = middle(&plain, CompareSide::Right);

    plain.wheel(WM_MOUSEWHEEL, 120, x, y, true);
    moved.wheel(WM_MOUSEWHEEL, 120, x + 200, y + 100, true);

    let (expected, actual) = (requests(&plain), requests(&moved));
    assert_eq!(expected.len(), 1);
    assert_eq!(actual.len(), 1);
    assert_eq!(actual[0].contents, expected[0].contents);
    assert_eq!(actual[0].acting, expected[0].acting);
    assert_eq!(actual[0].anchor, expected[0].anchor);
}

#[test]
fn a_click_at_fit_only_selects_the_cell() {
    let rig = compare_rig();
    let (x, y) = middle(&rig, CompareSide::Right);

    let (handled, _) = rig.mouse(WM_LBUTTONDOWN, x, y, MKL);
    rig.mouse(WM_MOUSEMOVE, x + 40, y, MKL);
    rig.mouse(WM_LBUTTONUP, x + 40, y, 0);

    assert!(!handled);
    assert_eq!(*rig.host.compare_selections.borrow(), [false]);
    assert!(gestures(&rig).is_empty());
    assert!(!rig.window.captured.get());
}

#[test]
fn a_drag_on_a_zoomed_photo_pans_past_the_threshold_and_a_click_does_not() {
    let rig = compare_rig();
    rig.host.compare_pannable.set(true);
    let (x, y) = middle(&rig, CompareSide::Left);

    rig.mouse(WM_LBUTTONDOWN, x, y, MKL);
    assert!(rig.window.captured.get());
    rig.mouse(WM_MOUSEMOVE, x + 1, y, MKL);
    rig.mouse(WM_LBUTTONUP, x + 1, y, 0);
    assert!(gestures(&rig).is_empty(), "a click without a drag only selects");
    assert!(!rig.window.captured.get());

    rig.mouse(WM_LBUTTONDOWN, x, y, MKL);
    rig.mouse(WM_MOUSEMOVE, x + 30, y + 10, MKL);
    rig.mouse(WM_MOUSEMOVE, x + 35, y + 10, MKL);
    rig.mouse(WM_LBUTTONUP, x + 35, y + 10, 0);
    rig.mouse(WM_MOUSEMOVE, x + 90, y, MKL);

    assert_eq!(
        gestures(&rig),
        [
            CompareGesture::Pan(PointD { x: 30.0, y: 10.0 }),
            CompareGesture::Pan(PointD { x: 5.0, y: 0.0 }),
        ]
    );
    assert!(requests(&rig).iter().all(|request| request.acting == Some(0)));
    assert_eq!(*rig.host.compare_selections.borrow(), [true, true]);
    assert!(!rig.window.captured.get());
}

#[test]
fn a_lost_capture_ends_the_compare_drag() {
    let rig = compare_rig();
    rig.host.compare_pannable.set(true);
    let (x, y) = middle(&rig, CompareSide::Left);

    rig.mouse(WM_LBUTTONDOWN, x, y, MKL);
    rig.send(WM_CAPTURECHANGED, 0, 0);
    rig.mouse(WM_MOUSEMOVE, x + 30, y, MKL);

    assert!(gestures(&rig).is_empty());
}

#[test]
fn a_touchpad_swipe_pans_only_when_the_cell_under_the_cursor_can() {
    for (pannable, over, pans) in [(1, CompareSide::Right, true), (0, CompareSide::Right, false)] {
        let rig = Rig::configured(|s| s.touchpad_swipe_enabled = true);
        rig.host.is_compare_visible.set(true);
        rig.host.compare_pannable_side.set(Some(pannable));
        let (x, y) = middle(&rig, over);

        rig.wheel(WM_MOUSEWHEEL, 30, x, y, false);

        let requests = requests(&rig);
        assert_eq!(requests.len(), usize::from(pans), "pannable cell {pannable}");
        for request in requests {
            assert!(matches!(request.gesture, CompareGesture::Pan(_)));
            assert_eq!(request.acting, Some(1));
        }
    }
}

// ---- survey (Rust-only, C8) --------------------------------------------------------------------------------------------------------------

/// The survey of `cells` photos on screen.
fn survey_rig(cells: usize) -> Rig {
    let rig = compare_rig();
    rig.host.survey_cells.set(Some(cells));
    rig
}

/// The border box of the survey cell `index`.
fn survey_cell(rig: &Rig, cells: usize, index: usize) -> pr_app::input::primitives::RectD {
    let client = rig.window.client_size.get();
    let size = pr_app::input::primitives::SizeD {
        width: client.width,
        height: client.height,
    };
    layout::cell_above(size, cells, index, rig.host.compare_bottom.get())
}

#[test]
fn a_click_selects_the_survey_cell_of_three_and_of_four() {
    for cells in [3, 4] {
        let rig = survey_rig(cells);
        for index in 0..cells {
            let cell = survey_cell(&rig, cells, index);
            let (x, y) = ((cell.x + cell.width / 2.0) as i32, (cell.y + cell.height / 2.0) as i32);
            let (handled, _) = rig.mouse(WM_LBUTTONDOWN, x, y, MKL);
            rig.mouse(WM_LBUTTONUP, x, y, 0);
            assert!(!handled);
        }

        assert_eq!(*rig.host.survey_selections.borrow(), (0..cells).collect::<Vec<_>>());
        assert!(rig.host.compare_selections.borrow().is_empty());
        assert!(gestures(&rig).is_empty());
        assert!(!rig.window.captured.get());
    }
}

#[test]
fn a_click_in_a_gap_selects_nothing() {
    let rig = survey_rig(3);
    let cell = survey_cell(&rig, 3, 0);
    let (x, y) = (
        (cell.x + cell.width + layout::CELL_MARGIN) as i32,
        (cell.y + cell.height / 2.0) as i32,
    );

    rig.mouse(WM_LBUTTONDOWN, x, y, MKL);

    assert!(rig.host.survey_selections.borrow().is_empty());
    assert!(rig.host.compare_selections.borrow().is_empty());
}

#[test]
fn survey_keys_reach_the_host_as_survey_commands() {
    let rig = survey_rig(3);

    for key in [KeyId::RIGHT, KeyId::LEFT, KeyId::BACK, KeyId::N] {
        assert!(rig.key_down(key, false, false).0, "{key:?}");
    }
    rig.host.survey_cells.set(Some(0));
    rig.host.is_compare_visible.set(false);
    rig.key_down(KeyId::S, false, false);
    rig.key_down(KeyId::S, true, false);

    assert_eq!(
        rig.host.commands_snapshot(),
        [
            ReviewCommand::SURVEY_NEXT,
            ReviewCommand::SURVEY_PREVIOUS,
            ReviewCommand::SURVEY_DROP,
            ReviewCommand::TOGGLE_SURVEY,
            ReviewCommand::MARK_FOR_SURVEY,
        ]
    );
}

#[test]
fn a_held_escape_leaves_the_survey_and_does_not_close_the_window() {
    let rig = survey_rig(3);

    rig.key_down(KeyId::ESCAPE, false, false);
    rig.host.survey_cells.set(Some(0));
    rig.host.is_compare_visible.set(false);
    assert!(rig.key_down(KeyId::ESCAPE, true, false).0);
    assert!(rig.key_down(KeyId::ESCAPE, true, false).0);
    assert_eq!(rig.host.commands_snapshot(), [ReviewCommand::TOGGLE_SURVEY]);

    // A new press closes as before.
    rig.key_down(KeyId::ESCAPE, false, false);
    assert_eq!(
        rig.host.commands_snapshot(),
        [ReviewCommand::TOGGLE_SURVEY, ReviewCommand::CLOSE]
    );
}
