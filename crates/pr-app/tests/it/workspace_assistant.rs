//! The "Assistant access (MCP)" panel (view model level, no window). Rust-only, no C# counterpart. The settings file is
//! a real one under a `TempRoot`; a click is a request of the view model or a pointer outcome on an item of the panel.
//!
//! Not looked at: the window itself; a window close or changed settings while a question is open (the fake dialog
//! cannot reach the view model).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::metadata::SettingsMetadataWriter;
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::viewmodels::main::{
    AssistantChange, AssistantDeps, AssistantRequest, AssistantSaved, AssistantStore, AssistantView,
    FileAssistantStore, claude_code_command, claude_desktop_settings,
};
use pr_app::workspace::builder::{CHAR_WIDTH, HEADER_INDEX, PanelBuilder};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{Chrome, WorkspaceModule, WorkspaceView, compute};
use pr_app::workspace::panels::{self, PanelAction, PanelKind, PanelSnapshot, ShellSnapshot};
use pr_app::workspace::scene::{ItemKind, SceneItem, WidgetId};
use pr_core::abstractions::{FileReplacer, SystemClock};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::settings::mcp_settings::{McpSettings, McpSettingsFile};
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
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
    _root: TempRoot,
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
        env.vm.set_assistant(AssistantDeps {
            store: store.clone(),
            server_exe: server_exe.map(str::to_owned),
        });
        Self {
            env,
            store,
            path,
            _root: root,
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
