//! Rust-only: the pure half of the form dialog (values, clamping, the state of a form) and the default of
//! `DialogService::show_form`.

use std::path::{Path, PathBuf};
use std::rc::Rc;

use pr_core::abstractions::{
    BatchReviewItem, DialogService, FormField, FormFieldKind, FormLogic, FormState, FormValue, FormValues,
    SkippedEntry, commit_number, complete_values, settle_form,
};

fn field(id: &'static str, kind: FormFieldKind) -> FormField {
    FormField {
        id,
        label: id.to_owned(),
        kind,
        tab_group: String::new(),
    }
}

fn number(min: i64, max: i64) -> FormFieldKind {
    FormFieldKind::Number {
        min,
        max,
        unit: "mm".to_owned(),
    }
}

/// A list whose items depend on a check box.
struct Depends;

impl FormLogic for Depends {
    fn fields(&self) -> Vec<FormField> {
        vec![
            field("small", FormFieldKind::Check),
            field(
                "paper",
                FormFieldKind::Choice {
                    items: vec!["A3".to_owned(), "A4".to_owned(), "A5".to_owned()],
                },
            ),
        ]
    }

    fn initial(&self) -> FormValues {
        FormValues::default().with("paper", FormValue::Choice(2))
    }

    fn state(&self, values: &FormValues) -> FormState {
        let small = values.check("small") == Some(true);
        FormState {
            items: if small {
                vec![("paper", vec!["A6".to_owned()])]
            } else {
                Vec::new()
            },
            error: (values.choice("paper") == Some(0)).then(|| "pick".to_owned()),
            ..FormState::default()
        }
    }

    fn accept_label(&self) -> String {
        "Print".to_owned()
    }
}

#[test]
fn every_kind_keeps_its_value_through_the_controls() {
    let cases = [
        (
            FormFieldKind::Choice {
                items: vec!["a".to_owned(), "b".to_owned()],
            },
            FormValue::Choice(1),
        ),
        (number(-5, 500), FormValue::Number(-3)),
        (FormFieldKind::Check, FormValue::Check(true)),
        (
            FormFieldKind::Text { max: 20 },
            FormValue::Text("Ảnh cưới & <1>".to_owned()),
        ),
        (
            FormFieldKind::Folder,
            FormValue::Text(format!(r"C:\{}", "rất dài\\".repeat(60))),
        ),
        (
            FormFieldKind::File {
                filter_name: "ICC".to_owned(),
                pattern: "*.icc".to_owned(),
            },
            FormValue::Text(r"C:\profiles\a.icc".to_owned()),
        ),
    ];
    for (kind, value) in cases {
        let field = field("x", kind);
        assert_eq!(field.normalize(Some(&value)), Some(value.clone()), "{field:?}");
        if matches!(value, FormValue::Number(_) | FormValue::Text(_)) {
            let shown = field.shown(Some(&value));
            if matches!(field.kind, FormFieldKind::Number { .. } | FormFieldKind::Text { .. }) {
                assert_eq!(field.from_box(&shown, None), Some(value.clone()), "{field:?}");
            } else {
                // A path line is never read back.
                assert_eq!(field.from_box("cut…", Some(&value)), Some(value.clone()), "{field:?}");
            }
        }
    }
    let note = field("n", FormFieldKind::Note);
    assert_eq!(note.normalize(Some(&FormValue::Check(true))), None);
}

#[test]
fn a_missing_or_foreign_value_becomes_the_empty_value_of_the_kind() {
    let fields = [
        field("list", FormFieldKind::Choice { items: Vec::new() }),
        field("count", number(2, 9)),
        field("on", FormFieldKind::Check),
        field("name", FormFieldKind::Text { max: 3 }),
        field("note", FormFieldKind::Note),
    ];
    let initial = FormValues::default()
        .with("on", FormValue::Number(1))
        .with("name", FormValue::Text("ab\u{1F600}".to_owned()));
    let values = complete_values(&fields, &initial);
    assert_eq!(values.choice("list"), Some(0));
    assert_eq!(values.number("count"), Some(2));
    assert_eq!(values.check("on"), Some(false));
    // The emoji is two UTF-16 units: it does not fit and is not split.
    assert_eq!(values.text("name"), Some("ab"));
    assert_eq!(values.get("note"), None);
}

#[test]
fn a_number_box_is_clamped_and_an_unreadable_one_keeps_the_number_before() {
    assert_eq!(commit_number(" 12 ", 5, 0, 100), 12);
    assert_eq!(commit_number("200", 5, 0, 100), 100);
    assert_eq!(commit_number("-3", 5, 0, 100), 0);
    assert_eq!(commit_number("99999999999999999999", 5, 0, 100), 100);
    assert_eq!(commit_number("-99999999999999999999", 5, 0, 100), 0);
    for unreadable in ["", "-", "1.5", "1 000", "abc"] {
        assert_eq!(commit_number(unreadable, 5, 0, 100), 5, "{unreadable:?}");
        assert_eq!(commit_number(unreadable, 500, 0, 100), 100, "{unreadable:?}");
    }
}

#[test]
fn a_choice_past_the_new_items_moves_to_the_first_and_the_state_is_asked_again() {
    let fields = Depends.fields();
    let mut values = complete_values(&fields, &Depends.initial());
    let state = settle_form(&Depends, &fields, &mut values);
    assert_eq!(values.choice("paper"), Some(2));
    assert_eq!(state.error, None);

    values.set("small", FormValue::Check(true));
    let state = settle_form(&Depends, &fields, &mut values);
    assert_eq!(values.choice("paper"), Some(0));
    assert_eq!(state.items_of(&fields[1]), ["A6".to_owned()]);
    assert_eq!(state.error.as_deref(), Some("pick"));
}

/// Only what `DialogService` requires.
struct Bare;

impl DialogService for Bare {
    fn show_confirmation(&self, _: &str, _: &str) -> bool {
        false
    }
    fn show_message(&self, _: &str, _: &str) {}
    fn show_error(&self, _: &str, _: &str) {}
    fn pick_folder(&self, _: Option<&Path>) -> Option<PathBuf> {
        None
    }
    fn show_batch_review(&self, _: &[BatchReviewItem]) -> bool {
        false
    }
    fn show_recovery(&self) {}
    fn show_diagnostics(&self) {}
    fn show_settings(&self) -> bool {
        false
    }
    fn show_benchmark(&self, _: Option<&Path>) {}
    fn show_skipped_files(&self, _: &[SkippedEntry]) {}
}

#[test]
fn a_dialog_service_without_the_form_answers_none() {
    assert_eq!(Bare.show_form("title", Rc::new(Depends)), None);
}
