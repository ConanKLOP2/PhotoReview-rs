use pr_platform_win::dialogs::native::list_dialog::{CANCEL_ID, CONFIRM_ID, HEADING_ID, INTRO_ID, LIST_ID};

// C#: ListDialog.HeadingId / IntroId / ListId / ConfirmId / CancelId
#[test]
fn list_dialog_control_ids_are_stable_and_non_colliding() {
    assert_eq!(HEADING_ID, 300);
    assert_eq!(INTRO_ID, 301);
    assert_eq!(LIST_ID, 302);
    assert_eq!(CONFIRM_ID, 1);
    assert_eq!(CANCEL_ID, 2);
    assert_ne!(HEADING_ID, CONFIRM_ID);
    assert_ne!(INTRO_ID, CANCEL_ID);
    assert_ne!(LIST_ID, CONFIRM_ID);
}

// Rust-only (PARITY D-ui-batch-review-columns).
mod columns {
    use super::LIST_ID;
    use pr_app::presenters::secondary::NumberFormatting;
    use pr_core::abstractions::{BatchReviewItem, SkippedEntry, SkippedKind};
    use pr_l10n::localizer::built_in_english_localizer;
    use pr_platform_win::dialogs::native::controls::basic::line_text_color;
    use pr_platform_win::dialogs::native::list_dialog::{
        ColumnStops, LBS_USETABSTOPS, ListDialog, ListDialogContent, column_stops,
    };
    use pr_platform_win::win32::control_constants::{LBS_HASSTRINGS, LBS_OWNERDRAWFIXED};

    struct Plain;
    impl NumberFormatting for Plain {
        fn grouped_i64(&self, value: i64) -> String {
            value.to_string()
        }
        fn grouped_f64(&self, value: f64) -> String {
            value.to_string()
        }
        fn percent_one_decimal(&self, ratio: f64) -> String {
            ratio.to_string()
        }
    }

    fn list_style(content: &ListDialogContent) -> u32 {
        ListDialog::build_items(content)
            .iter()
            .find(|item| item.id == LIST_ID)
            .map(|item| item.style)
            .expect("a list")
    }

    #[test]
    fn only_batch_review_has_tab_separated_lines_and_tab_stops() {
        let localizer = built_in_english_localizer();
        let items = [
            BatchReviewItem {
                path: r"C:\a\one    two.jpg".into(),
                length: Some(5),
            },
            BatchReviewItem {
                path: r"C:\a\gone.jpg".into(),
                length: None,
            },
        ];
        let batch = ListDialogContent::for_batch_review(&items, &localizer, &Plain);
        for line in &batch.lines {
            assert_eq!(line.matches('\t').count(), 2, "{line:?}");
        }
        assert!(batch.lines[0].starts_with("one    two.jpg\t"), "{:?}", batch.lines[0]);
        assert!(batch.tabbed_columns);
        assert_ne!(list_style(&batch) & LBS_USETABSTOPS, 0);

        let skipped = ListDialogContent::for_skipped_files(
            &[SkippedEntry {
                path: r"C:\a\x.jpg".into(),
                kind: SkippedKind::FileUnreadable,
                reason: "a	b".to_owned(),
            }],
            &localizer,
        );
        assert_eq!(list_style(&skipped) & LBS_USETABSTOPS, 0);
        let choice = ListDialogContent::for_choice("t", "i", &["a\tb".to_owned()], 0, &localizer);
        assert_eq!(
            list_style(&choice) & LBS_USETABSTOPS,
            0,
            "a tab in the text changes nothing"
        );
    }

    // new (PARITY D-ui-list-dialog-selection): the rows are drawn by the app and keep their strings.
    #[test]
    fn every_list_dialog_list_is_owner_drawn_with_strings() {
        let choice = ListDialogContent::for_choice("t", "i", &["a".to_owned()], 0, &built_in_english_localizer());
        let style = list_style(&choice);
        assert_ne!(style & LBS_OWNERDRAWFIXED, 0);
        assert_ne!(style & LBS_HASSTRINGS, 0);
        let dialog = ListDialog::new(choice);
        assert_eq!(dialog.row_cells(0), Some(vec![(0, "a".to_owned())]));
        assert_eq!(dialog.row_cells(1), None);
        assert_eq!(dialog.row_cells(-1), None);
    }

    // new (PARITY D-ui-list-dialog-selection): high contrast keeps the system's selected-text colour.
    #[test]
    fn a_selected_row_in_high_contrast_has_the_highlight_text_colour() {
        let sys = |index: i32| index as u32 * 10;
        assert_eq!(line_text_color(true, true, &sys, 7), 140);
        assert_eq!(line_text_color(false, true, &sys, 7), 7);
        assert_eq!(line_text_color(true, false, &sys, 7), 7);
    }

    #[test]
    fn column_stops_follow_the_widest_text_of_each_column() {
        // dx(u) = u * 2, 10 px per character: the stops are px / 2 units.
        let dx = |units: i32| units * 2;
        let measure = |text: &str| text.chars().count() as i32 * 10;
        let lines = ["ab\tc\tdefg".to_owned(), "abcd\tcde\td".to_owned()];
        assert_eq!(
            column_stops(&lines, &dx, &measure),
            ColumnStops {
                units: [28, 51],
                extent: 102 + 40 + 16,
            }
        );
    }
}
