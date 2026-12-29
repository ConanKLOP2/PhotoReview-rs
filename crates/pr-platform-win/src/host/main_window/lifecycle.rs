//! Port of `PhotoReview.Shell.Win32/ShellMainWindow.cs` lines 226-452: forwarded-open members, layout and decode-box helpers, change handlers, window event handlers, closing, closed, `ReleaseRenderer` and `Dispose`.
//! The Rust view models return a `ChangeSet`, so the C# `PropertyChanged` subscriptions become ONE entry point, [`MainWindow::apply_changes`]; its fan-out order is fixed in [`fan_out_changes`] over the small [`ChangeSteps`] trait, so it can be pinned without a window.

use std::rc::Rc;
use std::sync::Arc;

use pr_app::coordinators::presenter::state::PresenterChanges;
use pr_app::coordinators::traits::IPreloadController;
use pr_app::coordinators::zoom_detail::WakeFn;
use pr_app::viewmodels::main::{ChangeSet, MainProperty, MainViewModel};
use pr_app::viewmodels::viewer_state::{ViewerChanges, ViewerProperty};
use pr_core::abstractions::{UiAction, UiPriority};
use pr_imaging::adaptive_preview::{InvalidPreviewArgument, calculate_target_decode_box};
use pr_imaging::decode_types::DecodeBox;
use pr_imaging::pixels::PixelBuffer;

use super::core::{
    FALLBACK_VIEWPORT_HEIGHT, FALLBACK_VIEWPORT_WIDTH, MainWindow, MainWindowError, MainWindowFeature, MainWindowInner,
    PREVIEW_QUALITY_MULTIPLIER, ViewportContent, coalesced_wake, post_to_window, unregister_window,
};
use crate::host::contracts::{CancelEventArgs, ShellWindowApi};
use crate::host::ui_dispatcher::Win32UiDispatcher;
use crate::win32::api::user32::show_window;
use crate::win32::messages::SW_RESTORE;
use crate::win32::startup::{is_iconic, set_foreground_window};

/// The wake function for the view model's `CompletionInbox`: ONE `Send` action while one is queued, found by "the current main window of the UI thread" (the inbox is built BEFORE the window exists).
/// A wake that finds no window is dropped; the first `pump_view_model` after the window exists drains whatever arrived.
pub fn view_model_wake(dispatcher: Win32UiDispatcher) -> WakeFn {
    coalesced_wake(dispatcher, None, UiPriority::Normal, MainWindowInner::pump_view_model)
}

// ---- the change fan-out ---------------------------------------------------------------------------------------------------------------------------

/// The steps of one change fan-out, as the window performs them (the window implements it over its own handlers; a test implements it with a recorder).
/// Every method runs with NO `RefCell` borrow of the view model or the viewer held by the caller.
pub trait ChangeSteps {
    /// C# `_disposed`: a disposed window ignores the whole fan-out.
    fn is_disposed(&self) -> bool;
    /// `on_image_changing(is_file_change)`.
    fn on_image_changing(&self, is_file_change: bool);
    /// `drain_pending_images()`.
    fn drain_pending_images(&self);
    /// `viewer.is_fit()` (a short borrow inside).
    fn viewer_is_fit(&self) -> bool;
    /// C# `_dispatcher.Post(UpdateFitSizeIfAlive, Render)`.
    fn post_update_fit_size(&self);
    /// C# `_window.SetTitle(_viewModel.FolderTitle)`.
    fn refresh_title(&self);
    /// `on_navigation_changed()`.
    fn on_navigation_changed(&self);
    /// The features' `on_current_index_changed(index)` with the current index.
    fn notify_current_index(&self);
    /// `on_viewer_fullscreen_changed()`.
    fn on_viewer_fullscreen_changed(&self);
    /// `on_viewer_changed()` (invalidate layout and frame).
    fn on_viewer_changed(&self);
    /// `on_compare_changed()`.
    fn on_compare_changed(&self);
    /// Every feature's `on_changes(changes)`.
    fn notify_features(&self, changes: &ChangeSet);
}

/// The fan-out of one `ChangeSet`, in the C# raise order of one view-model call; does nothing when the window is disposed.
///
/// 1. `image_changing` before any image is handled; 2. the images the hub reported during the call (and, for `CurrentImage` in Fit, the posted fit update);
/// 3. `FolderTitle`; 4. `CurrentIndex`; 5. the viewer (see [`fan_out_viewer`]); 6. the compare view model; 7. the features.
pub fn fan_out_changes(steps: &dyn ChangeSteps, changes: &ChangeSet) {
    if steps.is_disposed() {
        return;
    }
    if let Some(args) = changes.image_changing {
        steps.on_image_changing(args.is_file_change);
    }
    steps.drain_pending_images();
    if changes.main.contains(MainProperty::CurrentImage) && steps.viewer_is_fit() {
        steps.post_update_fit_size();
    }
    if changes.main.contains(MainProperty::FolderTitle) {
        steps.refresh_title();
    }
    if changes.main.contains(MainProperty::CurrentIndex) {
        steps.on_navigation_changed();
        steps.notify_current_index();
    }
    fan_out_viewer(steps, changes.viewer);
    // Rust-only (C8): the survey is drawn on the compare panel; its cells and images are reported by the presenter.
    if !changes.compare.is_empty() || changes.presenter.contains(PresenterChanges::SURVEY) {
        steps.on_compare_changed();
    }
    if !steps.is_disposed() {
        steps.notify_features(changes);
    }
}

