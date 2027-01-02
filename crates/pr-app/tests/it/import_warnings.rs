//! SECURITY-REVIEW-2026-12-03 `files-1` / `files-2` (Rust only, C# applies an imported file without asking): which entries of an
//! imported settings / actions file need consent, and that a refused or unanswered import changes nothing.

use std::path::Path;
use std::sync::Arc;

use pr_app::presenters::import_warnings::{
    ImportRisk, action_risks, confirmation, hold_back, is_network_path, settings_risks,
};
use pr_app::presenters::settings::{SettingsPresenter, SettingsPresenterOptions};
use pr_app::presenters::settings_field_map::FieldContext;
use pr_core::abstractions::{ShellIntegration, ShellMenuState};
use pr_core::model::FileOperationType;
use pr_core::settings::app_settings::{AppSettings, EnglishSettingsTexts};
use pr_core::settings::external_editors::ExternalEditor;
use pr_core::settings::shortcuts::ReviewAction;
use pr_l10n::localizer::built_in_english_localizer;
use pr_l10n::template::NumberCulture;
use pr_test_support::TempRoot;

const EDITOR: &str = r"C:\Tools\editor.exe";

fn editor(path: &str, arguments: &str) -> ExternalEditor {
    ExternalEditor {
        id: "one".to_owned(),
        name: "Editor".to_owned(),
        path: path.to_owned(),
        arguments: arguments.to_owned(),
    }
}

fn action(operation: FileOperationType, destination: &str) -> ReviewAction {
    ReviewAction {
        operation,
        destination: destination.to_owned(),
        ..ReviewAction::new("Keep")
    }
}

fn base() -> AppSettings {
    let mut settings = AppSettings::new(&EnglishSettingsTexts);
    settings.external_editors = vec![editor(EDITOR, ExternalEditor::DEFAULT_ARGUMENTS)];
    settings.default_external_editor_id = "one".to_owned();
    settings.external_editor_path = EDITOR.to_owned();
    settings
}

#[test]
fn network_paths_are_recognised_by_text() {
    for path in [
        r"\\server\share",
        r"//server/share/x",
        r"\/server\share",
        r"\\?\UNC\server\share",
        r"\\.\unc\server\share",
        r"\??\UNC\server\share",
        r"\\?\GLOBALROOT\Device\Mup\server\share",
        r"\\.\C:\..\UNC\server\share",
        r"//./C:/../UNC/server/share",
        r"//?/C:/../UNC/server/share",
        r"\\.\C:\x\..\..\UNC\server\share",
        r"\\.\C:\.. \UNC\server\share",
        r"\\.\C:..\UNC\server\share",
    ] {
        assert!(is_network_path(path), "{path}");
    }
    for path in [r"C:\photos", "Group-2", r"sub\\x", r"\\?\C:\photos", r"\\.\D:\x", ""] {
        assert!(!is_network_path(path), "{path}");
    }
}

#[test]
fn unchanged_or_harmless_settings_have_no_risk() {
    let current = base();
    assert_eq!(settings_risks(&current, &current.clone()), []);

    let mut imported = current.clone();
    imported.external_editors[0].name = "Renamed".to_owned();
    imported.external_editors[0].path = EDITOR.to_uppercase();
    imported.actions = vec![
        action(FileOperationType::Move, r"D:\Backup"),
        action(FileOperationType::Copy, "Best"),
        action(FileOperationType::Recycle, r"\\server\ignored"),
    ];
    imported.last_move_to_folder = Some(r"E:\picked".to_owned());
    assert_eq!(settings_risks(&current, &imported), []);

    // Removing editors adds nothing.
    imported.external_editors.clear();
    imported.external_editor_path.clear();
    assert_eq!(settings_risks(&current, &imported), []);
}

