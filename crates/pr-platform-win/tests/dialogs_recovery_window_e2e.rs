//! Native RecoveryDialog view checks; the other C# native scenarios remain tracked in PARITY.
#[path = "common/dialogs_dialog_fixture.rs"]
mod desktop;
#[path = "common/dialogs_recovery_fixture.rs"]
mod fixture;
#[path = "common/dialogs_painter_fixture.rs"]
mod painter;
use pr_app::presenters::recovery_window::RecoveryChecker;
use pr_core::file_actions::journal::DismissOutcome;
use pr_core::file_actions::journal_line::JournalEntry;
use pr_core::file_actions::recovery_check::{
    RecoveryCheckResult, RecoveryPathCheck, RecoveryPathStatus, RecoveryVerdict,
};
use pr_platform_win::dialogs::native::controls::basic::ComboBoxControl;
use pr_platform_win::dialogs::native::controls::basic::ListBoxControl;
use pr_platform_win::dialogs::recovery::{RecoveryDialog, RecoveryDialogSeams, layout::*};
use std::sync::Arc;

struct CheckedRows;
impl RecoveryChecker for CheckedRows {
    fn check(&self, entry: &JournalEntry) -> Result<RecoveryCheckResult, String> {
        Ok(RecoveryCheckResult {
            entry: entry.clone(),
            source: RecoveryPathCheck::new(
                entry.source.clone(),
                RecoveryPathStatus::Exists,
                Some(entry.size),
                None,
                true,
            ),
            destination: None,
            group_members: None,
            verdict: if entry.id == "e1" {
                RecoveryVerdict::AlreadyDone
            } else {
                RecoveryVerdict::CanRetry
            },
            sidecars_held: false,
        })
    }
}

// C#: RecoveryDialogTests.Filter_KeepsTheSelection_OfRowsThatStayVisible
#[test]
#[ignore = "native: needs desktop"]
fn filter_carries_selection_by_identity_when_visible_positions_differ_from_presenter_indices() {
    desktop::on_sta(|| {
        let _styles = desktop::activate_visual_styles();
        let owner = desktop::create_owner();
        let runner = Arc::new(fixture::QueuedRunner::default());
        let mut options = fixture::options();
        options.checker = Arc::new(CheckedRows);
        let mut services = fixture::services();
        services.runner = runner.clone();
        let d = RecoveryDialog::new(
            vec![fixture::entry("e1"), fixture::entry("e2"), fixture::entry("e3")],
            options,
            services,
            RecoveryDialogSeams {
                messages: Some(fixture::FakeMessages::yes()),
                auto_check: false,
                ..Default::default()
            },
            None,
        );
        d.show_modeless(owner, None, None).unwrap();
        d.start_checks();
        runner.run_all();
        d.pump_completions();
        ComboBoxControl::select(d.native().item(FILTER_ID), 1);
        desktop::command(d.native(), FILTER_ID, 1);
        assert_eq!(d.visible_rows(), vec![1, 2]);
        d.select_rows(&[0]);
        assert_eq!(d.selected_rows(), vec![1]);
        ComboBoxControl::select(d.native().item(FILTER_ID), 0);
        desktop::command(d.native(), FILTER_ID, 1);
        assert_eq!(d.selected_rows(), vec![1]);
        ComboBoxControl::select(d.native().item(FILTER_ID), 1);
        desktop::command(d.native(), FILTER_ID, 1);
        assert_eq!(d.selected_rows(), vec![1]);
        d.close();
        desktop::destroy_owner(owner);
    });
}