/// The viewer part of the fan-out. C# order: the windowing handler of `IsFullscreen` (subscribed by `RegisterWindowing`, inside `RegisterFeatures`) runs BEFORE
/// the core's `OnViewerChanged` (subscribed after `RegisterFeatures`), so fullscreen first, then the generic invalidation.
pub fn fan_out_viewer(steps: &dyn ChangeSteps, viewer: ViewerChanges) {
    if viewer.is_empty() || steps.is_disposed() {
        return;
    }
    if viewer.contains(ViewerProperty::IsFullscreen) {
        steps.on_viewer_fullscreen_changed();
    }
    steps.on_viewer_changed();
}

/// [`ChangeSteps`] over the real window.
struct InnerSteps<'a>(&'a MainWindowInner);

impl ChangeSteps for InnerSteps<'_> {
    fn is_disposed(&self) -> bool {
        self.0.is_disposed()
    }

    fn on_image_changing(&self, is_file_change: bool) {
        self.0.on_image_changing(is_file_change);
    }

    fn drain_pending_images(&self) {
        self.0.drain_pending_images();
    }

    fn viewer_is_fit(&self) -> bool {
        self.0.viewer.borrow().is_fit()
    }

    fn post_update_fit_size(&self) {
        post_to_window(
            &self.0.dispatcher,
            self.0.id,
            UiPriority::Render,
            MainWindowInner::update_fit_size_if_alive,
        );
    }

    fn refresh_title(&self) {
        // The borrow ends before `set_title` (it sends `WM_SETTEXT` and re-enters the window procedure).
        let Ok(view_model) = self.0.view_model.try_borrow() else {
            // A modal command holds the view model: the title is refreshed by the fan-out of the command's own result.
            return;
        };
        let title = view_model.folder_title().to_owned();
        drop(view_model);
        if let Err(error) = self.0.window.set_title(&title) {
            self.0.log.error("SetWindowText failed", Some(&error));
        }
    }

    fn on_navigation_changed(&self) {
        self.0.on_navigation_changed();
    }

    fn notify_current_index(&self) {
        let Ok(view_model) = self.0.view_model.try_borrow() else {
            return;
        };
        let index = view_model.current_index();
        drop(view_model);
        for feature in self.0.feature_snapshot() {
            feature.on_current_index_changed(index);
        }
    }

    fn on_viewer_fullscreen_changed(&self) {
        self.0.on_viewer_fullscreen_changed();
    }

    fn on_viewer_changed(&self) {
        self.0.on_viewer_changed();
    }

    fn on_compare_changed(&self) {
        self.0.on_compare_changed();
    }

    fn notify_features(&self, changes: &ChangeSet) {
        for feature in self.0.feature_snapshot() {
            feature.on_changes(changes);
        }
    }
}

/// Stops the preload controller when dropped (C# `finally { (PreloadController as IDisposable)?.Dispose(); }`), also while a panic unwinds.
struct StopPreload(Option<Arc<dyn IPreloadController>>);

impl Drop for StopPreload {
    fn drop(&mut self) {
        if let Some(preload) = self.0.take() {
            preload.cancel();
            preload.dispose();
        }
    }
}

/// Clears a flag when dropped (the pump guard).
struct ClearOnDrop<'a>(&'a std::cell::Cell<bool>);

impl Drop for ClearOnDrop<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// The loop of the window's view-model pump: runs `round` until no nested call asked for another one (`again`), then `tail` with `pumping` clear again,
/// so that `tail` may pump or close the window. A call while `pumping` only sets `again` and runs neither. `round` returns false to stop at once.
pub fn run_pump(
    pumping: &std::cell::Cell<bool>,
    again: &std::cell::Cell<bool>,
    mut round: impl FnMut() -> bool,
    tail: impl FnOnce(),
) {
    if pumping.replace(true) {
        again.set(true);
        return;
    }
    {
        let _guard = ClearOnDrop(pumping);
        loop {
            again.set(false);
            if !round() || !again.get() {
                break;
            }
        }
    }
    tail();
}

/// Rust-only (P-521): how long the window stays minimised before the preview RAM cache is trimmed.
pub const MINIMISE_TRIM_DELAY: std::time::Duration = std::time::Duration::from_secs(60);

