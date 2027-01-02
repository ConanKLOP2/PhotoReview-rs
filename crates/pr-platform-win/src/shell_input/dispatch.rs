//! Port of `PhotoReview.Shell.Win32/Input/ShellInput.cs` (420 lines, baseline `d92d6aae`): `IShellInputHost` and `ShellInput`.
//!
//! `ShellInput` owns the pointer controller, the shortcut router, the click counter and the operation counter, registers the keyboard, pointer
//! and wheel handlers (14a) on the window, and holds the decision order of `MainWindow.Window_KeyDown` (arrow pan, Esc, button Space/Enter, router,
//! command) and the mouse-region rules. The pure controllers are in `pr_app::input` (`PointerInputController`, `ShortcutRouter`) and are driven here
//! through `PointerContext`: no `await`; a render-pass wait is a `PointerStep::AwaitRender` that this unit posts through the
//! `UiDispatcher` at Render priority.
//!
//! Rust shape: `ShellInput` is a handle over an `Rc` core; the three handlers hold the core through the port traits of `handlers`.
//! The core's mutable state is in `RefCell`s that are borrowed only while a pure controller call runs; commands the controller asks for
//! (`next`, `previous`, `apply_fit`) and commands the router resolves are recorded and performed AFTER the borrows are released, because the host
//! can re-enter the handler chain (`SendMessage`, `WM_CAPTURECHANGED` from `ReleaseCapture`).
//!
//! No `unsafe` in this unit: everything is `Rc`/`RefCell`/traits; the OS reads are 14a's (`native`).

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::error::Error;
use std::fmt;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

use pr_app::input::feature_keys::FeatureKeySet;
use pr_app::input::key_id::KeyId;
use pr_app::input::mouse_gestures::resolve_keyboard_zoom_anchor;
use pr_app::input::mouse_gestures::resolve_middle_click;
use pr_app::input::operation_version::ViewportOperationVersion;
use pr_app::input::pointer::PointerInputController;
use pr_app::input::pointer::{
    CompareWheel, PointerCommands, PointerContext, PointerContinuation, PointerStep, PointerViewer,
};
use pr_app::input::primitives::{KeyModifiers, PointD, PointerButton, RectD};
use pr_app::input::review_command::{ReviewCommand, ReviewCommandType};
use pr_app::input::shortcut_router::{RouteState, ShortcutRouter, SurveyKeys, WorkspaceKeys};
use pr_app::input::surface::ImageSurface;
use pr_app::input::touchpad_gestures::WheelInput;
use pr_app::misc::viewport_convergence::is_stable_viewport;
use pr_app::misc::window_helpers::{self, is_beyond_drag_threshold};
use pr_app::viewmodels::compare_view::{CompareGesture, CompareRequest};
use pr_app::viewmodels::main::ViewerHandle;
use pr_app::viewmodels::viewer_state::{ViewerState, ViewerUpdate};
use pr_app::viewport::fit::{
    FitContinuation, FitStep, FitSurface, FitViewer, OperationVersion, apply_fit_resume, apply_fit_start,
};
use pr_app::viewport::types::ViewportSnapshot;
use pr_app::workspace::strip::GridKey;
use pr_core::abstractions::{Log, UiDispatcher, UiPriority};
use pr_core::diagnostics::perf::PhotoReviewPerf;
use pr_core::model::enums::InitialViewMode;
use pr_core::settings::app_settings::AppSettings;

use super::click_counter::ClickCounter;
use super::environment::ShellInputEnvironment;
use super::handlers::{
    KeyInputPort, KeyboardMessageHandler, PointerInputPort, PointerMessageHandler, WheelInputPort, WheelMessageHandler,
};
use super::native::dpi_of;
use crate::host::contracts::{EventHandlerId, PointD as HostPointD, ShellWindowApi, ShellWindowEvent};
use crate::shell_viewing::compare::{CompareSide, layout as compare_layout};

/// A hit test over a DIP point (C# `Func<PointD, bool>`).
pub type PointTest = Rc<dyn Fn(PointD) -> bool>;

/// A parameterless predicate (C# `Func<bool>`).
pub type Predicate = Rc<dyn Fn() -> bool>;

/// A parameterless notification handler (C# `EventHandler` of `PointerActivity`).
pub type ActivityHandler = Rc<dyn Fn()>;

/// The router a surface calls with the rendering time of every frame while the kinetic glide is hooked (`None` = the frame carried no time).
pub type FrameRouter = Rc<dyn Fn(Option<i64>)>;

/// `IImageSurface` plus `IFitSurface` of one object (C# `ViewportImageSurface`), plus the frame router the pure pointer controller cannot use itself:
/// it hooks a no-op render handler (`ImageSurface::hook_render_frame`), so the shell routes the frames to
/// `PointerInputController::on_kinetic_frame`.
pub trait InputSurface: ImageSurface + FitSurface {
    /// Installs (or clears) the router; the surface calls it once per frame of the viewport's frame clock while at least one hook is registered.
    fn set_frame_router(&mut self, router: Option<FrameRouter>);
}

/// C# `IShellInputHost`: what `ShellInput` needs from the main window besides the viewport. `&self` everywhere: the host is re-entered (a command can
/// close the window, which sends messages back into the handler chain). Commands run synchronously on the UI thread; the C# `Task` results
/// are gone.
pub trait ShellInputHost {
    /// C# `HasImages`.
    fn has_images(&self) -> bool;
    /// C# `IsFullscreen`.
    fn is_fullscreen(&self) -> bool;
    /// C# `IsCompareVisible`.
    fn is_compare_visible(&self) -> bool;
    /// Rust-only: the room below the compare panel on screen (`compare::layout::reserve_below`).
    fn compare_bottom_margin(&self) -> f64 {
        compare_layout::PANEL_BOTTOM_MARGIN
    }
    /// C# `CurrentHasComparePair`.
    fn current_has_compare_pair(&self) -> bool;
    /// Rust-only: Basic mode, without the later keys and the Compare gestures.
    fn basic_mode(&self) -> bool {
        false
    }
    /// C# `CurrentHasCapturePair`.
    fn current_has_capture_pair(&self) -> bool;
    /// Rust-only (R5a): the rating, flag and label keys are on. Default: off.
    fn rating_enabled(&self) -> bool {
        false
    }
    /// Rust-only: rating is connected and switched off. Default: no.
    fn rating_hint(&self) -> bool {
        false
    }
    /// Rust-only: F1 and Ctrl+comma are on. Default: off.
    fn app_keys(&self) -> bool {
        false
    }
    /// Rust-only (L8): the Quick Collection key is on. Default: off.
    fn collections_enabled(&self) -> bool {
        false
    }
    /// Rust-only (E4): edit mode is open. Default: no.
    fn is_edit_mode(&self) -> bool {
        false
    }
    /// C# `NextAsync()`: show the next image (the view model call, applied by the host).
    fn next(&self);
    /// C# `PreviousAsync()`.
    fn previous(&self);
    /// C# `CancelDuplicateCheck()`: Esc during a duplicate check cancels it and swallows the key (Q-R25); false when none runs.
    fn cancel_duplicate_check(&self) -> bool;
    /// Rust-only (multi-select): true while a batch or its undo runs; it stops after the running file.
    fn cancel_batch(&self) -> bool {
        false
    }
    /// Rust-only (E6): Esc during a JPEG export cancels it and swallows the key; false when none runs or it is already
    /// cancelled. Default: no export.
    fn cancel_export(&self) -> bool {
        false
    }
    /// Rust-only (W10): Esc during a slider drag restores the value from before it and swallows the key; false without
    /// a drag. Default: no sliders.
    fn cancel_edit_drag(&self) -> bool {
        false
    }
    /// C# `ExecuteAsync(command)`: the commands that are not viewport commands (folder navigation, file actions, fullscreen, Close, OpenFolder,
    /// CustomZoom, Refresh ...). `Err` is reported by `ShellInput` through [`ShellInputHost::report_action_failed`].
    fn execute(&self, command: ReviewCommand) -> Result<(), Box<dyn Error>>;
    /// C# `ReportActionFailed(actionName, exception)`: log and show the "action failed" status.
    fn report_action_failed(&self, action_name: &str, error: &dyn Error);
    /// C# `Tr.MainMenuZoom` (the localized "Zoom"), read at call time because the language can change at run time.
    fn zoom_action_name(&self) -> String;
    /// C# `ViewerState.ZoomModeChanged -> MainViewModel` (`presenter.SetViewerZoom(viewer.EffectiveZoom)`, MainViewModel.cs line 117): the viewer's
    /// zoom mode was changed by the input (D1, wheel, keys, click zoom, Fit). The Rust viewer has no event, so `ShellInput` calls this once, after every
    /// borrow of the pointer state, the surface and the viewer was released, so the host can lend the view model (and defer when it is busy). The zoom
    /// detail loader starts the full-resolution decode from it. Default: nothing (hosts that have no presenter).
    fn on_viewer_zoom_mode_changed(&self) {}
    /// Rust-only: the pointer pressed the single photo (`true`) or let it go. Default: nothing.
    fn set_photo_held(&self, _held: bool) {}
    /// C# `ShellMainWindow.TrySelectCompareAt` -> `Compare.SelectLeft()` / `SelectRight()` (the WPF `CompareLeft_Click` / `CompareRight_Click`): a left press on a compare cell
    /// selects it (`left` = the left cell). The Win32 baseline never wired the press to it , so the status line "click to select" did nothing.
    /// Default: nothing (hosts without a compare view).
    fn select_compare_side(&self, _left: bool) {}
    /// Rust-only (C3): a zoom or pan of the synced compare view; true when it changed (for `CanPan`, when a drag could move
    /// it). Default: nothing.
    fn compare_gesture(&self, _request: &CompareRequest) -> bool {
        false
    }
    /// Rust-only (C8): the cells of the open survey, `Some(0)` while it is closed, `None` without a survey (the default).
    fn survey_cells(&self) -> Option<usize> {
        None
    }
    /// Rust-only (C8): a left press on the cell `index` of the survey selects it. Default: nothing.
    fn select_survey_cell(&self, _index: usize) {}
    /// Rust-only (W4): which keys of the workspace layout are on. Default: Classic.
    fn workspace_keys(&self) -> WorkspaceKeys {
        WorkspaceKeys::Off
    }
    /// Rust-only: a point of the tone curve is selected, so the recycle key is about it. Default: no.
    fn curve_point_armed(&self) -> bool {
        false
    }
    /// Rust-only: the feature keys that are on. Default: none.
    fn feature_keys(&self) -> FeatureKeySet {
        FeatureKeySet::default()
    }
    /// Rust-only (W4): how many photos a grid key moves; only the grid knows its columns. Default: it does not say.
    fn grid_step(&self, _key: GridKey) -> Option<i32> {
        None
    }
    /// Rust-only (W4): the selected grid cell is on screen. Default: yes.
    fn grid_selection_visible(&self) -> bool {
        true
    }
    /// Rust-only (multi-select): several photos are selected. Default: no.
    fn grid_has_selection(&self) -> bool {
        false
    }
    /// Rust-only (W4): scrolls the grid to the selected cell. Default: nothing.
    fn reveal_grid_selection(&self) {}
}

