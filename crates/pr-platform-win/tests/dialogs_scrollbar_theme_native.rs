//! Rust-only (PARITY `X-dialogs-scrollbar-theme`, UI review 2026-12-07): the scroll bars of a dialog follow its theme, on real controls and pixels, in the order
//! a real dialog uses (the chrome runs on an EMPTY list box; the rows arrive later), and a theme change re-applies them. The theme is injected through
//! `ChromeOs`; the process-wide theme stays `ClassicDark`. Native: needs a desktop and comctl32 v6.

#[path = "common/dialogs_dialog_fixture.rs"]
mod desktop;
#[path = "common/dialogs_painter_fixture.rs"]
mod painter;

use std::cell::RefCell;
use std::rc::Rc;

use painter::{OwnerWindow, Shot, child_ex, client_on_screen, drain, luminance, rgb, window_rect};
use pr_platform_win::dialogs::native::chrome::{
    ChromeOs, DarkDialogChrome, DialogChromeControl, DialogColors, NativeDialogChrome, Win32ChromeOs,
    scroll_track_color_for,
};
use pr_platform_win::dialogs::native::controls::list_tree::ListViewControl;
use pr_platform_win::dialogs::native::dialog::core::{DialogContent, NativeDialog};
use pr_platform_win::dialogs::native::dialog::draw::WM_THEME_CHANGED;
use pr_platform_win::dialogs::native::painter::production_painter;
use pr_platform_win::dialogs::native::template::{DialogControlClass as C, DialogItem};
use pr_platform_win::win32::structs::{Hwnd, Rect};
use pr_platform_win::win32::{api, dialog_native, settings_native};
use windows::Win32::UI::Controls::IsAppThemed;

const WS_VSCROLL: u32 = 0x0020_0000;
const WS_HSCROLL: u32 = 0x0010_0000;
const LBS_NOINTEGRALHEIGHT: u32 = 0x0100;
const LVS_REPORT: u32 = 1;
const SBS_VERT: u32 = 1;
const ES_MULTILINE: u32 = 0x4;
const ES_AUTOVSCROLL: u32 = 0x40;
const WS_EX_CLIENTEDGE: u32 = 0x0200;
const LB_ADDSTRING: u32 = 0x0180;
const LB_SETHORIZONTALEXTENT: u32 = 0x0194;
const SM_CXVSCROLL: i32 = 2;
const SB_CTL: i32 = 2;

/// The real OS queries with a fixed scroll theme (`None` = the C# classic look).
struct FixedOs(Option<&'static str>);
impl ChromeOs for FixedOs {
    fn apply_title_bar(&self, dialog: Hwnd) -> bool {
        Win32ChromeOs.apply_title_bar(dialog)
    }
    fn combo_list_window(&self, combo: Hwnd) -> Hwnd {
        Win32ChromeOs.combo_list_window(combo)
    }
    fn list_view_header(&self, list_view: Hwnd) -> Hwnd {
        Win32ChromeOs.list_view_header(list_view)
    }
    fn window_style(&self, hwnd: Hwnd) -> u32 {
        Win32ChromeOs.window_style(hwnd)
    }
    fn keep_list_view_body(&self, list_view: Hwnd) {
        Win32ChromeOs.keep_list_view_body(list_view)
    }
    fn scroll_theme(&self) -> Option<&'static str> {
        self.0
    }
}

fn send(hwnd: Hwnd, message: u32, wparam: usize, lparam: isize) {
    // SAFETY: the messages used here carry integers or a NUL-terminated string that outlives this synchronous call.
    unsafe {
        dialog_native::user32::send_message(hwnd, message, wparam, lparam);
    }
}

/// The production painter and `SetWindowTheme`, with a fixed scroll theme.
fn real_chrome(scroll_theme: Option<&'static str>) -> DarkDialogChrome {
    DarkDialogChrome::with_seams(
        production_painter(),
        Box::new(|hwnd, app, ids| {
            let _ = dialog_native::uxtheme::set_window_theme(hwnd, Some(app), ids);
        }),
        Rc::new(FixedOs(scroll_theme)),
    )
}

struct Controls {
    owner: OwnerWindow,
    list: Hwnd,
    bar: Hwnd,
    edit: Hwnd,
    view: Hwnd,
}