/// Rust-only (P-521): tells a delayed trim whether it is still wanted: a later [`Self::arm`] or [`Self::cancel`] retires it.
#[derive(Debug, Default)]
pub struct TrimDelay(std::cell::Cell<u64>);

impl TrimDelay {
    /// Starts a new delay and returns its token.
    pub fn arm(&self) -> u64 {
        self.cancel();
        self.0.get()
    }

    /// Retires every token handed out.
    pub fn cancel(&self) {
        self.0.set(self.0.get().wrapping_add(1));
    }

    /// Whether `token` belongs to the newest delay.
    pub fn is_current(&self, token: u64) -> bool {
        self.0.get() == token
    }
}

// ---- pure helpers -------------------------------------------------------------------------------------------------------------------------------

/// C# `UpdateTargetDecodeBox`'s calculation: the viewport size in DIP, where a side of 1 DIP or less (not measured yet) is replaced by the fallback (2200 x
/// 1400), at `dpi` and with the 15 % quality margin. `Err` only for an invalid `dpi` (C# throws; the caller logs and keeps the old box).
pub fn target_decode_box_for(
    viewport_width: f64,
    viewport_height: f64,
    dpi: f64,
) -> Result<DecodeBox, InvalidPreviewArgument> {
    let width = if viewport_width > 1.0 {
        viewport_width
    } else {
        FALLBACK_VIEWPORT_WIDTH
    };
    let height = if viewport_height > 1.0 {
        viewport_height
    } else {
        FALLBACK_VIEWPORT_HEIGHT
    };
    calculate_target_decode_box(width, height, dpi, PREVIEW_QUALITY_MULTIPLIER)
}

/// Rust-only: whether `current` stays the decode box. True when the size was read from the window (no `explicit` argument), the client has a side of 1 DIP
/// or less (minimised) and a box was already set: the fallback of [`target_decode_box_for`] is for a viewport never measured, and a preload running while
/// minimised must keep its cache key.
pub fn keeps_decode_box(explicit: bool, client_width: f64, client_height: f64, current: DecodeBox) -> bool {
    !explicit && (client_width <= 1.0 || client_height <= 1.0) && current != DecodeBox::UNBOUNDED
}

/// Rust-only: the decode box that serves `main` and every box of `extra`: the maximum of each side, where an unconstrained side (`<= 0`) wins.
/// Without extra boxes it is `main` itself.
pub fn union_decode_box(main: DecodeBox, extra: impl IntoIterator<Item = DecodeBox>) -> DecodeBox {
    let side = |a: i32, b: i32| if a <= 0 || b <= 0 { 0 } else { a.max(b) };
    extra.into_iter().fold(main, |all, one| {
        DecodeBox::new(side(all.width, one.width), side(all.height, one.height))
    })
}

/// C# `ContentFromViewer`'s bitmap size: the width and height of the image when there is one that is not disposed, else `(0, 0)`.
pub fn bitmap_size(image: Option<&PixelBuffer>) -> (f64, f64) {
    match image {
        Some(image) if !image.is_disposed() => (f64::from(image.width()), f64::from(image.height())),
        _ => (0.0, 0.0),
    }
}

// ---- the public window API --------------------------------------------------------------------------------------------------------------------------

impl MainWindow {
    /// C# `IForwardedOpenTarget.IsMinimized`: `hwnd != 0 && IsIconic(hwnd)`.
    pub fn is_minimized(&self) -> bool {
        let hwnd = self.inner.window.hwnd();
        hwnd != 0 && is_iconic(hwnd)
    }

    /// C# `IForwardedOpenTarget.Restore()`: `hwnd != 0` -> `ShowWindow(hwnd, SW_RESTORE)` (back to the pre-minimise state, never forced to Normal).
    pub fn restore(&self) {
        let hwnd = self.inner.window.hwnd();
        if hwnd != 0 {
            let _ = show_window(hwnd, SW_RESTORE);
        }
    }

    /// C# `IForwardedOpenTarget.Activate()`: a destroyed window is `Err(WindowDestroyed)` ("The main window is already destroyed."); else
    /// `SetForegroundWindow(hwnd)` (the OS may refuse; ignored).
    pub fn activate(&self) -> Result<(), MainWindowError> {
        if self.inner.window.is_destroyed() {
            return Err(MainWindowError::WindowDestroyed);
        }
        let _ = set_foreground_window(self.inner.window.hwnd());
        Ok(())
    }

    /// C# `OpenPathAsync(path)` (also the forwarded-open entry): `vm.open_path(path)` and the returned `ChangeSet` through `apply_changes`. The C# `Task` is the
    /// view model's step machine, finished by `pump_view_model`.
    ///
    /// When a modal command (Settings, the folder picker) holds the view model, the path is queued and opened as soon as that command returns (never a panic).
    pub fn open_path(&self, path: &str) {
        self.inner.open_path(path);
    }