#[test]
fn new_or_changed_editors_are_listed() {
    let current = base();
    for (path, arguments) in [
        (r"C:\Windows\System32\cmd.exe", ExternalEditor::DEFAULT_ARGUMENTS),
        (EDITOR, "/c calc \"{file}\""),
        (r"\\server\share\x.exe", ExternalEditor::DEFAULT_ARGUMENTS),
    ] {
        let mut imported = current.clone();
        imported.external_editors.push(ExternalEditor {
            id: "two".to_owned(),
            ..editor(path, arguments)
        });
        assert_eq!(
            settings_risks(&current, &imported),
            [ImportRisk::Editor {
                name: "Editor".to_owned(),
                path: path.to_owned(),
                arguments: arguments.to_owned(),
            }]
        );
    }
    // The legacy single path counts too.
    let empty = AppSettings::new(&EnglishSettingsTexts);
    let mut legacy = empty.clone();
    legacy.external_editor_path = EDITOR.to_owned();
    assert_eq!(settings_risks(&empty, &legacy).len(), 1);
}

#[test]
fn new_network_destinations_are_listed_once_per_entry() {
    let share = r"\\server\share";
    let current = vec![action(FileOperationType::Copy, share)];
    let imported = vec![
        action(FileOperationType::Copy, &share.to_uppercase()),
        action(FileOperationType::Move, share),
        action(FileOperationType::Copy, r"\\other\share"),
    ];
    let destinations: Vec<_> = action_risks(&current, &imported)
        .into_iter()
        .map(|risk| match risk {
            ImportRisk::Action {
                operation, destination, ..
            } => (operation, destination),
            other => panic!("{other:?}"),
        })
        .collect();
    assert_eq!(
        destinations,
        [
            (FileOperationType::Move, share.to_owned()),
            (FileOperationType::Copy, r"\\other\share".to_owned())
        ]
    );

    let before = base();
    let mut after = before.clone();
    after.last_move_to_folder = Some(share.to_owned());
    after.last_copy_to_folder = Some(r"\\other\share".to_owned());
    assert_eq!(
        settings_risks(&before, &after),
        [
            ImportRisk::LastFolder {
                operation: FileOperationType::Move,
                destination: share.to_owned()
            },
            ImportRisk::LastFolder {
                operation: FileOperationType::Copy,
                destination: r"\\other\share".to_owned()
            },
        ]
    );
    assert_eq!(settings_risks(&after, &after.clone()), []);
}

#[test]
fn the_question_lists_the_entries_in_the_ui_language() {
    assert_eq!(confirmation("en", &[]), None);
    let risks = [ImportRisk::Editor {
        name: "Photo\nshop".to_owned(),
        path: EDITOR.to_owned(),
        arguments: "-x \u{202E}{file}".to_owned(),
    }];
    let english = confirmation("de", &risks).expect("a question");
    assert_eq!(english.title, "Confirm import");
    assert!(
        english
            .message
            .contains("- External editor \"Photo shop\": C:\\Tools\\editor.exe (arguments: -x  {file})"),
        "{}",
        english.message
    );
    assert_eq!(
        confirmation("vi-VN", &risks).expect("a question").title,
        "Xác nhận nhập"
    );
}

// The question names the operation of every folder entry: a Copy must never be announced as a Move, in either language.
#[test]
fn the_question_names_each_operation_and_destination() {
    let action_risk = |name: &str, operation, destination: &str| ImportRisk::Action {
        name: name.to_owned(),
        operation,
        destination: destination.to_owned(),
    };
    let folder_risk = |operation, destination: &str| ImportRisk::LastFolder {
        operation,
        destination: destination.to_owned(),
    };
    let risks = [
        action_risk("Best", FileOperationType::Copy, r"\server\copy"),
        action_risk("Drop", FileOperationType::Move, r"\server\move"),
        folder_risk(FileOperationType::Copy, r"\other\copy"),
        folder_risk(FileOperationType::Move, r"\other\move"),
    ];
    let lines = |language: &str| -> Vec<String> {
        confirmation(language, &risks)
            .expect("a question")
            .message
            .lines()
            .filter(|line| line.starts_with("- "))
            .map(str::to_owned)
            .collect()
    };
    assert_eq!(
        lines("en"),
        [
            r#"- Action "Best" (Copy): \server\copy"#,
            r#"- Action "Drop" (Move): \server\move"#,
            r"- Remembered folder (Copy): \other\copy",
            r"- Remembered folder (Move): \other\move",
        ]
    );
    assert_eq!(
        lines("vi"),
        [
            r#"- Thao tác "Best" (Sao chép): \server\copy"#,
            r#"- Thao tác "Drop" (Di chuyển): \server\move"#,
            r"- Thư mục đã nhớ (Sao chép): \other\copy",
            r"- Thư mục đã nhớ (Di chuyển): \other\move",
        ]
    );
}

