//! The native window of the second screen: an unowned shell window with its own surface and GPU cache. It decodes its
//! messages and draws; what they mean is decided by its owner.

use std::cell::{Cell, RefCell};
use std::fmt;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use pr_app::coordinators::proof::ColourTables;
use pr_app::input::primitives::{PointerButton, SizeD};
use pr_app::services::render::text::TextRenderer;
use pr_app::services::render::{GpuImageCache, PresentResult};
use pr_app::windowing::fullscreen::FullscreenController;
use pr_app::windowing::monitor_layout::ScreenRect;
use pr_app::workspace::panels::filmstrip::Cell as GridCell;
use pr_core::abstractions::{Log, UiPriority};
use pr_imaging::decode_types::DecodeBox;
use pr_imaging::pixels::PixelBuffer;

use super::{SecondFrame, SecondPainter, grid, paint};
use crate::host::contracts::{CancelEventArgs, ShellWindowApi, ShellWindowEvent, WindowMessage, WindowMessageHandler};
use crate::host::frame_clock::base::HostFrameClock;
use crate::host::main_window::core::{MainWindowError, UiLocalPoster, WindowImageCache};
use crate::host::main_window::lifecycle::target_decode_box_for;
use crate::host::main_window::windowing::{
    ShellFullscreen, Win32FullscreenNative, Win32MonitorLayout, Win32WindowOps, apply_title_bar,
};
use crate::host::shell_window::{ShellWindow, ShellWindowOptions};
use crate::render::device::RenderFault;
use crate::render::image_cache::policy::{DEFAULT_STRIPE_BYTES, MINIMUM_SCREEN_BYTES, StripeScheduler, StripeToken};
use crate::render::image_cache::upload::{D2dGpuImageCache, DEFAULT_GUTTER, ResourcesBitmapDevice};
use crate::render::surface::{D2dRenderSurface, SurfaceOptions};
use crate::shell_input::click_counter::ClickCounter;
use crate::shell_input::handlers::{KeyInputPort, KeyboardMessageHandler};
use crate::shell_input::native::{self, MK_CONTROL, MK_SHIFT, signed_high_word, signed_low_word};
use crate::shell_viewing::composer::ScheduleOnUi;
use crate::shell_viewing::pacer::FramePacer;
use crate::win32::api::user32;
use crate::win32::messages::{
    SWP_NOACTIVATE, SWP_NOZORDER, WM_DISPLAYCHANGE, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_LBUTTONDOWN, WM_MOUSEWHEEL,
    WM_RBUTTONUP, WM_WINDOWPOSCHANGED,
};
use crate::win32::startup::is_iconic;
use crate::win32::structs::{Hwnd, Lresult};

/// The window property that marks the second window (both windows have one window class).
pub const SECOND_SCREEN_MARK: &str = "PhotoReviewRs.SecondScreen";

/// The GPU budget of the second window: two screens of its client, a screen never smaller than Full HD.
pub fn second_budget_bytes(pixel_width: i32, pixel_height: i32) -> i64 {
    let bytes = i64::from(pixel_width.max(0))
        .saturating_mul(i64::from(pixel_height.max(0)))
        .saturating_mul(4);
    MINIMUM_SCREEN_BYTES.max(bytes).saturating_mul(2)
}

/// Whether a frame with this result has to be drawn again (a lost device emptied the GPU cache, or nothing came out).
pub fn frame_needs_repeat(result: PresentResult) -> bool {
    matches!(result, PresentResult::DeviceRecreated | PresentResult::Failed)
}

/// How many frames in a row may fail before the window counts as lost.
const MAX_FAILED_FRAMES: u32 = 3;

/// The frames that failed since the last one that came out.
#[derive(Debug, Default)]
struct FailedFrames(Cell<u32>);

impl FailedFrames {
    fn succeeded(&self) {
        self.0.set(0);
    }

    /// The length of the run of failures, this one included.
    fn failed(&self) -> u32 {
        let count = self.0.get().saturating_add(1);
        self.0.set(count);
        count
    }
}

/// Whether a move or size loop changed the window: a click on the title bar runs a loop too.
fn loop_changed_the_window(before: Option<ScreenRect>, after: Option<ScreenRect>) -> bool {
    before.is_none() || before != after
}