    /// THE replacement of the C# `PropertyChanged`/`ImageChanging`/`CatalogChanged` subscriptions. Does nothing when disposed. The fan-out order is the C# raise order for one view-model call
    /// (see [`fan_out_changes`]): image changing, queued images, `FolderTitle`, `CurrentIndex`, viewer (fullscreen first, then the generic invalidation), compare, then every feature's `on_changes`.
    /// The view-model borrow is NEVER held while a handler runs.
    pub fn apply_changes(&self, changes: &ChangeSet) {
        self.inner.apply_changes(changes);
    }

    /// Changes made on the viewer alone (zoom by wheel, pan reset): the viewer part of `apply_changes` (step 5) for callers that do not hold a `ChangeSet`.
    pub fn apply_viewer_changes(&self, changes: ViewerChanges) {
        self.inner.apply_viewer_changes(changes);
    }

    /// Runs `f` with the view model borrowed mutably, RELEASES the borrow, then `apply_changes(&result)`. The way features run commands.
    pub fn update_view_model(&self, f: impl FnOnce(&mut MainViewModel) -> ChangeSet) {
        self.inner.update_view_model(f);
    }

    /// Drains the view model's completions (`vm.pump()`, UI thread; the borrow ends before the changes are applied) and applies their union, then opens the
    /// queued paths and replays the close intents recorded meanwhile. Called by the wake action of [`view_model_wake`] and by tests; a second call while
    /// one is running (re-entry through a nested message loop) returns at once.
    pub fn pump_view_model(&self) {
        self.inner.pump_view_model();
    }

    /// how many commands were refused because a modal command held the view model (input, menu and feature calls; a refused command is also
    /// logged). Closes and wakes that arrive meanwhile are not lost: they are replayed when the modal command returns.
    pub fn dropped_busy_commands(&self) -> u32 {
        self.inner.modal_intents.dropped_commands()
    }

    /// C# `Dispose()` (lines 421-445); see `MainWindowInner::dispose_inner`. Idempotent. Safe to call on the UI thread after `WM_CLOSE` or without it.
    pub fn dispose(&self) {
        self.inner.dispose_inner(true);
    }
}

impl MainWindowInner {
    /// The features as they are now, in registration order; a copy, so that a hook may register features or call back into the window.
    pub(super) fn feature_snapshot(&self) -> Vec<Rc<dyn MainWindowFeature>> {
        self.features.borrow().clone()
    }

    /// The body of [`MainWindow::apply_changes`].
    pub(crate) fn apply_changes(&self, changes: &ChangeSet) {
        fan_out_changes(&InnerSteps(self), changes);
    }

    /// The body of [`MainWindow::apply_viewer_changes`].
    pub(crate) fn apply_viewer_changes(&self, changes: ViewerChanges) {
        fan_out_viewer(&InnerSteps(self), changes);
    }

    /// The body of [`MainWindow::update_view_model`]: `f` runs with the view model borrowed, the borrow ends, THEN the fan-out runs.
    pub(crate) fn update_view_model(&self, f: impl FnOnce(&mut MainViewModel) -> ChangeSet) {
        let changes = {
            // A feature calling back from inside a modal command (nested loop, borrow held) used to panic here: the command is refused, counted and logged.
            let Ok(mut view_model) = self.view_model.try_borrow_mut() else {
                self.note_busy_drop("View-model update");
                return;
            };
            f(&mut view_model)
        };
        self.apply_changes(&changes);
        self.after_view_model_call();
    }

    /// a command that needed the view model while a modal command held it is refused (the closure cannot be kept), but never silently: it is
    /// counted ([`MainWindow::dropped_busy_commands`]) and logged.
    pub(crate) fn note_busy_drop(&self, what: &str) {
        self.note_dropped_command();
        self.log.warn(&format!(
            "{what} skipped: the view model is busy (a modal command is running)."
        ));
    }

    /// The tail of every view-model call, run once its borrow has ended: drains a wake that arrived inside a modal command, opens the queued paths and
    /// replays the recorded close intents ([`Self::replay_modal_intents`]). Does nothing while an outer command still holds the borrow.
    pub(crate) fn after_view_model_call(&self) {
        if self.view_model.try_borrow_mut().is_err() {
            return;
        }
        // A wake that arrived inside a modal command (nested loop, borrow held) was deferred: drain it now that the borrow is gone.
        if self.pump_deferred.take() {
            self.pump_view_model();
        }
        self.open_queued_paths();
        self.replay_modal_intents();
    }

    /// with the view model free (asserted in debug builds), runs what `on_closed` and `on_closing` recorded while a modal command
    /// held it, once each and in this order: the session close (`Closed` already happened), then the close request (`Closing` was cancelled).
    pub(crate) fn replay_modal_intents(&self) {
        debug_assert!(
            self.view_model.try_borrow_mut().is_ok(),
            "modal intents are replayed only after the view-model borrow ended"
        );
        if self.modal_intents.take_closed() {
            self.finish_closed();
        }
        if self.modal_intents.take_close_request() && !self.disposed.get() && !self.window.is_destroyed() {
            self.window.close();
        }
    }

