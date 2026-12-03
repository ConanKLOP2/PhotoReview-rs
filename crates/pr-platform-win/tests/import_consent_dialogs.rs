//! SECURITY-REVIEW-2026-12-03 `files-1` / `files-2`: the Settings and the Actions dialogs ask before an import adds an external
//! editor or a network destination. No window is created, the file picker and the message boxes are fakes.
#[path = "common/settings_dialog_fixture.rs"]
mod fixture;

use pr_core::settings::external_editors::ExternalEditor;
use pr_core::settings::shortcuts::ReviewAction;
use pr_platform_win::dialogs::action_profiles::{ActionProfilesContent, DialogWarningSink, IMPORT_ID};
use pr_platform_win::dialogs::file_dialog::{FileDialogFilter, ShellFileDialog};
use pr_platform_win::dialogs::native::dialog::NativeDialog;
use pr_platform_win::dialogs::native::dialog::core::DialogContent;
use pr_platform_win::dialogs::settings::dialog::SettingsDialog;
use pr_platform_win::win32::structs::Hresult;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

struct Asking {
    answer: Cell<bool>,
    questions: RefCell<Vec<String>>,
    warnings: RefCell<Vec<String>>,
}

impl Asking {
    fn new() -> Rc<Self> {
        Rc::new(Self {
            answer: Cell::new(false),
            questions: RefCell::default(),
            warnings: RefCell::default(),
        })
    }
}

impl DialogWarningSink for Asking {
    fn show_warning(&self, _: isize, _: &str, message: &str) {
        self.warnings.borrow_mut().push(message.to_owned());
    }
    fn confirm(&self, _: isize, _: &str, message: &str) -> bool {
        self.questions.borrow_mut().push(message.to_owned());
        self.answer.get()
    }
}

struct Picker(String);
impl ShellFileDialog for Picker {
    fn pick_open_file(
        &self,
        _: isize,
        _: &str,
        _: &[FileDialogFilter],
        _: Option<&str>,
    ) -> Result<Option<String>, Hresult> {
        Ok(Some(self.0.clone()))
    }
    fn pick_save_file(
        &self,
        _: isize,
        _: &str,
        _: &[FileDialogFilter],
        _: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<Option<String>, Hresult> {
        Ok(None)
    }
}

#[test]
fn settings_import_with_a_new_editor_needs_yes() {
    let root = pr_test_support::TempRoot::new("consent-settings-dialog");
    let path = root.join("settings.json");
    let mut args = fixture::args();
    let mut imported = args.current.clone();
    imported.logging_enabled = !imported.logging_enabled;
    imported.external_editors = vec![ExternalEditor {
        path: r"\\server\share\x.exe".to_owned(),
        ..ExternalEditor::new()
    }];
    std::fs::write(&path, imported.to_json().unwrap()).unwrap();
    let before = args.current.logging_enabled;
    let sink = Asking::new();
    args.options.warnings = Some(sink.clone());
    let dialog = SettingsDialog::new(args).unwrap();

    dialog.import_settings_from(&path);
    assert_eq!(dialog.settings().logging_enabled, before, "\"no\" keeps the values");
    assert!(dialog.settings().external_editors.is_empty());

    sink.answer.set(true);
    dialog.import_settings_from(&path);
    assert_eq!(dialog.settings().logging_enabled, !before);
    assert_eq!(dialog.settings().external_editors.len(), 1);
    assert_eq!(sink.questions.borrow().len(), 2);
    assert!(sink.questions.borrow()[0].contains(r"\\server\share\x.exe"));
    assert!(sink.warnings.borrow().is_empty(), "{:?}", sink.warnings.borrow());
}

#[test]
fn actions_import_with_a_network_destination_needs_yes() {
    let root = pr_test_support::TempRoot::new("consent-actions-dialog");
    let path = root.join("actions.json");
    let mut remote = ReviewAction::new("Remote");
    remote.destination = r"\\server\share".to_owned();
    assert_eq!(
        pr_app::presenters::action_profiles::try_export(
            &path,
            &[remote],
            &pr_l10n::localizer::built_in_english_localizer()
        ),
        None
    );
    let sink = Asking::new();
    let content = Rc::new(ActionProfilesContent::new(
        &[ReviewAction::new("Local")],
        Some(Rc::new(Picker(path.to_str().unwrap().to_owned()))),
        Some(sink.clone()),
    ));
    let native = NativeDialog::with_chrome(content.clone(), None);
    let names = || content.actions().into_iter().map(|a| a.name).collect::<Vec<_>>();

    assert!(content.on_command(&native, IMPORT_ID, 0));
    assert_eq!(names(), ["Local"], "\"no\" keeps the list");

    sink.answer.set(true);
    assert!(content.on_command(&native, IMPORT_ID, 0));
    assert_eq!(names(), ["Remote"]);
    assert_eq!(sink.questions.borrow().len(), 2);
    assert!(sink.questions.borrow()[0].contains(r"\\server\share"));
}