/// Everything `ShellInput::new` needs (the C# constructor arguments plus the services the Rust controllers take per call).
pub struct ShellInputDeps {
    /// C# `window`.
    pub window: Rc<dyn ShellWindowApi>,
    /// C# `viewport` wrapped as `ViewportImageSurface`, shared with the main window's own use (Fit, refresh).
    pub surface: Rc<RefCell<dyn InputSurface>>,
    /// C# `viewer`.
    pub viewer: ViewerHandle,
    /// C# `Func<AppSettings> settings` (read at each use).
    pub settings: Rc<dyn Fn() -> Arc<AppSettings>>,
    /// C# `host`.
    pub host: Rc<dyn ShellInputHost>,
    /// The UI dispatcher: `Render` priority for the continuation of a zoom or Fit pass, `Normal` for the rest. The actions are `Send`, so they carry
    /// the id of this `ShellInput` and a plain-data continuation and find the `!Send` core again through a UI-thread registry (the technique
    /// of `host::main_window::core::with_window`).
    pub dispatcher: Arc<dyn UiDispatcher>,
    /// C# `environment` (default: the real Win32 reads).
    pub environment: Rc<ShellInputEnvironment>,
    /// C# `ILog? log`.
    pub log: Arc<dyn Log>,
    /// C# `Stopwatch.Frequency / 1000.0`: ticks of `ImageSurface::timestamp` per millisecond (`PointerInputController::new`).
    pub ticks_per_ms: f64,
}

impl fmt::Debug for ShellInputDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShellInputDeps").finish_non_exhaustive()
    }
}

/// Rust-only (C3): a tracked press that pans the compare cells.
#[derive(Debug, Clone, Copy)]
struct CompareDrag {
    side: usize,
    start: PointD,
    last: PointD,
    /// The drag threshold was crossed.
    moved: bool,
}

/// The mutable controllers; borrowed only for the duration of one pure call (never across the host or the OS).
struct InputState {
    /// C# `Pointer`.
    pointer: PointerInputController,
    /// C# `_router`.
    router: ShortcutRouter,
    /// C# `_version`: shared by the pointer controller and the Fit driver.
    versions: ViewportOperationVersion,
    /// C# `Clicks`.
    clicks: ClickCounter,
}

/// The shared core behind the [`ShellInput`] handle; the three handlers of 14a hold it as `Rc<dyn ...Port>`.
struct InputCore {
    /// The id the posted continuations carry (key of the UI-thread registry).
    id: u64,
    deps: ShellInputDeps,
    state: RefCell<InputState>,
    /// The settings object the router was last built from (a different `Arc` at a key press rebuilds the table).
    router_settings: RefCell<Arc<AppSettings>>,
    /// C# `OverlayHitTest`.
    overlay_hit_test: RefCell<Option<PointTest>>,
    /// C# `ActivationKeyOwned`.
    activation_key_owned: RefCell<Option<Predicate>>,
    /// C# `EscapeInterceptor`.
    escape_interceptor: RefCell<Option<Predicate>>,
    /// Rust-only: the Esc held down was already used (it left edit mode or the survey, or cancelled a duplicate check or an export): its repeats do
    /// nothing, so they never go on to leave full screen or close the window.
    escape_used: Cell<bool>,
    /// C# `PointerActivity` handlers.
    pointer_activity: RefCell<Vec<(EventHandlerId, ActivityHandler)>>,
    next_activity_id: Cell<EventHandlerId>,
    /// C# `LastPointerPosition`.
    last_pointer_position: Cell<Option<PointD>>,
    /// A pure pointer call is running: a nested `WM_CAPTURECHANGED` (from our own `ReleaseCapture`) is remembered instead of re-entering.
    in_pointer_call: Cell<bool>,
    /// Rust-only (C3): the drag that pans the compare cells.
    compare_drag: Cell<Option<CompareDrag>>,
    capture_lost_while_busy: Cell<bool>,
    /// What the host was last told by `set_photo_held`.
    photo_held: Cell<bool>,
    /// The `Deactivated` subscription, removed by `dispose`.
    deactivated_subscription: Cell<Option<EventHandlerId>>,
    disposed: Cell<bool>,
}

/// C# `ShellInput`: the input of the shell window. A cheap handle (`Clone` shares the core); `dispose` is explicit (C# `IDisposable`), `Drop` of the
/// last handle does nothing else.
#[derive(Clone)]
pub struct ShellInput {
    core: Rc<InputCore>,
}

impl fmt::Debug for ShellInput {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShellInput").finish_non_exhaustive()
    }
}

/// A process-wide counter of input ids; the id travels in the `Send` continuation actions.
static NEXT_INPUT_ID: AtomicU64 = AtomicU64::new(1);

thread_local! {
    /// UI-thread registry: input id to the (weak) core. A posted continuation finds the `!Send` core again through it (the technique of
    /// `host::main_window::core::with_window`). Entries are removed by `dispose` and by `Drop` of the core.
    static INPUTS: RefCell<HashMap<u64, Weak<InputCore>>> = RefCell::new(HashMap::new());
}

/// Runs `f` on the live core with this id on the CURRENT thread; `None` when it was disposed or dropped (or lives on another thread).
fn with_input<R>(id: u64, f: impl FnOnce(&InputCore) -> R) -> Option<R> {
    // The registry borrow ends before `f` runs: `f` may re-enter the registry (a nested post, a dispose).
    let core = INPUTS.with(|inputs| inputs.borrow().get(&id).and_then(Weak::upgrade))?;
    Some(f(&core))
}

/// Test seam (read only, no behaviour change): how many inputs the calling thread's registry still holds. A stale entry is a dead `Weak` under an id
/// that is never issued again, so without this the removal done by `dispose` and by `Drop` of the core has no other observable effect.
#[doc(hidden)]
pub fn registered_input_count() -> usize {
    INPUTS.with(|inputs| inputs.borrow().len())
}

fn unregister_input(id: u64) {
    // `try_with`: the thread-local may already be gone when the last handle drops during thread teardown.
    let _ = INPUTS.try_with(|inputs| {
        if let Ok(mut map) = inputs.try_borrow_mut() {
            map.remove(&id);
        }
    });
}

/// What a controller call asked the shell to do outside the call (recorded by [`ShellPointerCommands`], performed after every borrow is released).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PointerEffect {
    Next,
    Previous,
    ApplyFit,
}

