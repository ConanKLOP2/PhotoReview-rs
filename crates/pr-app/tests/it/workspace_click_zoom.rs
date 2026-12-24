//! The mouse click of a workspace Loupe or Develop and the workspace `Z` key (`docs/WORKSPACE-PLAN.md`, 1.7). Rust-only.

// Each integration binary uses a different subset of the shared fixture.
#[allow(dead_code)]
use crate::common::pointer_fixture;

use pointer_fixture::{Fixture, point};
use pr_app::input::pointer::PointerStep;
use pr_app::input::primitives::PointerButton;

/// Click-to-zoom off and a click zoom of 200 %: the workspace must ignore both.
fn fixture() -> Fixture {
    let mut f = Fixture::new();
    f.settings.click_to_zoom_enabled = false;
    f.settings.click_zoom_percent = 200;
    f.settings.kinetic_pan_enabled = false;
    f
}

fn click(f: &mut Fixture, x: f64, y: f64) -> bool {
    let mut taken = false;
    f.run(|c, ctx| {
        taken = c.on_image_press(ctx, PointerButton::Left, 1, point(x, y), 0);
        PointerStep::Done
    });
    f.run(|c, ctx| c.on_image_release(ctx, point(x, y), 10).step);
    taken
}

#[test]
fn a_workspace_click_toggles_fit_and_actual_size_without_writing_the_setting() {
    let mut f = fixture();
    f.controller.set_workspace_click(true);

    assert!(click(&mut f, 50.0, 50.0));
    assert!(!f.viewer.is_fit());
    assert!((f.viewer.zoom() - 1.0).abs() < 1e-9);
    assert_eq!(f.commands.fits, 0);

    assert!(click(&mut f, 50.0, 50.0));
    assert_eq!(f.commands.fits, 1, "the second click goes back to Fit");
    assert!(!f.settings.click_to_zoom_enabled);
    assert_eq!(f.settings.click_zoom_percent, 200);
}

#[test]
fn without_the_workspace_click_the_setting_decides() {
    let mut f = fixture();
    f.controller.set_workspace_click(true);
    f.controller.set_workspace_click(false);

    assert!(
        !click(&mut f, 50.0, 50.0),
        "Fit, click to zoom off: the press is not tracked"
    );
    assert!(f.viewer.is_fit());
}

#[test]
fn a_workspace_drag_pans_and_does_not_zoom() {
    let mut f = fixture();
    f.controller.set_workspace_click(true);
    f.viewer.set_zoom(2.0);
    f.surface.extent_width = 4000.0;
    f.surface.extent_height = 3000.0;
    f.surface.horizontal = 500.0;
    f.surface.vertical = 400.0;

    f.run(|c, ctx| {
        c.on_image_press(ctx, PointerButton::Left, 1, point(100.0, 100.0), 0);
        c.on_image_move(ctx, true, point(40.0, 100.0), 10);
        c.on_image_release(ctx, point(40.0, 100.0), 20).step
    });

    assert!(!f.surface.scrolls.is_empty());
    assert!((f.viewer.zoom() - 2.0).abs() < 1e-9);
}

#[test]
fn toggle_actual_size_goes_to_one_hundred_percent_and_back() {
    let mut f = fixture();
    f.surface.pointer = Some(point(10.0, 20.0));

    f.run(|c, ctx| c.toggle_actual_size(ctx));
    assert!((f.viewer.zoom() - 1.0).abs() < 1e-9);
    assert!(!f.viewer.is_fit());

    f.run(|c, ctx| c.toggle_actual_size(ctx));
    assert_eq!(f.commands.fits, 1);
}

#[test]
fn toggle_actual_size_without_images_does_nothing() {
    let mut f = fixture();
    f.commands.has_images = false;

    f.run(|c, ctx| c.toggle_actual_size(ctx));

    assert!(f.viewer.is_fit());
    assert_eq!(f.commands.fits, 0);
}
