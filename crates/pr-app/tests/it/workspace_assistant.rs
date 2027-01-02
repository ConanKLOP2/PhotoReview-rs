//! The "Assistant access (MCP)" panel (view model level, no window). Rust-only, no C# counterpart. The settings file is
//! a real one under a `TempRoot`; a click is a request of the view model or a pointer outcome on an item of the panel.
//!
//! Not looked at: the window itself; a window close or changed settings while a question is open (the fake dialog
//! cannot reach the view model).
//!
//! The list of the assistant's changes is a real `AssistantLog` under the `TempRoot`; a change is made by the real
//! sidecar writer and recorded as the server records it.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::metadata::{MetadataWriter, SettingsMetadataWriter, SidecarMetadataWriter};
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::viewmodels::main::{
    AssistantChange, AssistantDeps, AssistantRequest, AssistantSaved, AssistantStore, AssistantView,
    FileAssistantStore, LogStatus, claude_code_command, claude_desktop_settings,
};
use pr_app::workspace::builder::{CHAR_WIDTH, HEADER_INDEX, PanelBuilder};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{Chrome, WorkspaceModule, WorkspaceView, compute};
use pr_app::workspace::panels::{self, PanelAction, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SceneItem, WidgetId};
use pr_core::abstractions::{FileReplacer, FileSystem, SystemClock};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::assistant_log::{
    AssistantLog, ChangeRecord, CollectionRecord, Entry, EntryState, PhotoRecord, PhotoState,
};
use pr_core::library::collections::CollectionStore;
use pr_core::metadata::{
    BackupStore, Flag, KeywordEdit, Label, LabelNames, Rating, Replaced, SidecarWriter, TextEdit, TextField, XmpChange,
    XmpMetadata, read,
};
use pr_core::settings::mcp_settings::{McpSettings, McpSettingsFile};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::time::{DateTimeUtc, TICKS_PER_SECOND};
use pr_test_support::TempRoot;

use crate::support;
use support::main_env::MainEnv;
use support::preview_fakes::lock;

const LOAD: &str = "PhotoReviewRs.AssistantLoad";
const SAVE: &str = "PhotoReviewRs.AssistantSave";
const EXE: &str = r"D:\App\PhotoReviewMcp.exe";

/// Nothing is written in these tests.
struct NoReplacer;

impl FileReplacer for NoReplacer {
    fn is_read_only(&self, _: &Path) -> io::Result<bool> {
        Err(io::ErrorKind::Unsupported.into())
    }

    fn replace(&self, _: &Path, _: &Path, _: &Path) -> io::Result<()> {
        Err(io::ErrorKind::Unsupported.into())
    }
}

/// The file store, counting what is asked of it.
struct Recording {
    file: FileAssistantStore,
    loads: AtomicUsize,
    changes: Mutex<Vec<AssistantChange>>,
    /// What the next load answers instead of the file.
    stale: Mutex<Option<McpSettingsFile>>,
    failing: AtomicBool,
}

impl AssistantStore for Recording {
    fn load(&self) -> McpSettingsFile {
        self.loads.fetch_add(1, Ordering::SeqCst);
        lock(&self.stale).take().unwrap_or_else(|| self.file.load())
    }

    fn change(&self, change: &AssistantChange, named: Option<&McpSettings>) -> io::Result<AssistantSaved> {
        lock(&self.changes).push(change.clone());
        if self.failing.load(Ordering::SeqCst) {
            return Err(io::Error::other("disk is full"));
        }
        self.file.change(change, named)
    }
}

struct Rig {
    env: MainEnv,
    store: Arc<Recording>,
    path: PathBuf,
    log: Arc<AssistantLog>,
    root: TempRoot,
}

impl Rig {
    /// Connected, with `json` as the settings file (`None`: no file, no folder for it); the panel is not on screen.
    fn closed(json: Option<&str>, server_exe: Option<&str>) -> Self {
        let root = TempRoot::new("assistant");
        let path = root.path().join("data").join("mcp-settings.json");
        if let Some(json) = json {
            std::fs::create_dir_all(root.path().join("data")).expect("folder");
            std::fs::write(&path, json).expect("settings");
        }
        let store = Arc::new(Recording {
            file: FileAssistantStore {
                file_system: Arc::new(PhysicalFileSystem),
                path: path.clone(),
            },
            loads: AtomicUsize::new(0),
            changes: Mutex::new(Vec::new()),
            stale: Mutex::new(None),
            failing: AtomicBool::new(false),
        });
        let mut env = MainEnv::new();
        let log = Arc::new(AssistantLog::new(
            Arc::new(PhysicalFileSystem),
            root.path().join("data").join("assistant-changes"),
        ));
        env.vm.set_assistant(AssistantDeps {
            store: store.clone(),
            log: Arc::clone(&log),
            server_exe: server_exe.map(str::to_owned),
        });
        Self {
            env,
            store,
            path,
            log,
            root,
        }
    }

    fn shown(json: Option<&str>) -> Self {
        let mut rig = Self::closed(json, Some(EXE));
        rig.show();
        rig
    }

    fn ratings_on(&mut self) {
        let writer = SettingsMetadataWriter::new(
            Arc::new(PhysicalFileSystem),
            Arc::new(NoReplacer),
            Arc::new(SystemClock),
            self.path.with_file_name("metadata-settings.json"),
            self.path.with_file_name("xmp-backup"),
        );
        self.env.vm.set_metadata_writer(Arc::new(writer), true);
    }

    fn show(&mut self) {
        self.env.vm.want_panels(&[PanelKind::Assistant]);
        self.env.settle();
    }

    fn ask(&mut self, request: AssistantRequest) {
        self.env.vm.assistant_request(&request);
        self.env.settle();
    }

    fn view(&self) -> AssistantView {
        self.env.vm.assistant_view().expect("the file was read")
    }

    fn changes(&self) -> Vec<AssistantChange> {
        lock(&self.store.changes).clone()
    }

    fn questions(&self) -> Vec<String> {
        let asked = lock(&self.env.dialog.confirmations);
        asked.iter().map(|(_, question)| question.clone()).collect()
    }

    fn answer(&self, yes: bool) {
        self.env.dialog.confirm_answer.store(yes, Ordering::SeqCst);
    }

    fn pick(&self, folder: &str) {
        *lock(&self.env.dialog.picked) = Some(PathBuf::from(folder));
    }

    fn text(&self) -> String {
        std::fs::read_to_string(&self.path).expect("settings")
    }

    fn snapshot(&self) -> PanelSnapshot {
        panels::read(PanelKind::Assistant, &self.env.vm, &ShellSnapshot::default())
    }

    /// The panel in a column of 240 DIP.
    fn items(&self, language: &str) -> Vec<SceneItem> {
        build(&self.snapshot(), language, false)
    }