/// C# `PointerCommands`: `has_images` is the one query allowed inside a call; the rest only records.
struct ShellPointerCommands<'a> {
    host: &'a dyn ShellInputHost,
    effects: Vec<PointerEffect>,
}

impl PointerCommands for ShellPointerCommands<'_> {
    fn has_images(&self) -> bool {
        self.host.has_images()
    }

    fn next(&mut self) {
        self.effects.push(PointerEffect::Next);
    }

    fn previous(&mut self) {
        self.effects.push(PointerEffect::Previous);
    }

    fn apply_fit(&mut self) {
        self.effects.push(PointerEffect::ApplyFit);
    }
}

/// Resets `in_pointer_call` when a pure call ends, also when it panics.
struct BusyScope<'a>(&'a Cell<bool>);

impl<'a> BusyScope<'a> {
    fn enter(flag: &'a Cell<bool>) -> Self {
        flag.set(true);
        Self(flag)
    }
}

impl Drop for BusyScope<'_> {
    fn drop(&mut self) {
        self.0.set(false);
    }
}

/// `FitSurface` over the shared surface cell: every call takes its own short borrow, because the Fit driver is called while the `cancel_pan`
/// closure needs the same surface (it runs before any other surface call, never inside one).
struct SurfaceFitAdapter<'a>(&'a RefCell<dyn InputSurface>);

impl FitSurface for SurfaceFitAdapter<'_> {
    fn viewport_size(&self) -> (f64, f64) {
        FitSurface::viewport_size(&*self.0.borrow())
    }

    fn is_loaded(&self) -> bool {
        FitSurface::is_loaded(&*self.0.borrow())
    }

    fn update_layout(&mut self) {
        FitSurface::update_layout(&mut *self.0.borrow_mut());
    }

    fn update_fit_size(&mut self) {
        FitSurface::update_fit_size(&mut *self.0.borrow_mut());
    }

    fn capture(&self) -> ViewportSnapshot {
        FitSurface::capture(&*self.0.borrow())
    }

    fn scroll_home(&mut self) {
        FitSurface::scroll_home(&mut *self.0.borrow_mut());
    }
}

/// Each operation borrows the shared viewer only for that operation. Source-size and synchronous
/// layout callbacks then observe the live updated viewer without colliding with a held guard.
struct SharedViewerAdapter<'a>(&'a ViewerHandle);

impl FitViewer for SharedViewerAdapter<'_> {
    fn reset_fit(&mut self, viewport_width: f64, viewport_height: f64) {
        FitViewer::reset_fit(&mut *self.0.borrow_mut(), viewport_width, viewport_height);
    }
}

macro_rules! shared_viewer_update {
    ($name:ident($($arg:ident: $kind:ty),* $(,)?) -> $result:ty) => {
        fn $name(&mut self, $($arg: $kind),*) -> $result {
            self.0.borrow_mut().$name($($arg),*)
        }
    };
}

impl PointerViewer for SharedViewerAdapter<'_> {
    fn is_fit(&self) -> bool {
        self.0.borrow().is_fit()
    }
    fn zoom(&self) -> f64 {
        self.0.borrow().zoom()
    }
    shared_viewer_update!(set_zoom(value: f64) -> ViewerUpdate);
    shared_viewer_update!(zoom_to_actual_size() -> ViewerUpdate);
    shared_viewer_update!(zoom_to_fit_width() -> ViewerUpdate);
    shared_viewer_update!(zoom_to_fit_height() -> ViewerUpdate);
    shared_viewer_update!(zoom_in() -> ViewerUpdate);
    shared_viewer_update!(zoom_out() -> ViewerUpdate);
    shared_viewer_update!(wheel_zoom(delta: i32) -> ViewerUpdate);
    shared_viewer_update!(update_viewport(width: f64, height: f64, force: bool) -> ViewerUpdate);
    shared_viewer_update!(
        apply_initial_view_mode(
            mode: InitialViewMode,
            width: f64,
            height: f64,
            click_zoom_percent: i32,
            keep_zoom: bool,
        ) -> Option<ViewerUpdate>
    );
}

/// Maps `ViewportOperationVersion` (`i64`) to `viewport::fit::OperationVersion` (`u64`). The cast only reinterprets the bits: equality and
/// supersession are preserved, including across the wrap at `i64::MAX`.
struct VersionAdapter<'a>(&'a mut ViewportOperationVersion);

impl OperationVersion for VersionAdapter<'_> {
    #[allow(clippy::cast_sign_loss)] // bit reinterpretation, see the type doc
    fn next(&mut self) -> u64 {
        self.0.next_version() as u64
    }

    #[allow(clippy::cast_sign_loss)] // bit reinterpretation, see the type doc
    fn current(&self) -> u64 {
        self.0.current() as u64
    }
}

/// The handle the window's message handlers hold: a `Weak` of the core, so the window never keeps the input alive. A dead core answers
/// "not handled" and does nothing.
struct WeakPorts(Weak<InputCore>);

impl KeyInputPort for WeakPorts {
    fn handle_key_down(&self, key: KeyId, is_system_key: bool, is_repeat: bool, message_time: i32) -> bool {
        self.0
            .upgrade()
            .is_some_and(|core| core.handle_key_down_impl(key, is_system_key, is_repeat, message_time))
    }

    fn message_time(&self) -> i32 {
        self.0
            .upgrade()
            .map_or(0, |core| (core.deps.environment.message_time)())
    }
}

impl PointerInputPort for WeakPorts {
    fn handle_pointer_down(&self, button: PointerButton, pixel_x: i32, pixel_y: i32) -> bool {
        self.0
            .upgrade()
            .is_some_and(|core| core.handle_pointer_down_impl(button, pixel_x, pixel_y))
    }

    fn handle_pointer_move(&self, pixel_x: i32, pixel_y: i32, left_button_pressed: bool) {
        if let Some(core) = self.0.upgrade() {
            core.handle_pointer_move_impl(pixel_x, pixel_y, left_button_pressed);
        }
    }

    fn handle_left_button_up(&self, pixel_x: i32, pixel_y: i32) {
        if let Some(core) = self.0.upgrade() {
            core.handle_left_button_up_impl(pixel_x, pixel_y);
        }
    }

    fn handle_capture_lost(&self) {
        if let Some(core) = self.0.upgrade() {
            core.handle_capture_lost_impl();
        }
    }
}

impl WheelInputPort for WeakPorts {
    fn screen_to_client_dip(&self, screen_pixel: PointD) -> PointD {
        match self.0.upgrade() {
            Some(core) => WheelInputPort::screen_to_client_dip(&*core, screen_pixel),
            None => screen_pixel,
        }
    }

    fn handle_vertical_wheel(&self, delta: i32, ctrl: bool, client_dip: PointD) -> bool {
        self.0
            .upgrade()
            .is_some_and(|core| core.handle_vertical_wheel_impl(delta, ctrl, client_dip))
    }

    fn handle_horizontal_wheel(&self, delta: i32, ctrl: bool, client_dip: PointD) -> bool {
        self.0
            .upgrade()
            .is_some_and(|core| core.handle_horizontal_wheel_impl(delta, ctrl, client_dip))
    }
}

impl ShellInput {
    /// C# constructor: builds the controllers (`PointerInputController::new(ticks_per_ms)`, `ShortcutRouter::from_settings` of the current settings),
    /// installs the frame router on the surface, subscribes `Deactivated` (stops the glide) and adds the keyboard, pointer and wheel handlers to the
    /// window, in that order.
    pub fn new(deps: ShellInputDeps) -> ShellInput {
        let settings = (deps.settings)();
        let state = InputState {
            pointer: PointerInputController::new(deps.ticks_per_ms),
            router: ShortcutRouter::from_settings(&settings.shortcuts, &settings.actions),
            versions: ViewportOperationVersion::new(),
            clicks: ClickCounter::new(),
        };
        let id = NEXT_INPUT_ID.fetch_add(1, Ordering::Relaxed);
        let core = Rc::new(InputCore {
            id,
            deps,
            state: RefCell::new(state),
            router_settings: RefCell::new(settings),
            overlay_hit_test: RefCell::new(None),
            activation_key_owned: RefCell::new(None),
            escape_interceptor: RefCell::new(None),
            escape_used: Cell::new(false),
            pointer_activity: RefCell::new(Vec::new()),
            next_activity_id: Cell::new(1),
            last_pointer_position: Cell::new(None),
            in_pointer_call: Cell::new(false),
            compare_drag: Cell::new(None),
            capture_lost_while_busy: Cell::new(false),
            photo_held: Cell::new(false),
            deactivated_subscription: Cell::new(None),
            disposed: Cell::new(false),
        });
        INPUTS.with(|inputs| inputs.borrow_mut().insert(id, Rc::downgrade(&core)));

        // The frame router: a Weak, so the surface never keeps the input alive.
        let weak = Rc::downgrade(&core);
        let router: FrameRouter = Rc::new(move |ticks| {
            if let Some(core) = weak.upgrade() {
                core.on_render_frame(ticks);
            }
        });
        core.deps.surface.borrow_mut().set_frame_router(Some(router));

        // `Deactivated` stops the glide (it does not end a pan, like C#).
        let weak = Rc::downgrade(&core);
        let subscription = core.deps.window.subscribe(
            ShellWindowEvent::Deactivated,
            Box::new(move || {
                if let Some(core) = weak.upgrade() {
                    core.stop_kinetic_impl();
                }
            }),
        );
        core.deactivated_subscription.set(Some(subscription));

        // Keyboard, pointer, wheel, in that order.
        let ports = Rc::new(WeakPorts(Rc::downgrade(&core)));
        core.deps
            .window
            .add_message_handler(Rc::new(KeyboardMessageHandler::new(
                Rc::clone(&ports) as Rc<dyn KeyInputPort>
            )));
        core.deps.window.add_message_handler(Rc::new(PointerMessageHandler::new(
            Rc::clone(&ports) as Rc<dyn PointerInputPort>
        )));
        core.deps
            .window
            .add_message_handler(Rc::new(WheelMessageHandler::new(ports as Rc<dyn WheelInputPort>)));
        ShellInput { core }
    }

