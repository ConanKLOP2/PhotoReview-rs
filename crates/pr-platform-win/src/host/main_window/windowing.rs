//! Port of `PhotoReview.Shell.Win32/Windowing/{ShellFullscreen.cs, TitleBar.cs, ShellMainWindow.Windowing.cs}` and of `PhotoReview.App.Shared/Windowing/MonitorLayout.cs` lines 25-80 (`Win32MonitorLayout`).
//!
//! The pure F11 state machine is `pr_app::windowing::fullscreen::FullscreenController`; this file adds the real `WindowOps`, the `IFullscreenNative` seam, the idempotent [`ShellFullscreen`] wrapper,
//! the dark title bar ([`apply_title_bar`] over the [`DwmWindowAttributes`] seam), [`Win32MonitorLayout`] and the window glue. `dark_title_bar::WindowsDarkTitleBar` is left as is (dialogs use it);
//! the shell title bar goes through the seam so that its six C# tests port.

use core::ffi::c_void;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::Arc;

use pr_app::windowing::contracts::WindowShowState;
use pr_app::windowing::fullscreen::{FullscreenController, MonitorSnapshot, WindowOps};
use pr_app::windowing::monitor_layout::{MonitorLayout, ScreenRect};
use pr_core::abstractions::UiPriority;
use windows::Win32::Foundation::HWND;
use windows::Win32::UI::WindowsAndMessaging::IsZoomed;

use super::core::{MainWindow, MainWindowInner, post_to_window};
use crate::host::contracts::{ShellWindowApi, ShellWindowEvent, WindowMessage, WindowMessageHandler};
use crate::win32::api::{dwmapi, user32};
use crate::win32::messages::{
    GWL_STYLE, MONITOR_DEFAULTTONEAREST, SW_SHOWMAXIMIZED, SW_SHOWNORMAL, SWP_NOACTIVATE, SWP_NOZORDER,
    WM_DISPLAYCHANGE, WM_EXITSIZEMOVE, WM_SETTINGCHANGE,
};
use crate::win32::startup;
use crate::win32::structs::{Hwnd, Lresult, MonitorInfo, Rect, WindowPlacement};

/// C# `TitleBar.CaptionColorBgr` = `Dark.Window` #171717 as a `COLORREF` (`0x00BBGGRR`).
pub const CAPTION_COLOR_BGR: u32 = 0x0017_1717;
/// C# `TitleBar.DwmwaUseImmersiveDarkModeLegacy` = 19 (Windows 10 before build 18985). The current attribute (20) is `win32::api::dwmapi::DWMWA_USE_IMMERSIVE_DARK_MODE`
/// and the caption colour attribute (35) `DWMWA_CAPTION_COLOR`.
pub const DWMWA_USE_IMMERSIVE_DARK_MODE_LEGACY: u32 = 19;

/// `RECT` -> [`ScreenRect`].
fn screen_rect(rect: &Rect) -> ScreenRect {
    ScreenRect::new(rect.left, rect.top, rect.right, rect.bottom)
}

/// `GetMonitorInfo` of `monitor`: `(rcMonitor, rcWork)`; `None` for a null handle or a refused call.
fn monitor_rects(monitor: isize) -> Option<(ScreenRect, ScreenRect)> {
    if monitor == 0 {
        return None;
    }
    let mut info = MonitorInfo::default();
    user32::get_monitor_info(monitor, &mut info).ok()?;
    Some((screen_rect(&info.rcMonitor), screen_rect(&info.rcWork)))
}

// ---- the dark title bar --------------------------------------------------------------------------------------------------------------------------

/// C# `IDwmWindowAttributes`: the seam of [`apply_title_bar`] on `DwmSetWindowAttribute` (tests record the calls; no DWM needed).
pub trait DwmWindowAttributes {
    /// `true` when DWM accepted the attribute (`S_OK`); `false` on a Windows that does not know it (not an error).
    fn set(&self, hwnd: Hwnd, attribute: u32, value: u32) -> bool;
}

/// C# `DwmWindowAttributes.Instance`: `dwmapi::dwm_set_window_attribute(hwnd, attribute, &value)` with `Result::is_ok`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Win32DwmWindowAttributes;

