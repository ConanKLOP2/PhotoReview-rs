//! P-488: the PRODUCTION `SecondaryWindowDialogs` wires the external editor windows (the Settings opener, the manager, the executable picker, the name prompt and
//! the default-editor list).
//!
//! C# source: `Shell.Win32/Dialogs/Native/Win32SecondaryWindowPort.cs` (baseline `6b14662f`): `ShowSettings` (`ShowExternalEditors`), `ShowExternalEditors`,
//! `PromptAddExternalEditor`, `PromptDefaultExternalEditor`.
//!
//! No test starts a program, touches the Recycle Bin or reads user settings: the file picker and the warnings are fakes, settings live in a `TempRoot`.
//! The native tests create test-owned modal windows and are driven from the port's ready hook (no sleeps, no polls).
#![cfg(windows)]
use pr_app::coordinators::zoom_detail::ThreadRunner;
use pr_app::presenters::benchmark::BenchmarkSessionFactory;
use pr_app::services::contracts::ClipboardService;
use pr_core::abstractions::{DialogService, Log, NullLog, SettingsTarget, ShellIntegration, ShellMenuState};
use pr_core::app_paths::AppPaths;
use pr_core::settings::app_settings::{AppSettings, EnglishSettingsTexts};
use pr_core::settings::external_editors::{ExternalEditor, ExternalEditors};
use pr_core::settings::store::SettingsStore;
use pr_l10n::tr;
use pr_platform_win::dialogs::action_profiles::{DialogWarningSink, FileFilterText};
use pr_platform_win::dialogs::dialog_service::SecondaryWindowPort;
use pr_platform_win::dialogs::file_dialog::{FileDialogFilter, ShellFileDialog};
use pr_platform_win::dialogs::folder_dialog::NativeShellFolderDialog;
use pr_platform_win::dialogs::native::controls::basic::ListBoxControl;
use pr_platform_win::dialogs::native::dialog::{ID_CANCEL, ID_OK, NativeDialog};
use pr_platform_win::dialogs::native::external_editors_dialog::{
    ExternalEditorsEdit, LIST_HEADER_ID, LIST_ID, REMOVE_ID,
};
use pr_platform_win::dialogs::native::list_dialog::ListDialogContent;
use pr_platform_win::dialogs::secondary_window_port::{
    PortOptions, ReadyHook, SecondaryWindowDialogs, Win32SecondaryWindowPort,
};
use pr_platform_win::dialogs::settings::builder::inputs::SettingsPageBuilder;
use pr_platform_win::dialogs::settings::dialog::frame::page_id_base;
use pr_platform_win::dialogs::settings::page_view::SettingsPageView;
use pr_platform_win::dialogs::settings::pages::files::FilesSettingsPage;
use pr_platform_win::host::ui_dispatcher::Win32UiDispatcher;
use pr_platform_win::shell_startup::locale::{
    WindowsNumberFormatting, WindowsRecoveryTimeFormatter, group_separator, local_long_time_text,
};
use pr_platform_win::shell_viewing::presentation_sink::ShellPresentationHub;
use pr_platform_win::ui_driver;
use pr_platform_win::win32::structs::{Hresult, Hwnd};
use pr_shell::startup::composition_root::{ShellHostServices, ShellServices, ShellServicesOptions};
use pr_shell::startup::secondary_dialogs::{
    DialogFactorySeams, DialogHostParts, DialogServices, ProductionSecondaryWindowDialogs,
};
use pr_test_support::{FakeClock, FakeFileSystem, TempRoot};
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

type PickCall = (Hwnd, String, Vec<FileDialogFilter>, Option<String>);

/// The fake shell file picker: records the call and answers what the test queued.
struct Picker {
    answer: RefCell<Result<Option<String>, Hresult>>,
    calls: RefCell<Vec<PickCall>>,
}
impl Picker {
    fn new(answer: Result<Option<String>, Hresult>) -> Rc<Self> {
        Rc::new(Self {
            answer: RefCell::new(answer),
            calls: RefCell::new(Vec::new()),
        })
    }
}
impl ShellFileDialog for Picker {
    fn pick_open_file(
        &self,
        owner: Hwnd,
        title: &str,
        filters: &[FileDialogFilter],
        initial_folder: Option<&str>,
    ) -> Result<Option<String>, Hresult> {
        self.calls.borrow_mut().push((
            owner,
            title.to_owned(),
            filters.to_vec(),
            initial_folder.map(str::to_owned),
        ));
        self.answer.borrow().clone()
    }
    fn pick_save_file(
        &self,
        _: Hwnd,
        _: &str,
        _: &[FileDialogFilter],
        _: Option<&str>,
        _: Option<&str>,
        _: Option<&str>,
    ) -> Result<Option<String>, Hresult> {
        panic!("no save picker in the external editor flows")
    }
}

