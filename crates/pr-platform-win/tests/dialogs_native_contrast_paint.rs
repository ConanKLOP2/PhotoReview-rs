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
use pr_platform_win::dialogs::native::edit_centering::{self, ES_READ_ONLY};
use pr_platform_win::dialogs::native::painter::frame::ERROR_BORDER_PROP;
use pr_platform_win::dialogs::native::painter::look::{Look, RoundedFill, ShapeKind, edit_corner_radius, paint_shape};
use pr_platform_win::dialogs::native::painter::{NativeDialogChromePainter, edit_frame_repaint_count};
use pr_platform_win::dialogs::native::template::DialogControlClass;
use pr_platform_win::win32::api::user32::{get_client_rect, get_dpi_for_window, get_window_rect};
use pr_platform_win::win32::dialog_chrome::{remove_prop, set_prop};
use pr_platform_win::win32::dialog_native;
use pr_platform_win::win32::structs::{Hwnd, Point, Rect};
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

// ---- rounded edit boxes (P-494) -------------------------------------------------------------------------------------------------------------------------

/// A single-line edit box with a client edge, the chrome painter and the centring subclass, in the given attach order (`chrome_first` = the order of the plain
/// dialogs; `false` = the order of the Settings pages).
fn rounded_edit(owner: &OwnerWindow, style: u32, width: i32, height: i32, chrome_first: bool) -> Hwnd {
    let edit = child_ex(
        owner,
        DialogControlClass::Edit,
        style,
        WS_EX_CLIENTEDGE,
        "",
        width,
        height,
    );
    let attach_chrome = || {
        let kind = NativeDialogChromePainter::kind_for(edit, DialogControlClass::Edit);
        assert!(NativeDialogChromePainter::attach(edit, kind));
    };
    if chrome_first {
        attach_chrome();
        assert!(edit_centering::attach(edit));
    } else {
        assert!(edit_centering::attach(edit));
        attach_chrome();
        edit_centering::refresh(edit);
    }
    edit
}

/// The client area in window coordinates, and the window size.
fn client_in_window(edit: Hwnd) -> (Rect, i32, i32) {
    let window = get_window_rect(edit).expect("window rect");
    let client = get_client_rect(edit).expect("client rect");
    let mut origin = Point {
        x: window.left,
        y: window.top,
    };
    assert!(dialog_native::user32::screen_to_client(edit, &mut origin));
    let (left, top) = (-origin.x, -origin.y);
    let inside = Rect {
        left,
        top,
        right: left + client.right,
        bottom: top + client.bottom,
    };
    (inside, window.right - window.left, window.bottom - window.top)
}

fn printed(edit: Hwnd) -> Canvas {
    let (_, width, height) = client_in_window(edit);
    let canvas = Canvas::new(width, height);
    send(edit, WM_PRINT, canvas.dc as usize, PRF_NONCLIENT);
    canvas
}

fn all_pixels(canvas: &Canvas) -> Vec<u32> {
    canvas.pixels_in(0, canvas.width)
}

#[test]
#[ignore = "native: needs desktop; changes the process-wide theme and restores it"]
fn the_client_area_of_a_rounded_edit_box_never_covers_its_outline() {
    let _serial = serial();
    on_sta(|| {
        let owner = OwnerWindow::hidden();
        let _theme = Themed::set(Theme::IosLight);
        let look = Look::for_theme(Theme::IosLight);
        for height in [22, 28, 32, 44, 60] {
            let edit = rounded_edit(&owner, 0, 160, height, true);
            let (client, width, height) = client_in_window(edit);
            let (outline, scale) = (0x0000_00FF_u32, f64::from(get_dpi_for_window(edit).max(96)) / 96.0);
            let canvas = Canvas::new(width, height);
            let radius = edit_corner_radius(&look, scale, width, height, false);
            // The real GDI shape, drawn without any clipping, independently of the inset formula.
            paint_shape(
                canvas.dc,
                &RoundedFill {
                    kind: ShapeKind::RoundRect,
                    rect: Rect {
                        left: 0,
                        top: 0,
                        right: width,
                        bottom: height,
                    },
                    diameter: radius * 2,
                    fill: 0x00FF_0000,
                    outline,
                },
            );
            for y in client.top..client.bottom {
                for x in client.left..client.right {
                    assert_ne!(
                        canvas.pixel(x, y),
                        outline,
                        "height {height} radius {radius} at ({x}, {y})"
                    );
                }
            }
        }
    });
}