impl DwmWindowAttributes for Win32DwmWindowAttributes {
    fn set(&self, hwnd: Hwnd, attribute: u32, value: u32) -> bool {
        dwmapi::dwm_set_window_attribute(hwnd, attribute, &value).is_ok()
    }
}

/// C# `TitleBar.Apply(hwnd, dwm)`: `hwnd == 0` -> `false`, no call. Else `dark = dwm.set(hwnd, 20, 1) || dwm.set(hwnd, 19, 1)` (19 only when 20 failed),
/// then ALWAYS `dwm.set(hwnd, 35, CAPTION_COLOR_BGR)` (result ignored); returns `dark`. Never panics for an OS refusal. `dwm = None` uses
/// [`Win32DwmWindowAttributes`]. (The C# `catch (DllNotFoundException or EntryPointNotFoundException)` -> `false` is inside the real seam: `dwmapi` is
/// bound at run time, a missing library makes `set` return `false`.)
pub fn apply_title_bar(hwnd: Hwnd, dwm: Option<&dyn DwmWindowAttributes>) -> bool {
    if hwnd == 0 {
        return false;
    }
    let real = Win32DwmWindowAttributes;
    let dwm: &dyn DwmWindowAttributes = dwm.unwrap_or(&real);
    // `ClassicDark` (the process default) keeps the C# calls exactly and never needs the Windows build, unless an iOS plan ran before (then
    // the reset of the text colour, corner and backdrop is build dependent).
    let theme = pr_app::theme::active();
    let build = if theme == pr_app::theme::Theme::ClassicDark && !crate::dark_title_bar::ios_chrome_applied() {
        0
    } else {
        crate::dark_title_bar::windows_build()
    };
    apply_window_chrome(hwnd, dwm, theme, build, crate::dark_title_bar::BackdropMaterial::None)
}

/// Rust-only: the frame of `hwnd` for `theme` on Windows `build`, as [`crate::dark_title_bar::chrome_plan`] decides: the dark or light bar first
/// (attribute 20, else 19), then the best-effort items (caption colour, text colour, round corners, system backdrop; every result ignored).
/// Called again for every open window when the theme changes (`appearance::repaint_all_windows`). `hwnd == 0` -> `false`, no call.
pub fn apply_window_chrome(
    hwnd: Hwnd,
    dwm: &dyn DwmWindowAttributes,
    theme: pr_app::theme::Theme,
    build: u32,
    backdrop: crate::dark_title_bar::BackdropMaterial,
) -> bool {
    if hwnd == 0 {
        return false;
    }
    let plan =
        crate::dark_title_bar::chrome_plan_after(theme, build, backdrop, crate::dark_title_bar::ios_chrome_applied());
    crate::dark_title_bar::note_chrome_applied(theme);
    let immersive_dark = u32::from(plan.immersive_dark);
    let dark = dwm.set(hwnd, dwmapi::DWMWA_USE_IMMERSIVE_DARK_MODE, immersive_dark)
        || dwm.set(hwnd, DWMWA_USE_IMMERSIVE_DARK_MODE_LEGACY, immersive_dark);
    for (attribute, value) in plan.best_effort_calls() {
        let _ = dwm.set(hwnd, attribute, value);
    }
    dark
}

// ---- the real WindowOps, FullscreenNative and MonitorLayout ---------------------------------------------------------------------------------------

/// The user32 calls of `FullscreenController` (C# `LibraryImport` block), on the `windows` crate through `win32::api` / `win32::startup`.
/// Stateless: `Copy`, no `unsafe` of its own except the one `SetWindowLongPtr` wrapper call.
#[derive(Debug, Clone, Copy, Default)]
pub struct Win32WindowOps;