    /// C# `Dispose()`: idempotent; unsubscribes `Deactivated`, clears the frame router, `Pointer.OnWindowClosed()` (stops the glide, ends a pan).
    pub fn dispose(&self) {
        let core = &self.core;
        if core.disposed.replace(true) {
            return;
        }
        if let Some(subscription) = core.deactivated_subscription.take() {
            core.deps.window.unsubscribe(subscription);
        }
        core.deps.surface.borrow_mut().set_frame_router(None);
        core.with_pointer_surface(|pointer, surface| pointer.on_window_closed(surface));
        unregister_input(core.id);
    }

    /// C# `RebuildShortcuts(settings)` (R2-F-27: only when the settings change).
    pub fn rebuild_shortcuts(&self, settings: &AppSettings) {
        self.core
            .state
            .borrow_mut()
            .router
            .rebuild(&settings.shortcuts, &settings.actions);
    }

    /// C# `NoteCurrentIndexChanged(index)`: `Pointer.OnCurrentIndexChanged` (navigation stops a glide; a full-resolution swap of the same image does not).
    pub fn note_current_index_changed(&self, index: i32) {
        self.core
            .with_pointer_surface(|pointer, surface| pointer.on_current_index_changed(surface, index));
    }

    /// C# `OnZoomModeChanged` (the `ViewerState.ZoomModeChanged` handler): stops the glide. The Rust viewer has no event: this runs when a pointer
    /// call reports `ViewerUpdate::zoom_mode_changed` and when the main window sees a zoom or stretch bit in a view-model `ChangeSet` (14c).
    pub fn on_zoom_mode_changed(&self) {
        self.core.stop_kinetic_impl();
    }

    /// C# `ApplyInitialViewAsync()`: `Pointer.apply_initial_view(settings.initial_view_mode, settings.click_zoom_percent)`.
    pub fn apply_initial_view(&self) {
        let core = &self.core;
        let step = core.run_pointer(|pointer, ctx| {
            let mode = ctx.settings.initial_view_mode;
            let percent = ctx.settings.click_zoom_percent;
            pointer.apply_initial_view(ctx, mode, percent)
        });
        core.post_pointer_step(step);
    }

    /// C# `Pointer.OnWindowPreviewMouseDown()`: the window-level press tunnel without a mouse message, called by the main window's scroll-bar press hook
    /// (`MainWindowFeature::on_scroll_bar_press`, 14c's `InputFeature`). Runs `pointer.on_window_preview_mouse_down(surface)` (stops a kinetic glide and cancels a
    /// pending fit), under the same borrow discipline as `handle_pointer_down`.
    pub fn pointer_press_tunnel(&self) {
        self.core.pointer_press_tunnel_impl();
    }

    /// Rust-only (W5): ends the glide, a compare drag and an image pan, so that nothing keeps moving by the coordinates
    /// of an image area that is about to change. The later release of the button then means nothing.
    pub fn end_drags(&self) {
        // Inside a pointer call the state is borrowed: the call ends before any area change it could cause.
        if self.core.in_pointer_call.get() {
            return;
        }
        self.core.stop_kinetic_impl();
        self.core.end_compare_drag();
        self.core
            .with_pointer_surface(|pointer, surface| pointer.cancel_pan(surface));
    }

    /// C# `ApplyFitAsync()`: `apply_fit_start(.., cancel_pan = Pointer.cancel_pan)`; an `AwaitRender` continuation is posted at Render priority and
    /// resumed with `apply_fit_resume`.
    pub fn apply_fit(&self) {
        if self.core.deps.host.is_compare_visible() && !self.core.deps.host.basic_mode() {
            self.core.compare_apply(CompareGesture::Fit, None, None);
            return;
        }
        self.core.apply_fit_impl();
    }

    /// C# `ExecuteAsync(command)` (public: menus and buttons run the same path as keys): the viewport commands run on the controllers
    /// (`ZoomActualSize`, `ToggleFit`, `ZoomIn`, `ZoomOut`, `ClickZoom`, `FitWidth`/`FitWidth2` with `misc::window_helpers::fit_width_anchor_for`,
    /// `FitHeight`), the rest goes to `ShellInputHost::execute`. An `Err` is logged and reported with the command name.
    pub fn execute(&self, command: ReviewCommand) {
        self.core.execute_guarded(command);
    }

    /// C# `Input.Pointer.SetClickZoomLevelAsync(percent)` (used by the Zoom menu, 14c and 14f): `set_click_zoom_level` plus its continuation.
    pub fn set_click_zoom_level(&self, percent: i32) {
        let core = &self.core;
        if core.deps.host.is_compare_visible() && !core.deps.host.basic_mode() {
            core.compare_apply(CompareGesture::Level(percent), None, None);
            return;
        }
        let step = core.run_pointer(|pointer, ctx| pointer.set_click_zoom_level(ctx, percent));
        core.post_pointer_step(step);
    }

    /// C# `OnSourceSizeSwapping` (`PointerInputController` subscribes to `ViewerState.SourceSizeSwapping` in its constructor; ADR 0008 amendment R4): the shell
    /// calls this from the closure it passes to `ViewerState::swap_source_size`, with the viewer state BEFORE the size changes. The re-anchor of the image
    /// point at the viewport centre is posted at Render priority (it runs after the layout of the new size). Nothing here reads the viewer through its
    /// handle (the caller holds it mutably): the state is the `before` argument.
    pub fn on_source_size_swapping(&self, before: &ViewerState) {
        let core = &self.core;
        let continuation = {
            // The production hook fires from the presenter, possibly inside another input call: a busy input skips the re-anchor (no RefCell panic).
            let (Ok(mut guard), Ok(surface)) = (core.state.try_borrow_mut(), core.deps.surface.try_borrow()) else {
                return;
            };
            let _busy = BusyScope::enter(&core.in_pointer_call);
            let InputState { pointer, versions, .. } = &mut *guard;
            pointer.on_source_size_swapping(before, &*surface, versions);
            pointer.take_pending_continuation()
        };
        if let Some(continuation) = continuation {
            core.post_pointer_step(PointerStep::AwaitRender(continuation));
        }
    }

    /// C# `Input.Clicks.Reset()` (`internal`, used by the G-INPUT replay): forget the current click chain.
    pub fn reset_clicks(&self) {
        self.core.state.borrow_mut().clicks.reset();
    }

    /// C# `Input.Clicks.Seed(...)` (`internal`, used by the G-INPUT replay): as if `count` consecutive clicks had happened, the last at `time`.
    pub fn seed_clicks(&self, button: PointerButton, x: i32, y: i32, time: i32, count: i32) {
        self.core.state.borrow_mut().clicks.seed(button, x, y, time, count);
    }

    /// C# `Pointer.StopKinetic()` (Refresh and `Deactivated` use it).
    pub fn stop_kinetic(&self) -> bool {
        self.core.stop_kinetic_impl()
    }

    /// C# `OverlayHitTest` setter: true when the DIP point is over an overlay element that takes the mouse.
    pub fn set_overlay_hit_test(&self, test: Option<PointTest>) {
        *self.core.overlay_hit_test.borrow_mut() = test;
    }

    /// C# `ActivationKeyOwned` setter: a focused button or compare cell owns Space/Enter.
    pub fn set_activation_key_owned(&self, owned: Option<Predicate>) {
        *self.core.activation_key_owned.borrow_mut() = owned;
    }

