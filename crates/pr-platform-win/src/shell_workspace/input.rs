//! The mouse of the workspace frame (ADR-D-2026-12-24, plan section 1.6). Inserted first in the window's handler chain,
//! so it sees real client coordinates before the overlay, the scroll bars, the image input and the menu.
//!
//! In the workspace everything outside the image area is its own: nothing there reaches the photo, also when the zoomed
//! photo lies under a panel. In Classic only a press on the switch button is taken. While somebody else holds the capture
//! (an image pan, a scroll bar) every message passes through.
//!
//! In the grid (W8) and while the crop frame is open (W15) the image area is the frame's too.
//!
//! Panels (W6): a press on an item is ours with either of the two main buttons, and the pointer machine says what it
//! meant; the wheel over a scroll group is taken also inside the image area (the grid).
//!
//! Over a painted area the position of the pointer is kept for the ring of the brush, and each move repaints.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use pr_app::input::primitives::{PointD, PointerButton, RectD};
use pr_app::input::wheel_message;
use pr_app::workspace::interact::{Outcome, PointerEvent, PointerMachine};
use pr_app::workspace::scene::{ItemKind, Scene, WidgetId};

use crate::host::contracts::{ShellCursor, ShellWindowApi, WindowMessage, WindowMessageHandler};
use crate::shell_input::click_counter::ClickCounter;
use crate::shell_input::environment::ShellInputEnvironment;
use crate::shell_input::native::{MK_CONTROL, MK_SHIFT};
use crate::shell_overlay::messages::{high_word, low_word};
use crate::win32::control_constants::WM_MOUSELEAVE;
use crate::win32::messages::{
    WM_CAPTURECHANGED, WM_ENABLE, WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP,
    WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDBLCLK,
    WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDBLCLK, WM_XBUTTONDOWN, WM_XBUTTONUP,
};
use crate::win32::structs::{Lparam, Lresult, Wparam};

pub const WM_ENTERMENULOOP: u32 = 0x0211;
pub const WM_EXITMENULOOP: u32 = 0x0212;

const LOOP_MENU: u8 = 1;
const LOOP_SIZE_MOVE: u8 = 2;
/// A modal dialog disables its owner.
const LOOP_DIALOG: u8 = 4;

/// What the input needs from the frame (tests use a fake).
pub trait WorkspaceHost {
    /// The items that take the pointer now.
    fn scene(&self) -> Rc<Scene>;
    /// The part of the client that belongs to the photo; `None` in Classic.
    fn image_area(&self) -> Option<RectD>;
    /// The centre is the frame's too (the grid): nothing reaches the photo under it.
    fn owns_centre(&self) -> bool {
        false
    }
    /// Stops a kinetic glide and a pending Fit, before a press is swallowed.
    fn stop_glide(&self);
    /// A button went down somewhere in the window, before the scene is asked for: what moves by itself stops, so that
    /// the press meets what was drawn.
    fn press_began(&self) {}
    /// What the pointer did to an item or a scroll group (never `None` or `Pressed`). `item`: the item's rectangle;
    /// `anchor`: its bottom-left corner, client DIP. It may open a dialog, so the implementation posts it.
    fn outcome(&self, outcome: Outcome, item: Option<RectD>, anchor: PointD);
    /// The highlighted or pressed item changed.
    fn hover_changed(&self);
    /// Hands a mouse message to the frame's tooltips.
    fn relay_mouse(&self, message: u32, wparam: Wparam, lparam: Lparam);
    /// A menu, a move or resize of the window, or a modal dialog began: no frame tick may arrive until it ends.
    fn foreign_loop_entered(&self) {}
}

/// The message handler of the frame. No `RefCell` borrow is held across a window or host call.
pub struct WorkspaceInput {
    /// The real window, not the image area adapter.
    window: Rc<dyn ShellWindowApi>,
    host: Weak<dyn WorkspaceHost>,
    machine: RefCell<PointerMachine>,
    clicks: RefCell<ClickCounter>,
    /// The double click settings and the message clock (tests replace them).
    env: ShellInputEnvironment,
    /// The button of a press of ours that is down and for which we hold the capture.
    holding: Cell<Option<PointerButton>>,
    /// A press of the right button was taken that the photo must not see the end of.
    right_swallowed: Cell<bool>,
    /// Our own `release_pointer` is running: the `WM_CAPTURECHANGED` it causes is not a stolen capture.
    releasing: Cell<bool>,
    hover: Cell<Option<WidgetId>>,
    /// Where the pointer is while it is over a painted area or paints.
    brush: Cell<Option<PointD>>,
    /// The cursor a part of the crop frame set.
    cursor: Cell<Option<ShellCursor>>,
    /// `LOOP_*` bits of the loops that run now and are not the app's own.
    foreign_loops: Cell<u8>,
}

