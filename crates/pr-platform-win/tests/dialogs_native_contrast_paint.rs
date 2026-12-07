//! Rust-only (UI review 2026-12-07, P-493 / P-494): the readability rules reach the PIXELS, not only the pure colour functions: the badge and the subtitle
//! of a selected list row (`ListBoxControl::draw_item`), the border of an edit box (`WM_PRINT` through the chrome painter) and the label of a disabled
//! check box.
//!
//! This binary changes the process-wide active theme, so it lives alone (the other test binaries keep `ClassicDark`). Native: paints into GDI bitmaps.

#[path = "common/dialogs_painter_fixture.rs"]
mod painter;

#[path = "common/owner_draw_fixture.rs"]
mod canvas;

use canvas::{Canvas, serial};
use painter::{OwnerWindow, child, child_ex, on_sta};
use pr_app::theme::{self, Theme};
use pr_platform_win::dialogs::native::chrome::DialogColors;
use pr_platform_win::dialogs::native::controls::basic::ListBoxControl;
use pr_platform_win::dialogs::native::painter::NativeDialogChromePainter;
use pr_platform_win::dialogs::native::template::DialogControlClass;
use pr_platform_win::win32::dialog_native;
use pr_platform_win::win32::structs::{Hwnd, Rect};
use windows::Win32::Foundation::{HWND, RECT};
use windows::Win32::Graphics::Gdi::HDC;
use windows::Win32::UI::Controls::{DRAWITEMSTRUCT, ODS_FLAGS, ODS_SELECTED};

const WM_PRINT: u32 = 0x0317;
const WM_PRINTCLIENT: u32 = 0x0318;
const PRF_NONCLIENT: isize = 2;
const PRF_CLIENT: isize = 4;
const WS_EX_CLIENTEDGE: u32 = 0x0200;
const WS_DISABLED: u32 = 0x0800_0000;
const BS_AUTOCHECKBOX: u32 = 3;
const PAD_X: i32 = 10;
const ROW: Rect = Rect {
    left: 0,
    top: 0,
    right: 300,
    bottom: 48,
};

/// Restores `ClassicDark` when the test ends, also by a panic.
struct Themed;
impl Themed {
    fn set(theme: Theme) -> Self {
        theme::set_active(theme);
        Self
    }
}
impl Drop for Themed {
    fn drop(&mut self) {
        theme::set_active(Theme::ClassicDark);
    }
}

fn colour(key: &str) -> u32 {
    DialogColors::from_key(key).expect(key)
}

fn send(hwnd: Hwnd, message: u32, wparam: usize, lparam: isize) {
    // SAFETY: the messages used here carry a memory DC handle and flags; the window is live during the synchronous call.
    unsafe {
        dialog_native::user32::send_message(hwnd, message, wparam, lparam);
    }
}

fn row(owner: &OwnerWindow, selected: bool, badge: Option<&str>, subtitle: Option<&str>) -> Canvas {
    let canvas = Canvas::new(ROW.right, ROW.bottom);
    let draw = DRAWITEMSTRUCT {
        itemID: 0,
        itemState: ODS_FLAGS(if selected { ODS_SELECTED.0 } else { 0 }),
        hwndItem: HWND(owner.hwnd as *mut core::ffi::c_void),
        hDC: HDC(canvas.dc as *mut core::ffi::c_void),
        rcItem: RECT {
            left: ROW.left,
            top: ROW.top,
            right: ROW.right,
            bottom: ROW.bottom,
        },
        ..Default::default()
    };
    ListBoxControl::draw_item(&draw, "Title", badge, 0, PAD_X, subtitle, None);
    canvas
}