// Text from the file cannot forge or reorder lines: control characters, line/paragraph separators and bidirectional marks,
// overrides and isolates all become spaces, in every kind of entry.
#[test]
fn line_breaks_and_bidirectional_controls_in_the_file_become_spaces() {
    let hostile = [
        '\n', '\r', '\t', '\u{0085}', '\u{2028}', '\u{2029}', '\u{200E}', '\u{200F}', '\u{202A}', '\u{202B}',
        '\u{202C}', '\u{202D}', '\u{202E}', '\u{2066}', '\u{2067}', '\u{2068}', '\u{2069}',
    ];
    for c in hostile {
        let value = format!("a{c}b");
        let risks = [
            ImportRisk::Editor {
                name: value.clone(),
                path: value.clone(),
                arguments: value.clone(),
            },
            ImportRisk::Action {
                name: value.clone(),
                operation: FileOperationType::Move,
                destination: value.clone(),
            },
            ImportRisk::LastFolder {
                operation: FileOperationType::Copy,
                destination: value.clone(),
            },
        ];
        let message = confirmation("en", &risks).expect("a question").message;
        assert_eq!(message.matches("a b").count(), 6, "U+{:04X}: {message}", u32::from(c));
        assert!(!message.contains(&value), "U+{:04X}: {message}", u32::from(c));
    }
}

#[derive(Debug)]
struct InertShell;
impl ShellIntegration for InertShell {
    fn get_state(&self, _: &str) -> ShellMenuState {
        ShellMenuState::NotRegistered
    }
    fn register(&self, _: &str) -> std::io::Result<()> {
        panic!("unexpected registration")
    }
    fn unregister(&self) -> std::io::Result<()> {
        panic!("unexpected unregistration")
    }
}

fn presenter() -> SettingsPresenter {
    SettingsPresenter::new(
        &base(),
        SettingsPresenterOptions::new(16 << 30, Arc::new(EnglishSettingsTexts), Arc::new(InertShell)),
    )
}

fn write(path: &Path, settings: &AppSettings) {
    std::fs::write(path, settings.to_json().expect("serializable")).expect("write");
}

#[test]
fn a_risky_settings_file_is_applied_only_after_yes() {
    let texts = built_in_english_localizer();
    let numbers = NumberCulture::invariant();
    let ctx = FieldContext {
        texts: &texts,
        numbers: &numbers,
    };
    let root = TempRoot::new("import-consent");
    let path = root.join("settings.json");
    let mut risky = base();
    risky.click_zoom_percent = 333;
    risky.external_editors[0].path = r"\\server\share\x.exe".to_owned();
    write(&path, &risky);

    let mut target = presenter();
    let before = target.settings().clone();
    let mut refreshed = 0;
    let mut refresh = |_: &SettingsPresenter| {
        refreshed += 1;
        Ok(())
    };
    // A caller that cannot ask does not apply it.
    let result = target.import_settings_from(&path, &mut refresh, &ctx);
    assert_eq!((result.error, result.repairs_notice), (None, None));
    assert_eq!(target.settings(), &before);

    let pending = target.begin_settings_import(&path, &ctx).expect("readable");
    let question = pending.confirmation().expect("a question");
    assert!(
        question.message.contains(r"\\server\share\x.exe"),
        "{}",
        question.message
    );
    // What was asked about is what gets applied, even if the file changes meanwhile.
    std::fs::write(&path, "not json").expect("write");
    let result = target.finish_settings_import(pending, true, &mut refresh, &ctx);
    assert_eq!(result.error, None);
    assert_eq!(target.settings().click_zoom_percent, 333);
    assert_eq!(target.settings().external_editors[0].path, r"\\server\share\x.exe");
    assert_eq!(refreshed, 1);
}