impl std::fmt::Debug for WorkspaceInput {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceInput")
            .field("holding", &self.holding.get())
            .finish_non_exhaustive()
    }
}

/// Outside the area (left and top edges inside, right and bottom outside).
fn outside(area: Option<RectD>, p: PointD) -> bool {
    area.is_some_and(|a| !((a.x..a.right()).contains(&p.x) && (a.y..a.bottom()).contains(&p.y)))
}

/// The cursor over a part of the crop frame; `None` elsewhere.
fn cursor_of(kind: &ItemKind) -> Option<ShellCursor> {
    let ItemKind::CropPart(part) = kind else {
        return None;
    };
    Some(match (part.horizontal, part.vertical) {
        (0, 0) => ShellCursor::SizeAll,
        (_, 0) => ShellCursor::SizeWe,
        (0, _) => ShellCursor::SizeNs,
        (x, y) if x == y => ShellCursor::SizeNwse,
        _ => ShellCursor::SizeNesw,
    })
}

/// A point where the photo takes no mouse message.
fn foreign(host: &dyn WorkspaceHost, at: PointD) -> bool {
    host.owns_centre() || outside(host.image_area(), at)
}

/// Hands `outcome` to the host with the rectangle of its item.
fn deliver(host: &dyn WorkspaceHost, scene: &Scene, outcome: Outcome, at: PointD) {
    let id = match outcome {
        Outcome::None | Outcome::Pressed(_) => return,
        Outcome::Drag { id, .. }
        | Outcome::DragEnd { id, .. }
        | Outcome::Click { id, .. }
        | Outcome::Context { id, .. }
        | Outcome::BrushSize { id, .. }
        | Outcome::DragCancel(id)
        | Outcome::DoubleClick(id) => Some(id),
        Outcome::Scroll { .. } | Outcome::Resize { .. } => None,
    };
    let item = id.and_then(|id| scene.items().find(|(item, _)| item.id == id).map(|(item, _)| item.rect));
    let anchor = item.map_or(at, |rect| PointD {
        x: rect.x,
        y: rect.bottom(),
    });
    host.outcome(outcome, item, anchor);
}

impl WorkspaceInput {
    pub fn new(window: Rc<dyn ShellWindowApi>, host: Weak<dyn WorkspaceHost>) -> Self {
        Self {
            window,
            host,
            machine: RefCell::new(PointerMachine::default()),
            clicks: RefCell::new(ClickCounter::new()),
            env: ShellInputEnvironment::default(),
            holding: Cell::new(None),
            right_swallowed: Cell::new(false),
            releasing: Cell::new(false),
            hover: Cell::new(None),
            brush: Cell::new(None),
            cursor: Cell::new(None),
            foreign_loops: Cell::new(0),
        }
    }

    /// Replaces the double click settings and the clock.
    #[must_use]
    pub fn with_environment(mut self, env: ShellInputEnvironment) -> Self {
        self.env = env;
        self
    }

    /// True while a loop that does not tick the frame clock may be running.
    pub fn in_foreign_loop(&self) -> bool {
        self.foreign_loops.get() != 0
    }

    fn note_loop(&self, host: &dyn WorkspaceHost, message: &WindowMessage) {
        let (bit, entered) = match message.msg {
            WM_ENTERMENULOOP => (LOOP_MENU, true),
            WM_EXITMENULOOP => (LOOP_MENU, false),
            WM_ENTERSIZEMOVE => (LOOP_SIZE_MOVE, true),
            WM_EXITSIZEMOVE => (LOOP_SIZE_MOVE, false),
            WM_ENABLE => (LOOP_DIALOG, message.wparam == 0),
            _ => return,
        };
        let loops = self.foreign_loops.get();
        self.foreign_loops.set(if entered { loops | bit } else { loops & !bit });
        if entered {
            host.foreign_loop_entered();
        }
    }

    /// The item under the pointer.
    pub fn hovered(&self) -> Option<WidgetId> {
        self.hover.get()
    }

    /// Where the ring of the brush belongs, client DIP.
    pub fn brush_pointer(&self) -> Option<PointD> {
        self.brush.get()
    }

    /// Moves the ring of the brush, or takes it away.
    fn show_brush(&self, at: Option<PointD>) {
        if self.brush.replace(at) != at {
            self.window.invalidate();
        }
    }

    /// The item held down.
    pub fn pressed(&self) -> Option<WidgetId> {
        self.machine.try_borrow().ok().and_then(|machine| machine.pressed())
    }

    /// Ends a press without a click and gives the capture back (the layout under it is about to change).
    pub fn cancel(&self) {
        if self.drop_press() && self.window.has_pointer_capture() {
            self.release();
        }
        self.hover.set(None);
        self.show_brush(None);
        self.show_cursor(None);
    }

