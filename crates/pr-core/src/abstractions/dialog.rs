//! Port of `IDialogService.cs`. Implemented by `pr-app`; core code only asks through this seam.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use super::SkippedEntry;
use crate::edit::export_settings::{ExportDialogRequest, ExportDialogResult};
use crate::settings::external_editors::ExternalEditor;

/// Validation callback for a rename prompt; `is_commit` permits one disk probe.
pub type RenameValidateFn = Arc<dyn Fn(&str, bool) -> Option<String>>;

/// Rename prompt data: shown stem, fixed extension, and a cheap validation callback.
pub struct RenamePromptRequest {
    pub initial_name: String,
    pub extension: String,
    /// Returns localized refusal text, or None when valid; `is_commit` permits one disk probe.
    pub validate: RenameValidateFn,
}

impl std::fmt::Debug for RenamePromptRequest {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RenamePromptRequest")
            .field("initial_name", &self.initial_name)
            .field("extension", &self.extension)
            .finish_non_exhaustive()
    }
}

/// One line of the batch-review dialog: the file and its size in bytes when known (`None` = unknown or gone).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchReviewItem {
    pub path: PathBuf,
    pub length: Option<u64>,
}

/// Which part of the Settings dialog to open on (C# `SettingsTarget`, d92d6aae).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SettingsTarget {
    /// The last page shown (default behaviour).
    #[default]
    Default,
    /// The Files page with the External Editor path field focused.
    ExternalEditor,
}

/// Rust-only: what one row of a form dialog is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormFieldKind {
    /// A drop-down list; the value is the index of the chosen item.
    Choice { items: Vec<String> },
    /// A whole number between `min` and `max`; `unit` is shown after the box and may be empty.
    Number { min: i64, max: i64, unit: String },
    /// A check box captioned with the label of the field.
    Check,
    /// One line of at most `max` UTF-16 units.
    Text { max: usize },
    /// A folder chosen with the folder picker; the value is its path, `""` when none.
    Folder,
    /// An existing file chosen with the file picker; `pattern` is `*.ext`, several separated by `;`.
    File { filter_name: String, pattern: String },
    /// Read-only wrapped text: the label, unless [`FormState::notes`] replaces it. It has no value.
    Note,
}

/// Rust-only: one row of a form dialog.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FormField {
    /// The key of the value in [`FormValues`]; unique within one form.
    pub id: &'static str,
    pub label: String,
    pub kind: FormFieldKind,
    /// The heading of the group the field belongs to; `""` = none. A heading is shown where it changes.
    pub tab_group: String,
}

/// Rust-only: the value of one field.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FormValue {
    Choice(usize),
    Number(i64),
    Check(bool),
    /// The text of `Text`, `Folder` and `File` fields.
    Text(String),
}

/// Rust-only: the values of a form by field id.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormValues(BTreeMap<&'static str, FormValue>);

impl FormValues {
    pub fn set(&mut self, id: &'static str, value: FormValue) {
        self.0.insert(id, value);
    }

    /// [`set`](Self::set) for building [`FormLogic::initial`].
    #[must_use]
    pub fn with(mut self, id: &'static str, value: FormValue) -> Self {
        self.set(id, value);
        self
    }

    pub fn get(&self, id: &str) -> Option<&FormValue> {
        self.0.get(id)
    }

    pub fn choice(&self, id: &str) -> Option<usize> {
        match self.get(id) {
            Some(FormValue::Choice(index)) => Some(*index),
            _ => None,
        }
    }

    pub fn number(&self, id: &str) -> Option<i64> {
        match self.get(id) {
            Some(FormValue::Number(number)) => Some(*number),
            _ => None,
        }
    }

    pub fn check(&self, id: &str) -> Option<bool> {
        match self.get(id) {
            Some(FormValue::Check(on)) => Some(*on),
            _ => None,
        }
    }

    pub fn text(&self, id: &str) -> Option<&str> {
        match self.get(id) {
            Some(FormValue::Text(text)) => Some(text),
            _ => None,
        }
    }
}