/// Creates the four scrolling controls, runs the chrome while the list box and the list view are still empty, then fills them.
fn build(scroll_theme: Option<&'static str>) -> Controls {
    let owner = OwnerWindow::dark();
    let list = child_ex(
        &owner,
        C::ListBox,
        WS_VSCROLL | WS_HSCROLL | LBS_NOINTEGRALHEIGHT,
        WS_EX_CLIENTEDGE,
        "",
        240,
        200,
    );
    let bar = child_ex(&owner, C::ScrollBar, SBS_VERT, 0, "", 20, 200);
    let edit = child_ex(
        &owner,
        C::Edit,
        WS_VSCROLL | ES_MULTILINE | ES_AUTOVSCROLL,
        WS_EX_CLIENTEDGE,
        &"line\r\n".repeat(80),
        240,
        200,
    );
    let view = child_ex(&owner, C::ListView, LVS_REPORT, 0, "", 240, 200);
    let chrome = real_chrome(scroll_theme);
    let controls = [
        (list, C::ListBox),
        (bar, C::ScrollBar),
        (edit, C::Edit),
        (view, C::ListView),
    ]
    .map(|(hwnd, class)| DialogChromeControl { hwnd, class });
    chrome.apply(owner.hwnd, &controls);

    let row: Vec<u16> = "row\0".encode_utf16().collect();
    for _ in 0..50 {
        send(list, LB_ADDSTRING, 0, row.as_ptr() as isize);
    }
    send(list, LB_SETHORIZONTALEXTENT, 1000, 0);
    settings_native::set_scroll_info(
        bar,
        SB_CTL,
        &pr_platform_win::win32::structs::ScrollInfo {
            fMask: windows::Win32::UI::WindowsAndMessaging::SCROLLINFO_MASK(0x17), // SIF_ALL
            nMax: 100,
            nPage: 10,
            ..Default::default()
        },
        true,
    );
    ListViewControl::add_column(view, 0, "c", 200, false);
    for i in 0..50 {
        ListViewControl::add_row(view, &["row".to_owned()], i);
    }
    drain(owner.hwnd);
    Controls {
        owner,
        list,
        bar,
        edit,
        view,
    }
}

/// The screen rectangle of the vertical scroll bar of `control` (the whole window for a `SB_CTL`).
fn bar_rect(control: Hwnd, is_bar_control: bool) -> Rect {
    if is_bar_control {
        return window_rect(control);
    }
    let client = client_on_screen(control);
    let width = api::user32::get_system_metrics_for_dpi(SM_CXVSCROLL, api::user32::get_dpi_for_window(control));
    Rect {
        left: client.right,
        top: client.top,
        right: client.right + width,
        bottom: client.bottom,
    }
}

fn pixels(shot: &Shot, rect: Rect) -> Vec<u32> {
    (rect.top..rect.bottom)
        .flat_map(|y| (rect.left..rect.right).map(move |x| (x, y)))
        .map(|(x, y)| shot.at(x, y))
        .collect()
}

/// The middle of the track in the lower half: the thumb sits at the top (position 0), the arrow button at the very bottom.
fn track_pixel(shot: &Shot, rect: Rect) -> u32 {
    shot.at(
        (rect.left + rect.right) / 2,
        rect.top + (rect.bottom - rect.top) * 3 / 4,
    )
}

fn themed() -> bool {
    // SAFETY: no arguments.
    unsafe { IsAppThemed() }.as_bool()
}