impl WindowOps for Win32WindowOps {
    /// `win32::startup::is_iconic`.
    fn is_iconic(&self, hwnd: isize) -> bool {
        startup::is_iconic(hwnd)
    }
    /// `show_window(hwnd, SW_SHOWNORMAL)`.
    fn show_normal(&self, hwnd: isize) {
        user32::show_window(hwnd, SW_SHOWNORMAL);
    }
    /// `show_window(hwnd, SW_MAXIMIZE)` (3, the same value as `SW_SHOWMAXIMIZED`).
    fn show_maximized(&self, hwnd: isize) {
        user32::show_window(hwnd, SW_SHOWMAXIMIZED);
    }
    /// `get_window_placement` -> `rcNormalPosition`; `None` when the call fails.
    fn normal_position(&self, hwnd: isize) -> Option<ScreenRect> {
        let mut placement = WindowPlacement::default();
        user32::get_window_placement(hwnd, &mut placement).ok()?;
        Some(screen_rect(&placement.rcNormalPosition))
    }
    /// `get_window_rect`; `None` when the call fails.
    fn window_rect(&self, hwnd: isize) -> Option<ScreenRect> {
        user32::get_window_rect(hwnd).ok().map(|rect| screen_rect(&rect))
    }
    /// `monitor_from_window(hwnd, MONITOR_DEFAULTTONEAREST)` (0 -> `None`) then `get_monitor_info` (failure -> `None`): handle, `rcMonitor`, `rcWork`.
    fn nearest_monitor(&self, hwnd: isize) -> Option<MonitorSnapshot> {
        let handle = user32::monitor_from_window(hwnd, MONITOR_DEFAULTTONEAREST);
        let (monitor, work) = monitor_rects(handle)?;
        Some(MonitorSnapshot { handle, monitor, work })
    }
    /// `get_window_long_ptr(hwnd, GWL_STYLE)`.
    fn window_style(&self, hwnd: isize) -> isize {
        user32::get_window_long_ptr(hwnd, GWL_STYLE)
    }
    /// `set_window_long_ptr(hwnd, GWL_STYLE, style)` (the one `unsafe` call).
    fn set_window_style(&self, hwnd: isize, style: isize) {
        // SAFETY: `GWL_STYLE` takes a style bit set; the value is never a pointer or an index that the callee dereferences.
        unsafe { user32::set_window_long_ptr(hwnd, GWL_STYLE, style) };
    }
    /// `set_window_pos(hwnd, 0, left, top, width, height, flags)`, width/height by wrapping subtraction (`ScreenRect::width/height`); an `Err` is ignored (C# ignored
    /// the `BOOL`).
    fn set_window_pos(&self, hwnd: isize, rect: ScreenRect, flags: u32) {
        let _ = user32::set_window_pos(hwnd, 0, rect.left, rect.top, rect.width(), rect.height(), flags);
    }
}

/// C# `IFullscreenNative` (mutable seam of [`ShellFullscreen`]; all coordinates physical pixels).
pub trait FullscreenNative {
    /// Minimised -> `Minimized`, maximised -> `Maximized`, else `Normal`.
    fn current_state(&self, hwnd: Hwnd) -> WindowShowState;
    /// The whole monitor (`rcMonitor`, taskbar included) nearest to the window; `None` when unknown.
    fn try_get_monitor_rect(&self, hwnd: Hwnd) -> Option<ScreenRect>;
    /// `GetWindowRect`; `None` on failure.
    fn try_get_window_rect(&self, hwnd: Hwnd) -> Option<ScreenRect>;
    /// ONE `SetWindowPos(hwnd, 0, rect, SWP_NOZORDER | SWP_NOACTIVATE)`.
    fn move_to(&self, hwnd: Hwnd, rect: ScreenRect);
    /// The fallback when there is no monitor information: `ShowWindow(Maximized ? SW_SHOWMAXIMIZED : SW_SHOWNORMAL)`.
    fn show(&self, hwnd: Hwnd, state: WindowShowState);
}

/// C# `Win32FullscreenNative.Instance`.
#[derive(Debug, Clone, Copy, Default)]
pub struct Win32FullscreenNative;