#[test]
fn a_harmless_settings_file_imports_without_a_question() {
    let texts = built_in_english_localizer();
    let numbers = NumberCulture::invariant();
    let ctx = FieldContext {
        texts: &texts,
        numbers: &numbers,
    };
    let root = TempRoot::new("import-no-question");
    let path = root.join("settings.json");
    let mut harmless = base();
    harmless.click_zoom_percent = 333;
    write(&path, &harmless);

    let mut target = presenter();
    assert_eq!(
        target
            .begin_settings_import(&path, &ctx)
            .expect("readable")
            .confirmation(),
        None
    );
    let result = target.import_settings_from(&path, &mut |_| Ok(()), &ctx);
    assert_eq!(result.error, None);
    assert_eq!(target.settings().click_zoom_percent, 333);
}

// P-490 (Rust-only): the first-run import of the C# settings has nobody to ask on the settings worker, so what the guard would
// ask about is held back and offered later.
fn risky() -> AppSettings {
    let mut settings = base();
    settings.default_external_editor_id = "one".to_owned();
    settings.external_editor_path = EDITOR.to_owned();
    settings.click_zoom_percent = 250;
    settings.actions = vec![
        action(FileOperationType::Move, r"\\server\share\keep"),
        action(FileOperationType::Copy, r"D:\local"),
    ];
    settings.last_move_to_folder = Some(r"\\server\share\last".to_owned());
    settings.last_copy_to_folder = Some(r"D:\last".to_owned());
    settings
}

#[test]
fn hold_back_removes_every_entry_the_guard_asks_about_and_keeps_the_rest() {
    let mut imported = risky();
    let held = hold_back(&mut imported).expect("risks");
    assert_eq!(held.risks().len(), 3, "{:?}", held.risks());
    assert!(imported.external_editors.is_empty());
    assert!(imported.external_editor_path.is_empty());
    assert!(imported.default_external_editor_id.is_empty());
    assert_eq!(imported.actions, vec![action(FileOperationType::Copy, r"D:\local")]);
    assert_eq!(imported.last_move_to_folder, None);
    assert_eq!(imported.last_copy_to_folder.as_deref(), Some(r"D:\last"));
    assert_eq!(imported.click_zoom_percent, 250);
    assert!(settings_risks(&AppSettings::new(&EnglishSettingsTexts), &imported).is_empty());
}

#[test]
fn hold_back_holds_the_legacy_single_editor_path() {
    let mut imported = AppSettings::new(&EnglishSettingsTexts);
    imported.external_editor_path = EDITOR.to_owned();
    let held = hold_back(&mut imported).expect("the legacy path is an editor");
    assert!(imported.external_editor_path.is_empty());
    let mut target = imported.clone();
    held.restore(&mut target);
    assert_eq!(target.external_editor_path, EDITOR);
}

#[test]
fn hold_back_of_safe_settings_changes_nothing() {
    let mut imported = AppSettings::new(&EnglishSettingsTexts);
    imported.last_move_to_folder = Some(r"D:\local".to_owned());
    let before = imported.clone();
    assert!(hold_back(&mut imported).is_none());
    assert_eq!(imported, before);
}

#[test]
fn held_back_restore_brings_back_exactly_what_was_removed() {
    let full = risky();
    let mut imported = full.clone();
    let held = hold_back(&mut imported).expect("risks");
    held.restore(&mut imported);
    assert_eq!(imported, full);
}

#[test]
fn held_back_question_lists_the_entries_in_the_ui_language() {
    let held = hold_back(&mut risky()).expect("risks");
    for (code, word) in [("en", "left out"), ("vi", "chưa được thêm")] {
        let question = held.question(code);
        assert!(question.message.contains(word), "{}", question.message);
        assert!(question.message.contains(EDITOR), "{}", question.message);
        assert!(question.message.contains(r"\\server\share\keep"));
        assert!(question.message.contains(r"\\server\share\last"));
        // Only the English text names the button: the box's buttons follow the language of Windows.
        assert_eq!(
            question.message.contains("\"No\""),
            code == "en",
            "{}",
            question.message
        );
    }
}
