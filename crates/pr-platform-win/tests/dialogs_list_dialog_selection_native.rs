//! Rust-only (PARITY `D-ui-list-dialog-selection`, UI review 2026-12-07 finding 9): the list of the list dialogs (default editor, skipped files, batch review) draws
//! its rows itself, so the selected row has the theme's look instead of the system blue rectangle. Real dialogs and pixels; type-ahead, the keyboard, the
//! sideways scroll and the batch review columns keep working. Native: needs a desktop.

#[path = "common/dialogs_dialog_fixture.rs"]
mod desktop;
#[path = "common/dialogs_painter_fixture.rs"]
mod painter;

use std::rc::Rc;
use std::sync::{Mutex, PoisonError};

use desktop::{drain, item, on_sta, show_on_owner};
use painter::{Shot, client_on_screen};
use pr_app::theme::{self, Theme};
use pr_core::abstractions::BatchReviewItem;
use pr_l10n::localizer::built_in_english_localizer;
use pr_platform_win::dialogs::native::dialog::NativeDialog;
use pr_platform_win::dialogs::native::list_dialog::{
    LIST_ID, ListDialog, ListDialogContent, column_stops, stop_pixels,
};
use pr_platform_win::dialogs::native::painter::look::Look;
use pr_platform_win::win32::structs::{Hwnd, Rect};
use pr_platform_win::win32::{control_constants as cc, dialog_native};

const WM_CHAR: u32 = 0x0102;
const WM_KEYDOWN: u32 = 0x0100;
const WM_HSCROLL: u32 = 0x0114;
const VK_UP: usize = 0x26;
const SB_RIGHT: usize = 7;
const LB_GETITEMRECT: u32 = 0x0198;
/// The system highlight of the default light Windows theme as `0xRRGGBB`: what the system list box painted.
const SYSTEM_HIGHLIGHT: u32 = 0x0000_78D7;

/// The theme is process-wide: one test at a time.
static THEME: Mutex<()> = Mutex::new(());

/// Restores `ClassicDark` when a test ends, also by a panic.
struct ThemeGuard;
impl Drop for ThemeGuard {
    fn drop(&mut self) {
        theme::set_active(Theme::ClassicDark);
    }
}

fn send(hwnd: Hwnd, message: u32, wparam: usize, lparam: isize) -> isize {
    // SAFETY: the messages used here carry integers, or a pointer to a RECT that outlives this synchronous call.
    unsafe { dialog_native::user32::send_message(hwnd, message, wparam, lparam) }
}

/// `COLORREF` of a palette key in `theme` as `0xRRGGBB`.
fn rgb(theme: Theme, key: &str) -> u32 {
    let c = Look::for_theme(theme).color(key);
    ((c & 0xFF) << 16) | (c & 0xFF00) | ((c >> 16) & 0xFF)
}

fn row_rect(list: Hwnd, index: usize) -> Rect {
    let mut rect = Rect::default();
    send(list, LB_GETITEMRECT, index, std::ptr::from_mut(&mut rect) as isize);
    rect
}

/// Pixels of the list's client area, addressed in client coordinates.
struct ListShot {
    shot: Shot,
    client: Rect,
}

impl ListShot {
    fn take(dialog: &NativeDialog) -> ListShot {
        let list = item(dialog, LIST_ID);
        let _ = dialog_native::user32::invalidate_rect(list, None, true);
        drain(dialog);
        ListShot {
            // The dialog, not `Shot::capture`: GetParent of a dialog is its owner.
            shot: Shot::capture_window(dialog.hwnd()),
            client: client_on_screen(list),
        }
    }

    fn at(&self, x: i32, y: i32) -> u32 {
        self.shot.at(self.client.left + x, self.client.top + y)
    }

    fn width(&self) -> i32 {
        self.client.right - self.client.left
    }