    /// The body of [`MainWindow::open_path`]: opens `path` now, or queues it when the view model is borrowed (a modal command is running its nested loop).
    pub(crate) fn open_path(&self, path: &str) {
        if self.view_model.try_borrow_mut().is_err() {
            self.pending_opens.borrow_mut().push_back(path.to_owned());
            return;
        }
        self.update_view_model(|vm| vm.open_path(path));
    }

    /// Opens the paths queued by [`Self::open_path`], FIFO, while the view model is free; stops (keeping the rest) if it is borrowed again.
    fn open_queued_paths(&self) {
        while self.view_model.try_borrow_mut().is_ok() {
            let Some(path) = self.pending_opens.borrow_mut().pop_front() else {
                break;
            };
            self.update_view_model(|vm| vm.open_path(&path));
        }
    }

    /// The body of [`MainWindow::pump_view_model`] and the wake action. A call while a pump runs (a nested message loop inside a handler) returns at once but
    /// makes the running pump go round once more, so a completion that arrived meanwhile is not left waiting for the next wake.
    pub(crate) fn pump_view_model(&self) {
        if self.disposed.get() {
            return;
        }
        run_pump(
            &self.pumping,
            &self.pump_again,
            || {
                let changes = {
                    // A modal command (`show_settings`) holds the mutable borrow for its nested loop: defer to `update_view_model`, never panic.
                    let Ok(mut view_model) = self.view_model.try_borrow_mut() else {
                        self.pump_deferred.set(true);
                        return false;
                    };
                    view_model.pump()
                };
                self.apply_changes(&changes);
                !self.disposed.get()
            },
            // `vm.pump()` can show a dialog while the view model is borrowed: a close (or an open) that arrived during it is run now.
            || self.after_view_model_call(),
        );
    }

    /// C# `ContentFromViewer()` (lines 250-258): `ViewportContent { stretch, image_width, image_height, max_image_width, max_image_height, bitmap_width,
    /// bitmap_height, is_fit }` from `viewer` and `image` (width/height of the bitmap only when it is not disposed, else 0).
    pub(super) fn content_from_viewer(&self) -> ViewportContent {
        let viewer = self.viewer.borrow();
        let image = self.image.borrow();
        let (bitmap_width, bitmap_height) = bitmap_size(image.as_deref());
        ViewportContent {
            stretch: viewer.stretch(),
            image_width: viewer.image_width(),
            image_height: viewer.image_height(),
            max_image_width: viewer.max_image_width(),
            max_image_height: viewer.max_image_height(),
            bitmap_width,
            bitmap_height,
            is_fit: viewer.is_fit(),
        }
    }

    /// C# `UpdateFitSize()` (261-266): `(w, h) = viewport.viewport_size()`; `viewer.update_viewport(w, h, force = false)` (the returned update goes through
    /// `apply_viewer_changes`); `update_target_decode_box(None)`; publish the size for `size_source`.
    pub(super) fn update_fit_size(&self) {
        let (width, height) = self.viewport.viewport_size();
        let update = {
            let mut viewer = self.viewer.borrow_mut();
            viewer.update_viewport(width, height, false)
        };
        self.apply_viewer_changes(update.changes);
        self.update_target_decode_box(None);
        self.publish_viewport_size();
    }

    /// C# `UpdateTargetDecodeBox(viewportSize?)` (269-276): `viewer.set_dpi_scale(window.dpi_scale())`; `size_source.set_target_decode_box(
    /// calculate_target_decode_box(w > 1 ? w : 2200, h > 1 ? h : 1400, dpi, 1.15))` with `(w, h)` = the argument or the client size. The scale and the
    /// box change in the same turn (never through a post). Rust-only: without an argument the size is the REAL client, not the viewport (which is the
    /// image area), so a change of the area keeps the box and decodes nothing again; an empty client keeps a box already set ([`keeps_decode_box`]).
    pub(super) fn update_target_decode_box(&self, viewport_size: Option<(f64, f64)>) {
        let (width, height) = viewport_size.unwrap_or_else(|| {
            let client = self.window.client_size_dip();
            (client.width, client.height)
        });
        let dpi = self.window.dpi_scale();
        let changes = {
            let mut viewer = self.viewer.borrow_mut();
            viewer.set_dpi_scale(dpi)
        };
        self.apply_viewer_changes(changes);
        // The main window's own box: `size_source` may hold a wider one. Before the first calculation it holds the startup prediction.
        let current = self
            .main_decode_box
            .get()
            .unwrap_or_else(|| self.size_source.target_decode_box());
        if keeps_decode_box(viewport_size.is_some(), width, height, current) {
            self.main_decode_box.set(Some(current));
            return;
        }
        // C# throws only for an invalid argument (NaN, infinite or non-positive) and the fallbacks make a bad size unreachable; a bad dpi keeps the old box.
        match target_decode_box_for(width, height, dpi) {
            Ok(decode_box) => {
                self.main_decode_box.set(Some(decode_box));
                self.publish_decode_box(decode_box);
            }
            Err(error) => self
                .log
                .error("The target decode box could not be calculated", Some(&error)),
        }
    }