impl FullscreenNative for Win32FullscreenNative {
    /// `is_iconic` -> Minimized; `IsZoomed` (the `windows` crate, one `unsafe` call; `win32::api` has no wrapper) -> Maximized; else Normal.
    fn current_state(&self, hwnd: Hwnd) -> WindowShowState {
        if startup::is_iconic(hwnd) {
            return WindowShowState::Minimized;
        }
        // SAFETY: `IsZoomed` takes a handle value that the OS validates; no pointer is involved.
        let zoomed = unsafe { IsZoomed(HWND(hwnd as *mut c_void)) }.as_bool();
        if zoomed {
            WindowShowState::Maximized
        } else {
            WindowShowState::Normal
        }
    }
    /// `MonitorFromWindow(DEFAULTTONEAREST)`; a null handle or a failing `GetMonitorInfo` -> `None`.
    fn try_get_monitor_rect(&self, hwnd: Hwnd) -> Option<ScreenRect> {
        let monitor = user32::monitor_from_window(hwnd, MONITOR_DEFAULTTONEAREST);
        monitor_rects(monitor).map(|(monitor, _)| monitor)
    }
    fn try_get_window_rect(&self, hwnd: Hwnd) -> Option<ScreenRect> {
        user32::get_window_rect(hwnd).ok().map(|rect| screen_rect(&rect))
    }
    fn move_to(&self, hwnd: Hwnd, rect: ScreenRect) {
        let _ = user32::set_window_pos(
            hwnd,
            0,
            rect.left,
            rect.top,
            rect.width(),
            rect.height(),
            SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    fn show(&self, hwnd: Hwnd, state: WindowShowState) {
        let command = if state == WindowShowState::Maximized {
            SW_SHOWMAXIMIZED
        } else {
            SW_SHOWNORMAL
        };
        user32::show_window(hwnd, command);
    }
}

/// C# `Win32MonitorLayout` (`MonitorLayout.cs` 25-80): `monitor_of` = `monitor_from_window(hwnd, MONITOR_DEFAULTTONEAREST)`; `try_get_work(m)` = `m != 0 &&
/// get_monitor_info(m)` -> `rcWork`; `work_areas()` = `enum_display_monitors(None)` mapped through `try_get_work` (a monitor whose info call fails is skipped,
/// enumeration order kept; a failing enumeration gives an empty list). `Send + Sync` as the trait demands (zero-sized).
#[derive(Debug, Clone, Copy, Default)]
pub struct Win32MonitorLayout;

impl MonitorLayout for Win32MonitorLayout {
    fn monitor_of(&self, hwnd: isize) -> isize {
        user32::monitor_from_window(hwnd, MONITOR_DEFAULTTONEAREST)
    }
    fn try_get_work(&self, monitor: isize) -> Option<ScreenRect> {
        monitor_rects(monitor).map(|(_, work)| work)
    }
    fn work_areas(&self) -> Vec<ScreenRect> {
        match user32::enum_display_monitors(None) {
            Ok(items) => items
                .iter()
                .filter_map(|item| self.try_get_work(item.monitor))
                .collect(),
            Err(_) => Vec::new(),
        }
    }
}

/// A shared monitor layout (the seam holds an `Arc`, the controller wants a `Box`).
struct SharedLayout(Arc<dyn MonitorLayout>);

impl MonitorLayout for SharedLayout {
    fn monitor_of(&self, hwnd: isize) -> isize {
        self.0.monitor_of(hwnd)
    }
    fn try_get_work(&self, monitor: isize) -> Option<ScreenRect> {
        self.0.try_get_work(monitor)
    }
    fn work_areas(&self) -> Vec<ScreenRect> {
        self.0.work_areas()
    }
}

// ---- ShellFullscreen -----------------------------------------------------------------------------------------------------------------------------

/// C# `ShellFullscreen`: F11 on the shell's HWND. All methods take `&self` (the window procedure re-enters while `apply` runs: `SetWindowPos` raises
/// `WM_SIZE`, possibly `WM_DPICHANGED`), the controller sits in a `RefCell` that is borrowed ONLY around `enter`/`exit`, and `refit` uses `try_borrow`
///: a re-entrant `refit` during `enter`/`exit` returns `false`.
pub struct ShellFullscreen {
    controller: RefCell<FullscreenController>,
    ops: Rc<dyn WindowOps>,
    native: Rc<dyn FullscreenNative>,
    active: Cell<bool>,
}

impl std::fmt::Debug for ShellFullscreen {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellFullscreen")
            .field("active", &self.active.get())
            .finish_non_exhaustive()
    }
}

impl ShellFullscreen {
    /// C# constructor: `controller` over the monitor layout, `ops` for the controller's own user32 calls, `native` for the fallback and `refit`.
    pub fn new(controller: FullscreenController, ops: Rc<dyn WindowOps>, native: Rc<dyn FullscreenNative>) -> Self {
        Self {
            controller: RefCell::new(controller),
            ops,
            native,
            active: Cell::new(false),
        }
    }

