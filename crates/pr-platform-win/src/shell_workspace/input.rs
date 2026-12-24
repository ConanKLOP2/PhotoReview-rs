//! The mouse of the workspace frame (ADR-D-2026-12-24, plan section 1.6). Inserted first in the window's handler chain,
//! so it sees real client coordinates before the overlay, the scroll bars, the image input and the menu.
//!
//! In the workspace everything outside the image area is its own: nothing there reaches the photo, also when the zoomed
//! photo lies under a panel. In Classic only a press on the switch button is taken. While somebody else holds the capture
//! (an image pan, a scroll bar) every message passes through.

use std::cell::{Cell, RefCell};
use std::rc::{Rc, Weak};

use pr_app::input::primitives::{PointD, PointerButton, RectD};
use pr_app::workspace::frame::{self, FrameAction};
use pr_app::workspace::interact::{Outcome, PointerEvent, PointerMachine};
use pr_app::workspace::scene::{Scene, WidgetId};

use crate::host::contracts::{ShellWindowApi, WindowMessage, WindowMessageHandler};
use crate::shell_overlay::messages::{high_word, low_word};
use crate::win32::control_constants::WM_MOUSELEAVE;
use crate::win32::messages::{
    WM_CAPTURECHANGED, WM_LBUTTONDBLCLK, WM_LBUTTONDOWN, WM_LBUTTONUP, WM_MBUTTONDBLCLK, WM_MBUTTONDOWN, WM_MBUTTONUP,
    WM_MOUSEHWHEEL, WM_MOUSEMOVE, WM_MOUSEWHEEL, WM_RBUTTONDBLCLK, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_XBUTTONDBLCLK,
    WM_XBUTTONDOWN, WM_XBUTTONUP,
};
use crate::win32::structs::{Lparam, Lresult, Wparam};

/// What the input needs from the frame (tests use a fake).
pub trait WorkspaceHost {
    /// The items that take the pointer now.
    fn scene(&self) -> Rc<Scene>;
    /// The part of the client that belongs to the photo; `None` in Classic.
    fn image_area(&self) -> Option<RectD>;
    /// Stops a kinetic glide and a pending Fit, before a press is swallowed.
    fn stop_glide(&self);
    /// Runs the action of a clicked item. `anchor`: the item's bottom-left corner, client DIP. It may open a dialog, so
    /// the implementation posts it.
    fn perform(&self, action: FrameAction, anchor: PointD);
    /// The highlighted or pressed item changed.
    fn hover_changed(&self);
    /// Hands a mouse message to the frame's tooltips.
    fn relay_mouse(&self, message: u32, wparam: Wparam, lparam: Lparam);
}

/// The message handler of the frame. No `RefCell` borrow is held across a window or host call.
pub struct WorkspaceInput {
    /// The real window, not the image area adapter.
    window: Rc<dyn ShellWindowApi>,
    host: Weak<dyn WorkspaceHost>,
    machine: RefCell<PointerMachine>,
    /// A left press of ours is down and we hold the capture.
    holding: Cell<bool>,
    /// Our own `release_pointer` is running: the `WM_CAPTURECHANGED` it causes is not a stolen capture.
    releasing: Cell<bool>,
    hover: Cell<Option<WidgetId>>,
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

impl WorkspaceInput {
    pub fn new(window: Rc<dyn ShellWindowApi>, host: Weak<dyn WorkspaceHost>) -> Self {
        Self {
            window,
            host,
            machine: RefCell::new(PointerMachine::default()),
            holding: Cell::new(false),
            releasing: Cell::new(false),
            hover: Cell::new(None),
        }
    }

    /// The item under the pointer.
    pub fn hovered(&self) -> Option<WidgetId> {
        self.hover.get()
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
    }