fn window_rect(hwnd: Hwnd) -> Option<ScreenRect> {
    user32::get_window_rect(hwnd)
        .ok()
        .map(|rect| ScreenRect::new(rect.left, rect.top, rect.right, rect.bottom))
}

/// What the window tells its owner. Every call comes from inside a message: the owner posts the work.
pub trait SecondWindowEvents {
    fn paint(&self);
    fn close_requested(&self);
    fn wheel(&self, delta: i32);
    /// The left button went down at this client pixel.
    fn pressed(&self, x: i32, y: i32, ctrl: bool, shift: bool);
    /// The second press of a double click. It comes instead of [`Self::pressed`]: what is under the pointer may have
    /// moved since the first press.
    fn double_click(&self);
    fn menu_requested(&self);
    /// A move or size loop that moved or resized the window ended.
    fn moved(&self);
    /// Any change of place or size, also without a move loop (Win+Shift+arrow).
    fn position_changed(&self);
    fn displays_changed(&self);
    fn size_changed(&self);
}

/// What a second window is made of.
pub struct SecondWindowDeps {
    pub title: String,
    pub clock: Rc<dyn HostFrameClock>,
    pub poster: UiLocalPoster,
    pub text: Rc<dyn TextRenderer>,
    pub scheduler: Rc<dyn StripeScheduler>,
    /// The key port of the second window; `None` without input.
    pub keys: Option<Rc<dyn KeyInputPort>>,
    pub events: Weak<dyn SecondWindowEvents>,
    pub prefer_warp: bool,
    pub log: Arc<dyn Log>,
}

impl fmt::Debug for SecondWindowDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecondWindowDeps").finish_non_exhaustive()
    }
}

/// The pointer messages of the window.
struct PointerMessages {
    events: Weak<dyn SecondWindowEvents>,
    window: Weak<ShellWindow>,
    clicks: RefCell<ClickCounter>,
    /// The window rectangle when the running move or size loop began.
    loop_start: Cell<Option<ScreenRect>>,
}

impl PointerMessages {
    /// Counts a press of the left button; true on the second of a double click.
    fn double_click(&self, x: i32, y: i32) -> bool {
        let Some(window) = self.window.upgrade() else {
            return false;
        };
        let (width, height) = native::double_click_size_pixels(native::dpi_of(window.dpi_scale()));
        let mut clicks = self.clicks.borrow_mut();
        let count = clicks.register(
            PointerButton::Left,
            x,
            y,
            native::message_time(),
            native::double_click_time_ms(),
            width,
            height,
        );
        if count == 2 {
            clicks.reset();
        }
        count == 2
    }
}

/// A press of the left button with the key state `keys`: a click, or the end of a double click.
fn deliver_press(events: &dyn SecondWindowEvents, double: bool, (x, y): (i32, i32), keys: i32) {
    if double {
        events.double_click();
    } else {
        events.pressed(x, y, keys & MK_CONTROL != 0, keys & MK_SHIFT != 0);
    }
}

impl WindowMessageHandler for PointerMessages {
    fn try_handle(&self, message: &WindowMessage) -> Option<Lresult> {
        let events = self.events.upgrade()?;
        match message.msg {
            WM_MOUSEWHEEL if message.wparam as i32 & MK_CONTROL == 0 => {
                events.wheel(signed_high_word(message.wparam as isize));
                Some(0)
            }
            WM_LBUTTONDOWN => {
                let (x, y) = (signed_low_word(message.lparam), signed_high_word(message.lparam));
                let double = self.double_click(x, y);
                deliver_press(events.as_ref(), double, (x, y), message.wparam as i32);
                None
            }
            WM_RBUTTONUP => {
                events.menu_requested();
                Some(0)
            }
            WM_ENTERSIZEMOVE => {
                self.loop_start.set(window_rect(message.hwnd));
                None
            }
            WM_EXITSIZEMOVE => {
                if loop_changed_the_window(self.loop_start.take(), window_rect(message.hwnd)) {
                    events.moved();
                }
                None
            }
            WM_WINDOWPOSCHANGED => {
                events.position_changed();
                None
            }
            WM_DISPLAYCHANGE => {
                events.displays_changed();
                None
            }
            _ => None,
        }
    }
}