    /// C# `IsActive`.
    pub fn is_active(&self) -> bool {
        self.active.get()
    }

    /// C# `RestoreState`: `controller.state_before()` while active, else `None`.
    pub fn restore_state(&self) -> Option<WindowShowState> {
        if !self.active.get() {
            return None;
        }
        self.controller.try_borrow().ok().map(|c| c.state_before())
    }

    /// C# `RestoreBounds`: the Normal rect (physical pixels) at the moment F11 was entered while active, else `None`.
    pub fn restore_bounds(&self) -> Option<(i32, i32, i32, i32)> {
        if !self.active.get() {
            return None;
        }
        self.controller.try_borrow().ok().and_then(|c| c.normal_bounds())
    }

    /// C# `Apply(hwnd, fullscreen)`: `hwnd == 0` or `fullscreen == active` -> `false` and NOTHING touched (idempotent; a second enter must not overwrite the
    /// state from before the first). Enter: `controller.enter(ops, hwnd, native.current_state(hwnd))`, `active = true`, and when
    /// `controller.enter_needs_maximized_state()` (no monitor information) `native.show(hwnd, Maximized)`. Exit: `controller.exit(ops, hwnd)`, `active = false`,
    /// and when `controller.exit_needs_state_restore()` `native.show(hwnd, controller.state_before())`. `true` = the state really changed.
    pub fn apply(&self, hwnd: Hwnd, fullscreen: bool) -> bool {
        if hwnd == 0 || fullscreen == self.active.get() {
            return false;
        }
        if fullscreen {
            let current = self.native.current_state(hwnd);
            {
                // A nested `apply` from a message handler that runs inside `enter` is refused instead of panicking.
                let Ok(mut controller) = self.controller.try_borrow_mut() else {
                    return false;
                };
                controller.enter(&*self.ops, hwnd, current);
            }
            self.active.set(true);
            let needs_maximized = self.controller.borrow().enter_needs_maximized_state();
            if needs_maximized {
                self.native.show(hwnd, WindowShowState::Maximized);
            }
        } else {
            {
                let Ok(mut controller) = self.controller.try_borrow_mut() else {
                    return false;
                };
                controller.exit(&*self.ops, hwnd);
            }
            self.active.set(false);
            let (needs_restore, state_before) = {
                let controller = self.controller.borrow();
                (controller.exit_needs_state_restore(), controller.state_before())
            };
            if needs_restore {
                self.native.show(hwnd, state_before);
            }
        }
        true
    }

    /// C# `Refit(hwnd)`: only while active, with a handle, and not in the maximise fallback; needs both `try_get_monitor_rect` and `try_get_window_rect` and a window
    /// that differs from the monitor; then `native.move_to(hwnd, monitor)` and `true`. Re-entrant during `apply` -> `false`.
    pub fn refit(&self, hwnd: Hwnd) -> bool {
        if !self.active.get() || hwnd == 0 {
            return false;
        }
        match self.controller.try_borrow() {
            // The maximise fallback keeps the window covering the monitor by itself.
            Ok(controller) if !controller.enter_needs_maximized_state() => {}
            // An `enter` or `exit` is in progress (the borrow is held across its `SetWindowPos`), or the fallback applies.
            _ => return false,
        }
        let Some(monitor) = self.native.try_get_monitor_rect(hwnd) else {
            return false;
        };
        let Some(window) = self.native.try_get_window_rect(hwnd) else {
            return false;
        };
        if window == monitor {
            return false;
        }
        self.native.move_to(hwnd, monitor);
        true
    }

    /// C# `Reset()`: the window was destroyed in F11; drop the state.
    pub fn reset(&self) {
        self.active.set(false);
    }
}

// ---- seams and window glue ---------------------------------------------------------------------------------------------------------------------------

/// C# `ShellWindowingSeams(Native, MonitorLayout, Dwm)` plus the `WindowOps` of the controller (C# let the controller call user32 directly). `None` = real Win32.
#[derive(Default)]
pub struct ShellWindowingSeams {
    /// The F11 fallback and `refit` operations.
    pub native: Option<Rc<dyn FullscreenNative>>,
    /// The controller's user32 calls.
    pub ops: Option<Rc<dyn WindowOps>>,
    /// The monitor layout of `FullscreenController::exit` (work areas for the saved rect). An `Arc`: the options stay in the window,
    /// so the layout cannot be moved out of them into the controller.
    pub monitor_layout: Option<Arc<dyn MonitorLayout>>,
    /// `DwmSetWindowAttribute`.
    pub dwm: Option<Rc<dyn DwmWindowAttributes>>,
}

impl std::fmt::Debug for ShellWindowingSeams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellWindowingSeams").finish_non_exhaustive()
    }
}