    fn action(&self, text: &str) -> Option<PanelAction> {
        let items = self.items("en");
        let item = items
            .iter()
            .find(|item| said(item) == Some(text))
            .unwrap_or_else(|| panic!("no {text} in {items:?}"));
        let outcome = Outcome::Click {
            id: WidgetId {
                owner: PanelKind::Assistant.owner(),
                index: item.id.index,
            },
            at: PointD::default(),
            ctrl: false,
            shift: false,
        };
        panels::action(&outcome, None, &self.snapshot())
    }
}

fn build(snapshot: &PanelSnapshot, language: &str, collapsed: bool) -> Vec<SceneItem> {
    let area = RectD {
        x: 0.0,
        y: 0.0,
        width: 240.0,
        height: 600.0,
    };
    let mut builder = PanelBuilder::new(PanelKind::Assistant.owner(), area, language);
    panels::build(snapshot, &mut builder);
    builder.finish(collapsed).items
}

fn said(item: &SceneItem) -> Option<&str> {
    match &item.kind {
        ItemKind::Label { text } | ItemKind::Button { text, .. } | ItemKind::Check { text, .. } => Some(text),
        _ => None,
    }
}

fn buttons(items: &[SceneItem]) -> Vec<&str> {
    items
        .iter()
        .filter(|item| matches!(item.kind, ItemKind::Button { .. } | ItemKind::Check { .. }))
        .filter_map(said)
        .collect()
}

const ON: &str = r#"{"version":1,"enabled":true,"folders":["D:\\Photos"]}"#;

#[test]
fn nothing_is_read_while_the_panel_is_closed() {
    let mut rig = Rig::closed(Some(ON), Some(EXE));
    let loads = |rig: &Rig| rig.store.loads.load(Ordering::SeqCst);
    rig.env.vm.want_panels(&[PanelKind::Keywords]);
    rig.env.settle();
    assert_eq!(loads(&rig), 0);
    assert_eq!(rig.env.vm.assistant_view(), None);

    rig.show();
    rig.show();
    assert_eq!(loads(&rig), 1);
    assert_eq!(rig.view().settings.folders, [r"D:\Photos"]);

    rig.env.vm.want_panels(&[]);
    rig.show();
    assert_eq!(loads(&rig), 2);
}

#[test]
fn a_closed_section_keeps_its_header_and_an_unconnected_panel_has_none() {
    let rig = Rig::closed(None, Some(EXE));
    let header = build(&rig.snapshot(), "en", true);
    assert_eq!(header.len(), 1);
    assert_eq!(header[0].id.index, HEADER_INDEX);
    assert!(build(&rig.snapshot(), "en", false).is_empty());

    let env = MainEnv::new();
    let snapshot = panels::read(PanelKind::Assistant, &env.vm, &ShellSnapshot::default());
    assert!(build(&snapshot, "en", true).is_empty());
}