#[derive(Default)]
struct Warnings(RefCell<Vec<(Hwnd, String, String)>>);
impl DialogWarningSink for Warnings {
    fn show_warning(&self, owner: Hwnd, title: &str, message: &str) {
        self.0.borrow_mut().push((owner, title.to_owned(), message.to_owned()));
    }
    // A "discard changes?" question must never keep a test window open.
    fn confirm(&self, _: Hwnd, _: &str, _: &str) -> bool {
        true
    }
}

#[derive(Default)]
struct TestLog(Mutex<Vec<String>>);
impl Log for TestLog {
    fn enabled(&self) -> bool {
        true
    }
    fn info(&self, _: &str) {}
    fn warn(&self, _: &str) {}
    fn error(&self, message: &str, _: Option<&(dyn std::error::Error + 'static)>) {
        self.0.lock().unwrap().push(message.to_owned());
    }
}

struct Clip;
impl ClipboardService for Clip {
    fn try_set_text(&self, _: &str) -> bool {
        true
    }
}

#[derive(Debug)]
struct NoIntegration;
impl ShellIntegration for NoIntegration {
    fn get_state(&self, _: &str) -> ShellMenuState {
        ShellMenuState::NotRegistered
    }
    fn register(&self, _: &str) -> std::io::Result<()> {
        Ok(())
    }
    fn unregister(&self) -> std::io::Result<()> {
        Ok(())
    }
}

fn services(settings_store: Option<Arc<SettingsStore>>) -> Rc<DialogServices> {
    let sessions: BenchmarkSessionFactory = Arc::new(|_, _| unreachable!("factory is not invoked"));
    Rc::new(DialogServices {
        settings_store,
        localization: None,
        update_checker: None,
        decoder_factory: None,
        journal: None,
        recovery_retry: None,
        file_system: Arc::new(FakeFileSystem::new()),
        metrics: None,
        explorer_snapshot: None,
        settings_texts: Arc::new(EnglishSettingsTexts),
        shell_integration: Arc::new(NoIntegration),
        physical_memory_bytes: 0,
        runner: Arc::new(ThreadRunner),
        benchmark_sessions: sessions,
    })
}

fn factory_with(
    picker: Rc<Picker>,
    log: Arc<dyn Log>,
    warnings: Rc<Warnings>,
    settings_store: Option<Arc<SettingsStore>>,
) -> Rc<ProductionSecondaryWindowDialogs> {
    Rc::new(ProductionSecondaryWindowDialogs::new(
        services(settings_store),
        DialogHostParts {
            clipboard: Rc::new(Clip),
            file_dialog: picker,
            folder_dialog: Rc::new(NativeShellFolderDialog::new()),
            log,
            version: None,
            localizer: Box::new(pr_l10n::localizer::Localizer::current),
            numbers: Rc::new(WindowsNumberFormatting),
            time: Rc::new(WindowsRecoveryTimeFormatter),
            group_separator: group_separator(),
            current_time_text: Arc::new(local_long_time_text),
        },
        DialogFactorySeams {
            warnings: Some(warnings),
            ..Default::default()
        },
    ))
}

fn factory(picker: Rc<Picker>) -> Rc<ProductionSecondaryWindowDialogs> {
    factory_with(picker, Arc::new(NullLog), Rc::new(Warnings::default()), None)
}

fn editor(id: &str, name: &str, path: &str) -> ExternalEditor {
    ExternalEditor {
        id: id.to_owned(),
        name: name.to_owned(),
        path: path.to_owned(),
        arguments: ExternalEditor::DEFAULT_ARGUMENTS.to_owned(),
    }
}

fn two_editors() -> Vec<ExternalEditor> {
    vec![
        editor("a", "Alpha", r"C:\fake\alpha.exe"),
        editor("b", "Beta", r"C:\fake\beta.exe"),
    ]
}

// C#: Win32SecondaryWindowPort.PromptAddExternalEditor, through the production composition root and dialog service.
#[test]
fn composition_root_add_editor_reaches_the_file_picker_with_title_filter_and_folder() {
    let picker = Picker::new(Ok(None));
    let log: Arc<dyn Log> = Arc::new(NullLog);
    let root = ShellServices::build(
        ShellHostServices {
            dispatcher: Win32UiDispatcher::new(log.clone()).unwrap(),
            owner_window: Rc::new(|| 0),
            message_loop: None,
        },
        Rc::new(ShellPresentationHub::new()),
        log,
        ShellServicesOptions {
            file_dialog: Some(picker.clone()),
            ..Default::default()
        },
    );
    assert!(root.bind_dialog_services(services(None)));
    let folder = TempRoot::new("p488-picker");

    assert_eq!(
        root.dialog_service.prompt_add_external_editor(Some(folder.path())),
        None
    );

    assert_eq!(
        *picker.calls.borrow(),
        [(
            0,
            tr::dialog_external_editor_add_title(),
            FileFilterText::parse(&tr::dialog_file_filter_executable()),
            Some(folder.path().to_string_lossy().into_owned()),
        )]
    );
}

#[test]
fn pick_executable_returns_the_picked_path_and_drops_blank_or_cancelled_answers() {
    for (answer, expected) in [
        (Some(r"C:\fake\app.exe"), Some(r"C:\fake\app.exe")),
        (Some("   "), None),
        (None, None),
    ] {
        let picker = Picker::new(Ok(answer.map(str::to_owned)));
        let picked = factory(picker.clone()).pick_executable(7, Some("start"));
        assert_eq!(picked.as_deref(), expected, "answer {answer:?}");
        assert_eq!(picker.calls.borrow().len(), 1);
        assert_eq!(picker.calls.borrow()[0].0, 7);
        assert_eq!(picker.calls.borrow()[0].3.as_deref(), Some("start"));
    }
}

#[test]
fn pick_executable_failure_logs_the_hresult_warns_and_answers_none() {
    let picker = Picker::new(Err(Hresult(0x8000_4005_u32 as i32)));
    let log = Arc::new(TestLog::default());
    let warnings = Rc::new(Warnings::default());
    let factory = factory_with(picker, log.clone(), warnings.clone(), None);

    assert_eq!(factory.pick_executable(11, None), None);

    let lines = log.0.lock().unwrap().clone();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].contains("0x80004005"), "{lines:?}");
    let shown = warnings.0.borrow();
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].0, 11);
    assert_eq!(shown[0].1, tr::dialog_settings_open_failed_title());
    assert!(!shown[0].2.trim().is_empty());
}