    /// True when a press of ours was down. A drag it was part of is reported as cancelled.
    fn drop_press(&self) -> bool {
        if self.holding.replace(None).is_none() {
            return false;
        }
        let outcome = self
            .machine
            .borrow_mut()
            .handle(&Scene::default(), PointerEvent::Cancel, PointD::default());
        if let Some(host) = self.host.upgrade() {
            deliver(host.as_ref(), &Scene::default(), outcome, PointD::default());
        }
        true
    }

    /// Sets the cursor of a part of the crop frame, and the arrow again after it. The photo's own cursor is left alone.
    fn show_cursor(&self, cursor: Option<ShellCursor>) {
        if self.cursor.replace(cursor) != cursor {
            self.window.set_cursor(cursor.unwrap_or(ShellCursor::Arrow));
        }
    }

    /// The crop frame is gone, and its cursor with it.
    pub fn leave_crop(&self) {
        self.show_cursor(None);
    }

    fn release(&self) {
        self.releasing.set(true);
        self.window.release_pointer();
        self.releasing.set(false);
    }

    fn client_point(&self, message: &WindowMessage) -> PointD {
        self.window
            .client_pixel_to_dip(low_word(message.lparam), high_word(message.lparam))
    }

    fn click_count(&self, button: PointerButton, message: &WindowMessage) -> u32 {
        let dpi = (self.window.dpi_scale() * 96.0).round() as u32;
        let (width, height) = (self.env.double_click_size_pixels)(dpi);
        let count = self.clicks.borrow_mut().register(
            button,
            low_word(message.lparam),
            high_word(message.lparam),
            (self.env.message_time)(),
            (self.env.double_click_time_ms)(),
            width,
            height,
        );
        u32::try_from(count).unwrap_or(1)
    }

    /// A press of the left or right button. The left one is ours anywhere outside the photo, the right one only on an
    /// item.
    fn down(&self, host: &dyn WorkspaceHost, message: &WindowMessage, button: PointerButton) -> Option<Lresult> {
        let at = self.client_point(message);
        let scene = host.scene();
        let hit = scene.hit(at).is_some();
        if !hit && !foreign(host, at) {
            return None;
        }
        host.stop_glide();
        let left = button == PointerButton::Left;
        if left {
            host.relay_mouse(message.msg, message.wparam, message.lparam);
        }
        if hit {
            let down = PointerEvent::Down {
                button,
                clicks: self.click_count(button, message),
                ctrl: (message.wparam as i32 & MK_CONTROL) != 0,
                shift: (message.wparam as i32 & MK_SHIFT) != 0,
            };
            let outcome = self.machine.borrow_mut().handle(&scene, down, at);
            self.holding.set(Some(button));
            self.window.capture_pointer();
            deliver(host, &scene, outcome, at);
            host.hover_changed();
        }
        Some(0)
    }

    fn up(&self, host: &dyn WorkspaceHost, message: &WindowMessage, button: PointerButton) -> Option<Lresult> {
        // Only the release of a press we took: the release of an image press must reach the pointer controller.
        if self.holding.get() != Some(button) {
            return None;
        }
        self.holding.set(None);
        if button == PointerButton::Left {
            host.relay_mouse(message.msg, message.wparam, message.lparam);
        }
        if self.window.has_pointer_capture() {
            self.release();
        }
        let at = self.client_point(message);
        let scene = host.scene();
        let outcome = self.machine.borrow_mut().handle(&scene, PointerEvent::Up, at);
        deliver(host, &scene, outcome, at);
        host.hover_changed();
        Some(0)
    }

    fn moved(&self, host: &dyn WorkspaceHost, message: &WindowMessage) -> Option<Lresult> {
        let at = self.client_point(message);
        let scene = host.scene();
        let hit = scene.hit(at).filter(|item| item.enabled && item.kind.is_interactive());
        let hover = hit.map(|item| item.id);
        // A drag keeps the cursor it began with.
        if self.holding.get().is_none() {
            self.show_cursor(hit.and_then(|item| cursor_of(&item.kind)));
        }
        if self.hover.replace(hover) != hover {
            host.hover_changed();
        }
        // A press keeps to its item, also where the pointer has left it.
        let under = if self.holding.get().is_some() {
            self.pressed()
        } else {
            hover
        };
        let painted = under.is_some_and(|id| {
            scene
                .items()
                .any(|(item, _)| item.id == id && matches!(item.kind, ItemKind::PaintArea))
        });
        self.show_brush(painted.then_some(at));
        host.relay_mouse(message.msg, message.wparam, message.lparam);
        self.holding.get()?;
        let outcome = self.machine.borrow_mut().handle(&scene, PointerEvent::Move, at);
        deliver(host, &scene, outcome, at);
        Some(0)
    }