#[test]
fn a_no_to_each_question_changes_nothing() {
    for (json, request) in [
        (r#"{"version":1,"folders":["D:\\Photos"]}"#, AssistantRequest::TurnOn),
        (ON, AssistantRequest::Pictures(true)),
        (ON, AssistantRequest::Writes(true)),
        (ON, AssistantRequest::Texts(true)),
        (ON, AssistantRequest::AddFolder),
    ] {
        let mut rig = Rig::shown(Some(json));
        rig.answer(false);
        rig.pick(r"D:\Other");

        rig.ask(request.clone());

        assert_eq!(rig.questions().len(), 1, "{request:?}");
        assert!(rig.changes().is_empty(), "{request:?}");
        assert_eq!(rig.text(), json, "{request:?}");
    }
}

#[test]
fn a_yes_writes_exactly_one_change() {
    for (request, change, asked) in [
        (
            AssistantRequest::Pictures(true),
            AssistantChange::Pictures(true),
            "stored AI descriptions",
        ),
        (
            AssistantRequest::Writes(true),
            AssistantChange::Writes(true),
            "change ratings",
        ),
        (
            AssistantRequest::Texts(true),
            AssistantChange::Texts(true),
            "read the titles and captions",
        ),
        (
            AssistantRequest::AddFolder,
            AssistantChange::AddFolder(r"D:\Other".to_owned()),
            r"D:\Other",
        ),
    ] {
        let mut rig = Rig::shown(Some(ON));
        rig.pick("D:\\Other\\");

        rig.ask(request.clone());

        assert_eq!(rig.changes(), [change], "{request:?}");
        assert_eq!(rig.questions().len(), 1, "{request:?}");
        assert!(rig.questions()[0].contains(asked), "{:?}", rig.questions());
        assert!(!rig.questions()[0].contains("Also allowed"), "{:?}", rig.questions());
        assert_eq!(rig.view().problem, None);
        assert!(!rig.view().busy);
        assert_eq!(rig.view().settings, rig.store.file.load().settings);
    }
}

#[test]
fn turning_on_without_a_file_makes_it_and_says_that_nothing_is_visible() {
    let mut rig = Rig::shown(None);

    rig.ask(AssistantRequest::TurnOn);

    assert_eq!(rig.changes(), [AssistantChange::Enabled(true)]);
    assert!(rig.store.file.load().settings.enabled);
    let question = &rig.questions()[0];
    assert!(question.contains("No folder chosen: nothing is visible."), "{question}");
    assert!(!question.contains("Also allowed"), "{question}");
}

#[test]
fn switching_off_and_removing_need_no_question() {
    let all = r#"{"version":1,"enabled":true,"allowPictures":true,"allowWrites":true,"allowTexts":true,"folders":["D:\\Photos"]}"#;
    let mut rig = Rig::shown(Some(all));
    rig.answer(false);

    rig.ask(AssistantRequest::Pictures(false));
    rig.ask(AssistantRequest::Writes(false));
    rig.ask(AssistantRequest::Texts(false));
    rig.ask(AssistantRequest::RemoveFolder(r"D:\Photos".to_owned()));
    rig.ask(AssistantRequest::TurnOff);

    assert!(rig.questions().is_empty());
    assert_eq!(
        rig.changes(),
        [
            AssistantChange::Pictures(false),
            AssistantChange::Writes(false),
            AssistantChange::Texts(false),
            AssistantChange::RemoveFolder(r"D:\Photos".to_owned()),
            AssistantChange::Enabled(false),
        ]
    );
    let settings = rig.store.file.load().settings;
    assert!(!settings.enabled && !settings.allow_pictures && !settings.allow_writes && !settings.allow_texts);
    assert!(settings.folders.is_empty());
}

#[test]
fn switched_off_keeps_the_other_switches_and_turning_on_names_them() {
    let kept = r#"{"version":1,"allowPictures":true,"allowWrites":true,"allowTexts":true,"folders":["D:\\Photos"]}"#;
    let mut rig = Rig::shown(Some(kept));
    let checks: Vec<(bool, bool)> = rig
        .items("en")
        .iter()
        .filter_map(|item| match item.kind {
            ItemKind::Check { checked, .. } => Some((checked, item.enabled)),
            _ => None,
        })
        .collect();
    assert_eq!(checks, [(true, false), (true, false), (true, false)]);
    assert_eq!(buttons(&rig.items("en"))[0], "Turn on…");

    rig.ask(AssistantRequest::TurnOn);

    let question = &rig.questions()[0];
    for part in [
        r"D:\Photos",
        "Also allowed: reduced pictures and stored AI descriptions.",
        "Also allowed: changes.",
        "Also allowed: titles and captions.",
    ] {
        assert!(question.contains(part), "{part}: {question}");
    }
}

#[test]
fn the_titles_and_captions_row_asks_in_both_languages() {
    for (language, row, asked) in [
        ("en", "Titles and captions too", "read the titles and captions"),
        ("vi", "Cả tiêu đề và chú thích", "đọc tiêu đề và chú thích"),
    ] {
        let mut rig = Rig::shown(Some(ON));
        rig.env.format.use_language(language == "vi");
        rig.answer(false);
        assert!(buttons(&rig.items(language)).contains(&row), "{language}");

        rig.ask(AssistantRequest::Texts(true));

        assert!(rig.questions()[0].contains(asked), "{:?}", rig.questions());
    }
    let rig = Rig::shown(Some(ON));
    assert_eq!(
        rig.action("Titles and captions too"),
        Some(PanelAction::Assistant(AssistantRequest::Texts(true)))
    );
}

#[test]
fn a_folder_question_names_the_folder() {
    let mut rig = Rig::shown(Some(ON));
    rig.pick(r"E:\Wedding 2024");
    let action = rig.action("Add folder…").expect("the button does something");

    panels::apply(&mut rig.env.vm, &action);
    rig.env.settle();

    assert!(
        rig.questions()[0].ends_with(r"E:\Wedding 2024"),
        "{:?}",
        rig.questions()
    );
    assert_eq!(rig.view().settings.folders, [r"D:\Photos", r"E:\Wedding 2024"]);
}

#[test]
fn a_folder_question_names_what_is_already_allowed() {
    let all = r#"{"version":1,"enabled":true,"allowPictures":true,"allowWrites":true,"allowTexts":true,"folders":["D:\\Photos"]}"#;
    let mut rig = Rig::shown(Some(all));
    rig.pick(r"D:\Other");

    rig.ask(AssistantRequest::AddFolder);

    let question = &rig.questions()[0];
    for part in [
        r"D:\Other",
        "Also allowed: reduced pictures and stored AI descriptions.",
        "Also allowed: changes.",
        "Also allowed: titles and captions.",
    ] {
        assert!(question.contains(part), "{part}: {question}");
    }
}

#[test]
fn a_yes_about_settings_that_changed_on_disk_saves_nothing() {
    let off = r#"{"version":1,"folders":["D:\\Photos"]}"#;
    let elsewhere = r#"{"version":1,"allowPictures":true,"folders":["D:\\Photos","D:\\Private"]}"#;
    let elsewhere_on = r#"{"version":1,"enabled":true,"folders":["D:\\Photos","D:\\Private"]}"#;
    for (shown, on_disk, request) in [
        (off, elsewhere, AssistantRequest::TurnOn),
        (ON, elsewhere_on, AssistantRequest::Pictures(true)),
        (ON, elsewhere_on, AssistantRequest::Writes(true)),
        (ON, elsewhere_on, AssistantRequest::Texts(true)),
        (ON, elsewhere_on, AssistantRequest::AddFolder),
    ] {
        let mut rig = Rig::shown(Some(shown));
        rig.pick(r"D:\Other");
        std::fs::write(&rig.path, on_disk).expect("settings");

        rig.ask(request.clone());

        assert_eq!(rig.text(), on_disk, "{request:?}");
        assert_eq!(rig.view().settings, rig.store.file.load().settings, "{request:?}");
        assert_eq!(
            rig.view().problem.as_deref(),
            Some("Settings changed elsewhere. Nothing was saved; try again."),
            "{request:?}"
        );
        assert!(!rig.view().busy, "{request:?}");
    }
}

#[test]
fn drive_roots_and_network_folders_are_refused_without_a_question() {
    for (picked, note) in [
        (r"D:\", "Choose a folder, not a whole drive."),
        (
            r"\\server\share\photos",
            "Network paths are not supported. Use a drive letter.",
        ),
        (r"d:\photos", "The folder is already in the list."),
    ] {
        let mut rig = Rig::shown(Some(ON));
        rig.pick(picked);

        rig.ask(AssistantRequest::AddFolder);

        assert!(rig.questions().is_empty(), "{picked}");
        assert!(rig.changes().is_empty(), "{picked}");
        assert_eq!(rig.view().problem.as_deref(), Some(note), "{picked}");
    }
}

#[test]
fn a_damaged_file_shows_no_button_and_is_left_alone() {
    let damaged = r#"{"version":1,"enabled":"yes"}"#;
    let mut rig = Rig::shown(Some(damaged));
    assert!(!rig.view().writable);
    assert!(buttons(&rig.items("en")).is_empty());

    rig.pick(r"D:\Other");
    for request in [
        AssistantRequest::TurnOn,
        AssistantRequest::TurnOff,
        AssistantRequest::AddFolder,
    ] {
        rig.ask(request);
    }

    assert!(rig.questions().is_empty());
    assert!(rig.changes().is_empty());
    assert_eq!(rig.text(), damaged);
}

#[test]
fn a_load_older_than_a_change_does_not_win() {
    let mut rig = Rig::shown(Some(ON));
    *lock(&rig.store.stale) = Some(rig.store.file.load());
    rig.env.vm.want_panels(&[]);
    rig.env.vm.want_panels(&[PanelKind::Assistant]);
    rig.env.vm.assistant_request(&AssistantRequest::TurnOff);

    // The change answers first, then the load that was started before it.
    assert!(rig.env.runner.run_tagged(SAVE));
    assert!(rig.env.runner.run_tagged(LOAD));
    rig.env.settle();

    assert!(!rig.view().settings.enabled);
}

#[test]
fn a_panel_coming_back_during_a_change_does_not_read() {
    let mut rig = Rig::shown(Some(ON));
    rig.env.vm.assistant_request(&AssistantRequest::TurnOff);
    rig.env.vm.want_panels(&[]);
    rig.env.vm.want_panels(&[PanelKind::Assistant]);

    assert_eq!(rig.env.runner.count_of(LOAD), 0);
}

#[test]
fn one_change_at_a_time() {
    let mut rig = Rig::shown(Some(ON));
    rig.env.vm.assistant_request(&AssistantRequest::TurnOff);
    assert!(rig.view().busy);
    assert!(
        rig.items("en")
            .iter()
            .all(|item| { !matches!(item.kind, ItemKind::Button { .. } | ItemKind::Check { .. }) || !item.enabled })
    );

    rig.ask(AssistantRequest::RemoveFolder(r"D:\Photos".to_owned()));

    assert_eq!(rig.changes(), [AssistantChange::Enabled(false)]);
}

#[test]
fn a_change_that_is_not_saved_is_said_and_the_file_is_read_again() {
    let mut rig = Rig::shown(Some(ON));
    rig.store.failing.store(true, Ordering::SeqCst);

    rig.ask(AssistantRequest::TurnOff);

    assert_eq!(
        rig.view().problem.as_deref(),
        Some("The setting was not saved: disk is full")
    );
    assert!(rig.view().settings.enabled);
    assert_eq!(rig.store.loads.load(Ordering::SeqCst), 2);
}

#[test]
fn the_connection_texts_name_the_server_beside_the_app() {
    assert_eq!(
        claude_code_command(EXE),
        r#"claude mcp add --scope user photoreview -- "D:\App\PhotoReviewMcp.exe""#
    );
    let entry: serde_json::Value = serde_json::from_str(&claude_desktop_settings(EXE)).expect("JSON");
    assert_eq!(
        entry,
        serde_json::json!({"mcpServers": {"photoreview": {"command": EXE, "args": []}}})
    );
    assert!(claude_desktop_settings(EXE).contains('\n'));
}

#[test]
fn copying_says_what_happened() {
    let mut rig = Rig::shown(Some(ON));
    assert_eq!(
        rig.action("Copy command for Claude Code"),
        Some(PanelAction::Assistant(AssistantRequest::CopyClaudeCode))
    );

    // The test environment has no clipboard.
    rig.ask(AssistantRequest::CopyClaudeDesktop);

    assert_eq!(rig.env.vm.status_text(), "Could not copy.");
    assert!(rig.changes().is_empty());
}

#[test]
fn without_the_server_program_the_copy_buttons_are_a_text() {
    let mut rig = Rig::closed(Some(ON), None);
    rig.show();
    let items = rig.items("en");

    assert!(!buttons(&items).iter().any(|text| text.starts_with("Copy")));
    let said: Vec<&str> = items.iter().filter_map(said).collect();
    assert!(said.join(" ").contains("PhotoReviewMcp.exe is missing beside the app."));
}

/// Every text of a row fits its row; returns how many rows were looked at.
fn assert_rows_fit(items: &[SceneItem], language: &str) -> usize {
    let mut rows = 0;
    for item in items.iter().filter(|item| item.id.index != HEADER_INDEX) {
        let width = match item.kind {
            // The box and its gap, as the painter leaves them.
            ItemKind::Check { .. } => item.rect.width - 18.0,
            _ => item.rect.width,
        };
        let text = said(item).expect("a text");
        let needed = f64::from(u32::try_from(text.chars().count()).expect("short")) * CHAR_WIDTH;
        assert!(needed <= width, "{language}: {text}");
        assert!(
            item.rect.x >= 0.0 && item.rect.x + item.rect.width <= 240.0,
            "{language}: {text}"
        );
        rows += 1;
    }
    rows
}

#[test]
fn every_row_fits_a_narrow_column_in_both_languages() {
    let long = format!(r"D:\{}", "a".repeat(297));
    let with_folder = format!(
        r#"{{"version":1,"enabled":true,"folders":["{}"]}}"#,
        long.replace('\\', r"\\")
    );
    for language in ["en", "vi"] {
        for (json, exe) in [
            (None, Some(EXE)),
            (Some(with_folder.as_str()), Some(EXE)),
            (Some(r#"{"version":1,"enabled":true}"#), None),
            (Some("damaged"), Some(EXE)),
        ] {
            let mut rig = Rig::closed(json, exe);
            rig.env.format.use_language(language == "vi");
            rig.show();
            assert!(assert_rows_fit(&rig.items(language), language) > 0);
        }
        let mut rig = Rig::shown(Some(ON));
        rig.env.format.use_language(language == "vi");
        rig.pick(r"D:\");
        rig.ask(AssistantRequest::AddFolder);
        assert!(rig.view().problem.is_some());
        assert_rows_fit(&rig.items(language), language);
    }
}

#[test]
fn a_folder_can_be_removed_while_access_is_off() {
    let off = r#"{"version":1,"folders":["D:\\Private"]}"#;
    let mut rig = Rig::shown(Some(off));
    assert_eq!(buttons(&rig.items("en")).last(), Some(&"Remove"));
    assert!(rig.items("en").iter().any(|item| said(item) == Some(r"D:\Private")));

    let action = rig.action("Remove").expect("the button does something");
    panels::apply(&mut rig.env.vm, &action);
    rig.env.settle();

    assert!(rig.questions().is_empty());
    assert_eq!(rig.changes(), [AssistantChange::RemoveFolder(r"D:\Private".to_owned())]);
    let settings = rig.store.file.load().settings;
    assert!(settings.folders.is_empty() && !settings.enabled);
}

#[test]
fn ratings_that_are_off_are_said_while_changes_are_allowed() {
    let writes = r#"{"version":1,"enabled":true,"allowWrites":true,"folders":["D:\\Photos"]}"#;
    let kept_off = r#"{"version":1,"allowWrites":true,"folders":["D:\\Photos"]}"#;
    let note = |rig: &Rig, language: &str, start: &str| {
        rig.items(language)
            .iter()
            .any(|item| said(item).is_some_and(|text| text.starts_with(start)))
    };
    for (json, ratings, said_so) in [
        (writes, false, true),
        (writes, true, false),
        (ON, false, false),
        (kept_off, false, false),
    ] {
        let mut rig = Rig::shown(Some(json));
        if ratings {
            rig.ratings_on();
        }

        assert_eq!(note(&rig, "en", "Ratings are off"), said_so, "{json} {ratings}");
        assert_eq!(note(&rig, "vi", "Xếp hạng đang tắt"), said_so, "{json} {ratings}");
        assert_rows_fit(&rig.items("en"), "en");
        assert_rows_fit(&rig.items("vi"), "vi");
    }
}

#[test]
fn the_classic_layout_has_no_assistant_panel() {
    let shown = |layout, module| {
        let chrome = Chrome {
            settings: WorkspaceSettings {
                layout,
                ..WorkspaceSettings::default()
            },
            module,
            view: WorkspaceView::Loupe,
            fullscreen: false,
            wanted_side: None,
        };
        let size = SizeD {
            width: 1024.0,
            height: 720.0,
        };
        panels::visible(&chrome, &compute(size, 1.0, &chrome))
    };
    for module in [WorkspaceModule::Library, WorkspaceModule::Develop] {
        assert!(shown(LayoutChoice::Workspace, module).contains(&PanelKind::Assistant));
        assert!(!shown(LayoutChoice::Classic, module).contains(&PanelKind::Assistant));
    }
}

// ---- the changes of the assistant -------------------------------------------------------------------------------------

/// `ReplaceFileW` in miniature (two renames), on files of the test root only.
struct RenameReplacer;

impl FileReplacer for RenameReplacer {
    fn is_read_only(&self, path: &Path) -> io::Result<bool> {
        Ok(std::fs::metadata(path)?.permissions().readonly())
    }

    fn replace(&self, target: &Path, replacement: &Path, displaced: &Path) -> io::Result<()> {
        std::fs::rename(target, displaced)?;
        std::fs::rename(replacement, target)
    }
}

/// The panel with ratings on and the writer the server's changes are made with.
struct Changes {
    rig: Rig,
    writer: Arc<SidecarMetadataWriter>,
}

impl Changes {
    fn new() -> Self {
        let mut rig = Rig::shown(Some(ON));
        let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
        let backups = BackupStore::new(Arc::clone(&file_system), rig.root.path().join("xmp-backup"), 1 << 24);
        let writer = SidecarWriter::new(
            Arc::clone(&file_system),
            Arc::new(RenameReplacer),
            Arc::new(SystemClock),
            backups,
        );
        let writer = Arc::new(SidecarMetadataWriter::new(
            file_system,
            writer,
            Box::new(LabelNames::default),
        ));
        rig.env.vm.set_metadata_writer(writer.clone(), true);
        Self { rig, writer }
    }

    /// A RAW that exists.
    fn photo(&self, name: &str) -> String {
        let folder = self.rig.root.path().join("photos");
        std::fs::create_dir_all(&folder).expect("folder");
        let path = folder.join(name);
        std::fs::write(&path, b"raw").expect("photo");
        path.to_str().expect("path").to_owned()
    }

    fn write(&self, photo: &str, change: &XmpChange) -> ChangeRecord {
        match self.writer.write(photo, change, None).expect("written") {
            Replaced::Value { previous, written } => ChangeRecord {
                previous: Some(previous),
                written,
                undone: false,
            },
            other => panic!("nothing was replaced: {other:?}"),
        }
    }

    /// One call of the assistant: made, and recorded as the server records it.
    fn assistant(&self, calls: &[(&str, Vec<XmpChange>)]) -> String {
        let photos = calls
            .iter()
            .map(|(photo, changes)| PhotoRecord {
                path: (*photo).to_owned(),
                state: PhotoState::Done,
                changes: changes.iter().map(|change| self.write(photo, change)).collect(),
                unknown: false,
            })
            .collect();
        self.record(EntryState::Done, DateTimeUtc::now(), photos, None)
    }

    fn record(
        &self,
        state: EntryState,
        time: DateTimeUtc,
        photos: Vec<PhotoRecord>,
        collection: Option<CollectionRecord>,
    ) -> String {
        let mut entry = Entry {
            id: String::new(),
            time,
            tool: "set_marks".to_owned(),
            state: EntryState::Writing,
            photos,
            collection,
        };
        self.rig.log.begin(&mut entry).expect("recorded");
        entry.state = state;
        self.rig.log.update(&entry).expect("recorded");
        entry.id
    }

    /// The panel comes on screen again and reads the list.
    fn reopen(&mut self) {
        self.rig.env.vm.want_panels(&[]);
        self.rig.show();
    }

    fn undo(&mut self, id: &str) {
        self.rig.ask(AssistantRequest::Undo(id.to_owned()));
    }

    fn values(&self, photo: &str) -> XmpMetadata {
        let sidecar = Path::new(photo).with_extension("xmp");
        let bytes = std::fs::read(sidecar).expect("sidecar");
        read(&bytes, &LabelNames::default()).expect("XMP")
    }

    fn stars(&self, photo: &str) -> u8 {
        self.values(photo).rating.map_or(0, Rating::stars)
    }

    fn status(&self) -> String {
        self.rig.env.vm.status_text()
    }

    fn row_status(&self, id: &str) -> LogStatus {
        let view = self.rig.view();
        let row = view.changes.iter().find(|row| row.id == id).expect("a row");
        row.what.as_ref().expect("readable").status
    }

    fn list_problem(&self) -> Option<String> {
        self.rig.view().changes_problem
    }
}

fn rating(stars: u8) -> XmpChange {
    XmpChange::Rating(Rating::new(stars).expect("stars"))
}

fn title(text: &str) -> XmpChange {
    XmpChange::Text(TextEdit {
        set: vec![(TextField::Title, vec![text.to_owned()])],
        only_if: Vec::new(),
    })
}

fn caption(text: &str) -> XmpChange {
    XmpChange::Text(TextEdit {
        set: vec![(TextField::Caption, vec![text.to_owned()])],
        only_if: Vec::new(),
    })
}

fn text_of(values: &XmpMetadata, field: TextField) -> Vec<String> {
    values
        .text
        .as_deref()
        .map_or_else(Vec::new, |text| text.get(field).to_vec())
}

#[test]
fn every_kind_of_value_goes_back_and_the_jpeg_is_not_touched() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let jpeg = Path::new(&photo).with_extension("jpg");
    std::fs::write(&jpeg, b"jpeg bytes").expect("jpeg");
    let words = XmpChange::Keywords(KeywordEdit {
        add: vec!["Hanoi".to_owned()],
        add_paths: vec!["Places|Hanoi".to_owned()],
        ..KeywordEdit::default()
    });
    let id = changes.assistant(&[(
        &photo,
        vec![
            rating(4),
            XmpChange::Flag(Flag::Picked),
            XmpChange::Label(Some(Label::Custom("Keep".to_owned()))),
            words,
            title("A title"),
            caption("A caption"),
        ],
    )]);
    let sidecar = Path::new(&photo).with_extension("xmp");
    assert!(
        std::fs::read_to_string(&sidecar)
            .expect("sidecar")
            .contains("Places|Hanoi")
    );
    changes.reopen();
    assert_eq!(changes.row_status(&id), LogStatus::Undoable);

    changes.undo(&id);

    let values = changes.values(&photo);
    assert_eq!(changes.stars(&photo), 0);
    assert!(values.flag.is_none_or(|flag| flag == Flag::Unflagged));
    assert_eq!(values.label, None);
    assert!(values.keywords.is_empty(), "{:?}", values.keywords);
    assert!(
        !std::fs::read_to_string(&sidecar)
            .expect("sidecar")
            .contains("Places|Hanoi")
    );
    assert!(text_of(&values, TextField::Title).is_empty());
    assert!(text_of(&values, TextField::Caption).is_empty());
    assert_eq!(std::fs::read(&jpeg).expect("jpeg"), b"jpeg bytes");
    assert_eq!(changes.status(), "Taken back 6, left as they are 0, failed 0.");
    assert_eq!(changes.row_status(&id), LogStatus::Undone);
    let question = &changes.rig.questions()[0];
    for part in [
        "1 photo",
        "photos",
        "rating: 0 \u{2192} 4",
        "Values changed since then are left as they are.",
    ] {
        assert!(question.contains(part), "{part}: {question}");
    }
}

#[test]
fn a_no_writes_nothing() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let id = changes.assistant(&[(&photo, vec![rating(5)])]);
    changes.reopen();
    changes.rig.answer(false);

    changes.undo(&id);

    assert_eq!(changes.stars(&photo), 5);
    assert_eq!(changes.rig.questions().len(), 1);
    assert_eq!(changes.row_status(&id), LogStatus::Undoable);
}

#[test]
fn a_second_click_while_one_runs_does_nothing() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let id = changes.assistant(&[(&photo, vec![rating(5)])]);
    changes.reopen();

    changes
        .rig
        .env
        .vm
        .assistant_request(&AssistantRequest::Undo(id.clone()));
    assert!(changes.rig.view().changes_busy);
    changes.undo(&id);

    assert_eq!(changes.rig.questions().len(), 1);
    assert_eq!(changes.status(), "Taken back 1, left as they are 0, failed 0.");
}

#[test]
fn a_value_the_user_set_later_is_kept() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let id = changes.assistant(&[(&photo, vec![rating(5)])]);
    changes.write(&photo, &rating(2));
    changes.reopen();

    changes.undo(&id);

    assert_eq!(changes.stars(&photo), 2);
    assert_eq!(changes.status(), "Taken back 0, left as they are 1, failed 0.");
    assert_eq!(changes.row_status(&id), LogStatus::Undone);
}

#[test]
fn the_newer_change_of_a_value_goes_first_and_the_users_value_between_survives() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let first = changes.assistant(&[(&photo, vec![rating(5)])]);
    changes.write(&photo, &rating(3));
    let second = changes.assistant(&[(&photo, vec![rating(5)])]);
    changes.reopen();

    changes.undo(&first);
    assert_eq!(changes.list_problem().as_deref(), Some("Undo the newer change first."));
    assert!(changes.rig.questions().is_empty());
    assert_eq!(changes.stars(&photo), 5);

    changes.undo(&second);
    assert_eq!(changes.stars(&photo), 3);
    changes.undo(&first);

    assert_eq!(changes.stars(&photo), 3);
    assert_eq!(changes.status(), "Taken back 0, left as they are 1, failed 0.");
}