    /// Rust-only: publishes the decode box again, after a feature's [`MainWindowFeature::extra_decode_box`] changed.
    #[allow(dead_code)] // For the second window, which is not wired yet.
    pub(crate) fn refresh_decode_box(&self) {
        if let Some(main) = self.main_decode_box.get() {
            self.publish_decode_box(main);
        }
    }

    /// `main` widened by the features' boxes goes to the decoders. The feature list is a copy: no borrow is held while they answer.
    fn publish_decode_box(&self, main: DecodeBox) {
        let extra = self
            .feature_snapshot()
            .into_iter()
            .filter_map(|feature| feature.extra_decode_box());
        self.size_source.set_target_decode_box(union_decode_box(main, extra));
    }

    /// C# `UpdateFitSizeIfAlive()` (306-312): `update_fit_size()` unless disposed.
    pub(super) fn update_fit_size_if_alive(&self) {
        if !self.disposed.get() {
            self.update_fit_size();
        }
    }

    /// C# `OnViewerChanged()` (278-287): unless disposed, `viewport.invalidate_layout()` and `window.invalidate()`.
    pub(super) fn on_viewer_changed(&self) {
        if self.disposed.get() {
            return;
        }
        self.invalidate_layout_and_window();
    }

    /// C# `OnClientSizeChanged` (316-325): unless disposed, `viewport.invalidate_layout()` and `window.invalidate()`. Rust-only: when the
    /// client area becomes empty (minimised) the GPU memory is released first; the frames after the restore upload it again, and the
    /// neighbours are prefetched again (`apply_prefetch_lookup` uploads none meanwhile). After [`MINIMISE_TRIM_DELAY`] without a
    /// restore the preview RAM cache is trimmed (P-521).
    pub(super) fn on_client_size_changed(&self) {
        if self.disposed.get() {
            return;
        }
        let (width, height) = self.window.client_size_pixels();
        let hidden = width <= 0 || height <= 0;
        let was_hidden = self.viewing.client_hidden.replace(hidden);
        if hidden && !was_hidden {
            self.release_gpu_memory();
            self.arm_ram_trim();
        } else if was_hidden && !hidden {
            self.end_ram_trim();
            self.on_navigation_changed();
        }
        self.invalidate_layout_and_window();
    }

    /// `clear_gpu_cache`, then the device is trimmed; a surface that is being drawn on is left alone.
    fn release_gpu_memory(&self) {
        self.clear_gpu_cache();
        if let Ok(surface) = self.surface.try_borrow() {
            if let Some(surface) = surface.as_ref() {
                surface.resources().trim();
            }
        }
    }

    fn arm_ram_trim(&self) {
        let token = self.viewing.trim_delay.arm();
        let weak = self.weak_self.clone();
        self.poster.post_after(
            MINIMISE_TRIM_DELAY,
            UiPriority::Background,
            Box::new(move || {
                if let Some(window) = weak.upgrade() {
                    window.trim_ram_if_still_minimised(token);
                }
            }),
        );
    }

    /// Nothing when the window was restored or closed meanwhile, or while a modal command holds the view model.
    fn trim_ram_if_still_minimised(&self, token: u64) {
        if self.disposed.get() || !self.viewing.client_hidden.get() || !self.viewing.trim_delay.is_current(token) {
            return;
        }
        let preload = {
            let Ok(mut view_model) = self.view_model.try_borrow_mut() else {
                return;
            };
            if !view_model.trim_for_minimise() {
                return;
            }
            view_model.preload_controller().cloned()
        };
        *self.viewing.trimmed.borrow_mut() = Some(preload);
    }

    fn end_ram_trim(&self) {
        self.viewing.trim_delay.cancel();
        let Some(preload) = self.viewing.trimmed.borrow_mut().take() else {
            return;
        };
        if let Some(preload) = preload {
            preload.resume_after_trim();
        }
        // While a modal command holds the view model, the next navigation starts the preload instead.
        if let Ok(view_model) = self.view_model.try_borrow() {
            view_model.preload_after_trim();
        }
    }

    /// C# `OnDpiChanged` (327-337): unless disposed, `update_target_decode_box(None)`, `viewport.invalidate_layout()`, `window.invalidate()`. Runs AFTER the
    /// windowing handler (`on_windowing_dpi_changed`): it was subscribed first, so the decode box reads the final client size.
    pub(super) fn on_dpi_changed(&self) {
        if self.disposed.get() {
            return;
        }
        self.update_target_decode_box(None);
        self.invalidate_layout_and_window();
    }