#[test]
#[ignore = "native: needs desktop"]
fn the_dark_theme_darkens_every_scroll_bar_even_of_a_list_that_overflows_after_the_chrome_ran() {
    desktop::on_sta(|| {
        let _styles = desktop::activate_visual_styles();
        if !themed() {
            eprintln!("skipped: visual styles are off on this desktop");
            return;
        }
        let c = build(Some("DarkMode_Explorer"));
        let shot = Shot::capture(c.owner.hwnd);
        for (name, hwnd, is_bar) in [
            ("list box", c.list, false),
            ("scroll bar", c.bar, true),
            ("edit", c.edit, false),
            ("list view", c.view, false),
        ] {
            let track = track_pixel(&shot, bar_rect(hwnd, is_bar));
            assert!(luminance(track) <= 0.12, "{name}: track #{track:06X}");
        }
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn the_ios_light_theme_replaces_the_bevelled_classic_bar() {
    desktop::on_sta(|| {
        let _styles = desktop::activate_visual_styles();
        if !themed() {
            eprintln!("skipped: visual styles are off on this desktop");
            return;
        }
        let strip = |theme: Option<&'static str>| {
            let c = build(theme);
            let shot = Shot::capture(c.owner.hwnd);
            pixels(&shot, bar_rect(c.list, false))
        };
        let classic = strip(None);
        let light = strip(Some("Explorer"));
        assert_ne!(classic, light);
        let bevel = |p: &u32| *p == 0x0069_6969 || *p == 0x00A0_A0A0;
        assert!(classic.iter().any(bevel), "the classic bar has 3D edges (test sanity)");
        assert!(!light.iter().any(bevel), "no 3D edge pixel in the themed bar");
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn the_flat_borders_stay_after_focus_with_the_scroll_theme() {
    desktop::on_sta(|| {
        let _styles = desktop::activate_visual_styles();
        let c = build(Some("DarkMode_Explorer"));
        for (name, hwnd) in [("edit", c.edit), ("list box", c.list)] {
            let _ = dialog_native::user32::set_focus(hwnd);
            drain(c.owner.hwnd);
            let shot = Shot::capture(c.owner.hwnd);
            let rect = window_rect(hwnd);
            let left = shot.at(rect.left, (rect.top + rect.bottom) / 2);
            assert_eq!(left, rgb("Dark.BorderStrong"), "{name}: #{left:06X}");
        }
    });
}

type Log = Rc<RefCell<Vec<String>>>;

struct LoggingChrome(Log);
impl NativeDialogChrome for LoggingChrome {
    fn apply(&self, _: Hwnd, _: &[DialogChromeControl]) {}
    fn retheme_scroll_bars(&self, controls: &[DialogChromeControl]) {
        let classes: Vec<_> = controls.iter().map(|c| c.class).collect();
        self.0.borrow_mut().push(format!("retheme {classes:?}"));
    }
}

struct LoggingContent(Log);
impl DialogContent for LoggingContent {
    fn title(&self) -> String {
        "theme".to_owned()
    }
    fn items(&self) -> Vec<DialogItem> {
        vec![DialogItem::new(C::ListBox, 101, "", 0x5020_0000)]
    }
    fn preferred_client_size(&self, _: &NativeDialog) -> (i32, i32) {
        (200, 100)
    }
    fn layout_controls(&self, _: &NativeDialog, _: i32, _: i32) {}
    fn on_theme_changed(&self, _: &NativeDialog) {
        self.0.borrow_mut().push("content".to_owned());
    }
}

#[test]
#[ignore = "native: needs desktop"]
fn a_theme_change_rethemes_the_template_and_late_controls_before_the_content_hook() {
    desktop::on_sta(|| {
        let log: Log = Log::default();
        let dialog = NativeDialog::with_chrome(
            Rc::new(LoggingContent(log.clone())),
            Some(Rc::new(LoggingChrome(log.clone()))),
        );
        let seen = log.clone();
        desktop::show_on_owner(&dialog, move |d, _| {
            d.apply_chrome(&[DialogChromeControl {
                hwnd: d.hwnd(),
                class: C::Edit,
            }]);
            send(d.hwnd(), WM_THEME_CHANGED, 0, 0);
            assert_eq!(*seen.borrow(), ["retheme [ListBox, Edit]", "content"]);
            d.close();
        })
        .unwrap();
    });
}

/// A list view like the Benchmark results (three columns, three rows, row 1 selected, empty space below) after the real chrome and a retheme; returns the pixels
/// of its client area below the header.
fn list_view_body(first: Option<&'static str>, second: Option<&'static str>) -> (Vec<u32>, Rect, Shot) {
    let owner = OwnerWindow::dark();
    let view = child_ex(&owner, C::ListView, ListViewControl::DEFAULT_STYLE, 0, "", 400, 200);
    let controls = [DialogChromeControl {
        hwnd: view,
        class: C::ListView,
    }];
    real_chrome(first).apply(owner.hwnd, &controls);
    ListViewControl::configure(view, DialogColors::input(), DialogColors::text_strong());
    for column in 0..3 {
        ListViewControl::add_column(view, column, "c", 100, false);
    }
    for i in 0..3 {
        ListViewControl::add_row(view, &["row".to_owned()], i);
    }
    ListViewControl::select_row(view, 1);
    drain(owner.hwnd);
    if second != first {
        real_chrome(second).retheme_scroll_bars(&controls);
        drain(owner.hwnd);
    }
    let shot = Shot::capture(owner.hwnd);
    let client = client_on_screen(view);
    let header = window_rect(api_header(view));
    let body = Rect {
        top: header.bottom,
        ..client
    };
    (pixels(&shot, body), body, shot)
}

fn api_header(view: Hwnd) -> Hwnd {
    Win32ChromeOs.list_view_header(view)
}

#[test]
#[ignore = "native: needs desktop"]
fn the_scroll_theme_leaves_the_body_of_a_list_view_classic() {
    desktop::on_sta(|| {
        let _styles = desktop::activate_visual_styles();
        let (classic, body, shot) = list_view_body(None, None);
        let selected = classic.iter().filter(|&&p| p == rgb("Dark.Selection")).count();
        assert!(
            selected > 1000,
            "the selected row is filled with Dark.Selection ({selected} px)"
        );
        // The column boundaries in the empty area under the rows: plain background, no divider lines.
        let empty_y = (body.top + body.bottom) * 3 / 4;
        let background = shot.at(body.left + 50, empty_y);
        for x in body.left + 2..body.left + 320 {
            assert_eq!(shot.at(x, empty_y), background, "x = {}", x - body.left);
        }
        for (first, second) in [
            (Some("DarkMode_Explorer"), Some("DarkMode_Explorer")),
            (Some("Explorer"), Some("Explorer")),
            (Some("DarkMode_Explorer"), Some("Explorer")),
            (None, Some("DarkMode_Explorer")),
        ] {
            let (themed, ..) = list_view_body(first, second);
            let different = classic.iter().zip(&themed).filter(|(a, b)| a != b).count();
            assert_eq!(
                different, 0,
                "{first:?} then {second:?}: {different} body pixels changed"
            );
        }
    });
}

struct BarContent;
impl DialogContent for BarContent {
    fn title(&self) -> String {
        "bar".to_owned()
    }
    fn items(&self) -> Vec<DialogItem> {
        vec![DialogItem::new(C::ScrollBar, 101, "", 0x5000_0001)]
    }
    fn preferred_client_size(&self, _: &NativeDialog) -> (i32, i32) {
        (100, 320)
    }
    fn layout_controls(&self, dialog: &NativeDialog, _: i32, _: i32) {
        let _ = api::user32::set_window_pos(dialog.item(101), 0, 40, 10, 17, 300, 0x0014);
    }
}

/// The themed `SCROLLBAR` control paints part of its track with the `WM_CTLCOLORSCROLLBAR` brush of the dialog: both sides of the thumb must have one colour.
#[test]
#[ignore = "native: needs desktop"]
fn both_sides_of_the_thumb_of_a_scroll_bar_control_have_the_track_colour() {
    desktop::on_sta(|| {
        let _styles = desktop::activate_visual_styles();
        if !themed() {
            eprintln!("skipped: visual styles are off on this desktop");
            return;
        }
        for theme in ["Explorer", "DarkMode_Explorer"] {
            // No owner: the pixel capture prints the top-level window, which must be the dialog itself.
            let dialog = NativeDialog::with_chrome(Rc::new(BarContent), Some(Rc::new(real_chrome(Some(theme)))));
            dialog.show_modeless(0, None, None, None).unwrap();
            let bar = dialog.item(101);
            settings_native::set_scroll_info(
                bar,
                SB_CTL,
                &pr_platform_win::win32::structs::ScrollInfo {
                    fMask: windows::Win32::UI::WindowsAndMessaging::SCROLLINFO_MASK(0x17), // SIF_ALL
                    nMax: 100,
                    nPage: 10,
                    nPos: 45,
                    ..Default::default()
                },
                true,
            );
            drain(dialog.hwnd());
            let shot = Shot::capture(bar);
            let rect = window_rect(bar);
            let at = |percent: i32| shot.at(rect.left + 3, rect.top + (rect.bottom - rect.top) * percent / 100);
            let (above, below) = (at(20), at(80));
            dialog.close();
            assert_eq!(
                above, below,
                "{theme}: #{above:06X} above, #{below:06X} below the thumb"
            );
            assert_eq!(above, scroll_track_color_for(theme), "{theme}: #{above:06X}");
        }
    });
}

/// The drop-down list of a combo box with more rows than fit.
#[test]
#[ignore = "native: needs desktop"]
fn the_drop_down_list_of_a_combo_box_gets_a_dark_scroll_bar() {
    desktop::on_sta(|| {
        let _styles = desktop::activate_visual_styles();
        if !themed() {
            eprintln!("skipped: visual styles are off on this desktop");
            return;
        }
        let owner = OwnerWindow::dark();
        let combo = child_ex(&owner, C::ComboBox, 0x0003 | WS_VSCROLL, 0, "", 200, 200);
        real_chrome(Some("DarkMode_Explorer")).apply(
            owner.hwnd,
            &[DialogChromeControl {
                hwnd: combo,
                class: C::ComboBox,
            }],
        );
        let row: Vec<u16> = "row\0".encode_utf16().collect();
        for _ in 0..80 {
            send(combo, 0x0143, 0, row.as_ptr() as isize); // CB_ADDSTRING
        }
        send(combo, 0x014F, 1, 0); // CB_SHOWDROPDOWN
        let list = Win32ChromeOs.combo_list_window(combo);
        drain(owner.hwnd);
        let shot = Shot::capture_window(list);
        let track = track_pixel(&shot, bar_rect(list, false));
        send(combo, 0x014F, 0, 0);
        assert!(luminance(track) <= 0.12, "track #{track:06X}");
    });
}