#[test]
#[ignore = "native: paints into a GDI bitmap; changes the process-wide theme and restores it"]
fn the_badge_of_a_selected_ios_row_is_painted_as_an_input_coloured_pill() {
    let _serial = serial();
    on_sta(|| {
        let owner = OwnerWindow::hidden();
        for ios in [Theme::IosLight, Theme::IosDark] {
            let _theme = Themed::set(ios);
            // Inside the right padding of the pill (`pad_x` right of the text), half way down: the fill, never a glyph or the outline.
            let at = (ROW.right - PAD_X - PAD_X / 2, ROW.bottom / 2);
            let selected = row(&owner, true, Some("Badge"), None);
            assert_eq!(selected.pixel(at.0, at.1), colour("Dark.Input"), "{ios:?} selected");
            let plain = row(&owner, false, Some("Badge"), None);
            assert_eq!(plain.pixel(at.0, at.1), colour("Dark.Surface"), "{ios:?} not selected");
        }
    });
}

#[test]
#[ignore = "native: paints into a GDI bitmap; changes the process-wide theme and restores it"]
fn the_subtitle_of_a_selected_row_is_painted_in_the_soft_text_colour() {
    let _serial = serial();
    on_sta(|| {
        let owner = OwnerWindow::hidden();
        let _theme = Themed::set(Theme::ClassicDark);
        // The lower half of the row holds the subtitle only; the default DC font is a bitmap font, so its pixels are the exact text colour.
        let lower = |canvas: &Canvas| -> Vec<u32> {
            (ROW.bottom / 2..ROW.bottom)
                .flat_map(|y| (PAD_X..ROW.right - PAD_X).map(move |x| (x, y)))
                .map(|(x, y)| canvas.pixel(x, y))
                .collect()
        };
        let (soft, muted) = (colour("Dark.TextSoft"), colour("Dark.TextMuted"));
        assert_ne!(soft, muted);
        let selected = lower(&row(&owner, true, None, Some("Subtitle HHHH")));
        assert!(selected.contains(&soft) && !selected.contains(&muted), "selected");
        let plain = lower(&row(&owner, false, None, Some("Subtitle HHHH")));
        assert!(plain.contains(&muted) && !plain.contains(&soft), "not selected");
    });
}

#[test]
#[ignore = "native: needs desktop; changes the process-wide theme and restores it"]
fn the_border_of_an_edit_box_is_painted_in_the_field_border_colour() {
    let _serial = serial();
    on_sta(|| {
        let owner = OwnerWindow::hidden();
        let edit = child_ex(&owner, DialogControlClass::Edit, 0, WS_EX_CLIENTEDGE, "", 120, 24);
        let kind = NativeDialogChromePainter::kind_for(edit, DialogControlClass::Edit);
        assert!(NativeDialogChromePainter::attach(edit, kind), "{kind:?}");
        for (active, key) in [
            (Theme::IosLight, "Dark.FieldBorder"),
            (Theme::IosDark, "Dark.FieldBorder"),
            (Theme::ClassicDark, "Dark.BorderStrong"),
        ] {
            let _theme = Themed::set(active);
            let canvas = Canvas::new(120, 24);
            send(edit, WM_PRINT, canvas.dc as usize, PRF_NONCLIENT);
            assert_eq!(canvas.pixel(0, 12), colour(key), "{active:?} left edge");
            assert_eq!(canvas.pixel(60, 0), colour(key), "{active:?} top edge");
        }
    });
}

#[test]
#[ignore = "native: needs desktop; changes the process-wide theme and restores it"]
fn the_label_of_a_disabled_ios_check_box_is_painted_in_the_disabled_colour() {
    let _serial = serial();
    on_sta(|| {
        let owner = OwnerWindow::hidden();
        let check = child(
            &owner,
            DialogControlClass::Button,
            BS_AUTOCHECKBOX | WS_DISABLED,
            "Disabled HHHH",
            200,
            24,
        );
        let kind = NativeDialogChromePainter::kind_for(check, DialogControlClass::Button);
        assert!(NativeDialogChromePainter::attach(check, kind), "{kind:?}");
        let _theme = Themed::set(Theme::IosLight);
        let canvas = Canvas::new(200, 24);
        send(check, WM_PRINTCLIENT, canvas.dc as usize, PRF_CLIENT);
        let label = canvas.pixels_in(20, 200);
        let (disabled, muted) = (colour("Dark.TextDisabled"), colour("Dark.TextMuted"));
        assert_ne!(disabled, muted);
        assert!(label.contains(&disabled) && !label.contains(&muted));
    });
}