// C#: RecoveryDialogTests.Opens_WithTheRowsBeforeTheChecks_AsCheckingNeutralBadges
#[test]
#[ignore = "native: needs desktop"]
fn opens_with_rows_and_summary_before_checks() {
    desktop::on_sta(|| {
        let _styles = desktop::activate_visual_styles();
        let owner = desktop::create_owner();
        let dialog = RecoveryDialog::new(
            vec![fixture::entry("e1"), fixture::entry("e2"), fixture::entry("e3")],
            fixture::options(),
            fixture::services(),
            RecoveryDialogSeams {
                messages: Some(fixture::FakeMessages::yes()),
                auto_check: false,
                ..Default::default()
            },
            None,
        );
        dialog.show_modeless(owner, None, None).unwrap();
        assert_eq!(ListBoxControl::count(dialog.native().item(LIST_ID)), 3);
        assert_eq!(dialog.visible_rows(), vec![0, 1, 2]);
        let summary = dialog.with_presenter(|p| p.summary_text(&pr_l10n::localizer::built_in_english_localizer()));
        assert_eq!(dialog.native().get_item_text(SUMMARY_ID), summary);
        assert!(!dialog.row_view(0).text.is_empty());
        assert!(!dialog.row_view(0).badge.unwrap().is_empty());
        assert!(desktop::is_visible(dialog.native(), DETAILS_EMPTY_ID));
        dialog.close();
        desktop::destroy_owner(owner);
    });
}

// C#: RecoveryDialogTests.EmptyJournal_ShowsTheEmptySummary_AndNoRows
#[test]
#[ignore = "native: needs desktop"]
fn empty_journal_shows_its_summary_and_no_rows() {
    desktop::on_sta(|| {
        let _styles = desktop::activate_visual_styles();
        let owner = desktop::create_owner();
        let dialog = RecoveryDialog::new(
            Vec::new(),
            fixture::options(),
            fixture::services(),
            RecoveryDialogSeams {
                messages: Some(fixture::FakeMessages::yes()),
                auto_check: false,
                ..Default::default()
            },
            None,
        );
        dialog.show_modeless(owner, None, None).unwrap();
        assert_eq!(ListBoxControl::count(dialog.native().item(LIST_ID)), 0);
        assert!(!dialog.native().get_item_text(SUMMARY_ID).is_empty());
        assert!(!dialog.is_enabled(RETRY_ID));
        assert!(!dialog.is_enabled(CLEAR_ALL_ID));
        dialog.close();
        desktop::destroy_owner(owner);
    });
}

// C#: RecoveryDialogTests.ClearSelected_RemovesRowsWithoutSelectingNeighbours
#[test]
#[ignore = "native: needs desktop"]
fn removing_selected_entry_does_not_select_its_neighbour_and_refreshes_buttons() {
    desktop::on_sta(|| {
        let _styles = desktop::activate_visual_styles();
        let owner = desktop::create_owner();
        let mut options = fixture::options();
        options.dismiss = Some(Box::new(|entries| {
            Ok(DismissOutcome {
                dismissed: entries.to_vec(),
                skipped: vec![],
            })
        }));
        let dialog = RecoveryDialog::new(
            vec![fixture::entry("e1"), fixture::entry("e2"), fixture::entry("e3")],
            options,
            fixture::services(),
            RecoveryDialogSeams {
                messages: Some(fixture::FakeMessages::yes()),
                auto_check: false,
                ..Default::default()
            },
            None,
        );
        dialog.show_modeless(owner, None, None).unwrap();
        dialog.select_rows(&[1]);
        assert!(dialog.is_enabled(CLEAR_SELECTED_ID));
        desktop::command(dialog.native(), CLEAR_SELECTED_ID, 0);
        assert_eq!(
            dialog.with_presenter(|p| p.rows().iter().map(|r| r.entry().id.clone()).collect::<Vec<_>>()),
            vec!["e1", "e3"]
        );
        assert_eq!(ListBoxControl::count(dialog.native().item(LIST_ID)), 2);
        assert!(dialog.selected_rows().is_empty());
        assert!(!dialog.is_enabled(CLEAR_SELECTED_ID));
        assert!(desktop::is_visible(dialog.native(), DETAILS_EMPTY_ID));
        dialog.close();
        desktop::destroy_owner(owner);
    });
}