/// The second window. Dropping it disposes it.
pub struct SecondWindow {
    window: Rc<ShellWindow>,
    fullscreen: ShellFullscreen,
    surface: RefCell<Option<D2dRenderSurface>>,
    cache: RefCell<Option<Rc<WindowImageCache>>>,
    painter: RefCell<Option<Rc<dyn SecondPainter>>>,
    /// The GPU thumbnails of the grid; `None` leaves its cells without pictures.
    thumbnails: RefCell<Option<Rc<WindowImageCache>>>,
    text: Rc<dyn TextRenderer>,
    pacer: RefCell<FramePacer>,
    log: Arc<dyn Log>,
    failed_frames: FailedFrames,
    disposed: Cell<bool>,
}

impl fmt::Debug for SecondWindow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecondWindow")
            .field("window", &self.window)
            .finish_non_exhaustive()
    }
}

impl SecondWindow {
    /// A hidden window at `rect` with its renderer. A failure leaves nothing behind.
    pub fn create(deps: SecondWindowDeps, rect: ScreenRect) -> Result<Rc<Self>, MainWindowError> {
        let window = Rc::new(ShellWindow::create(
            ShellWindowOptions {
                title: deps.title,
                ..Default::default()
            },
            Rc::clone(&deps.clock),
        )?);
        move_window(window.hwnd(), rect);
        apply_title_bar(window.hwnd(), None);

        let options = SurfaceOptions {
            prefer_warp: deps.prefer_warp,
            ..SurfaceOptions::default()
        };
        // Declared after `window`, so that an early return releases the swap chain while the window lives.
        let mut surface = D2dRenderSurface::create_window_surface(window.hwnd(), options)?;
        let (width, height) = window.client_size_pixels();
        if width > 0 && height > 0 && (surface.pixel_width() != width || surface.pixel_height() != height) {
            surface.resize(width, height, window.dpi_scale())?;
        }
        let device = ResourcesBitmapDevice::new(Rc::clone(surface.resources()));
        let cache = D2dGpuImageCache::with_options(
            Rc::clone(&device),
            deps.scheduler,
            second_budget_bytes(surface.pixel_width(), surface.pixel_height()),
            DEFAULT_STRIPE_BYTES,
            None,
            DEFAULT_GUTTER,
        )
        .map_err(|error| {
            deps.log.error(
                "The GPU image cache of the second screen could not be created",
                Some(&error),
            );
            MainWindowError::Render(RenderFault::InvalidOperation {
                message: "The GPU image cache could not be created.",
            })
        })?;
        let thumbnails = grid::thumbnail_cache(Rc::clone(&device));
        if thumbnails.is_none() {
            deps.log.error(
                "The GPU thumbnail cache of the second screen could not be created",
                None,
            );
        }
        device.attach_to_surface(&mut surface);
        let cache = Rc::new(cache);

        let weak = Rc::downgrade(&window);
        let invalidate: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(window) = weak.upgrade() {
                window.invalidate();
            }
        });
        let poster = deps.poster;
        let schedule_on_ui: ScheduleOnUi = Rc::new(move |delay, job| {
            poster.post_after(delay, UiPriority::Background, job);
        });
        let text = Rc::clone(&deps.text);
        let painter = paint::create(Rc::clone(&cache), deps.clock, invalidate, schedule_on_ui, deps.text);

        if let Some(keys) = deps.keys {
            window.add_message_handler(Rc::new(KeyboardMessageHandler::new(keys)));
        }
        window.add_message_handler(Rc::new(PointerMessages {
            events: deps.events.clone(),
            window: Rc::downgrade(&window),
            clicks: RefCell::new(ClickCounter::new()),
            loop_start: Cell::new(None),
        }));
        let events = deps.events.clone();
        window.subscribe_render(Box::new(move |_tick| {
            if let Some(events) = events.upgrade() {
                events.paint();
            }
        }));
        let events = deps.events.clone();
        window.subscribe_closing(Box::new(move |args: &mut CancelEventArgs| {
            if let Some(events) = events.upgrade() {
                args.cancel = true;
                events.close_requested();
            }
        }));
        for event in [ShellWindowEvent::ClientSizeChanged, ShellWindowEvent::DpiChanged] {
            let events = deps.events.clone();
            window.subscribe(
                event,
                Box::new(move || {
                    if let Some(events) = events.upgrade() {
                        events.size_changed();
                    }
                }),
            );
        }
        user32::set_window_mark(window.hwnd(), SECOND_SCREEN_MARK);

        let fullscreen = ShellFullscreen::new(
            FullscreenController::new(Box::new(Win32MonitorLayout)),
            Rc::new(Win32WindowOps),
            Rc::new(Win32FullscreenNative),
        );
        Ok(Rc::new(Self {
            window,
            fullscreen,
            surface: RefCell::new(Some(surface)),
            cache: RefCell::new(Some(cache)),
            painter: RefCell::new(Some(painter)),
            thumbnails: RefCell::new(thumbnails),
            text,
            pacer: RefCell::new(FramePacer::new()),
            log: deps.log,
            failed_frames: FailedFrames::default(),
            disposed: Cell::new(false),
        }))
    }

    pub fn hwnd(&self) -> Hwnd {
        self.window.hwnd()
    }

    pub fn dpi_scale(&self) -> f64 {
        self.window.dpi_scale()
    }

    pub fn client_size_pixels(&self) -> (i32, i32) {
        self.window.client_size_pixels()
    }

    pub fn client_size_dip(&self) -> SizeD {
        self.window.client_size_dip()
    }

    /// Shows the window without taking the focus.
    pub fn show(&self) {
        self.window.show(false);
    }

    pub fn invalidate(&self) {
        self.window.invalidate();
    }

    pub fn is_minimised(&self) -> bool {
        is_iconic(self.window.hwnd())
    }

    pub fn is_full_screen(&self) -> bool {
        self.fullscreen.is_active()
    }

    pub fn set_full_screen(&self, full_screen: bool) {
        if self.fullscreen.apply(self.window.hwnd(), full_screen) {
            self.window.invalidate();
        }
    }

    /// Covers the monitor again after its size or scale changed.
    pub fn refit(&self) {
        if !self.is_minimised() {
            self.fullscreen.refit(self.window.hwnd());
        }
    }

    /// Puts the window at `windowed`, then on the full screen of that monitor when `full_screen`.
    pub fn place(&self, windowed: ScreenRect, full_screen: bool) {
        self.set_full_screen(false);
        move_window(self.window.hwnd(), windowed);
        self.set_full_screen(full_screen);
    }

    /// The window rectangle, physical pixels.
    pub fn rect(&self) -> Option<ScreenRect> {
        window_rect(self.window.hwnd())
    }

    /// The box photos have to be decoded for to be sharp here; `None` while minimised.
    pub fn decode_box(&self) -> Option<DecodeBox> {
        let (width, height) = self.window.client_size_pixels();
        if self.disposed.get() || self.is_minimised() || width <= 0 || height <= 0 {
            return None;
        }
        let client = self.window.client_size_dip();
        target_decode_box_for(client.width, client.height, self.window.dpi_scale()).ok()
    }

    pub fn set_picture(&self, picture: Option<Arc<PixelBuffer>>, is_file_change: bool) {
        let painter = self.painter.borrow().clone();
        if let Some(painter) = painter {
            painter.set_picture(picture, is_file_change);
        }
    }

    /// The colour tables of this window. False while a frame holds the surface.
    pub fn set_colour(&self, tables: &ColourTables) -> bool {
        {
            let Ok(mut guard) = self.surface.try_borrow_mut() else {
                return false;
            };
            let Some(surface) = guard.as_mut() else {
                return false;
            };
            surface.set_tables(tables.screen.clone(), tables.proof.clone());
        }
        // After the surface: a proof without its table would read as a device failure.
        let painter = self.painter.borrow().clone();
        if let Some(painter) = painter {
            painter.set_proof(tables.proof.is_some());
        }
        self.invalidate();
        true
    }

    /// True once after a frame was refused a colour table.
    pub fn take_table_failure(&self) -> bool {
        let painter = self.painter.borrow().clone();
        painter.is_some_and(|painter| painter.take_table_failure())
    }

    /// Runs one prefetch stripe of the second window's cache.
    pub fn run_stripe(&self, token: StripeToken) {
        let cache = self.cache.borrow().clone();
        if let Some(cache) = cache {
            if let Err(error) = cache.run_stripe(token) {
                self.log.error("Image upload stripe failed", Some(&error));
            }
        }
    }

    /// Draws one frame of what `scene` gives for the client size and the scale, then the `cells` of the grid (none
    /// outside Grid). Never waits for the monitor: a swap chain that is not ready is asked again at the next tick.
    /// True, once, when the window cannot draw any more.
    pub fn present(&self, scene: impl FnOnce(SizeD, f64) -> SecondFrame, cells: &[GridCell]) -> bool {
        if self.disposed.get() || self.window.is_destroyed() || self.is_minimised() {
            return false;
        }
        let (width, height) = self.window.client_size_pixels();
        if width <= 0 || height <= 0 {
            return false;
        }
        let painter = self.painter.borrow().clone();
        let cache = self.cache.borrow().clone();
        let (Some(painter), Some(cache)) = (painter, cache) else {
            return false;
        };
        let scale = self.window.dpi_scale();
        let frame = scene(self.window.client_size_dip(), scale);
        let result = 'frame: {
            let Ok(mut guard) = self.surface.try_borrow_mut() else {
                return false;
            };
            let Some(surface) = guard.as_mut() else {
                return false;
            };
            if surface.frame_latency_wait_handle() != 0 {
                match surface.wait_for_next_frame(0) {
                    Ok(ready) => {
                        if self.pacer.borrow_mut().should_defer(ready) {
                            self.window.invalidate();
                            return false;
                        }
                    }
                    Err(fault) => break 'frame Err(fault),
                }
            }
            if surface.pixel_width() != width || surface.pixel_height() != height || surface.dpi_scale() != scale {
                if let Err(fault) = surface.resize(width, height, scale) {
                    break 'frame Err(fault);
                }
                let budget = second_budget_bytes(width, height);
                if budget > cache.budget_bytes() {
                    if let Err(error) = cache.set_budget_bytes(budget) {
                        self.log
                            .error(&format!("Second screen cache budget failed: {error:?}"), None);
                    }
                }
            }
            surface.set_immediate_present(true);
            match surface.begin_draw_context() {
                Ok(context) => {
                    painter.draw(context, &frame);
                    let thumbnails = self.thumbnails.borrow().clone();
                    let waiting = thumbnails.filter(|_| !cells.is_empty()).is_some_and(|thumbnails| {
                        grid::draw(context, frame.client, cells, thumbnails.as_ref(), self.text.as_ref())
                    });
                    if waiting {
                        // The rest is uploaded by the next frame.
                        self.window.invalidate();
                    }
                }
                Err(fault) => break 'frame Err(fault),
            }
            surface.end_draw_and_present()
        };
        match result {
            Ok(PresentResult::Failed) => {
                self.log.error("Second screen frame failed", None);
                self.frame_failed()
            }
            Ok(result) => {
                self.failed_frames.succeeded();
                if let Err(error) = cache.retain(&painter.retained_ids()) {
                    self.log
                        .error(&format!("Second screen cache retain failed: {error:?}"), None);
                }
                if frame_needs_repeat(result) {
                    self.window.invalidate();
                }
                false
            }
            Err(fault) => {
                self.log.error("Second screen frame failed", Some(&fault));
                self.frame_failed()
            }
        }
    }

    /// Draws again until the run of failures is too long.
    fn frame_failed(&self) -> bool {
        let count = self.failed_frames.failed();
        if count < MAX_FAILED_FRAMES {
            self.window.invalidate();
        }
        count == MAX_FAILED_FRAMES
    }

    /// Painter, cache, surface, window: a flip swap chain must be released while its window lives. Idempotent.
    pub fn dispose(&self) {
        if self.disposed.replace(true) {
            return;
        }
        let painter = self.painter.borrow_mut().take();
        if let Some(painter) = painter {
            painter.clear();
            painter.dispose();
        }
        let thumbnails = self.thumbnails.borrow_mut().take();
        drop(thumbnails);
        let cache = self.cache.borrow_mut().take();
        drop(cache);
        let surface = self
            .surface
            .try_borrow_mut()
            .ok()
            .and_then(|mut surface| surface.take());
        drop(surface);
        user32::remove_window_mark(self.window.hwnd(), SECOND_SCREEN_MARK);
        self.window.dispose();
    }
}