    /// The vertical wheel: taken outside the photo and over a scroll group, which scrolls or resizes.
    fn wheel(&self, host: &dyn WorkspaceHost, message: &WindowMessage) -> Option<Lresult> {
        // The wheel messages carry screen pixels.
        let at = self
            .window
            .screen_to_client_dip(wheel_message::screen_point(message.lparam as i64));
        let scene = host.scene();
        if !foreign(host, at) && scene.scroll_group_at(at).is_none() {
            return None;
        }
        let event = PointerEvent::Wheel {
            delta: wheel_message::delta(message.wparam as i64),
            ctrl: (message.wparam as i32 & MK_CONTROL) != 0,
        };
        let outcome = self.machine.borrow_mut().handle(&scene, event, at);
        deliver(host, &scene, outcome, at);
        Some(0)
    }

    /// Takes a message of another button or of the wheel when its point is not the photo's.
    fn swallow_outside(&self, host: &dyn WorkspaceHost, at: PointD, result: Lresult) -> Option<Lresult> {
        foreign(host, at).then_some(result)
    }
}

impl WindowMessageHandler for WorkspaceInput {
    fn try_handle(&self, message: &WindowMessage) -> Option<Lresult> {
        let host = self.host.upgrade()?;
        let host = host.as_ref();
        // Never handled: the other handlers and the defaults still see these.
        self.note_loop(host, message);
        match message.msg {
            WM_CAPTURECHANGED => {
                if !self.releasing.get() && message.lparam != message.hwnd && self.drop_press() {
                    host.hover_changed();
                }
                return None;
            }
            WM_MOUSELEAVE => {
                self.show_brush(None);
                if self.hover.take().is_some() {
                    host.hover_changed();
                }
                return None;
            }
            _ => {}
        }
        if matches!(
            message.msg,
            WM_LBUTTONDOWN
                | WM_LBUTTONDBLCLK
                | WM_RBUTTONDOWN
                | WM_RBUTTONDBLCLK
                | WM_MBUTTONDOWN
                | WM_MBUTTONDBLCLK
                | WM_XBUTTONDOWN
                | WM_XBUTTONDBLCLK
        ) {
            host.press_began();
        }
        // Somebody else's drag.
        if self.holding.get().is_none() && self.window.has_pointer_capture() {
            return None;
        }
        match message.msg {
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK if self.holding.get().is_none() => {
                self.down(host, message, PointerButton::Left)
            }
            // A release without a press of ours must not reach a photo that is not shown.
            WM_LBUTTONUP if self.holding.get().is_none() && host.owns_centre() => Some(0),
            WM_LBUTTONUP => self.up(host, message, PointerButton::Left),
            WM_MOUSEMOVE => self.moved(host, message),
            WM_MOUSEWHEEL => self.wheel(host, message),
            // Our own press holds the capture: the other buttons do nothing.
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK | WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN
            | WM_MBUTTONDBLCLK
                if self.holding.get().is_some() =>
            {
                if matches!(message.msg, WM_RBUTTONDOWN | WM_RBUTTONDBLCLK) {
                    self.right_swallowed.set(true);
                }
                Some(0)
            }
            // In Classic a right click on the switch button stays the photo's.
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK
                if host.image_area().is_some() && host.scene().hit(self.client_point(message)).is_some() =>
            {
                self.down(host, message, PointerButton::Right)
            }
            WM_RBUTTONUP if self.holding.get() == Some(PointerButton::Right) => {
                self.up(host, message, PointerButton::Right)
            }
            // The photo never saw the press, so its menu must not open, wherever the button is released.
            WM_RBUTTONUP if self.right_swallowed.take() => Some(0),
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => {
                let result = self.swallow_outside(host, self.client_point(message), 0);
                if matches!(message.msg, WM_RBUTTONDOWN | WM_RBUTTONDBLCLK) {
                    self.right_swallowed.set(result.is_some());
                }
                if result.is_some() {
                    host.stop_glide();
                }
                result
            }
            WM_XBUTTONDOWN | WM_XBUTTONDBLCLK => {
                // TRUE, as `WM_XBUTTONDOWN` documents: no browser back / forward command follows.
                let result = self.swallow_outside(host, self.client_point(message), 1);
                if result.is_some() {
                    host.stop_glide();
                }
                result
            }
            // Swallowing the right release also keeps the right-click menu of the photo away.
            WM_RBUTTONUP | WM_MBUTTONUP => self.swallow_outside(host, self.client_point(message), 0),
            WM_XBUTTONUP => self.swallow_outside(host, self.client_point(message), 1),
            WM_MOUSEHWHEEL => {
                let screen = wheel_message::screen_point(message.lparam as i64);
                self.swallow_outside(host, self.window.screen_to_client_dip(screen), 0)
            }
            _ => None,
        }
    }
}