// C#: Win32SecondaryWindowPort.ShowExternalEditors.
#[test]
fn external_editors_finish_returns_the_outcome_only_for_ok() {
    let factory = factory(Picker::new(Ok(None)));
    let list = two_editors();
    let cancelled = factory.external_editors(&list, Some("b")).expect("manager dialog");
    assert_eq!(cancelled.dialog.hwnd(), 0);
    assert_eq!((cancelled.finish)(ID_CANCEL), None);
    let applied = factory.external_editors(&list, Some("b")).expect("manager dialog");
    assert_eq!(
        (applied.finish)(ID_OK),
        Some(ExternalEditorsEdit {
            editors: list,
            default_id: "b".to_owned(),
        })
    );
}

// C#: TextPromptDialog / ListDialog.ForChoice. The OK values are proven by the native tests (they are set by the window's OK command).
#[test]
fn name_prompt_and_choice_list_are_built_and_cancel_answers_none() {
    let factory = factory(Picker::new(Ok(None)));
    let prompt = factory.text_prompt("title", "label", "initial").expect("name prompt");
    assert_eq!((prompt.finish)(ID_CANCEL), None);
    let content = || {
        ListDialogContent::for_choice(
            "title",
            "intro",
            &["Alpha".to_owned(), "Beta".to_owned()],
            1,
            &pr_l10n::localizer::Localizer::current(),
        )
    };
    let list = factory.choice_list(content()).expect("choice list");
    assert_eq!((list.finish)(ID_CANCEL), None);
    // Never shown, so nothing was selected.
    let unshown = factory.choice_list(content()).expect("choice list");
    assert_eq!((unshown.finish)(ID_OK), None);
}

/// The production factory behind the real port; the ready hook answers each shown window with `answer` (`ID_OK` = the real OK command, which runs the
/// window's `on_ok`; anything else ends the modal loop as cancelled).
struct Rig {
    _dispatcher: Win32UiDispatcher,
    owner: Hwnd,
    answer: Rc<Cell<i32>>,
    shown: Rc<Cell<usize>>,
    port: Rc<Win32SecondaryWindowPort>,
}