impl Drop for SecondWindow {
    fn drop(&mut self) {
        self.dispose();
    }
}

/// Moves a window that is not full screen to `rect`. Twice: the first move onto a monitor with another scale makes
/// Windows resize the window.
fn move_window(hwnd: Hwnd, rect: ScreenRect) {
    for _ in 0..2 {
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
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_budget_is_two_screens_and_at_least_two_full_hd_screens() {
        assert_eq!(second_budget_bytes(800, 600), 16_588_800);
        assert_eq!(second_budget_bytes(0, -1), 16_588_800);
        assert_eq!(second_budget_bytes(3840, 2160), 66_355_200);
    }

    #[test]
    fn only_a_run_of_failed_frames_loses_the_window() {
        let frames = FailedFrames::default();
        assert_eq!(frames.failed(), 1);
        assert_eq!(frames.failed(), 2);
        frames.succeeded();
        assert_eq!(frames.failed(), 1);
        assert_eq!(frames.failed(), 2);
        assert_eq!(frames.failed(), MAX_FAILED_FRAMES);
    }

    /// Notes the presses it gets; the rest is not used.
    #[derive(Default)]
    struct Presses(RefCell<Vec<&'static str>>);

    impl SecondWindowEvents for Presses {
        fn paint(&self) {}
        fn close_requested(&self) {}
        fn wheel(&self, _delta: i32) {}
        fn pressed(&self, _x: i32, _y: i32, _ctrl: bool, _shift: bool) {
            self.0.borrow_mut().push("pressed");
        }
        fn double_click(&self) {
            self.0.borrow_mut().push("double");
        }
        fn menu_requested(&self) {}
        fn moved(&self) {}
        fn position_changed(&self) {
            self.0.borrow_mut().push("position");
        }
        fn displays_changed(&self) {}
        fn size_changed(&self) {}
    }

    #[test]
    fn the_second_press_of_a_double_click_is_not_a_click_of_its_own() {
        let presses = Presses::default();
        deliver_press(&presses, false, (10, 20), 0);
        deliver_press(&presses, true, (10, 20), 0);
        assert_eq!(*presses.0.borrow(), ["pressed", "double"]);
    }

    #[test]
    fn a_change_of_place_without_a_move_loop_is_reported_and_left_to_windows() {
        let presses = Rc::new(Presses::default());
        let events: Weak<dyn SecondWindowEvents> = Rc::<Presses>::downgrade(&presses);
        let messages = PointerMessages {
            events,
            window: Weak::new(),
            clicks: RefCell::new(ClickCounter::new()),
            loop_start: Cell::new(None),
        };
        let message = WindowMessage {
            hwnd: 1,
            msg: WM_WINDOWPOSCHANGED,
            wparam: 0,
            lparam: 0,
        };
        assert_eq!(messages.try_handle(&message), None);
        assert_eq!(*presses.0.borrow(), ["position"]);
    }

    #[test]
    fn a_click_on_the_title_bar_is_not_a_move() {
        let at = Some(ScreenRect::new(10, 20, 810, 620));
        assert!(!loop_changed_the_window(at, at));
        assert!(loop_changed_the_window(at, Some(ScreenRect::new(11, 20, 811, 620))));
        assert!(loop_changed_the_window(at, Some(ScreenRect::new(10, 20, 900, 620))));
        assert!(loop_changed_the_window(None, at));
    }

    #[test]
    fn a_lost_device_or_a_failed_present_draws_again() {
        assert!(frame_needs_repeat(PresentResult::DeviceRecreated));
        assert!(frame_needs_repeat(PresentResult::Failed));
        assert!(!frame_needs_repeat(PresentResult::Presented));
        assert!(!frame_needs_repeat(PresentResult::Occluded));
    }
}