    /// C# `EscapeInterceptor` setter: Esc closes the Tools popup first (R7-6); true = handled.
    pub fn set_escape_interceptor(&self, interceptor: Option<Predicate>) {
        *self.core.escape_interceptor.borrow_mut() = interceptor;
    }

    /// C# `PointerActivity +=`: mouse move or horizontal wheel (the auto-hide of the overlay).
    pub fn subscribe_pointer_activity(&self, handler: ActivityHandler) -> EventHandlerId {
        let id = self.core.next_activity_id.get();
        self.core.next_activity_id.set(id + 1);
        self.core.pointer_activity.borrow_mut().push((id, handler));
        id
    }

    /// C# `PointerActivity -=`; an unknown id is a no-op.
    pub fn unsubscribe_pointer_activity(&self, id: EventHandlerId) {
        self.core
            .pointer_activity
            .borrow_mut()
            .retain(|(existing, _)| *existing != id);
    }

    /// C# `LastPointerPosition`: the last mouse-move position in client DIP.
    pub fn last_pointer_position(&self) -> Option<PointD> {
        self.core.last_pointer_position.get()
    }

    /// The handler of 14a's keyboard decode (`Rc<dyn KeyInputPort>` over the shared core).
    pub fn key_port(&self) -> Rc<dyn KeyInputPort> {
        Rc::clone(&self.core) as Rc<dyn KeyInputPort>
    }

    /// The pointer port.
    pub fn pointer_port(&self) -> Rc<dyn PointerInputPort> {
        Rc::clone(&self.core) as Rc<dyn PointerInputPort>
    }

    /// The wheel port.
    pub fn wheel_port(&self) -> Rc<dyn WheelInputPort> {
        Rc::clone(&self.core) as Rc<dyn WheelInputPort>
    }
}

impl Drop for InputCore {
    fn drop(&mut self) {
        unregister_input(self.id);
    }
}

impl InputCore {
    /// C# `PixelsToDip` / `ClientDip(x, y)`: `window.client_pixel_to_dip` (pixels over `dpi_scale`, from the image area origin).
    fn client_dip(&self, pixel_x: i32, pixel_y: i32) -> PointD {
        self.deps.window.client_pixel_to_dip(pixel_x, pixel_y)
    }

    /// C# `IsOverImage(point)`: inside the image rectangle (`surface.image_origin()`, `image_actual_width/height`), `RectD::contains`.
    fn is_over_image(&self, point: PointD) -> bool {
        let surface = self.deps.surface.borrow();
        let origin = surface.image_origin();
        RectD {
            x: origin.x,
            y: origin.y,
            width: surface.image_actual_width(),
            height: surface.image_actual_height(),
        }
        .contains(point)
    }

    /// C# `IsInsideViewport(point)`: `0 <= x < viewport_width && 0 <= y < viewport_height`.
    fn is_inside_viewport(&self, point: PointD) -> bool {
        let surface = self.deps.surface.borrow();
        point.x >= 0.0 && point.y >= 0.0 && point.x < surface.viewport_width() && point.y < surface.viewport_height()
    }

    /// C# `IsOverOverlay(point)`.
    fn is_over_overlay(&self, point: PointD) -> bool {
        // The hook is cloned out first: it may call back into the input (set another hook).
        let test = self.overlay_hit_test.borrow().clone();
        test.is_some_and(|test| test(point))
    }

    /// Calls a parameterless predicate hook; unset = false.
    fn call_predicate(slot: &RefCell<Option<Predicate>>) -> bool {
        let predicate = slot.borrow().clone();
        predicate.is_some_and(|predicate| predicate())
    }

    /// C# `PointerActivity?.Invoke`: the handlers are cloned out of the list first, no borrow is held while they run.
    fn raise_pointer_activity(&self) {
        let handlers: Vec<ActivityHandler> = self
            .pointer_activity
            .borrow()
            .iter()
            .map(|(_, handler)| Rc::clone(handler))
            .collect();
        for handler in handlers {
            handler();
        }
    }