#[test]
fn a_newer_change_of_another_field_does_not_block() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let first = changes.assistant(&[(&photo, vec![title("One")])]);
    changes.assistant(&[(&photo, vec![caption("Two")])]);
    changes.reopen();

    changes.undo(&first);

    let values = changes.values(&photo);
    assert!(text_of(&values, TextField::Title).is_empty());
    assert_eq!(text_of(&values, TextField::Caption), ["Two"]);
}

#[test]
fn a_newer_change_is_seen_on_the_fresh_list_after_the_question() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let first = changes.assistant(&[(&photo, vec![rating(4)])]);
    changes.reopen();
    // Recorded after the panel read its list.
    changes.assistant(&[(&photo, vec![rating(5)])]);

    changes.undo(&first);

    assert_eq!(changes.rig.questions().len(), 1);
    assert_eq!(changes.list_problem().as_deref(), Some("Undo the newer change first."));
    assert_eq!(changes.stars(&photo), 5);
}

#[test]
fn a_missing_photo_is_said_and_stays_on_offer() {
    let mut changes = Changes::new();
    let gone = changes.photo("gone.cr3");
    let here = changes.photo("here.cr3");
    let id = changes.assistant(&[(&gone, vec![rating(5)]), (&here, vec![rating(5)])]);
    std::fs::remove_file(&gone).expect("removed");
    changes.reopen();

    changes.undo(&id);

    assert_eq!(changes.stars(&here), 0);
    assert_eq!(
        changes.status(),
        "Taken back 1, left as they are 0, failed 0. Not found 1."
    );
    assert_eq!(changes.row_status(&id), LogStatus::Undoable);
}