    /// Pixels of the middle line of `row` in `xs` that are not `background`.
    fn ink(&self, row: Rect, xs: std::ops::Range<i32>, background: u32) -> usize {
        let mut count = 0;
        for y in (row.top + 3)..(row.bottom - 3) {
            count += xs.clone().filter(|&x| self.at(x, y) != background).count();
        }
        count
    }
}

fn choice(lines: &[&str], selected: i32) -> Rc<ListDialog> {
    let lines: Vec<String> = lines.iter().map(|line| (*line).to_owned()).collect();
    Rc::new(ListDialog::new(ListDialogContent::for_choice(
        "t",
        "intro",
        &lines,
        selected,
        &built_in_english_localizer(),
    )))
}

#[test]
#[ignore = "native: needs desktop"]
fn the_selected_row_has_the_selection_look_of_every_theme() {
    let _lock = THEME.lock().unwrap_or_else(PoisonError::into_inner);
    for current in [Theme::ClassicDark, Theme::IosLight, Theme::IosDark] {
        on_sta(move || {
            let _restore = ThemeGuard;
            theme::set_active(current);
            let dialog = NativeDialog::new(choice(&["alpha", "bravo", "charlie"], 1));
            show_on_owner(&dialog, |d, _| {
                let list = item(d, LIST_ID);
                let shot = ListShot::take(d);
                let (selected, other) = (row_rect(list, 1), row_rect(list, 2));
                let (selection, input) = (rgb(current, "Dark.Selection"), rgb(current, "Dark.Input"));
                let far = shot.width() - 20;
                let middle = (selected.top + selected.bottom) / 2;

                assert_eq!(shot.at(far, middle), selection, "{current:?}: the selected row");
                assert_ne!(shot.at(far, middle), SYSTEM_HIGHLIGHT, "{current:?}");
                assert_eq!(
                    shot.at(far, (other.top + other.bottom) / 2),
                    input,
                    "{current:?}: another row"
                );
                // iOS: a pill inset from the row; classic: the whole row (2 px in: past the classic focus rectangle).
                let corner = if current == Theme::ClassicDark {
                    selection
                } else {
                    input
                };
                assert_eq!(shot.at(2, selected.top + 2), corner, "{current:?}: left of the pill");
                assert!(
                    shot.ink(selected, 4..60, selection) > 10,
                    "{current:?}: the selected row keeps its text"
                );
                d.close();
            })
            .unwrap();
        });
    }
}