/// The fields that `ShellMainWindow.Windowing.cs` added: `_fullscreen`, `_displayChangeHandler`, `_windowingDisposed`.
pub struct WindowingState {
    pub(super) fullscreen: RefCell<Option<Rc<ShellFullscreen>>>,
    pub(super) display_change_handler: RefCell<Option<Rc<DisplayChangeHandler>>>,
    pub(super) windowing_disposed: Cell<bool>,
    /// Id of the `DpiChanged` subscription (`OnWindowingDpiChanged`).
    pub(super) dpi_subscription: Cell<Option<u64>>,
    /// Rust-only: id of the `Activated` subscription (the monitor check).
    pub(super) activated_subscription: Cell<Option<u64>>,
    /// Rust-only: the `HMONITOR` the window was last seen on; 0 = not known.
    pub(super) last_monitor: Cell<isize>,
}

impl std::fmt::Debug for WindowingState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowingState").finish_non_exhaustive()
    }
}

impl Default for WindowingState {
    /// Nothing registered.
    fn default() -> Self {
        Self {
            fullscreen: RefCell::new(None),
            display_change_handler: RefCell::new(None),
            windowing_disposed: Cell::new(false),
            dpi_subscription: Cell::new(None),
            activated_subscription: Cell::new(None),
            last_monitor: Cell::new(0),
        }
    }
}

/// Rust-only: records the monitor `current` in `last` and answers whether the features hear about it: it differs from the last one seen, or the
/// monitors themselves changed. An unknown monitor (0) is not recorded.
pub fn note_monitor(last: &Cell<isize>, current: isize, display_changed: bool) -> bool {
    if current == 0 {
        return display_changed;
    }
    last.replace(current) != current || display_changed
}

/// C# `DisplayChangeHandler(owner)`: observes `WM_DISPLAYCHANGE` (and, Rust-only, the "ImmersiveColorSet" `WM_SETTINGCHANGE`) and ALWAYS returns `None` (default processing still runs). Holds a `Weak`.
pub struct DisplayChangeHandler {
    owner: std::rc::Weak<MainWindowInner>,
}

impl std::fmt::Debug for DisplayChangeHandler {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DisplayChangeHandler").finish_non_exhaustive()
    }
}

impl WindowMessageHandler for DisplayChangeHandler {
    /// `WM_DISPLAYCHANGE` -> `owner.on_display_changed()`; (Rust-only) the end of a move or resize loop -> the monitor check; every message ->
    /// `None`.
    fn try_handle(&self, message: &WindowMessage) -> Option<Lresult> {
        if message.msg == WM_DISPLAYCHANGE {
            if let Some(owner) = self.owner.upgrade() {
                owner.on_display_changed();
            }
        } else if message.msg == WM_EXITSIZEMOVE {
            if let Some(owner) = self.owner.upgrade() {
                owner.post_monitor_check();
            }
        } else if message.msg == WM_SETTINGCHANGE && message.wparam == 0 {
            // Rust-only: Windows switched between light and dark ("ImmersiveColorSet"): the iOS-auto theme follows (still observed only: `None`).
            // SAFETY: this is the handler of that very `WM_SETTINGCHANGE` with `wParam == 0`: the system broadcasts `lParam` as 0 or a pointer to a
            // NUL-terminated UTF-16 setting name that stays valid until the message returns, and the handler returns only after the call below.
            if let Some(text) = unsafe { crate::appearance::lparam_text(message.lparam) } {
                let _ = crate::appearance::on_system_setting_changed(&text);
            }
        }
        None
    }
}