#[test]
fn nothing_is_asked_with_ratings_off_or_while_a_file_action_runs() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let id = changes.assistant(&[(&photo, vec![rating(5)])]);
    changes.reopen();

    changes.rig.env.vm.set_rating_enabled(false);
    changes.undo(&id);
    changes.rig.env.vm.set_rating_enabled(true);
    let mut held = None;
    assert!(changes.rig.env.gate.run_exclusive(|turn| held = Some(turn)));
    changes.undo(&id);
    if let Some(turn) = held {
        turn.finish();
    }

    assert!(changes.rig.questions().is_empty());
    assert_eq!(changes.stars(&photo), 5);
}

#[test]
fn a_window_close_waits_for_the_writes() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let id = changes.assistant(&[(&photo, vec![rating(5)])]);
    changes.reopen();
    changes.rig.env.vm.assistant_request(&AssistantRequest::Undo(id));
    let closed = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&closed);

    let ran_now = changes
        .rig
        .env
        .vm
        .when_file_action_idle(Box::new(move || flag.store(true, Ordering::SeqCst)));

    assert!(!ran_now);
    assert!(!closed.load(Ordering::SeqCst));
    changes.rig.env.settle();
    assert!(closed.load(Ordering::SeqCst));
    assert_eq!(changes.stars(&photo), 0);
}