#[test]
#[ignore = "native: needs desktop"]
fn type_ahead_arrows_and_row_texts_work_on_the_owner_drawn_list() {
    on_sta(|| {
        let dialog = NativeDialog::new(choice(&["alpha", "bravo", "charlie"], 0));
        show_on_owner(&dialog, |d, _| {
            let list = item(d, LIST_ID);
            send(list, WM_CHAR, usize::from(b'c'), 0);
            assert_eq!(send(list, cc::LB_GETCURSEL, 0, 0), 2);
            send(list, WM_KEYDOWN, VK_UP, 0);
            assert_eq!(send(list, cc::LB_GETCURSEL, 0, 0), 1);
            // LBS_HASSTRINGS: the list still holds the texts (what a screen reader reads).
            assert_eq!(
                pr_platform_win::dialogs::native::controls::basic::ListBoxControl::text_at(list, 1),
                "bravo"
            );
            let row = row_rect(list, 0);
            assert!(row.bottom - row.top >= d.line_height(), "the rows fit the font");
            d.close();
        })
        .unwrap();
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn a_long_selected_line_scrolls_to_its_end_with_the_selection() {
    let _lock = THEME.lock().unwrap_or_else(PoisonError::into_inner);
    for current in [Theme::ClassicDark, Theme::IosLight] {
        on_sta(move || {
            let _restore = ThemeGuard;
            theme::set_active(current);
            // Dots, then a wide tail: an ellipsis or a cut at the first view width would leave the tail out.
            let long = format!("start {}{}", ". ".repeat(200), "W".repeat(8));
            let dialog = NativeDialog::new(choice(&[&long, "b"], 0));
            show_on_owner(&dialog, |d, _| {
                let list = item(d, LIST_ID);
                let _ = ListShot::take(d);
                send(list, WM_HSCROLL, SB_RIGHT, 0);
                let shot = ListShot::take(d);
                let row = row_rect(list, 0);
                let selection = rgb(current, "Dark.Selection");
                let width = shot.width();

                assert!(
                    shot.ink(row, (width - 70)..(width - 14), selection) > 60,
                    "{current:?}: the tail of the line is visible at the right end"
                );
                assert_eq!(shot.at(width - 10, row.top + 3), selection, "{current:?}");
                assert_eq!(shot.at(10, row.top + 3), selection, "{current:?}");
                d.close();
            })
            .unwrap();
        });
    }
}

#[test]
#[ignore = "native: needs desktop"]
fn batch_review_rows_place_their_cells_on_the_column_stops() {
    let _lock = THEME.lock().unwrap_or_else(PoisonError::into_inner);
    on_sta(|| {
        let items = [BatchReviewItem {
            path: r"C:\photos\a-photo.jpg".into(),
            length: Some(123_456),
        }];
        struct Plain;
        impl pr_app::presenters::secondary::NumberFormatting for Plain {
            fn grouped_i64(&self, value: i64) -> String {
                value.to_string()
            }
            fn grouped_f64(&self, value: f64) -> String {
                format!("{value:.0}")
            }
            fn percent_one_decimal(&self, ratio: f64) -> String {
                format!("{ratio:.1}")
            }
        }
        let content = ListDialogContent::for_batch_review(&items, &built_in_english_localizer(), &Plain);
        let lines = content.lines.clone();
        let dialog = NativeDialog::new(Rc::new(ListDialog::new(content)));
        show_on_owner(&dialog, |d, _| {
            let list = item(d, LIST_ID);
            let shot = ListShot::take(d);
            let row = row_rect(list, 0);
            let stops = column_stops(&lines, &|units| d.dx(units), &|text| d.measure_text_width(text, 0));
            let second = d.dx(4) + stop_pixels(stops.units[0], d.dx(400));
            let background = shot.at(shot.width() - 3, row.top + 2);

            assert_eq!(
                shot.ink(row, (second - d.dx(6))..second, background),
                0,
                "the gap before the size column is empty"
            );
            assert!(
                shot.ink(row, second..(second + d.dx(12)), background) > 5,
                "the size column starts at its stop"
            );

            // The selected row keeps its columns on the selection fill.
            send(list, cc::LB_SETCURSEL, 0, 0);
            let shot = ListShot::take(d);
            let selection = rgb(Theme::ClassicDark, "Dark.Selection");
            assert_eq!(shot.at(shot.width() - 3, row.top + 2), selection);
            assert_eq!(shot.ink(row, (second - d.dx(6))..second, selection), 0);
            assert!(shot.ink(row, second..(second + d.dx(12)), selection) > 5);
            d.close();
        })
        .unwrap();
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn a_preselected_row_at_the_end_of_a_long_list_is_in_view_when_the_dialog_opens() {
    on_sta(|| {
        let lines: Vec<String> = (0..50).map(|i| format!("editor {i:02}")).collect();
        let lines: Vec<&str> = lines.iter().map(String::as_str).collect();
        for selected in [49, 25] {
            let dialog = NativeDialog::new(choice(&lines, selected));
            show_on_owner(&dialog, |d, _| {
                let list = item(d, LIST_ID);
                let client = client_on_screen(list);
                let row = row_rect(list, selected as usize);
                assert!(
                    row.top >= 0 && row.bottom <= client.bottom - client.top,
                    "row {selected} spans {}..{} of {}",
                    row.top,
                    row.bottom,
                    client.bottom - client.top
                );
                d.close();
            })
            .unwrap();
        }
    });
}