    /// C# `OnClosing(sender, CancelEventArgs)` (341-362). `vm.defer_close_for_file_action()` true (a file action holds the gate): `args.cancel = true`;
    /// when `close_when_file_action_done` is not yet set, set it and ask the gate (`vm.when_file_action_idle(waiter)`) whose `Send` waiter posts
    /// `close_when_file_action_done_waiter` to the window; return. Otherwise: `is_closing_or_closed = true`; `save_placement()`; `release_renderer()`
    /// WHILE THE HWND IS ALIVE (a flip-model swap chain with a queued Present released after the window is gone can hang the flush for ever).
    pub(super) fn on_closing(&self, args: &mut CancelEventArgs) {
        // a close that arrives inside a modal command (the view model is borrowed) is cancelled and remembered; the command's tail asks again.
        let Ok(view_model) = self.view_model.try_borrow() else {
            args.cancel = true;
            self.modal_intents.request_close();
            return;
        };
        let defer = view_model.defer_close_for_file_action();
        drop(view_model);
        if defer {
            args.cancel = true;
            if !self.close_when_file_action_done.get() {
                self.close_when_file_action_done.set(true);
                // Rust-only: the cancelled close shows why the window stays open. The borrow was released above.
                let changes = match self.view_model.try_borrow_mut() {
                    Ok(mut view_model) => Some(view_model.show_close_deferred_status()),
                    Err(_) => None,
                };
                if let Some(changes) = changes {
                    self.apply_changes(&changes);
                }
                let dispatcher = self.dispatcher.clone();
                let id = self.id;
                // The gate runs the waiter inline when it became free meanwhile, and that happens under the borrow below: the waiter therefore only POSTS the
                // close (`window.close()` raises `Closed`, whose handler borrows the view model mutably).
                let waiter: UiAction = Box::new(move || {
                    post_to_window(
                        &dispatcher,
                        id,
                        UiPriority::Normal,
                        MainWindowInner::close_when_file_action_done_waiter,
                    );
                });
                let _ = self.view_model.borrow().when_file_action_idle(waiter);
            }
            return;
        }

        self.is_closing_or_closed.set(true);
        self.save_placement();
        self.release_renderer();
    }

    /// The waiter of C# `CloseWhenFileActionDoneAsync` (364-379): `close_when_file_action_done = false`; when not disposed and the window is not destroyed,
    /// `window.close()` (which raises `Closing` again, now with the gate free). Never throws; a panic is not caught (R0003).
    pub(super) fn close_when_file_action_done_waiter(&self) {
        self.close_when_file_action_done.set(false);
        if !self.disposed.get() && !self.window.is_destroyed() {
            self.window.close();
        }
    }

    /// C# `SavePlacement()` (381-388): `placement_file` set -> `placement.save(hwnd, file, windowing.restore_state(), windowing.restore_bounds())` (
    /// closing during F11 saves the state and the Normal rect from before F11). The result is ignored; failures are logged by the port.
    pub(super) fn save_placement(&self) {
        let Some(file) = self.options.placement_file.as_deref() else {
            return;
        };
        let fullscreen = self.windowing.fullscreen.borrow().clone();
        let (state, bounds) = match fullscreen {
            Some(fullscreen) => (fullscreen.restore_state(), fullscreen.restore_bounds()),
            None => (None, None),
        };
        let _ = self.placement.save(self.window.hwnd(), file, state, bounds);
    }

    /// C# `OnClosed` (390-403): `is_closing_or_closed = true`; `cloak.stop()`; `vm.close_session()` (its `ChangeSet` is dropped: the window is gone) and, even if
    /// that panics, the preload controller is stopped (`try`/`finally` -> a drop guard).
    pub(super) fn on_closed(&self) {
        self.is_closing_or_closed.set(true);
        self.cloak.stop();
        // `Closed` inside a modal command (view model borrowed): the session close runs when the command returns.
        if self.view_model.try_borrow_mut().is_err() {
            self.modal_intents.note_closed();
            return;
        }
        self.finish_closed();
    }

    /// The view-model part of C# `OnClosed`: `vm.close_session()`, then the preload controller is stopped (also if that panics). The borrow must be free.
    fn finish_closed(&self) {
        let preload = self.view_model.borrow().preload_controller().cloned();
        let _stop_preload = StopPreload(preload);
        let _ = self.view_model.borrow_mut().close_session();
    }