#[test]
fn unreadable_and_unfinished_entries_say_so() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let earlier = changes.write(&photo, &rating(2));
    let record = changes.write(&photo, &rating(5));
    let two_hours_ago = DateTimeUtc::now()
        .checked_add_ticks(-7_200 * TICKS_PER_SECOND)
        .expect("a time");
    let older = changes.record(
        EntryState::Done,
        two_hours_ago,
        vec![PhotoRecord {
            path: photo.clone(),
            state: PhotoState::Done,
            changes: vec![earlier],
            unknown: false,
        }],
        None,
    );
    let hour_ago = DateTimeUtc::now()
        .checked_add_ticks(-3_600 * TICKS_PER_SECOND)
        .expect("a time");
    let done_photo = PhotoRecord {
        path: photo.clone(),
        state: PhotoState::Done,
        changes: vec![record],
        unknown: false,
    };
    let trying = PhotoRecord {
        state: PhotoState::Trying,
        ..PhotoRecord::waiting(changes.photo("b.cr3"))
    };
    let old = changes.record(EntryState::Writing, hour_ago, vec![done_photo, trying.clone()], None);
    let young = changes.record(EntryState::Writing, DateTimeUtc::now(), vec![trying], None);
    let damaged = "20200101T0000000000000Z-0000000001-0000000000.json";
    std::fs::write(
        changes.rig.root.path().join("data/assistant-changes").join(damaged),
        "x",
    )
    .expect("damaged");
    changes.reopen();

    assert_eq!(changes.row_status(&old), LogStatus::Unknown { undoable: true });
    assert_eq!(changes.row_status(&young), LogStatus::Unknown { undoable: false });
    let items = changes.rig.items("en");
    let undo = buttons(&items).iter().filter(|text| **text == "Undo…").count();
    assert_eq!(undo, 2);
    let said: Vec<&str> = items.iter().filter_map(said).collect();
    assert!(said.join(" ").contains("One entry cannot be read."), "{said:?}");
    assert!(
        said.join(" ").contains("Result unknown: check these photos."),
        "{said:?}"
    );

    changes.undo(&young);
    assert!(changes.rig.questions().is_empty());
    changes.undo(&old);

    assert_eq!(changes.stars(&photo), 2);
    assert_eq!(changes.row_status(&old), LogStatus::Unknown { undoable: false });
    let listed = changes.rig.log.list().expect("list");
    let marked = listed
        .iter()
        .find(|listed| listed.id == old)
        .and_then(|listed| listed.entry.as_ref());
    assert!(marked.expect("entry").photos[0].changes[0].undone);

    // The newer entry is taken back, so it holds the older one no longer.
    changes.undo(&older);

    assert_eq!(changes.list_problem(), None);
    assert_eq!(changes.stars(&photo), 0);
}