// Rust-only (PARITY X-dialogs-scrollbar-theme): the details box shows its scroll bar only when the text overflows (the C# box always shows it, disabled).
#[test]
#[ignore = "native: needs desktop"]
fn the_details_box_shows_its_scroll_bar_only_while_the_text_overflows() {
    use pr_platform_win::dialogs::native::dialog::draw::WM_THEME_CHANGED;
    use pr_platform_win::win32::{api::user32, dialog_native};

    desktop::on_sta(|| {
        let _styles = desktop::activate_visual_styles();
        let dialog = RecoveryDialog::new(
            vec![fixture::entry("e1")],
            fixture::options(),
            fixture::services(),
            RecoveryDialogSeams {
                messages: Some(fixture::FakeMessages::yes()),
                auto_check: false,
                ..Default::default()
            },
            None,
        );
        // No owner: the pixel capture prints the top-level window, which must be the dialog itself.
        dialog.show_modeless(0, None, None).unwrap();
        dialog.select_rows(&[0]);
        let native = dialog.native();
        let edit = native.item(DETAILS_ID);
        let has_bar = || user32::get_window_long_ptr(edit, -16) as u32 & 0x0020_0000 != 0;
        let lay_out = |text: &str| {
            native.set_item_text(DETAILS_ID, text);
            native.run_layout();
        };

        lay_out("one line");
        assert!(!has_bar(), "a short text needs no scroll bar");
        // The theme is re-applied while the bar is hidden.
        // SAFETY: the message carries no pointer; the window is live during the synchronous call.
        unsafe { dialog_native::user32::send_message(native.hwnd(), WM_THEME_CHANGED, 0, 0) };

        lay_out(&"line\r\n".repeat(300));
        assert!(has_bar(), "300 lines overflow");
        // SAFETY: no arguments.
        if unsafe { windows::Win32::UI::Controls::IsAppThemed() }.as_bool() {
            // The bar that was hidden during the theme change comes back with the dark theme.
            painter::drain(native.hwnd());
            let shot = painter::Shot::capture(native.hwnd());
            let client = painter::client_on_screen(edit);
            let track = shot.at(client.right + 4, client.top + (client.bottom - client.top) * 3 / 4);
            assert!(painter::luminance(track) <= 0.12, "track #{track:06X}");
        }
        lay_out("one line");
        assert!(!has_bar(), "hidden again");

        // The same text on a tall and on a short window.
        let frame = desktop::window_rect(native.hwnd());
        let resize = |height: i32| {
            user32::set_window_pos(native.hwnd(), 0, 0, 0, desktop::width(frame), height, 0x0016).unwrap();
        };
        let line = native.line_height();
        let lines = desktop::height(desktop::window_rect(edit)) / line + 4;
        lay_out(&"line\r\n".repeat(lines as usize));
        assert!(has_bar(), "{lines} lines overflow the preferred size");
        resize(desktop::height(frame) + 8 * line);
        assert!(!has_bar(), "a taller window fits them");
        resize(desktop::height(frame));
        assert!(has_bar(), "and the old height overflows again");

        dialog.close();
    });
}

// Rust-only (PARITY D-ui-recovery-path-box; C# measures the path with plain word wrap, which cannot break a path, and gives the box one line).
#[test]
#[ignore = "native: needs desktop"]
fn a_long_path_is_shown_whole_in_its_box() {
    use pr_platform_win::win32::{api::user32, dialog_native};

    desktop::on_sta(|| {
        let _styles = desktop::activate_visual_styles();
        let mut entry = fixture::entry("e1");
        entry.source = r"C:\Users\Photographer\Pictures\Wedding_2026_Session_0_Final_Selects_Retouched\IMG_0042_edit_final_v3_export_for_print_and_web.JPG".to_owned();
        entry.destination = Some(entry.source.replace("Pictures", "Archive"));
        let dialog = RecoveryDialog::new(
            vec![entry.clone()],
            fixture::options(),
            fixture::services(),
            RecoveryDialogSeams {
                messages: Some(fixture::FakeMessages::yes()),
                auto_check: false,
                ..Default::default()
            },
            None,
        );
        dialog.show_modeless(0, None, None).unwrap();
        dialog.select_rows(&[0]);
        let native = dialog.native();
        for (id, path) in [
            (SOURCE_PATH_ID, entry.source.clone()),
            (DESTINATION_PATH_ID, entry.destination.unwrap()),
        ] {
            let edit = native.item(id);
            assert_eq!(desktop::text_of(edit), path);
            let last = path.encode_utf16().count() - 1;
            // SAFETY: EM_POSFROMCHAR takes a scalar character index and returns the packed client position.
            let position = unsafe { dialog_native::user32::send_message(edit, 0x00d6, last, 0) };
            let y = i32::from((position as u32 >> 16) as u16 as i16);
            let client = user32::get_client_rect(edit).unwrap();
            assert!(
                y >= 0 && y + native.line_height() <= client.bottom,
                "control {id}: the last character is at y {y}, line {} in a box {} high",
                native.line_height(),
                client.bottom
            );
        }
        dialog.close();
    });
}

