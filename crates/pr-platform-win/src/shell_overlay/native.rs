//! Port of `PhotoReview.Shell.Win32/Overlay/OverlayNative.cs`: the user32 helpers the overlay needs (`TrackMouseEvent` with `TME_LEAVE`, the Shift key state, `ClientToScreen`).
//! Everything is behind [`OverlayOs`] so [`super::messages::OverlayMessageHandler`] is testable without a window. The tooltip constants live in `tooltips`.

use std::ffi::c_void;

use windows::Win32::Foundation::{HWND, POINT};
use windows::Win32::Graphics::Gdi::ClientToScreen;

use crate::win32::structs::Hwnd;

pub use crate::win32::control_constants::WM_MOUSELEAVE;

pub const TME_LEAVE: u32 = 0x0000_0002;
pub const VK_SHIFT: i32 = 0x10;
pub const VK_TAB: i32 = 0x09;
pub const VK_RETURN: i32 = 0x0D;
pub const VK_SPACE: i32 = 0x20;
/// `VK_ESCAPE` (new, P-XX: Escape returns the keyboard from the toolbar to the image; C# has no such key).
pub const VK_ESCAPE: i32 = 0x1B;

/// The three OS calls of the overlay message path. UI thread, `&self` (the handler is re-entered by nested `SendMessage`).
pub trait OverlayOs {
    /// C# `RequestMouseLeave(hwnd)`: asks for one `WM_MOUSELEAVE` for `hwnd` (`TrackMouseEvent`, `TME_LEAVE`). A failure is ignored (C# ignored it).
    fn request_mouse_leave(&self, hwnd: Hwnd);

    /// C# `IsKeyDown(virtualKey)`: bit 15 of `GetKeyState`.
    fn is_key_down(&self, virtual_key: i32) -> bool;

    /// C# `ClientOriginOnScreen(hwnd)`: client origin in physical screen pixels; `(0, 0)` when `ClientToScreen` fails.
    fn client_origin_on_screen(&self, hwnd: Hwnd) -> (i32, i32);
}

/// The real [`OverlayOs`] (user32).
#[derive(Debug, Clone, Copy, Default)]
pub struct Win32OverlayOs;

impl OverlayOs for Win32OverlayOs {
    fn request_mouse_leave(&self, hwnd: Hwnd) {
        let _ = crate::win32::dialog_chrome::track_mouse_event(TME_LEAVE, hwnd, 0);
    }

    fn is_key_down(&self, virtual_key: i32) -> bool {
        key_state_is_down(crate::win32::settings_native::get_key_state(virtual_key))
    }

    fn client_origin_on_screen(&self, hwnd: Hwnd) -> (i32, i32) {
        let mut origin = POINT { x: 0, y: 0 };
        // SAFETY: origin is a live stack value. ClientToScreen writes it synchronously and does not retain the pointer;
        // HWND is an opaque handle whose validity is checked by user32.
        let converted = unsafe { ClientToScreen(HWND(hwnd as *mut c_void), &mut origin) };
        if converted.as_bool() {
            (origin.x, origin.y)
        } else {
            (0, 0)
        }
    }
}

/// C# `(GetKeyState(virtualKey) & 0x8000) != 0` for a raw `GetKeyState` result (pure, tested with a table: `i16::MIN` and `-1` are down, `1` (toggled
/// only) and `0` are not).
pub fn key_state_is_down(state: i16) -> bool {
    (state as u16 & 0x8000) != 0
}
