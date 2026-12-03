//! Rust-only (theme feature, look B): a native dialog that is open when the theme changes repaints with the new palette.
//!
//! This binary changes the process-wide active theme, so it lives alone (the other test binaries keep `ClassicDark`). Native: needs a desktop.

#[path = "common/dialogs_dialog_fixture.rs"]
mod fixture;

use std::rc::Rc;

use fixture::{RecordingContent, on_sta, show_on_owner};
use pr_app::theme::{self, Theme};
use pr_platform_win::dialogs::native::chrome::DialogColors;
use pr_platform_win::dialogs::native::dialog::core::NativeDialog;
use pr_platform_win::dialogs::native::dialog::draw::WM_THEME_CHANGED;
use pr_platform_win::dialogs::native::template::{DialogControlClass, DialogItem};
use pr_platform_win::win32::dialog_native;
use windows::Win32::Graphics::Gdi::{
    CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetPixel, HDC, HGDIOBJ, SelectObject,
};
use windows::Win32::UI::WindowsAndMessaging::MoveWindow;

const WM_PRINTCLIENT: u32 = 0x0318;
const PRF_CLIENT: isize = 4;
const BUTTON_ID: i32 = 103;

struct MemoryDc {
    dc: HDC,
    bitmap: HGDIOBJ,
    old: HGDIOBJ,
}

impl MemoryDc {
    fn new() -> Self {
        let screen = dialog_native::user32::get_dc(0);
        // SAFETY: the screen DC is live for these compatible GDI creations.
        let dc = unsafe { CreateCompatibleDC(Some(HDC(screen as *mut _))) };
        // SAFETY: the screen DC is live and 320x64 is a valid bitmap size.
        let bitmap = unsafe { CreateCompatibleBitmap(HDC(screen as *mut _), 320, 64) };
        // SAFETY: bitmap and memory DC are live, compatible GDI objects.
        let old = unsafe { SelectObject(dc, HGDIOBJ(bitmap.0)) };
        dialog_native::user32::release_dc(0, screen);
        Self {
            dc,
            bitmap: HGDIOBJ(bitmap.0),
            old,
        }
    }
    fn handle(&self) -> usize {
        self.dc.0 as usize
    }
}

impl Drop for MemoryDc {
    fn drop(&mut self) {
        // SAFETY: restore the original selected object before deleting this DC and bitmap.
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap);
            let _ = DeleteDC(self.dc);
        }
    }
}

fn brush_colour(handle: isize) -> u32 {
    assert_ne!(handle, 0);
    let mut bytes = [0u8; 16];
    assert!(dialog_native::gdi32::get_object(handle, &mut bytes) >= 8);
    u32::from_ne_bytes(bytes[4..8].try_into().unwrap())
}

fn send(hwnd: isize, message: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: the messages used here carry a memory DC handle or nothing; the window is live during the synchronous call.
    unsafe { dialog_native::user32::send_message(hwnd, message, wparam, lparam) }
}

#[test]
#[ignore = "native: needs desktop; changes the process-wide theme and restores it"]
fn an_open_dialog_subscribes_follows_a_theme_change_and_unsubscribes_when_closed() {
    on_sta(|| {
        let handlers_before = theme::changed_handler_count();
        let content = Rc::new(RecordingContent::default());
        *content.items.borrow_mut() = vec![DialogItem::new(
            DialogControlClass::Button,
            BUTTON_ID,
            "OK",
            0x5000_0001, // WS_CHILD | WS_VISIBLE | BS_DEFPUSHBUTTON
        )];
        let dialog = NativeDialog::new(content);
        show_on_owner(&dialog, |d, _| {
            assert_eq!(
                theme::changed_handler_count(),
                handlers_before + 1,
                "the open dialog is subscribed"
            );
            theme::set_active(Theme::IosLight);
            // The subscription posts this message; send it directly so the test needs no message pump.
            send(d.hwnd(), WM_THEME_CHANGED, 0, 0);

            let dc = MemoryDc::new();
            let brush = send(d.hwnd(), dialog_native::WM_CTLCOLORDLG, dc.handle(), 0);
            assert_eq!(
                brush_colour(brush),
                DialogColors::window(),
                "the window brush was rebuilt for the light theme"
            );
            assert_eq!(DialogColors::window(), 0x00FF_FFFF);

            // The default button paints as an accent capsule with the corner left alone (the pixel is read away from the centred caption).
            let button = dialog_native::user32::get_dlg_item(d.hwnd(), BUTTON_ID);
            // SAFETY: a live child window of the dialog and plain integers.
            unsafe {
                let _ = MoveWindow(windows::Win32::Foundation::HWND(button as *mut _), 0, 0, 100, 30, true);
            }
            send(button, WM_PRINTCLIENT, dc.handle(), PRF_CLIENT);
            // SAFETY: the memory DC is live; the pixel read has no side effect.
            let (centre, corner) = unsafe { (GetPixel(dc.dc, 12, 15), GetPixel(dc.dc, 0, 0)) };
            assert_eq!(
                centre.0, 0x00FF_7A00,
                "systemBlue on the default button, beside the caption"
            );
            assert_eq!(
                corner.0, 0x00FF_FFFF,
                "the capsule leaves the window colour in the corner"
            );

            theme::set_active(Theme::ClassicDark);
            d.close();
        })
        .unwrap();
        assert_eq!(
            theme::changed_handler_count(),
            handlers_before,
            "closing the dialog unsubscribes it"
        );
    });
}
