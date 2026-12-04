//! P-487: the window's GPU image cache clears itself when the surface recreates its device (C# `GpuImageCache` ctor: `surface.DeviceRecreated +=
//! OnDeviceRecreated`, `GpuImageCache.cs` 60 and 290). Every test goes through `MainWindow::attach_renderer` and never forwards the event itself, so
//! it fails when the production wiring is missing. Native: a real UI thread, a hidden (never shown) shell window and a WARP offscreen surface; the
//! loss is the `EndDraw` fault seam or `recreate_device`. `render_now` is synchronous; no sleeps.
#![cfg(windows)]

#[path = "../../pr-app/tests/file_action_fakes/mod.rs"]
mod file_action_fakes;
#[path = "common/main_window_fixture.rs"]
mod main_window_fixture;
#[path = "common/main_window_frame_fixture.rs"]
mod main_window_frame_fixture;
#[path = "common/main_window_viewing_fixture.rs"]
mod main_window_viewing_fixture;
#[path = "common/shell_window_fixture.rs"]
mod shell_window_fixture;
mod support {
    #[path = "../../../pr-app/tests/support/main_env.rs"]
    pub mod main_env;
    #[path = "../../../pr-app/tests/support/presenter_fakes.rs"]
    pub mod presenter_fakes;
    #[path = "../../../pr-app/tests/support/preview_fakes.rs"]
    pub mod preview_fakes;
}
#[path = "common/ui_thread.rs"]
mod ui_thread;

use std::rc::Rc;
use std::sync::Arc;

use main_window_fixture::{Built, finish, run, start_ui};
use main_window_frame_fixture::inject_device_loss;
use main_window_viewing_fixture::{built_with_renderer, solid};
use pr_app::viewmodels::main::ChangeSet;
use pr_imaging::decode_types::PlatformImage;
use pr_platform_win::host::main_window::core::WindowImageCache;
use pr_platform_win::render::device::DeviceResources;

fn cache_of(built: &Built) -> Rc<WindowImageCache> {
    built.window.image_cache().expect("attach_renderer made the cache")
}

fn resources_of(built: &Built) -> Rc<DeviceResources> {
    built
        .window
        .with_surface(|surface| Rc::clone(surface.resources()))
        .expect("a surface that is not being drawn")
}

/// The cumulative `skipped_image_draws` of the window's draw context (read through an otherwise empty frame).
fn skipped_image_draws(built: &Built) -> i64 {
    built
        .window
        .with_surface(|surface| {
            let skipped = surface.begin_draw_context().expect("begin draw").skipped_image_draws();
            surface.end_draw_and_present().expect("present");
            skipped
        })
        .expect("a surface that is not being drawn")
}

// C#: GpuImageCache.OnDeviceRecreated (`Clear()`), reached from a frame whose EndDraw lost the device.
#[test]
#[ignore = "native: needs desktop"]
fn device_loss_clears_the_window_gpu_cache() {
    let ui = start_ui();
    run(&ui, || {
        let b = built_with_renderer();
        b.window.render_now();
        let cache = cache_of(&b);
        let resources = resources_of(&b);
        let baseline = resources.live_bitmap_count();
        let pixels = solid(64, 5);
        cache.get_or_upload_tiled(&pixels).expect("upload");
        assert_eq!(cache.inner().count(), 1, "precondition: the image is cached");
        assert!(
            resources.live_bitmap_count() > baseline,
            "precondition: a bitmap exists"
        );
        assert_eq!(resources.generation(), 0);

        inject_device_loss(&b.window);
        b.window.render_now();

        assert_eq!(resources.generation(), 1, "the frame lost the device exactly once");
        assert_eq!(cache.inner().count(), 0, "the cache cleared itself");
        assert_eq!(cache.inner().total_gpu_bytes(), 0);
        assert_eq!(
            resources.live_bitmap_count(),
            baseline,
            "the old bitmaps are given back"
        );
        let again = cache.get_or_upload_tiled(&pixels).expect("upload again");
        assert!(again.is_drawable(1), "the image is uploaded for the new device");
    });
    finish(ui);
}

// C#: the end-to-end effect of the same subscription: the frame after a device loss uploads the current image again and draws it.
#[test]
#[ignore = "native: needs desktop"]
fn the_current_image_is_drawn_again_after_device_loss() {
    let ui = start_ui();
    run(&ui, || {
        let b = built_with_renderer();
        let image = solid(64, 7);
        b.hub.raise(Some(&PlatformImage::Pixels(Arc::clone(&image))), true);
        b.window.apply_changes(&ChangeSet::default());
        b.window.render_now();
        let cache = cache_of(&b);
        let resources = resources_of(&b);
        assert!(
            cache.inner().contains(image.id()),
            "precondition: the frame uploaded the image"
        );

        inject_device_loss(&b.window);
        b.window.render_now(); // the frame that loses the device
        assert_eq!(resources.generation(), 1, "the frame lost the device exactly once");
        let skipped = skipped_image_draws(&b);

        b.window.render_now();

        let current = b
            .window
            .composer()
            .expect("composer")
            .current()
            .expect("a current image");
        assert_eq!(current.id(), image.id());
        // Checked BEFORE any `get_or_upload` of the test: the frame itself put the entry there.
        assert!(cache.inner().contains(current.id()));
        assert!(cache.inner().is_fully_uploaded(current.id()));
        assert_eq!(skipped_image_draws(&b), skipped, "the frame did not skip the image");
        let entry = cache.get_or_upload_tiled(&current).expect("the cached entry");
        assert!(
            entry.is_drawable(resources.generation()),
            "the entry belongs to the new device"
        );
    });
    finish(ui);
}

// C#: D2DRenderSurface.RecreateDevice raises DeviceRecreated for every caller (the resize / failed-buffers path uses it too).
#[test]
#[ignore = "native: needs desktop"]
fn a_recreate_outside_present_also_clears_the_cache() {
    let ui = start_ui();
    run(&ui, || {
        let b = built_with_renderer();
        let cache = cache_of(&b);
        let resources = resources_of(&b);
        let baseline = resources.live_bitmap_count();
        cache.get_or_upload_tiled(&solid(64, 9)).expect("upload");
        assert_eq!(cache.inner().count(), 1, "precondition: the image is cached");
        assert!(
            resources.live_bitmap_count() > baseline,
            "precondition: a bitmap exists"
        );

        b.window
            .with_surface(|surface| surface.recreate_device())
            .expect("a surface that is not being drawn")
            .expect("recreate");

        assert_eq!(resources.generation(), 1);
        assert_eq!(cache.inner().count(), 0, "the cache cleared itself");
        assert_eq!(resources.live_bitmap_count(), baseline, "no image bitmap is left");
    });
    finish(ui);
}

// Release order after a device loss: the cache goes before the surface, nothing is released twice or leaked.
#[test]
#[ignore = "native: needs desktop"]
fn dispose_after_a_device_loss_releases_everything() {
    let ui = start_ui();
    run(&ui, || {
        let b = built_with_renderer();
        let resources = resources_of(&b);
        let pixels = solid(64, 11);
        cache_of(&b).get_or_upload_tiled(&pixels).expect("upload");
        inject_device_loss(&b.window);
        b.window.render_now();
        assert_eq!(resources.generation(), 1);
        cache_of(&b).get_or_upload_tiled(&pixels).expect("upload again");

        b.window.dispose();

        assert_eq!(resources.live_bitmap_count(), 0);
    });
    finish(ui);
}