    /// C# `ReleaseRenderer()` (409-415), idempotent: the keep-warm setup first (its thread owns a device of its own and stops BEFORE the window's device goes
    /// away), then the features' `release_renderer` (reverse order), `dispose_viewing()`, `cache.take()` (drops the bitmaps through the device), then
    /// `surface.take()`. Reverse of creation. Called from `on_closing` (window alive) and again from `dispose_inner`.
    pub(super) fn release_renderer(&self) {
        if let Ok(mut keep_warm) = self.keep_warm.try_borrow_mut() {
            if let Some(setup) = keep_warm.as_mut() {
                setup.dispose();
            }
        }
        for feature in self.feature_snapshot().into_iter().rev() {
            feature.release_renderer();
        }
        self.dispose_viewing();
        // The values are dropped AFTER the borrows end (a drop may run device code).
        let cache = match self.cache.try_borrow_mut() {
            Ok(mut cache) => cache.take(),
            Err(_) => {
                self.log
                    .warn("release_renderer: the image cache is in use; dispose will retry");
                None
            }
        };
        drop(cache);
        let thumbnails = self
            .thumbnail_cache
            .try_borrow_mut()
            .ok()
            .and_then(|mut cache| cache.take());
        drop(thumbnails);
        let surface = match self.surface.try_borrow_mut() {
            Ok(mut surface) => surface.take(),
            Err(_) => {
                self.log
                    .warn("release_renderer: the surface is in use; dispose will retry");
                None
            }
        };
        drop(surface);
    }

    /// C# `Dispose()` body (421-445); `rethrow` = whether a captured panic may be resumed (false while panicking). Idempotent (`disposed`). Order:
    /// `disposed = true`; unsubscribe the hub, the window events (`window_subscriptions`) and the layout subscription; features' `dispose` (overlay, ...,
    /// reverse order); `size_source.set_viewport_size_fn(|| (0.0, 0.0))`; `cloak.stop()`; `image = None`; `dispose_windowing()`; `release_renderer()`;
    /// `viewport.dispose()`; unregister from the thread-local registry; `window.dispose()` (destroys the native window if it still exists) only
    /// when `rethrow` (while panicking the `ShellWindow` drop does it without resuming a captured panic).
    pub(super) fn dispose_inner(&self, rethrow: bool) {
        if self.disposed.replace(true) {
            return;
        }
        if let Some(id) = self.hub_subscription.take() {
            self.hub.unsubscribe_image_changed(id);
        }
        let subscriptions: Vec<_> = self.window_subscriptions.borrow_mut().drain(..).collect();
        for id in subscriptions {
            self.window.unsubscribe(id);
        }
        if let Some(id) = self.layout_subscription.take() {
            self.viewport.unsubscribe_layout_updated(id);
        }
        for feature in self.feature_snapshot().into_iter().rev() {
            feature.dispose();
        }
        self.size_source.set_viewport_size_fn(Arc::new(|| (0.0, 0.0)));
        self.cloak.stop();
        let image = self.image.try_borrow_mut().ok().and_then(|mut image| image.take());
        drop(image);
        self.dispose_windowing();
        self.release_renderer();
        self.viewport.dispose();
        unregister_window(self.id);
        if rethrow {
            self.window.dispose();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Rust-only (P-521): a restore retires the delayed trim, and only the newest minimise may trim.
    #[test]
    fn trim_delay_is_retired_by_a_restore_and_by_a_newer_minimise() {
        let delay = TrimDelay::default();
        let first = delay.arm();
        assert!(delay.is_current(first));
        delay.cancel();
        assert!(!delay.is_current(first));
        let second = delay.arm();
        let third = delay.arm();
        assert!(!delay.is_current(second));
        assert!(delay.is_current(third));
    }

    // Rust-only: without a second window the published box is the main window's, bit for bit.
    #[test]
    fn decode_box_without_extra_boxes_is_the_main_box() {
        for main in [DecodeBox::UNBOUNDED, DecodeBox::new(2760, 1840), DecodeBox::new(0, -5)] {
            assert_eq!(union_decode_box(main, []), main);
        }
    }

    // Rust-only: the union takes each side on its own, and the main box comes back once the other window is gone.
    #[test]
    fn decode_box_union_is_per_side_and_unconstrained_wins() {
        let main = DecodeBox::new(2000, 1500);
        let extra = [DecodeBox::new(3840, 1000), DecodeBox::new(100, 2160)];
        assert_eq!(union_decode_box(main, extra), DecodeBox::new(3840, 2160));
        assert_eq!(union_decode_box(main, []), main);
        assert_eq!(
            union_decode_box(main, [DecodeBox::new(0, 100)]),
            DecodeBox::new(0, 1500)
        );
        assert_eq!(
            union_decode_box(DecodeBox::UNBOUNDED, [DecodeBox::new(100, 100)]),
            DecodeBox::UNBOUNDED
        );
    }

    // Rust-only: a minimised main window keeps its own box, so the union with the other window's box stays.
    #[test]
    fn minimised_main_window_keeps_its_box_in_the_union() {
        let main = DecodeBox::new(2000, 1500);
        assert!(keeps_decode_box(false, 0.0, 0.0, main));
        assert_eq!(
            union_decode_box(main, [DecodeBox::new(3840, 2160)]),
            DecodeBox::new(3840, 2160)
        );
    }
}