fn rig(picker: Rc<Picker>) -> Rig {
    let dispatcher = Win32UiDispatcher::new(Arc::new(NullLog)).unwrap();
    let answer = Rc::new(Cell::new(ID_CANCEL));
    let shown = Rc::new(Cell::new(0));
    let (a, s) = (answer.clone(), shown.clone());
    let ready: ReadyHook = Rc::new(move |dialog: &NativeDialog| {
        s.set(s.get() + 1);
        if a.get() == ID_OK {
            assert!(ui_driver::post_command(dialog.hwnd(), 1));
            // Hang guard: a refused OK (blank name, lost selection) keeps the window open, so cancel is queued behind it and the test fails instead of
            // waiting forever. After an accepted OK the window is gone and the first result stands.
            assert!(ui_driver::post_command(dialog.hwnd(), 2));
        } else {
            dialog.end_modal(ID_CANCEL);
        }
    });
    let port = Win32SecondaryWindowPort::new(
        factory(picker),
        Arc::new(NullLog),
        PortOptions {
            ready: Some(ready),
            ..Default::default()
        },
    );
    Rig {
        owner: dispatcher.message_window(),
        _dispatcher: dispatcher,
        answer,
        shown,
        port,
    }
}

// C#: Win32SecondaryWindowPort.PromptAddExternalEditor.
#[test]
#[ignore = "native: creates test-owned modal windows"]
fn production_add_editor_prompt_answers_the_editor_for_ok_and_none_for_cancel() {
    let root = TempRoot::new("p488-add");
    let exe = root.path().join("FakeEditor.exe");
    std::fs::write(&exe, b"not a program, never started").unwrap();
    let exe = exe.to_string_lossy().into_owned();
    let rig = rig(Picker::new(Ok(Some(exe.clone()))));

    rig.answer.set(ID_OK);
    let added = rig
        .port
        .prompt_add_external_editor(rig.owner, Some(root.path()))
        .expect("OK adds the editor");
    assert_eq!(added.name, ExternalEditors::name_from_path(Some(&exe)));
    assert_eq!(added.path, exe);
    assert_eq!(rig.shown.get(), 1);

    rig.answer.set(ID_CANCEL);
    assert_eq!(rig.port.prompt_add_external_editor(rig.owner, Some(root.path())), None);
    assert_eq!(rig.shown.get(), 2);
}

// C#: Win32SecondaryWindowPort.PromptDefaultExternalEditor.
#[test]
#[ignore = "native: creates test-owned modal windows"]
fn production_default_editor_prompt_answers_the_selected_id_for_ok_and_none_for_cancel() {
    let rig = rig(Picker::new(Ok(None)));
    let list = two_editors();

    rig.answer.set(ID_OK);
    assert_eq!(
        rig.port.prompt_default_external_editor(rig.owner, &list, Some("b")),
        Some("b".to_owned())
    );
    assert_eq!(
        rig.port.prompt_default_external_editor(rig.owner, &list, None),
        Some("a".to_owned())
    );
    rig.answer.set(ID_CANCEL);
    assert_eq!(
        rig.port.prompt_default_external_editor(rig.owner, &list, Some("b")),
        None
    );
    assert_eq!(rig.shown.get(), 3);
}

// C#: Win32SecondaryWindowPort.ShowExternalEditors.
#[test]
#[ignore = "native: creates test-owned modal windows"]
fn production_editor_manager_answers_the_list_for_apply_and_none_for_cancel() {
    let dispatcher = Win32UiDispatcher::new(Arc::new(NullLog)).unwrap();
    let answer = Rc::new(Cell::new(ID_OK));
    let shown = Rc::new(Cell::new(0));
    let (a, s) = (answer.clone(), shown.clone());
    let port = Win32SecondaryWindowPort::new(
        factory(Picker::new(Ok(None))),
        Arc::new(NullLog),
        PortOptions {
            // The manager's outcome is the state of its content, so ending the loop with the id is enough.
            ready: Some(Rc::new(move |dialog: &NativeDialog| {
                s.set(s.get() + 1);
                dialog.end_modal(a.get());
            })),
            ..Default::default()
        },
    );
    let list = two_editors();
    assert_eq!(
        port.show_external_editors(dispatcher.message_window(), &list, Some("b")),
        Some(ExternalEditorsEdit {
            editors: list.clone(),
            default_id: "b".to_owned(),
        })
    );
    answer.set(ID_CANCEL);
    assert_eq!(
        port.show_external_editors(dispatcher.message_window(), &list, Some("b")),
        None
    );
    assert_eq!(shown.get(), 2);
}

