//! Port of `PhotoReview.Shell.Win32/Menus/ContextMenuMessageHandler.cs` (57 lines, baseline `d92d6aae`). Unit W8-14e. Contract: `contracts/W8-14e.md`.
//!
//! WP-24: `WM_CONTEXTMENU` to `ContextMenuController::show`. `DefWindowProc` sends `WM_CONTEXTMENU` when the right button is released (`lparam` = SCREEN
//! pixels, signed) and for the Menu key or Shift+F10 (`lparam` = -1: WPF opened it at the centre of the element). Only a point inside the client area
//! is taken: a right click on the title bar or the frame (the system also sends `WM_CONTEXTMENU` with non-client coordinates) is left to
//! `DefWindowProc` for the system menu. The point is converted to DIP with the window's DPI; the host scales it back when it shows the menu.
use std::fmt;
use std::rc::Rc;

use pr_app::input::primitives::PointD;

use super::controller::ContextMenuController;
use crate::host::contracts::{ShellWindowApi, WindowMessage, WindowMessageHandler};
use crate::shell_input::native::{signed_high_word, signed_low_word};
use crate::win32::messages::WM_CONTEXTMENU;
use crate::win32::structs::Lresult;

/// C# `ContextMenuMessageHandler(window, controller)`.
pub struct ContextMenuMessageHandler {
    window: Rc<dyn ShellWindowApi>,
    controller: Rc<ContextMenuController>,
    /// UI/UX finding #30: the pointer position in screen pixels (`None` when unreadable). The Menu key and Shift+F10 open the menu there when it is
    /// inside the client area, instead of at the client centre (which is over the photo).
    keyboard_anchor: Option<Box<dyn Fn() -> Option<PointD>>>,
}

impl ContextMenuMessageHandler {
    /// C# primary constructor.
    pub fn new(window: Rc<dyn ShellWindowApi>, controller: Rc<ContextMenuController>) -> Self {
        Self {
            window,
            controller,
            keyboard_anchor: None,
        }
    }

    /// Sets the pointer reader of the keyboard-invoked menu (finding #30); without it the menu opens at the client centre like C#.
    pub fn with_keyboard_anchor(mut self, anchor: Box<dyn Fn() -> Option<PointD>>) -> Self {
        self.keyboard_anchor = Some(anchor);
        self
    }

    /// True when `screen_pixel` is inside the client area (top-left inclusive, bottom-right exclusive).
    fn is_inside_client(&self, screen_pixel: PointD) -> bool {
        let client = self.window.screen_to_client_dip(screen_pixel);
        let size = self.window.client_size_dip();
        !(client.x < 0.0 || client.y < 0.0 || client.x >= size.width || client.y >= size.height)
    }

    /// C# `ClientCenterScreenPixel()`: the centre of the client area in screen pixels, derived from `screen_to_client_dip((0, 0))` (= minus the client
    /// origin over the scale): `origin + client_size * scale / 2`.
    fn client_center_screen_pixel(&self) -> PointD {
        let scale = self.scale();
        let size = self.window.client_size_dip();
        // The client DIP of the screen point (0, 0) is minus the client origin over the scale.
        let origin = self.window.screen_to_client_dip(PointD { x: 0.0, y: 0.0 });
        let origin_x = -origin.x * scale;
        let origin_y = -origin.y * scale;
        PointD {
            x: origin_x + size.width * scale / 2.0,
            y: origin_y + size.height * scale / 2.0,
        }
    }

    /// `dpi_scale`, or 1.0 when it is not positive.
    fn scale(&self) -> f64 {
        let scale = self.window.dpi_scale();
        if scale > 0.0 { scale } else { 1.0 }
    }
}

impl fmt::Debug for ContextMenuMessageHandler {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ContextMenuMessageHandler").finish_non_exhaustive()
    }
}

impl WindowMessageHandler for ContextMenuMessageHandler {
    /// `WM_CONTEXTMENU` only. `(x, y) = (signed low word, signed high word)` of `lparam`; `(-1, -1)` opens at the client centre; otherwise the point must be
    /// inside the client area (top-left inclusive, bottom-right exclusive) or the result is `None`. Then `controller.show(screen / scale)` with
    /// `scale = dpi_scale` (1.0 when not positive) and the result is `Some(0)`.
    fn try_handle(&self, message: &WindowMessage) -> Option<Lresult> {
        if message.msg != WM_CONTEXTMENU {
            return None;
        }
        let x = signed_low_word(message.lparam);
        let y = signed_high_word(message.lparam);
        let screen_pixel = if x == -1 && y == -1 {
            // Keyboard: at the pointer when it is over the client, else the client centre (C#).
            self.keyboard_anchor
                .as_ref()
                .and_then(|anchor| anchor())
                .filter(|pointer| self.is_inside_client(*pointer))
                .unwrap_or_else(|| self.client_center_screen_pixel())
        } else {
            let screen_pixel = PointD {
                x: f64::from(x),
                y: f64::from(y),
            };
            if !self.is_inside_client(screen_pixel) {
                return None; // non-client area: the system menu of the window
            }
            screen_pixel
        };
        let scale = self.scale();
        self.controller.show(PointD {
            x: screen_pixel.x / scale,
            y: screen_pixel.y / scale,
        });
        Some(0)
    }
}