#[test]
#[ignore = "native: needs desktop; changes the process-wide theme and restores it"]
fn the_frame_of_an_ios_edit_box_is_rounded_and_shows_focus_disabled_read_only_and_error() {
    let _serial = serial();
    on_sta(|| {
        let owner = OwnerWindow::hidden();
        for active in [Theme::IosLight, Theme::IosDark] {
            let _theme = Themed::set(active);
            for chrome_first in [true, false] {
                let edit = rounded_edit(&owner, 0, 160, 40, chrome_first);
                let read_only = rounded_edit(&owner, ES_READ_ONLY, 160, 40, chrome_first);
                let canvas = printed(edit);
                let (client, width, height) = client_in_window(edit);
                let (edge_x, mid_y) = (width / 2, height / 2);
                assert!(client.left > 2, "{active:?}: the frame is widened ({})", client.left);
                assert_eq!(canvas.pixel(0, 0), colour("Dark.Window"), "{active:?} corner");
                assert_eq!(
                    canvas.pixel(width - 1, height - 1),
                    colour("Dark.Window"),
                    "{active:?} corner"
                );
                assert_eq!(canvas.pixel(0, mid_y), colour("Dark.FieldBorder"), "{active:?} left");
                assert_eq!(canvas.pixel(edge_x, 0), colour("Dark.FieldBorder"), "{active:?} top");
                // The side strip next to the client area belongs to the field (light: window and input are both white).
                assert_eq!(
                    canvas.pixel(client.left - 1, mid_y),
                    colour("Dark.Input"),
                    "{active:?} strip"
                );
                let read_only = printed(read_only);
                assert_eq!(
                    read_only.pixel(0, mid_y),
                    colour("Dark.FieldBorder"),
                    "{active:?} read only"
                );

                // Painting the centring band afterwards must leave the rounded frame as it is, in both subclass orders.
                let before = all_pixels(&canvas);
                edit_centering::paint_band_into(edit, canvas.dc);
                assert!(all_pixels(&canvas) == before, "{active:?} chrome first {chrome_first}");

                dialog_native::user32::set_focus(edit);
                assert_eq!(dialog_native::user32::get_focus(), edit);
                let focused = printed(edit);
                assert_eq!(focused.pixel(0, mid_y), colour("Dark.Accent"), "{active:?} focus");
                assert_eq!(focused.pixel(1, mid_y), colour("Dark.Accent"), "{active:?} focus ring");

                set_prop(edit, ERROR_BORDER_PROP, 1);
                let refused = printed(edit);
                assert_eq!(
                    refused.pixel(0, mid_y),
                    colour("Dark.Warning"),
                    "{active:?} error beats focus"
                );
                assert_eq!(refused.pixel(1, mid_y), colour("Dark.Warning"), "{active:?} error");
                remove_prop(edit, ERROR_BORDER_PROP);

                dialog_native::user32::enable_window(edit, false);
                let disabled = printed(edit);
                assert_eq!(disabled.pixel(0, mid_y), colour("Dark.Border"), "{active:?} disabled");
            }
        }
    });
}

#[test]
#[ignore = "native: needs desktop; changes the process-wide theme and restores it"]
fn focus_and_enable_changes_repaint_an_ios_edit_frame_only() {
    let _serial = serial();
    on_sta(|| {
        let owner = OwnerWindow::hidden();
        for (active, repaints) in [(Theme::IosLight, true), (Theme::ClassicDark, false)] {
            let _theme = Themed::set(active);
            let edit = rounded_edit(&owner, 0, 160, 40, true);
            for (what, act) in [
                (
                    "focus",
                    Box::new(move || {
                        dialog_native::user32::set_focus(edit);
                    }) as Box<dyn Fn()>,
                ),
                (
                    "blur",
                    Box::new(|| {
                        dialog_native::user32::set_focus(0);
                    }),
                ),
                (
                    "disable",
                    Box::new(move || {
                        dialog_native::user32::enable_window(edit, false);
                    }),
                ),
            ] {
                let before = edit_frame_repaint_count();
                act();
                assert_eq!(edit_frame_repaint_count() > before, repaints, "{active:?} {what}");
            }
        }
    });
}

#[test]
#[ignore = "native: needs desktop; changes the process-wide theme and restores it"]
fn a_multi_line_box_keeps_everything_inside_its_border_and_other_boxes_keep_their_client_area() {
    let _serial = serial();
    on_sta(|| {
        const WS_VSCROLL: u32 = 0x0020_0000;
        const ES_MULTILINE: u32 = 4;
        let owner = OwnerWindow::hidden();
        let _theme = Themed::set(Theme::IosDark);
        for style in [ES_MULTILINE, ES_MULTILINE | WS_VSCROLL] {
            let plain = child_ex(&owner, DialogControlClass::Edit, style, WS_EX_CLIENTEDGE, "", 160, 80);
            let rounded = child_ex(&owner, DialogControlClass::Edit, style, WS_EX_CLIENTEDGE, "", 160, 80);
            let kind = NativeDialogChromePainter::kind_for(rounded, DialogControlClass::Edit);
            assert!(NativeDialogChromePainter::attach(rounded, kind));
            let (reference, canvas) = (printed(plain), printed(rounded));
            let edge = client_in_window(plain).0.left;
            for y in edge..canvas.height - edge {
                for x in edge..canvas.width - edge {
                    assert_eq!(
                        canvas.pixel(x, y),
                        reference.pixel(x, y),
                        "style {style:#x} at ({x}, {y})"
                    );
                }
            }
            assert_eq!(canvas.pixel(0, 0), colour("Dark.Window"), "style {style:#x} corner");
        }
        // Without the chrome painter nothing would draw the corners, so the frame is not widened.
        let bare = child_ex(&owner, DialogControlClass::Edit, 0, WS_EX_CLIENTEDGE, "", 160, 40);
        assert!(edit_centering::attach(bare));
        let (client, width, _) = client_in_window(bare);
        assert_eq!((client.left, client.right), (width - client.right, client.right));
        assert!(client.left <= 3, "no side padding: {}", client.left);
        // The classic look keeps the square frame and its client area.
        let _classic = Themed::set(Theme::ClassicDark);
        let classic = rounded_edit(&owner, 0, 160, 40, true);
        let (client, width, height) = client_in_window(classic);
        assert!(client.left <= 3 && width - client.right == client.left, "{client:?}");
        let canvas = printed(classic);
        for (x, y) in [(0, 0), (width - 1, height - 1), (0, height / 2)] {
            assert_eq!(canvas.pixel(x, y), colour("Dark.BorderStrong"), "classic ({x}, {y})");
        }
    });
}