    /// Runs one controller call with scoped state/surface borrows and per-operation viewer access. In this order: settings read, `f`, state/surface borrows released, a
    /// `WM_CAPTURECHANGED` remembered during the call replayed, then the recorded effects (`next`, `previous`, `apply_fit`), then the viewer update
    /// (`zoom_mode_changed` stops the glide, C# `OnZoomModeChanged`). The caller posts the returned `PointerStep`, if any.
    fn run_pointer<R>(&self, f: impl FnOnce(&mut PointerInputController, &mut PointerContext<'_>) -> R) -> R {
        let settings = (self.deps.settings)();
        let (result, effects) = {
            let _busy = BusyScope::enter(&self.in_pointer_call);
            let mut guard = self.state.borrow_mut();
            let state = &mut *guard;
            let mut viewer = SharedViewerAdapter(&self.deps.viewer);
            let mut surface = self.deps.surface.borrow_mut();
            let mut commands = ShellPointerCommands {
                host: &*self.deps.host,
                effects: Vec::new(),
            };
            let result = {
                let mut ctx = PointerContext {
                    surface: &mut *surface,
                    viewer: &mut viewer,
                    settings: &settings,
                    versions: &mut state.versions,
                    commands: &mut commands,
                    log: &*self.deps.log,
                };
                f(&mut state.pointer, &mut ctx)
            };
            (result, commands.effects)
        };
        self.replay_capture_lost();
        for effect in effects {
            match effect {
                PointerEffect::Next => self.deps.host.next(),
                PointerEffect::Previous => self.deps.host.previous(),
                PointerEffect::ApplyFit => self.apply_fit_impl(),
            }
        }
        let update = self.state.borrow_mut().pointer.take_viewer_update();
        if update.zoom_mode_changed {
            self.stop_kinetic_impl();
            self.deps.host.on_viewer_zoom_mode_changed();
        }
        if !update.changes.is_empty() {
            self.deps.window.invalidate();
        }
        self.report_photo_held();
        result
    }

    /// Tells the host when a press on the photo began or ended, after the borrows of the call are gone.
    fn report_photo_held(&self) {
        let Ok(held) = self.state.try_borrow().map(|state| state.pointer.is_press_tracked()) else {
            return;
        };
        if self.photo_held.replace(held) != held {
            self.deps.host.set_photo_held(held);
        }
    }

    /// Like [`InputCore::run_pointer`] for the calls that only need the controller and the surface (`stop_kinetic`, `cancel_pan`, ...): the viewer and
    /// the settings are not touched, so a stop can never collide with a viewer borrow of the host.
    fn with_pointer_surface<R>(&self, f: impl FnOnce(&mut PointerInputController, &mut dyn ImageSurface) -> R) -> R {
        let result = {
            let _busy = BusyScope::enter(&self.in_pointer_call);
            let mut guard = self.state.borrow_mut();
            let mut surface = self.deps.surface.borrow_mut();
            f(&mut guard.pointer, &mut *surface)
        };
        self.replay_capture_lost();
        self.report_photo_held();
        result
    }

    /// A `WM_CAPTURECHANGED` that arrived while a pure call was running (from our own `ReleaseCapture`) is replayed ONCE after the borrows are gone:
    /// the outer call already cancelled the pan, so this second `cancel_pan` is idempotent. It is not replayed again if that call
    /// provokes another message (`release_mouse_capture` only releases a capture it holds).
    fn replay_capture_lost(&self) {
        if self.capture_lost_while_busy.replace(false) {
            {
                let _busy = BusyScope::enter(&self.in_pointer_call);
                let mut guard = self.state.borrow_mut();
                let mut surface = self.deps.surface.borrow_mut();
                guard.pointer.on_lost_capture(&mut *surface);
            }
            self.capture_lost_while_busy.set(false);
        }
    }

    fn stop_kinetic_impl(&self) -> bool {
        self.with_pointer_surface(|pointer, surface| pointer.stop_kinetic(surface))
    }

    fn pointer_press_tunnel_impl(&self) {
        self.with_pointer_surface(|pointer, surface| pointer.on_window_preview_mouse_down(surface));
    }

    /// C# `ApplyFitAsync()` up to the render yield.
    fn apply_fit_impl(&self) {
        let step = {
            let _busy = BusyScope::enter(&self.in_pointer_call);
            let mut guard = self.state.borrow_mut();
            let InputState { pointer, versions, .. } = &mut *guard;
            let surface_cell: &RefCell<dyn InputSurface> = &self.deps.surface;
            let mut fit_surface = SurfaceFitAdapter(surface_cell);
            let mut fit_viewer = SharedViewerAdapter(&self.deps.viewer);
            let mut version_adapter = VersionAdapter(versions);
            apply_fit_start(
                &mut fit_surface,
                &mut fit_viewer,
                &mut version_adapter,
                &mut || pointer.cancel_pan(&mut *surface_cell.borrow_mut()),
                is_stable_viewport,
            )
        };
        self.finish_fit_step(step);
    }

    /// The continuation of a Fit pass (`apply_fit_resume`), run from the posted action with fresh borrows.
    fn resume_fit(&self, continuation: FitContinuation) {
        let step = {
            let _busy = BusyScope::enter(&self.in_pointer_call);
            let mut guard = self.state.borrow_mut();
            let mut fit_surface = SurfaceFitAdapter(&self.deps.surface);
            let mut version_adapter = VersionAdapter(&mut guard.versions);
            apply_fit_resume(continuation, &mut fit_surface, &mut version_adapter, is_stable_viewport)
        };
        self.finish_fit_step(step);
    }

    /// After a Fit step: replay a remembered capture loss, honour the `ZoomModeChanged` of `ResetFit` (the `FitViewer` seam returns `()`, so the
    /// viewer keeps it pending), repaint, and post the next pass.
    fn finish_fit_step(&self, step: FitStep) {
        self.replay_capture_lost();
        self.report_photo_held();
        let zoom_mode_changed = self.deps.viewer.borrow_mut().take_pending_zoom_mode_changed();
        if zoom_mode_changed {
            self.stop_kinetic_impl();
            self.deps.host.on_viewer_zoom_mode_changed();
        }
        self.deps.window.invalidate();
        self.post_fit_step(step);
    }

    fn post_fit_step(&self, step: FitStep) {
        if let FitStep::AwaitRender(continuation) = step {
            let id = self.id;
            self.deps.dispatcher.post_with_priority(
                Box::new(move || {
                    with_input(id, |core| core.resume_fit(continuation));
                }),
                UiPriority::Render,
            );
        }
    }

    /// `execute` with the error mapping of `ExecuteGuardedAsync`: an `Err` of the host is logged and reported with the command name.
    fn execute_guarded(&self, command: ReviewCommand) {
        if let Err(error) = self.execute_command(command) {
            let name = format!("{:?}", command.kind);
            self.deps.log.error(&format!("Command {name} failed"), Some(&*error));
            self.deps.host.report_action_failed(&name, &*error);
        }
    }

    /// C# `ExecuteAsync(command)`: the viewport commands on the controllers, everything else on the host (after every borrow was released).
    fn execute_command(&self, command: ReviewCommand) -> Result<(), Box<dyn Error>> {
        // Rust-only (W4): the grid covers the photo, so zoom and pan commands do nothing there.
        if matches!(
            command.kind,
            ReviewCommandType::ToggleFit
                | ReviewCommandType::ZoomIn
                | ReviewCommandType::ZoomOut
                | ReviewCommandType::ZoomActualSize
                | ReviewCommandType::ZoomToggleActual
                | ReviewCommandType::ClickZoom
                | ReviewCommandType::CustomZoom
                | ReviewCommandType::FitWidth
                | ReviewCommandType::FitWidth2
                | ReviewCommandType::FitHeight
        ) && self.deps.host.workspace_keys() == WorkspaceKeys::Grid
        {
            return Ok(());
        }
        if self.deps.host.is_compare_visible()
            && !self.deps.host.basic_mode()
            && let Some(gesture) = self.compare_command_gesture(command.kind)
        {
            self.compare_apply(gesture, None, Some(self.compare_keyboard_anchor()));
            return Ok(());
        }
        match command.kind {
            ReviewCommandType::ZoomActualSize => {
                let step = self.run_pointer(|pointer, ctx| pointer.zoom_actual_size(ctx));
                self.post_pointer_step(step);
            }
            ReviewCommandType::ZoomToggleActual => {
                let step = self.run_pointer(|pointer, ctx| pointer.toggle_actual_size(ctx));
                self.post_pointer_step(step);
            }
            ReviewCommandType::ToggleFit => self.apply_fit_impl(),
            ReviewCommandType::ZoomIn => {
                let step = self.run_pointer(|pointer, ctx| pointer.zoom_in(ctx));
                self.post_pointer_step(step);
            }
            ReviewCommandType::ZoomOut => {
                let step = self.run_pointer(|pointer, ctx| pointer.zoom_out(ctx));
                self.post_pointer_step(step);
            }
            ReviewCommandType::ClickZoom => {
                let step = self.run_pointer(|pointer, ctx| pointer.toggle_click_zoom(ctx));
                self.post_pointer_step(step);
            }
            ReviewCommandType::FitWidth | ReviewCommandType::FitWidth2 => {
                let second = command.kind == ReviewCommandType::FitWidth2;
                let step = self.run_pointer(|pointer, ctx| {
                    let anchor = window_helpers::fit_width_anchor_for(ctx.settings, second);
                    pointer.fit_width(ctx, anchor)
                });
                self.post_pointer_step(step);
            }
            ReviewCommandType::FitHeight => {
                let step = self.run_pointer(|pointer, ctx| pointer.fit_height(ctx));
                self.post_pointer_step(step);
            }
            _ => return self.deps.host.execute(command),
        }
        Ok(())
    }

    // ---- synced compare view (Rust-only, C3) ----

    /// The compare gesture of a zoom command; `None` for every other command.
    fn compare_command_gesture(&self, kind: ReviewCommandType) -> Option<CompareGesture> {
        let settings = (self.deps.settings)();
        Some(match kind {
            ReviewCommandType::ToggleFit => CompareGesture::Fit,
            ReviewCommandType::ZoomIn => CompareGesture::ZoomIn,
            ReviewCommandType::ZoomOut => CompareGesture::ZoomOut,
            ReviewCommandType::ZoomActualSize => CompareGesture::ActualSize,
            ReviewCommandType::ZoomToggleActual => CompareGesture::ClickZoom {
                percent: 100,
                toggles_fit: true,
            },
            ReviewCommandType::ClickZoom => CompareGesture::ClickZoom {
                percent: settings.click_zoom_percent,
                toggles_fit: settings.click_zoom_key_toggles_fit,
            },
            ReviewCommandType::FitWidth | ReviewCommandType::FitWidth2 => CompareGesture::FitWidth(
                window_helpers::fit_width_anchor_for(&settings, kind == ReviewCommandType::FitWidth2),
            ),
            ReviewCommandType::FitHeight => CompareGesture::FitHeight,
            _ => return None,
        })
    }

    /// The keyboard zoom anchor; the view model uses it only when it lies in the selected cell.
    fn compare_keyboard_anchor(&self) -> PointD {
        let settings = (self.deps.settings)();
        let client = self.deps.window.client_size_dip();
        resolve_keyboard_zoom_anchor(
            settings.keyboard_zoom_anchor_or_default(),
            self.last_pointer_position.get(),
            client.width,
            client.height,
        )
    }

    fn compare_request(
        &self,
        gesture: CompareGesture,
        acting: Option<usize>,
        anchor: Option<PointD>,
    ) -> CompareRequest {
        let client = self.deps.window.client_size_dip();
        let bottom = self.deps.host.compare_bottom_margin();
        CompareRequest {
            contents: [CompareSide::Left, CompareSide::Right]
                .map(|side| compare_layout::content_above(client, side, bottom)),
            dpi_scale: self.deps.window.dpi_scale(),
            gesture,
            acting,
            anchor,
        }
    }

    /// Applies a gesture and repaints when the view changed.
    fn compare_apply(&self, gesture: CompareGesture, acting: Option<usize>, anchor: Option<PointD>) {
        let request = self.compare_request(gesture, acting, anchor);
        if self.deps.host.compare_gesture(&request) {
            self.deps.window.invalidate();
        }
    }

    /// A left press on a compare cell: it is selected as before, and when its photo is larger than the cell the press also
    /// starts a drag. Returns whether the press was taken.
    fn compare_press(&self, point: PointD) -> bool {
        let bottom = self.deps.host.compare_bottom_margin();
        let Some(side) = compare_layout::hit_test_above(self.deps.window.client_size_dip(), point, bottom) else {
            return false;
        };
        self.deps.host.select_compare_side(side == CompareSide::Left);
        if self.deps.host.basic_mode() {
            return false;
        }
        let side = side as usize;
        let request = self.compare_request(CompareGesture::CanPan, Some(side), None);
        if !self.deps.host.compare_gesture(&request) {
            return false;
        }
        self.compare_drag.set(Some(CompareDrag {
            side,
            start: point,
            last: point,
            moved: false,
        }));
        self.with_pointer_surface(|_, surface| {
            surface.set_pan_cursor(true);
            surface.capture_mouse();
        });
        true
    }

    fn compare_drag_move(&self, mut drag: CompareDrag, point: PointD, left_button_pressed: bool) {
        if !left_button_pressed || !self.deps.host.is_compare_visible() {
            self.end_compare_drag();
            return;
        }
        if !drag.moved {
            let (horizontal, vertical) = self.deps.surface.borrow().drag_threshold();
            if !is_beyond_drag_threshold(point.x - drag.start.x, point.y - drag.start.y, horizontal, vertical) {
                return;
            }
            drag.moved = true;
        }
        let delta = PointD {
            x: point.x - drag.last.x,
            y: point.y - drag.last.y,
        };
        drag.last = point;
        self.compare_drag.set(Some(drag));
        self.compare_apply(CompareGesture::Pan(delta), Some(drag.side), None);
    }

    fn end_compare_drag(&self) {
        // Taken first: releasing the capture sends the capture-lost message at once.
        if self.compare_drag.take().is_some() {
            self.with_pointer_surface(|_, surface| {
                surface.release_mouse_capture();
                surface.set_pan_cursor(false);
            });
        }
    }

    fn compare_wheel(&self, input: WheelInput, client_dip: PointD) -> bool {
        if self.deps.host.basic_mode() {
            return false;
        }
        let settings = (self.deps.settings)();
        // The cell under the cursor takes the gesture (outside both cells: the selected one).
        let bottom = self.deps.host.compare_bottom_margin();
        let side = compare_layout::hit_test_above(self.deps.window.client_size_dip(), client_dip, bottom)
            .map(|side| side as usize);
        // A request that changes nothing: can that cell pan, so that a touchpad swipe moves the photos?
        let zoomed = self
            .deps
            .host
            .compare_gesture(&self.compare_request(CompareGesture::CanPan, side, None));
        let action = self
            .state
            .borrow_mut()
            .pointer
            .route_compare_wheel(input, &settings, zoomed);
        let gesture = match action {
            CompareWheel::Ignore => return false,
            CompareWheel::ZoomIn => CompareGesture::ZoomIn,
            CompareWheel::ZoomOut => CompareGesture::ZoomOut,
            CompareWheel::Pan(delta) => CompareGesture::Pan(delta),
        };
        self.compare_apply(gesture, side, Some(client_dip));
        true
    }

    /// C# `HandleKeyDown`: the decision order (see the contract), then the command OUTSIDE every borrow.
    fn handle_key_down_impl(&self, key: KeyId, is_system_key: bool, is_repeat: bool, message_time: i32) -> bool {
        let host = &self.deps.host;
        let modifiers = (self.deps.environment.modifiers)();

        // Rust-only: see `escape_used`.
        if key == KeyId::ESCAPE {
            if is_repeat && self.escape_used.get() {
                return true;
            }
            self.escape_used.set(false);
        }
        // Rust-only (E4): in edit mode the arrows belong to the router, also when zoomed in.
        let editing = host.is_edit_mode();
        // Rust-only (W4).
        let workspace = host.workspace_keys();
        // An arrow the controller consumes decides about the glide itself; every other key stops it unconditionally.
        let arrow_consumed = modifiers == KeyModifiers::NONE
            && !editing
            && workspace != WorkspaceKeys::Grid
            && !host.is_compare_visible()
            && self.run_pointer(|pointer, ctx| pointer.try_pan_by_arrow(ctx, key, is_repeat));
        if !arrow_consumed {
            self.stop_kinetic_impl();
        }

        let perf = PhotoReviewPerf::log();
        if perf.is_enabled() {
            let delay = (self.deps.environment.tick_count)().wrapping_sub(message_time);
            perf.key_input(0, key.name(), f64::from(delay));
        }

        if arrow_consumed {
            return true;
        }
        // Rust-only (W10): Esc takes back a slider drag before anything else, also in full screen. Its repeats are
        // swallowed (`escape_used`).
        if key == KeyId::ESCAPE && host.cancel_edit_drag() {
            self.escape_used.set(true);
            return true;
        }
        // R7-6: Esc closes the Tools popup first, not the application.
        if key == KeyId::ESCAPE && Self::call_predicate(&self.escape_interceptor) {
            return true;
        }
        // Q-R25: Esc during a duplicate check cancels it (before leaving fullscreen or closing); the key is swallowed. Rust-only (E6): the same for
        // a running export, and for a running batch (multi-select). Its repeats are swallowed too (`escape_used`).
        if key == KeyId::ESCAPE && (host.cancel_duplicate_check() || host.cancel_batch() || host.cancel_export()) {
            self.escape_used.set(true);
            return true;
        }
        // Space/Enter belong to a focused button or compare cell.
        if (key == KeyId::SPACE || key == KeyId::ENTER) && Self::call_predicate(&self.activation_key_owned) {
            return false;
        }

        self.rebuild_router_if_settings_changed();
        let route_state = RouteState {
            is_fullscreen: host.is_fullscreen(),
            has_image: host.has_images(),
            has_compare_pair: host.current_has_compare_pair(),
            is_compare_visible: host.is_compare_visible(),
            has_capture_pair: host.current_has_capture_pair(),
            rating_enabled: host.rating_enabled(),
            collections_enabled: host.collections_enabled(),
            survey: SurveyKeys::of(host.survey_cells()),
            is_edit_mode: editing,
            workspace,
            curve_point: host.curve_point_armed(),
            features: host.feature_keys(),
            basic: host.basic_mode(),
            rating_hint: host.rating_hint(),
            app_keys: host.app_keys(),
        };
        let command = self.state.borrow().router.try_resolve(
            if is_system_key { KeyId::SYSTEM } else { key },
            if is_system_key { key } else { KeyId::NONE },
            modifiers,
            route_state,
        );
        let Some(command) = command else {
            return false;
        };
        // R2-F-06: a file action never repeats while the key is held; the key is still swallowed.
        if !(is_repeat && command.ignores_auto_repeat()) {
            // Rust-only: an Esc that leaves edit mode or the survey is used up. (W4) In the workspace every Esc is:
            // holding it must not end in the Classic "close".
            if key == KeyId::ESCAPE
                && (command.kind == ReviewCommandType::ToggleEdit
                    || command == ReviewCommand::TOGGLE_SURVEY
                    || command.kind == ReviewCommandType::Feature
                    || workspace != WorkspaceKeys::Off)
            {
                self.escape_used.set(true);
            }
            // Rust-only (W4): in the grid a file key acts only on a cell that is on screen; else it only shows it.
            // A selection is wider than the screen; its commands say how many photos they take.
            if workspace == WorkspaceKeys::Grid
                && command.kind.acts_on_selection()
                && !(command.kind.takes_selection() && host.grid_has_selection())
                && !host.grid_selection_visible()
            {
                host.reveal_grid_selection();
                return true;
            }
            self.execute_guarded(command);
        }
        true
    }

    /// the settings object changed since the router was built: rebuild lazily at the next key.
    fn rebuild_router_if_settings_changed(&self) {
        let current = (self.deps.settings)();
        let mut last = self.router_settings.borrow_mut();
        if !Arc::ptr_eq(&current, &last) {
            self.state
                .borrow_mut()
                .router
                .rebuild(&current.shortcuts, &current.actions);
            *last = current;
        }
    }

    /// C# `HandlePointerDown`.
    fn handle_pointer_down_impl(&self, button: PointerButton, pixel_x: i32, pixel_y: i32) -> bool {
        let environment = &self.deps.environment;
        let time = (environment.message_time)();
        let (slop_width, slop_height) = (environment.double_click_size_pixels)(dpi_of(self.deps.window.dpi_scale()));
        let double_click_time = (environment.double_click_time_ms)();
        // Registered before the routing, so a rejected press still counts toward a later double click.
        let click_count = self.state.borrow_mut().clicks.register(
            button,
            pixel_x,
            pixel_y,
            time,
            double_click_time,
            slop_width,
            slop_height,
        );
        // The window-level tunnel runs for EVERY button, also over the overlay and while comparing.
        self.pointer_press_tunnel_impl();

        let point = self.client_dip(pixel_x, pixel_y);
        if self.is_over_overlay(point) {
            return false;
        }
        // Rust-only (C8): the survey has its own cells, and nothing to drag.
        if let Some(cells) = self.deps.host.survey_cells().filter(|cells| *cells > 0) {
            if button == PointerButton::Left
                && let Some(index) = compare_layout::hit_test_cells_above(
                    self.deps.window.client_size_dip(),
                    cells,
                    point,
                    self.deps.host.compare_bottom_margin(),
                )
            {
                self.deps.host.select_survey_cell(index);
            }
            return false;
        }
        if self.deps.host.is_compare_visible() {
            // The press never reaches the single image; a left press on a cell selects that cell for the file actions, and
            // starts a pan when the photo there is larger than the cell (only then is the press consumed).
            return button == PointerButton::Left && self.compare_press(point);
        }
        match button {
            PointerButton::Left if self.is_over_image(point) => {
                // Rust-only (W4): in the workspace a click zooms whatever the settings say.
                let workspace_click = matches!(
                    self.deps.host.workspace_keys(),
                    WorkspaceKeys::Loupe | WorkspaceKeys::Develop
                );
                self.state.borrow_mut().pointer.set_workspace_click(workspace_click);
                self.run_pointer(|pointer, ctx| {
                    pointer.on_image_press(ctx, PointerButton::Left, click_count, point, time)
                })
            }
            PointerButton::Middle if self.is_inside_viewport(point) => {
                if click_count == 1 && self.deps.host.has_images() {
                    let action = (self.deps.settings)().middle_click_action_or_default();
                    if let Some(command) = resolve_middle_click(action) {
                        self.execute_guarded(command);
                    }
                }
                // ImageScroll_PreviewMouseDown: e.Handled = true for every middle press inside the viewport.
                true
            }
            // UI/UX finding #27 (deliberate divergence from C#, which maps no extra button): the thumb Back / Forward buttons go to the
            // previous / next photo like in other photo viewers. Every press steps (also the second of a fast pair), inside the viewport only.
            PointerButton::XButton1 | PointerButton::XButton2 if self.is_inside_viewport(point) => {
                if self.deps.host.has_images() {
                    self.execute_guarded(if button == PointerButton::XButton1 {
                        ReviewCommand::PREVIOUS
                    } else {
                        ReviewCommand::NEXT
                    });
                }
                true
            }
            _ => false,
        }
    }

    /// C# `HandlePointerMove`.
    fn handle_pointer_move_impl(&self, pixel_x: i32, pixel_y: i32, left_button_pressed: bool) {
        let point = self.client_dip(pixel_x, pixel_y);
        self.last_pointer_position.set(Some(point));
        self.raise_pointer_activity();
        if self.is_over_overlay(point) && !self.deps.window.has_pointer_capture() {
            return;
        }
        if let Some(drag) = self.compare_drag.get() {
            self.compare_drag_move(drag, point, left_button_pressed);
            return;
        }
        if self.deps.window.has_pointer_capture() || (self.is_over_image(point) && !self.deps.host.is_compare_visible())
        {
            let time = (self.deps.environment.message_time)();
            let _handled =
                self.run_pointer(|pointer, ctx| pointer.on_image_move(ctx, left_button_pressed, point, time));
        }
    }

    /// C# `HandleLeftButtonUp`.
    fn handle_left_button_up_impl(&self, pixel_x: i32, pixel_y: i32) {
        if self.compare_drag.get().is_some() {
            self.end_compare_drag();
            return;
        }
        let point = self.client_dip(pixel_x, pixel_y);
        if self.deps.window.has_pointer_capture()
            || (self.is_over_image(point) && !self.is_over_overlay(point) && !self.deps.host.is_compare_visible())
        {
            let time = (self.deps.environment.message_time)();
            let release = self.run_pointer(|pointer, ctx| pointer.on_image_release(ctx, point, time));
            self.post_pointer_step(release.step);
        }
    }

    /// C# `HandleCaptureLost`: `Pointer.on_lost_capture`, or remembered when a pointer call is running.
    fn handle_capture_lost_impl(&self) {
        // `try_borrow_mut` so a missed flag can never panic: a state that is borrowed is by definition inside a call.
        if self.in_pointer_call.get() || self.state.try_borrow_mut().is_err() {
            self.capture_lost_while_busy.set(true);
            return;
        }
        if self.compare_drag.take().is_some() {
            self.with_pointer_surface(|_, surface| surface.set_pan_cursor(false));
        }
        self.with_pointer_surface(|pointer, surface| pointer.on_lost_capture(surface));
    }

    /// C# `HandleVerticalWheel`.
    fn handle_vertical_wheel_impl(&self, delta: i32, ctrl: bool, client_dip: PointD) -> bool {
        if self.is_over_overlay(client_dip) {
            return false;
        }
        let environment = &self.deps.environment;
        let message_time = (environment.message_time)();
        // The device hint is valid only while the message is dispatched: read it here, inside the call.
        let input = WheelInput::new(delta, false, ctrl, message_time).with_hint((environment.wheel_device)());
        if self.deps.host.is_compare_visible() {
            return self.compare_wheel(input, client_dip);
        }
        let step = self.run_pointer(|pointer, ctx| pointer.on_wheel(ctx, input, client_dip));
        self.post_pointer_step(step);
        true
    }

    /// C# `HandleHorizontalWheel`.
    fn handle_horizontal_wheel_impl(&self, delta: i32, ctrl: bool, client_dip: PointD) -> bool {
        if !self.deps.window.is_loaded() || !self.is_inside_viewport(client_dip) {
            return false;
        }
        self.raise_pointer_activity();
        let environment = &self.deps.environment;
        // WM_MOUSEHWHEEL has no message time in the WPF version: the tick count is the time stamp.
        let tick_count = (environment.tick_count)();
        let input = WheelInput::new(delta, true, ctrl, tick_count).with_hint((environment.wheel_device)());
        if self.deps.host.is_compare_visible() {
            return self.compare_wheel(input, client_dip);
        }
        let step = self.run_pointer(|pointer, ctx| pointer.on_wheel(ctx, input, client_dip));
        self.post_pointer_step(step);
        true
    }

    /// Routes one frame to `Pointer.on_kinetic_frame` while the glide is hooked (the surface's frame router).
    fn on_render_frame(&self, rendering_time_ticks: Option<i64>) {
        let hooked = self
            .state
            .try_borrow()
            .is_ok_and(|state| state.pointer.is_kinetic_hooked());
        if hooked {
            self.run_pointer(|pointer, ctx| pointer.on_kinetic_frame(ctx, rendering_time_ticks));
        }
    }

    /// Posts the continuation of a `PointerStep::AwaitRender` at Render priority (`UiPriority::Render`): the `Send` action holds this input's id and
    /// the continuation, looks the core up in the UI-thread registry and calls `resume` with fresh borrows; a missing core (disposed) drops it. A
    /// continuation that returns another step is posted again.
    fn post_pointer_step(&self, step: PointerStep) {
        if let PointerStep::AwaitRender(continuation) = step {
            let id = self.id;
            self.deps.dispatcher.post_with_priority(
                Box::new(move || {
                    with_input(id, |core| core.resume_pointer(continuation));
                }),
                UiPriority::Render,
            );
        }
    }

    /// The continuation of a zoom pass (`PointerInputController::resume`), run from the posted action with fresh borrows.
    fn resume_pointer(&self, continuation: PointerContinuation) {
        let step = self.run_pointer(|pointer, ctx| pointer.resume(ctx, continuation));
        self.post_pointer_step(step);
    }

    /// The host-point twin conversion (`host::contracts::PointD` to `pr_app` `PointD`) until the layering follow-up removes the twin.
    fn from_host_point(point: HostPointD) -> PointD {
        PointD { x: point.x, y: point.y }
    }
}

impl KeyInputPort for InputCore {
    fn handle_key_down(&self, key: KeyId, is_system_key: bool, is_repeat: bool, message_time: i32) -> bool {
        self.handle_key_down_impl(key, is_system_key, is_repeat, message_time)
    }