    /// True when a press of ours was down.
    fn drop_press(&self) -> bool {
        if !self.holding.replace(false) {
            return false;
        }
        self.machine
            .borrow_mut()
            .handle(&Scene::default(), PointerEvent::Cancel, PointD::default());
        true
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

    fn left_down(&self, host: &dyn WorkspaceHost, message: &WindowMessage) -> Option<Lresult> {
        let at = self.client_point(message);
        let scene = host.scene();
        let hit = scene.hit(at).is_some();
        if !hit && !outside(host.image_area(), at) {
            return None;
        }
        host.stop_glide();
        host.relay_mouse(message.msg, message.wparam, message.lparam);
        if hit {
            let down = PointerEvent::Down {
                button: PointerButton::Left,
                clicks: 1,
                ctrl: false,
            };
            self.machine.borrow_mut().handle(&scene, down, at);
            self.holding.set(true);
            self.window.capture_pointer();
            host.hover_changed();
        }
        Some(0)
    }

    fn left_up(&self, host: &dyn WorkspaceHost, message: &WindowMessage) -> Option<Lresult> {
        // Only the release of a press we took: the release of an image press must reach the pointer controller.
        if !self.holding.replace(false) {
            return None;
        }
        host.relay_mouse(message.msg, message.wparam, message.lparam);
        if self.window.has_pointer_capture() {
            self.release();
        }
        let at = self.client_point(message);
        let scene = host.scene();
        let outcome = self.machine.borrow_mut().handle(&scene, PointerEvent::Up, at);
        if let Outcome::Click { id, .. } = outcome
            && let Some(item) = scene.hit(at)
            && let Some(action) = frame::action(id)
        {
            let anchor = PointD {
                x: item.rect.x,
                y: item.rect.bottom(),
            };
            host.perform(action, anchor);
        }
        host.hover_changed();
        Some(0)
    }

    fn moved(&self, host: &dyn WorkspaceHost, message: &WindowMessage) -> Option<Lresult> {
        let at = self.client_point(message);
        let scene = host.scene();
        let hover = scene
            .hit(at)
            .filter(|item| item.enabled && item.kind.is_interactive())
            .map(|item| item.id);
        if self.hover.replace(hover) != hover {
            host.hover_changed();
        }
        host.relay_mouse(message.msg, message.wparam, message.lparam);
        if !self.holding.get() {
            return None;
        }
        self.machine.borrow_mut().handle(&scene, PointerEvent::Move, at);
        Some(0)
    }

    /// Takes a message of another button or of the wheel when its point is not on the photo.
    fn swallow_outside(&self, host: &dyn WorkspaceHost, at: PointD, result: Lresult) -> Option<Lresult> {
        outside(host.image_area(), at).then_some(result)
    }
}

impl WindowMessageHandler for WorkspaceInput {
    fn try_handle(&self, message: &WindowMessage) -> Option<Lresult> {
        let host = self.host.upgrade()?;
        let host = host.as_ref();
        match message.msg {
            WM_CAPTURECHANGED => {
                if !self.releasing.get() && message.lparam != message.hwnd && self.drop_press() {
                    host.hover_changed();
                }
                return None;
            }
            WM_MOUSELEAVE => {
                if self.hover.take().is_some() {
                    host.hover_changed();
                }
                return None;
            }
            _ => {}
        }
        // Somebody else's drag.
        if !self.holding.get() && self.window.has_pointer_capture() {
            return None;
        }
        match message.msg {
            WM_LBUTTONDOWN | WM_LBUTTONDBLCLK => self.left_down(host, message),
            WM_LBUTTONUP => self.left_up(host, message),
            WM_MOUSEMOVE => self.moved(host, message),
            WM_RBUTTONDOWN | WM_RBUTTONDBLCLK | WM_MBUTTONDOWN | WM_MBUTTONDBLCLK => {
                let result = self.swallow_outside(host, self.client_point(message), 0);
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
            WM_MOUSEWHEEL | WM_MOUSEHWHEEL => {
                // The wheel messages carry screen pixels.
                let screen = PointD {
                    x: f64::from(low_word(message.lparam)),
                    y: f64::from(high_word(message.lparam)),
                };
                self.swallow_outside(host, self.window.screen_to_client_dip(screen), 0)
            }
            _ => None,
        }
    }
}