// Rust-only (PARITY D-ui-recovery-path-box): at the minimum window both two-line paths are whole (a cut second line turned "IMG_0005" into "IMG 0005"), and a
// path past the limit gets a scroll bar that reaches its file name.
#[test]
#[ignore = "native: needs desktop"]
fn at_the_minimum_window_two_line_paths_are_whole_and_a_longer_path_scrolls() {
    use pr_platform_win::win32::{api::user32, dialog_native};
    use windows::Win32::UI::WindowsAndMessaging::MINMAXINFO;

    let long = format!(
        r"C:\Users\Photographer\Pictures{}\IMG_0042_edit_final_v3_export_for_print_and_web.JPG",
        r"\Wedding_2026_Session_0_Final_Selects_Retouched".repeat(10)
    );
    for (source, overflows) in [(r"C:\Photos\Trip\IMG_0005.JPG".to_owned(), false), (long, true)] {
        desktop::on_sta(move || {
            let _styles = desktop::activate_visual_styles();
            let mut entry = fixture::entry("e1");
            entry.source = source.clone();
            entry.destination = Some(r"D:\Selects\Trip\IMG_0005.JPG".to_owned());
            entry.error = Some("Access to the path is denied.".to_owned());
            let dialog = RecoveryDialog::new(
                vec![entry.clone()],
                fixture::options(),
                fixture::services(),
                RecoveryDialogSeams {
                    messages: Some(fixture::FakeMessages::yes()),
                    auto_check: false,
                    ..Default::default()
                },
                None,
            );
            dialog.show_modeless(0, None, None).unwrap();
            dialog.select_rows(&[0]);
            let native = dialog.native();
            let mut info = MINMAXINFO::default();
            // SAFETY: WM_GETMINMAXINFO fills the live MINMAXINFO during this synchronous send.
            unsafe {
                dialog_native::user32::send_message(native.hwnd(), 0x0024, 0, std::ptr::from_mut(&mut info) as isize)
            };
            let min = info.ptMinTrackSize;
            user32::set_window_pos(native.hwnd(), 0, 0, 0, min.x, min.y, 0x0016).unwrap();
            for (id, path) in [
                (SOURCE_PATH_ID, source.clone()),
                (DESTINATION_PATH_ID, entry.destination.unwrap()),
            ] {
                let edit = native.item(id);
                let last = path.encode_utf16().count() - 1;
                let last_y = || {
                    // SAFETY: EM_POSFROMCHAR takes a scalar character index and returns the packed client position.
                    let position = unsafe { dialog_native::user32::send_message(edit, 0x00d6, last, 0) };
                    i32::from((position as u32 >> 16) as u16 as i16)
                };
                let has_bar = user32::get_window_long_ptr(edit, -16) as u32 & 0x0020_0000 != 0;
                let expected_bar = overflows && id == SOURCE_PATH_ID;
                assert_eq!(has_bar, expected_bar, "control {id}");
                if expected_bar {
                    // SAFETY: WM_VSCROLL with SB_BOTTOM carries integers only.
                    unsafe { dialog_native::user32::send_message(edit, 0x0115, 7, 0) };
                }
                let client = user32::get_client_rect(edit).unwrap();
                assert!(
                    last_y() >= 0 && last_y() + native.line_height() <= client.bottom,
                    "control {id}: the last line is at y {}, line {} in a box {} high",
                    last_y(),
                    native.line_height(),
                    client.bottom
                );
            }
            dialog.close();
        });
    }
}