/// Rust-only: what the values of a form mean for its controls.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FormState {
    /// The ids of the fields that cannot be used now.
    pub disabled: Vec<&'static str>,
    /// New texts of `Note` fields.
    pub notes: Vec<(&'static str, String)>,
    /// New items of `Choice` fields whose list depends on other fields.
    pub items: Vec<(&'static str, Vec<String>)>,
    /// Why the form cannot be accepted; OK is disabled while it is set.
    pub error: Option<String>,
}

impl FormState {
    pub fn is_enabled(&self, id: &str) -> bool {
        !self.disabled.contains(&id)
    }

    /// The text a `Note` field shows now.
    pub fn note_of<'a>(&'a self, field: &'a FormField) -> &'a str {
        self.notes
            .iter()
            .find(|(id, _)| *id == field.id)
            .map_or(&field.label, |(_, text)| text)
    }

    /// The items a `Choice` field offers now; empty for every other kind.
    pub fn items_of<'a>(&'a self, field: &'a FormField) -> &'a [String] {
        let FormFieldKind::Choice { items } = &field.kind else {
            return &[];
        };
        self.items
            .iter()
            .find(|(id, _)| *id == field.id)
            .map_or(items, |(_, replaced)| replaced)
    }
}

/// Rust-only: the rules of one option dialog. It is pure: [`state`](Self::state) runs on the UI thread on every
/// change, so whatever must be read from disk is read before the form opens.
pub trait FormLogic {
    fn fields(&self) -> Vec<FormField>;
    /// The values the form opens with; a field left out gets the empty value of its kind.
    fn initial(&self) -> FormValues;
    fn state(&self, values: &FormValues) -> FormState;
    /// The caption of the OK button.
    fn accept_label(&self) -> String;
}

/// `number` brought into the range of a field; a reversed range answers `max` instead of panicking.
fn in_range(number: i64, min: i64, max: i64) -> i64 {
    number.max(min).min(max)
}

/// The number a box holds: clamped when it is a whole number (one too long for `i64` goes to the end of its sign),
/// else `previous`.
pub fn commit_number(text: &str, previous: i64, min: i64, max: i64) -> i64 {
    let text = text.trim();
    let digits = text.strip_prefix(['-', '+']).unwrap_or(text);
    if digits.is_empty() || !digits.bytes().all(|byte| byte.is_ascii_digit()) {
        return in_range(previous, min, max);
    }
    let number = text
        .parse()
        .unwrap_or(if text.starts_with('-') { i64::MIN } else { i64::MAX });
    in_range(number, min, max)
}

/// The longest start of `text` that is at most `max` UTF-16 units and splits no character.
fn cut_to_units(text: &str, max: usize) -> String {
    let mut units = 0_usize;
    text.chars()
        .take_while(|c| {
            units = units.saturating_add(c.len_utf16());
            units <= max
        })
        .collect()
}

impl FormField {
    /// `value` as a value this field can hold: clamped or cut; the empty value of the kind when it is absent or of
    /// another kind. `None` for a `Note`.
    pub fn normalize(&self, value: Option<&FormValue>) -> Option<FormValue> {
        Some(match (&self.kind, value) {
            (FormFieldKind::Choice { .. }, Some(FormValue::Choice(index))) => FormValue::Choice(*index),
            (FormFieldKind::Choice { .. }, _) => FormValue::Choice(0),
            (FormFieldKind::Number { min, max, .. }, Some(FormValue::Number(number))) => {
                FormValue::Number(in_range(*number, *min, *max))
            }
            (FormFieldKind::Number { min, max, .. }, _) => FormValue::Number(in_range(*min, *min, *max)),
            (FormFieldKind::Check, Some(FormValue::Check(on))) => FormValue::Check(*on),
            (FormFieldKind::Check, _) => FormValue::Check(false),
            (FormFieldKind::Text { max }, Some(FormValue::Text(text))) => FormValue::Text(cut_to_units(text, *max)),
            (FormFieldKind::Folder | FormFieldKind::File { .. }, Some(FormValue::Text(text))) => {
                FormValue::Text(text.clone())
            }
            (FormFieldKind::Text { .. } | FormFieldKind::Folder | FormFieldKind::File { .. }, _) => {
                FormValue::Text(String::new())
            }
            (FormFieldKind::Note, _) => return None,
        })
    }

    /// The text a box or a path line shows for `value`; `""` for the other kinds.
    pub fn shown(&self, value: Option<&FormValue>) -> String {
        match self.normalize(value) {
            Some(FormValue::Number(number)) => number.to_string(),
            Some(FormValue::Text(text)) => text,
            _ => String::new(),
        }
    }

    /// The value of a `Number` or `Text` field whose box holds `text`; other kinds keep `previous`.
    pub fn from_box(&self, text: &str, previous: Option<&FormValue>) -> Option<FormValue> {
        match self.kind {
            FormFieldKind::Number { min, max, .. } => {
                let before = match previous {
                    Some(FormValue::Number(number)) => *number,
                    _ => min,
                };
                Some(FormValue::Number(commit_number(text, before, min, max)))
            }
            FormFieldKind::Text { max } => Some(FormValue::Text(cut_to_units(text, max))),
            _ => self.normalize(previous),
        }
    }
}

/// One valid value for every field of `fields` that has one.
pub fn complete_values(fields: &[FormField], initial: &FormValues) -> FormValues {
    let mut values = FormValues::default();
    for field in fields {
        if let Some(value) = field.normalize(initial.get(field.id)) {
            values.set(field.id, value);
        }
    }
    values
}

/// The state of `values`. A choice that points past its current items moves to the first one, and the state is
/// asked again (at most once per field).
pub fn settle_form(logic: &dyn FormLogic, fields: &[FormField], values: &mut FormValues) -> FormState {
    let mut state = logic.state(values);
    for _ in fields {
        let mut moved = false;
        for field in fields {
            let past = values
                .choice(field.id)
                .is_some_and(|index| index != 0 && index >= state.items_of(field).len());
            if past {
                values.set(field.id, FormValue::Choice(0));
                moved = true;
            }
        }
        if !moved {
            break;
        }
        state = logic.state(values);
    }
    state
}

/// Confirmation prompts and secondary windows.
pub trait DialogService {
    /// C# `PromptRename`: None means cancel or unsupported port (the WPF fallback).
    fn prompt_rename(&self, request: &RenamePromptRequest) -> Option<String> {
        let _ = request;
        None
    }
    /// Rust-only (L8): one line of text, trimmed and not blank. `None`: cancelled or unsupported.
    fn prompt_text(&self, title: &str, label: &str, initial: &str) -> Option<String> {
        let _ = (title, label, initial);
        None
    }
    /// Rust-only: as [`prompt_text`](Self::prompt_text), but OK with a blank box answers `Some("")`.
    fn prompt_text_allow_empty(&self, title: &str, label: &str, initial: &str) -> Option<String> {
        let _ = (title, label, initial);
        None
    }
    /// Rust-only (E6): the options of an export. `None`: cancelled with no preset saved or deleted, or unsupported.
    fn show_export_options(&self, request: &ExportDialogRequest) -> Option<ExportDialogResult> {
        let _ = request;
        None
    }
    /// Rust-only: a modal option dialog built from `logic`. `None`: cancelled or unsupported.
    fn show_form(&self, title: &str, logic: Rc<dyn FormLogic>) -> Option<FormValues> {
        let _ = (title, logic);
        None
    }
    /// Yes/No or OK/Cancel question; `true` = confirmed.
    fn show_confirmation(&self, title: &str, message: &str) -> bool;
    fn show_message(&self, title: &str, message: &str);
    fn show_error(&self, title: &str, message: &str);
    fn pick_folder(&self, initial_folder: Option<&Path>) -> Option<PathBuf>;
    /// Rust-only: one existing file of `extension` (without the dot). `None`: cancelled or unsupported.
    fn pick_file(&self, title: &str, extension: &str) -> Option<PathBuf> {
        let _ = (title, extension);
        None
    }
    /// sizes the caller already knows, so the dialog never stats files on the UI thread. (C# also has a
    /// path-only overload that forwards here with unknown sizes.)
    fn show_batch_review(&self, items: &[BatchReviewItem]) -> bool;
    fn show_recovery(&self);
    fn show_diagnostics(&self);
    /// `true` when the user saved changes.
    fn show_settings(&self) -> bool;
    /// Same dialog opened on the page/field for `target` (C# d92d6aae). Default ignores the target.
    fn show_settings_at(&self, target: SettingsTarget) -> bool {
        let _ = target;
        self.show_settings()
    }
    fn show_benchmark(&self, folder: Option<&Path>);
    /// Files skipped while loading a folder.
    fn show_skipped_files(&self, entries: &[SkippedEntry]);

    /// C# `PromptAddExternalEditor(string? initialFolder = null)` ("Add more editors..."): asks for an editor program (file picker) and the menu
    /// name; `None` when cancelled. Default (C# default interface method, the frozen WPF shell): `None`. The returned editor has the picked `path` and the
    /// typed `name` (`id` and `arguments` are the `ExternalEditor::new()` values; the caller assigns a fresh id).
    fn prompt_add_external_editor(&self, _initial_folder: Option<&Path>) -> Option<ExternalEditor> {
        None
    }

    /// C# `PromptDefaultExternalEditor(editors, currentId)` ("Set default editor..."): a choice list; the chosen editor's id, `None` when cancelled.
    /// Default: `None`.
    fn prompt_default_external_editor(&self, _editors: &[ExternalEditor], _current_id: Option<&str>) -> Option<String> {
        None
    }
}