#[test]
fn an_undone_entry_and_the_heading_in_both_languages() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let id = changes.assistant(&[(&photo, vec![rating(5)])]);
    changes.reopen();
    assert_eq!(
        changes.rig.action("Undo…"),
        Some(PanelAction::Assistant(AssistantRequest::Undo(id.clone())))
    );
    changes.undo(&id);

    for (language, heading, undone) in [
        ("en", "Changes by the assistant", "Undone"),
        ("vi", "Thay đổi của trợ lý", "Đã hoàn tác"),
    ] {
        let items = changes.rig.items(language);
        let said: Vec<&str> = items.iter().filter_map(said).collect();
        assert!(said.contains(&heading), "{said:?}");
        assert!(said.contains(&undone), "{said:?}");
        assert!(!said.contains(&"Undo…") && !said.contains(&"Hoàn tác…"), "{said:?}");
    }
}

#[test]
fn long_and_hostile_names_are_cleaned_and_fit() {
    let mut changes = Changes::new();
    let folder = format!("D:\\{}\u{202e}evil", "f".repeat(300));
    let record = ChangeRecord {
        previous: None,
        written: XmpChange::Keywords(KeywordEdit::adding(vec![format!("\u{202e}{}", "w".repeat(300))])),
        undone: false,
    };
    let photo = PhotoRecord {
        path: format!("{folder}\\a.cr3"),
        state: PhotoState::Done,
        changes: vec![record],
        unknown: false,
    };
    changes.record(EntryState::Done, DateTimeUtc::now(), vec![photo], None);
    let collection = CollectionRecord {
        name: format!("\u{202e}{}", "n".repeat(300)),
        added: vec!["D:\\a.cr3".to_owned()],
        removed: Vec::new(),
        created: false,
        undone: false,
    };
    changes.record(EntryState::Done, DateTimeUtc::now(), Vec::new(), Some(collection));
    changes.reopen();

    for language in ["en", "vi"] {
        let items = changes.rig.items(language);
        assert!(items.iter().filter_map(said).all(|text| !text.contains('\u{202e}')));
        assert!(assert_rows_fit(&items, language) > 0);
    }
}

#[test]
fn members_go_back_and_a_collection_that_is_gone_is_skipped() {
    let mut changes = Changes::new();
    let file = changes.rig.root.path().join("collections.json");
    let store = Arc::new(CollectionStore::new(Arc::new(PhysicalFileSystem), file));
    changes.rig.env.vm.set_collection_store(Arc::clone(&store));
    let (old, new) = ("D:\\old.cr3".to_owned(), "D:\\new.cr3".to_owned());
    store.add("Trip", std::slice::from_ref(&new)).expect("added");
    let record = CollectionRecord {
        name: "Trip".to_owned(),
        added: vec![new],
        removed: vec![old.clone()],
        created: true,
        undone: false,
    };
    let id = changes.record(EntryState::Done, DateTimeUtc::now(), Vec::new(), Some(record.clone()));
    changes.reopen();

    changes.undo(&id);

    let list = store.load().expect("collections");
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].members, [old]);
    assert_eq!(changes.status(), "Taken back 2, left as they are 0, failed 0.");
    assert_eq!(changes.row_status(&id), LogStatus::Undone);

    let gone = changes.record(EntryState::Done, DateTimeUtc::now(), Vec::new(), Some(record));
    store.delete("Trip").expect("deleted");
    changes.reopen();
    changes.undo(&gone);

    assert!(store.load().expect("collections").is_empty());
    assert_eq!(changes.status(), "Skipped: the collection is gone or was renamed.");
}

#[test]
fn clearing_asks_and_keeps_what_has_not_ended() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let ended = changes.assistant(&[(&photo, vec![rating(5)])]);
    let open = changes.record(
        EntryState::Writing,
        DateTimeUtc::now(),
        vec![PhotoRecord::waiting(photo.clone())],
        None,
    );
    changes.reopen();
    let ids = |changes: &Changes| -> Vec<String> {
        let list = changes.rig.log.list().expect("list");
        list.into_iter().map(|listed| listed.id).collect()
    };

    changes.rig.answer(false);
    changes.rig.ask(AssistantRequest::ClearList);
    assert_eq!(ids(&changes), [open.clone(), ended]);

    changes.rig.answer(true);
    changes.rig.ask(AssistantRequest::ClearList);

    assert_eq!(ids(&changes), [open]);
    assert_eq!(changes.rig.view().changes.len(), 1);
    assert!(!changes.rig.view().clearable);
    assert_eq!(changes.stars(&photo), 5);
}

/// A record of one photo of a call, as made by hand.
fn recorded(path: &str, state: PhotoState, changes: Vec<ChangeRecord>) -> PhotoRecord {
    PhotoRecord {
        path: path.to_owned(),
        state,
        changes,
        unknown: false,
    }
}

fn seconds_ago(seconds: i64) -> DateTimeUtc {
    DateTimeUtc::now()
        .checked_add_ticks(-seconds * TICKS_PER_SECOND)
        .expect("a time")
}

#[test]
fn clearing_keeps_what_holds_back_an_unfinished_entry() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let other = changes.photo("b.cr3");
    let record = changes.write(&photo, &rating(5));
    let open = changes.record(
        EntryState::Writing,
        seconds_ago(3_600),
        vec![recorded(&photo, PhotoState::Done, vec![record])],
        None,
    );
    changes.write(&photo, &rating(3));
    let newer = changes.assistant(&[(&photo, vec![rating(5)])]);
    changes.assistant(&[(&other, vec![rating(5)])]);
    changes.reopen();

    changes.rig.ask(AssistantRequest::ClearList);

    let left: Vec<String> = changes
        .rig
        .log
        .list()
        .expect("list")
        .into_iter()
        .map(|listed| listed.id)
        .collect();
    assert_eq!(left, [newer, open.clone()]);
    assert!(!changes.rig.view().clearable);
    changes.undo(&open);
    assert_eq!(changes.list_problem().as_deref(), Some("Undo the newer change first."));
    assert_eq!(changes.stars(&photo), 5);
}