    fn message_time(&self) -> i32 {
        (self.deps.environment.message_time)()
    }
}

impl PointerInputPort for InputCore {
    fn handle_pointer_down(&self, button: PointerButton, pixel_x: i32, pixel_y: i32) -> bool {
        self.handle_pointer_down_impl(button, pixel_x, pixel_y)
    }

    fn handle_pointer_move(&self, pixel_x: i32, pixel_y: i32, left_button_pressed: bool) {
        self.handle_pointer_move_impl(pixel_x, pixel_y, left_button_pressed);
    }

    fn handle_left_button_up(&self, pixel_x: i32, pixel_y: i32) {
        self.handle_left_button_up_impl(pixel_x, pixel_y);
    }

    fn handle_capture_lost(&self) {
        self.handle_capture_lost_impl();
    }
}

impl WheelInputPort for InputCore {
    fn screen_to_client_dip(&self, screen_pixel: PointD) -> PointD {
        let host = self.deps.window.screen_to_client_dip(HostPointD {
            x: screen_pixel.x,
            y: screen_pixel.y,
        });
        Self::from_host_point(host)
    }

    fn handle_vertical_wheel(&self, delta: i32, ctrl: bool, client_dip: PointD) -> bool {
        self.handle_vertical_wheel_impl(delta, ctrl, client_dip)
    }

    fn handle_horizontal_wheel(&self, delta: i32, ctrl: bool, client_dip: PointD) -> bool {
        self.handle_horizontal_wheel_impl(delta, ctrl, client_dip)
    }
}