impl MainWindowInner {
    /// C# `RegisterWindowing()` (34-45): seams = options or real; `apply_title_bar(hwnd, seams.dwm)` BEFORE the window is revealed (the cloak is still on);
    /// build `ShellFullscreen`; `window.add_message_handler(DisplayChangeHandler)`; subscribe `DpiChanged` -> `on_windowing_dpi_changed` (BEFORE the core's
    /// `DpiChanged` handler, because `register_features` runs first). The viewer `IsFullscreen` subscription is the `ChangeSet` step of `apply_changes`.
    pub(super) fn register_windowing(&self) {
        let seams = self.options.windowing.as_ref();
        let hwnd = self.window.hwnd();
        let dwm = seams.and_then(|s| s.dwm.as_deref());
        apply_title_bar(hwnd, dwm);

        let layout: Box<dyn MonitorLayout> = match seams.and_then(|s| s.monitor_layout.clone()) {
            Some(layout) => Box::new(SharedLayout(layout)),
            None => Box::new(Win32MonitorLayout),
        };
        let ops: Rc<dyn WindowOps> = seams
            .and_then(|s| s.ops.clone())
            .unwrap_or_else(|| Rc::new(Win32WindowOps));
        let native: Rc<dyn FullscreenNative> = seams
            .and_then(|s| s.native.clone())
            .unwrap_or_else(|| Rc::new(Win32FullscreenNative));
        let fullscreen = ShellFullscreen::new(FullscreenController::new(layout), ops, native);
        *self.windowing.fullscreen.borrow_mut() = Some(Rc::new(fullscreen));

        let handler = Rc::new(DisplayChangeHandler {
            owner: self.weak_self.clone(),
        });
        *self.windowing.display_change_handler.borrow_mut() = Some(Rc::clone(&handler));
        self.window.add_message_handler(handler);

        let weak = self.weak_self.clone();
        let id = self.window.subscribe(
            ShellWindowEvent::DpiChanged,
            Box::new(move || {
                if let Some(inner) = weak.upgrade() {
                    inner.on_windowing_dpi_changed();
                }
            }),
        );
        self.windowing.dpi_subscription.set(Some(id));

        self.windowing.last_monitor.set(Win32MonitorLayout.monitor_of(hwnd));
        let weak = self.weak_self.clone();
        let id = self.window.subscribe(
            ShellWindowEvent::Activated,
            Box::new(move || {
                if let Some(inner) = weak.upgrade() {
                    inner.post_monitor_check();
                }
            }),
        );
        self.windowing.activated_subscription.set(Some(id));
    }

    /// C# `DisposeWindowing()` (47-58), once: unsubscribe `DpiChanged`; `fullscreen.reset()`.
    pub(super) fn dispose_windowing(&self) {
        if self.windowing.windowing_disposed.replace(true) {
            return;
        }
        if let Some(id) = self.windowing.dpi_subscription.take() {
            self.window.unsubscribe(id);
        }
        if let Some(id) = self.windowing.activated_subscription.take() {
            self.window.unsubscribe(id);
        }
        let fullscreen = self.windowing.fullscreen.borrow().clone();
        if let Some(fullscreen) = fullscreen {
            fullscreen.reset();
        }
    }

    /// C# `ApplyFullscreen(bool)` (72-82): `fullscreen.apply(hwnd, value)`; on a real change `viewport.invalidate_layout()` and `window.invalidate()`; returns it.
    pub(super) fn apply_fullscreen(&self, fullscreen: bool) -> bool {
        let shell = self.windowing.fullscreen.borrow().clone();
        let Some(shell) = shell else {
            return false;
        };
        if !shell.apply(self.window.hwnd(), fullscreen) {
            return false;
        }
        // F11 was ONE `SetWindowPos`: the client size changed once, no extra `refit` here.
        self.invalidate_layout_and_window();
        true
    }

    /// C# `OnWindowingViewerChanged` for `IsFullscreen` (61-69): not disposed, window not destroyed -> `apply_fullscreen(viewer.is_fullscreen())`.
    pub(super) fn on_viewer_fullscreen_changed(&self) {
        if self.windowing.windowing_disposed.get() || self.window.is_destroyed() {
            return;
        }
        let fullscreen = self.viewer.borrow().is_fullscreen();
        self.apply_fullscreen(fullscreen);
    }