#[test]
fn a_photo_a_dead_call_was_writing_holds_back_older_entries() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    let record = changes.write(&photo, &rating(5));
    let first = changes.record(
        EntryState::Done,
        seconds_ago(7_200),
        vec![recorded(&photo, PhotoState::Done, vec![record])],
        None,
    );
    changes.write(&photo, &rating(3));
    // Written, but the call ended before it recorded the result.
    changes.write(&photo, &rating(5));
    changes.record(
        EntryState::Writing,
        seconds_ago(3_600),
        vec![recorded(&photo, PhotoState::Trying, Vec::new())],
        None,
    );
    changes.reopen();

    changes.undo(&first);

    assert!(changes.rig.questions().is_empty());
    assert_eq!(changes.stars(&photo), 5);
    let problem = changes.list_problem().expect("said");
    assert!(problem.contains("without recording it"), "{problem}");
}

#[test]
fn a_list_that_can_be_read_again_takes_the_message_away() {
    let mut changes = Changes::new();
    let photo = changes.photo("a.cr3");
    changes.assistant(&[(&photo, vec![rating(5)])]);
    // A folder in the place of the lock file cannot be opened.
    let lock_file = changes.rig.root.path().join("data/assistant-changes/log.lock");
    std::fs::remove_file(&lock_file).expect("lock file");
    std::fs::create_dir(&lock_file).expect("folder");
    changes.reopen();
    assert_eq!(
        changes.list_problem().as_deref(),
        Some("The list of changes cannot be read now.")
    );

    std::fs::remove_dir(&lock_file).expect("removed");
    changes.reopen();

    assert_eq!(changes.list_problem(), None);
    assert_eq!(changes.rig.view().changes.len(), 1);
}

#[test]
fn words_that_are_not_named_are_counted_and_still_compared() {
    let mut changes = Changes::new();
    changes.rig.answer(false);
    let words = |last: &str| -> Vec<String> {
        let mut words: Vec<String> = (0..24).map(|number| format!("word{number}")).collect();
        words.push(last.to_owned());
        words
    };
    let record = |last: &str| ChangeRecord {
        previous: None,
        written: XmpChange::Keywords(KeywordEdit::adding(words(last))),
        undone: false,
    };
    let (one, two) = (changes.photo("a.cr3"), changes.photo("b.cr3"));
    let same = changes.record(
        EntryState::Done,
        seconds_ago(60),
        vec![recorded(&one, PhotoState::Done, vec![record("x")])],
        None,
    );
    let differing = changes.record(
        EntryState::Done,
        DateTimeUtc::now(),
        vec![
            recorded(&two, PhotoState::Done, vec![record("x")]),
            recorded(&changes.photo("c.cr3"), PhotoState::Done, vec![record("y")]),
        ],
        None,
    );
    changes.reopen();

    changes.undo(&same);
    changes.undo(&differing);

    let questions = changes.rig.questions();
    assert_eq!(questions.len(), 2);
    assert!(questions[0].contains("+word9, +15 more"), "{questions:?}");
    assert!(questions[1].contains("keywords: several values"), "{questions:?}");
}

#[test]
fn a_photo_that_is_gone_stops_holding_back_the_others() {
    let mut changes = Changes::new();
    let gone = changes.photo("gone.cr3");
    let here = changes.photo("here.cr3");
    let first = changes.assistant(&[(&gone, vec![rating(4)]), (&here, vec![rating(4)])]);
    let second = changes.assistant(&[(&gone, vec![rating(5)])]);
    std::fs::remove_file(&gone).expect("removed");
    changes.reopen();

    changes.undo(&first);
    assert_eq!(changes.list_problem().as_deref(), Some("Undo the newer change first."));
    changes.undo(&second);
    assert_eq!(
        changes.status(),
        "Taken back 0, left as they are 0, failed 0. Not found 1."
    );
    changes.undo(&first);

    assert_eq!(changes.stars(&here), 0);
    assert_eq!(
        changes.status(),
        "Taken back 1, left as they are 0, failed 0. Not found 1."
    );
}

#[test]
fn a_photo_that_came_back_is_not_written_over_a_newer_change() {
    let mut changes = Changes::new();
    let gone = changes.photo("gone.cr3");
    let here = changes.photo("here.cr3");
    let first = changes.assistant(&[(&gone, vec![rating(5)]), (&here, vec![rating(5)])]);
    changes.write(&gone, &rating(3));
    let second = changes.assistant(&[(&gone, vec![rating(5)])]);
    std::fs::remove_file(&gone).expect("removed");
    changes.reopen();
    changes.undo(&second);
    std::fs::write(&gone, b"raw").expect("back");

    changes.undo(&first);

    assert_eq!(changes.stars(&gone), 5);
    assert_eq!(changes.stars(&here), 0);
    assert_eq!(
        changes.status(),
        "Taken back 1, left as they are 0, failed 0. Not found 1."
    );
    let listed = changes.rig.log.list().expect("list");
    let entry = listed
        .iter()
        .find(|listed| listed.id == first)
        .and_then(|listed| listed.entry.as_ref())
        .expect("the first call");
    assert!(!entry.photos[0].changes[0].undone);
}

#[test]
fn a_photo_a_dead_call_was_writing_does_not_hold_back_the_others() {
    let mut changes = Changes::new();
    let held = changes.photo("a.cr3");
    let free = changes.photo("b.cr3");
    let photos = [&held, &free]
        .map(|photo| recorded(photo, PhotoState::Done, vec![changes.write(photo, &rating(5))]))
        .to_vec();
    let first = changes.record(EntryState::Done, seconds_ago(7_200), photos, None);
    changes.record(
        EntryState::Writing,
        seconds_ago(3_600),
        vec![recorded(&held, PhotoState::Trying, Vec::new())],
        None,
    );
    changes.reopen();

    changes.undo(&first);

    assert_eq!(changes.stars(&held), 5);
    assert_eq!(changes.stars(&free), 0);
    assert_eq!(changes.status(), "Taken back 1, left as they are 1, failed 0.");
    assert_eq!(changes.row_status(&first), LogStatus::Undoable);

    changes.undo(&first);

    assert_eq!(changes.rig.questions().len(), 1);
    let problem = changes.list_problem().expect("said");
    assert!(problem.contains("without recording it"), "{problem}");
    assert_eq!(changes.stars(&held), 5);
}

#[test]
fn the_tools_menu_switches_access_off_without_a_question_and_without_the_panel() {
    let mut rig = Rig::closed(Some(ON), Some(EXE));
    assert!(
        rig.env.vm.assistant_off_switch().is_some(),
        "not read yet: it may be on"
    );

    rig.env.vm.turn_assistant_off();
    rig.env.settle();

    assert!(rig.questions().is_empty());
    assert_eq!(rig.changes(), [AssistantChange::Enabled(false)]);
    assert_eq!(rig.env.vm.status_text(), "Assistant access is off.");
    assert_eq!(rig.env.vm.assistant_off_switch(), None);
}

#[test]
fn the_startup_read_takes_the_off_switch_away_while_access_is_off() {
    let mut rig = Rig::closed(None, Some(EXE));

    rig.env.vm.read_assistant_settings();
    rig.env.settle();

    assert_eq!(rig.env.vm.assistant_off_switch(), None);
    assert!(!rig.path.exists());
}