fn settings_store(root: &Path) -> Arc<SettingsStore> {
    let paths = AppPaths::new(root, Some(root.to_str().unwrap()), true);
    let store = Arc::new(SettingsStore::new(
        paths,
        Arc::new(pr_core::io::physical::PhysicalFileSystem),
        Arc::new(NullLog),
        Arc::new(FakeClock::new()),
        Arc::new(EnglishSettingsTexts),
    ));
    let mut settings = AppSettings::new(&EnglishSettingsTexts);
    settings.external_editors = two_editors();
    settings.default_external_editor_id = "b".to_owned();
    settings.external_editor_path = r"C:\fake\beta.exe".to_owned();
    store.save(settings).expect("settings saved inside the temp root");
    store
}

/// What the nested manager showed when it opened.
#[derive(Debug, PartialEq, Eq)]
struct ShownManager {
    owned_by_settings: bool,
    settings_disabled: bool,
    header: String,
    /// (row text, badge) of every list row.
    rows: Vec<(String, Option<String>)>,
    selected: i32,
}

// C#: Win32SecondaryWindowPort.ShowSettings (`ShowExternalEditors`): "Manage editors..." in the production Settings window opens the manager on top of it,
// and what Apply answers there reaches the Files page and is saved by Settings.
#[test]
#[ignore = "native: creates test-owned modal windows"]
fn production_settings_manage_editors_opens_the_manager_over_settings() {
    let root = TempRoot::new("p488-settings");
    let store = settings_store(root.path());
    let manage = {
        let mut page = FilesSettingsPage::new();
        let mut builder = SettingsPageBuilder::new(page_id_base(5));
        page.declare(&mut builder);
        u16::try_from(page.editor_ids().manage).unwrap()
    };
    let warnings = Rc::new(Warnings::default());
    let dispatcher = Win32UiDispatcher::new(Arc::new(NullLog)).unwrap();
    let settings_window = Rc::new(Cell::new(0));
    let child = Rc::new(RefCell::new(Vec::<ShownManager>::new()));
    let (parent, seen) = (settings_window.clone(), child.clone());
    let ready: ReadyHook = Rc::new(move |dialog: &NativeDialog| {
        if parent.get() == 0 {
            parent.set(dialog.hwnd());
            // Handled in order by the Settings loop: manage, Save, cancel. The manage command runs the nested manager, whose hook finishes it before its loop
            // starts, so Save runs after it returned. The cancel only matters when Save is refused (no hang).
            assert!(ui_driver::post_command(dialog.hwnd(), manage));
            assert!(ui_driver::post_command(dialog.hwnd(), 1));
            assert!(ui_driver::post_command(dialog.hwnd(), 2));
        } else {
            let list = dialog.item(LIST_ID);
            seen.borrow_mut().push(ShownManager {
                owned_by_settings: ui_driver::first_window_owned_by(parent.get()) == Some(dialog.hwnd()),
                settings_disabled: !ui_driver::is_window_enabled(parent.get()),
                header: dialog.get_item_text(LIST_HEADER_ID),
                rows: (0..ListBoxControl::count(list))
                    .map(|index| {
                        let row = dialog.content().list_item_text(dialog, LIST_ID, index);
                        (row.text, row.badge)
                    })
                    .collect(),
                selected: ListBoxControl::selected_index(list),
            });
            // Remove the selected default editor, then Apply: both the list and the default change.
            assert!(dialog.content().on_command(dialog, REMOVE_ID, 0));
            let applied = dialog.content().on_ok(dialog);
            dialog.end_modal(if applied { ID_OK } else { ID_CANCEL });
        }
    });
    let port = Win32SecondaryWindowPort::new(
        factory_with(
            Picker::new(Ok(None)),
            Arc::new(NullLog),
            warnings.clone(),
            Some(store.clone()),
        ),
        Arc::new(NullLog),
        PortOptions {
            ready: Some(ready),
            ..Default::default()
        },
    );

    assert!(
        port.show_settings(dispatcher.message_window(), SettingsTarget::ExternalEditor),
        "Settings saved"
    );

    assert_ne!(settings_window.get(), 0, "Settings was shown");
    assert!(warnings.0.borrow().is_empty(), "{:?}", warnings.0.borrow());
    let list = two_editors();
    assert_eq!(
        *child.borrow(),
        [ShownManager {
            owned_by_settings: true,
            settings_disabled: true,
            header: tr::external_editors_list_header(),
            rows: vec![
                (list[0].display_name(), None),
                (list[1].display_name(), Some(tr::external_editors_default_badge())),
            ],
            selected: 1,
        }]
    );
    assert_eq!(port.open_count(), 0);
    let saved = store.current();
    assert_eq!(saved.external_editors, list[..1]);
    assert_eq!(saved.default_external_editor_id, "a");
    assert_eq!(saved.external_editor_path, list[0].path);
}