    /// C# `OnWindowingDpiChanged` (88-94): unless disposed, `fullscreen.refit(hwnd)`.
    pub(super) fn on_windowing_dpi_changed(&self) {
        if self.windowing.windowing_disposed.get() {
            return;
        }
        let shell = self.windowing.fullscreen.borrow().clone();
        if let Some(shell) = shell {
            shell.refit(self.window.hwnd());
        }
        self.post_monitor_check();
    }

    /// Rust-only: posted, so that the features never run inside the message that told of a move.
    fn post_monitor_check(&self) {
        if self.windowing.windowing_disposed.get() {
            return;
        }
        post_to_window(&self.dispatcher, self.id, UiPriority::Render, Self::check_monitor);
    }

    fn check_monitor(&self) {
        self.report_monitor(false);
    }

    fn check_monitor_after_display_change(&self) {
        self.report_monitor(true);
    }

    fn report_monitor(&self, display_changed: bool) {
        if self.windowing.windowing_disposed.get() || self.window.is_destroyed() {
            return;
        }
        let current = Win32MonitorLayout.monitor_of(self.window.hwnd());
        if note_monitor(&self.windowing.last_monitor, current, display_changed) {
            for feature in self.feature_snapshot() {
                feature.on_monitor_changed();
            }
        }
    }

    /// C# `OnDisplayChanged()` (97-112; the monitor report to the features is Rust-only): when not disposed and F11 is active, post (`UiPriority::Render`, through `post_to_window`) a job that, if the window is alive,
    /// not destroyed and `fullscreen.refit(hwnd)` moved it, calls `viewport.invalidate_layout()` and `window.invalidate()`. Not in F11: no refit.
    pub(super) fn on_display_changed(&self) {
        if self.windowing.windowing_disposed.get() {
            return;
        }
        let active = self
            .windowing
            .fullscreen
            .borrow()
            .as_ref()
            .is_some_and(|shell| shell.is_active());
        if active {
            // Posted, not inline: the job runs AFTER the OS finished moving the window.
            post_to_window(
                &self.dispatcher,
                self.id,
                UiPriority::Render,
                Self::refit_after_display_change,
            );
        }
        // Rust-only: after the refit (same priority), the features hear of the change, also out of F11.
        post_to_window(
            &self.dispatcher,
            self.id,
            UiPriority::Render,
            Self::check_monitor_after_display_change,
        );
    }

    /// The posted job of [`on_display_changed`](Self::on_display_changed): the window can close between the post and the run.
    fn refit_after_display_change(&self) {
        if self.windowing.windowing_disposed.get() || self.window.is_destroyed() {
            return;
        }
        let shell = self.windowing.fullscreen.borrow().clone();
        if let Some(shell) = shell {
            if shell.refit(self.window.hwnd()) {
                self.invalidate_layout_and_window();
            }
        }
    }
}

impl MainWindow {
    /// C# `ApplyFullscreen(bool)` (`internal`; the startup code, the menu and tests call it).
    pub fn apply_fullscreen(&self, fullscreen: bool) -> bool {
        self.inner.apply_fullscreen(fullscreen)
    }

    /// C# `Fullscreen` (diagnostics and tests).
    pub fn fullscreen(&self) -> Option<Rc<ShellFullscreen>> {
        self.inner.windowing.fullscreen.borrow().clone()
    }

    /// The `WM_DISPLAYCHANGE` observer that `register_windowing` put on the shell window (accessor only, like [`MainWindow::prefetch_host`]: a test calls
    /// `try_handle` on it directly, without a monitor change; the window itself never needs it).
    pub fn display_change_handler(&self) -> Option<Rc<DisplayChangeHandler>> {
        self.inner.windowing.display_change_handler.borrow().clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // Rust-only: one report per change of monitor, one for every change of the monitors.
    #[test]
    fn monitor_change_is_reported_once_per_change() {
        let last = Cell::new(1);
        assert!(!note_monitor(&last, 1, false));
        assert!(note_monitor(&last, 2, false));
        assert!(!note_monitor(&last, 2, false), "the second message of the same move");
        assert!(note_monitor(&last, 2, true), "the monitors changed");
        assert!(!note_monitor(&last, 0, false), "unknown: the last one stays");
        assert!(!note_monitor(&last, 2, false));
        assert!(note_monitor(&last, 0, true));
        assert!(note_monitor(&last, 1, false));
    }
}
