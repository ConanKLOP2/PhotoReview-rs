//! Rust-only, no C# counterpart: assistant access to chosen folders (MCP). This is the only place that writes
//! `mcp-settings.json`: one change at a time, on a worker, read afresh from the file. Everything that lets an app see or
//! do more is asked first; switching something off is not. The list of what the assistant changed and its Undo are in
//! `assistant_undo`.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::Arc;

use pr_core::abstractions::FileSystem;
use pr_core::library::assistant_log::{AssistantLog, Listed};
use pr_core::settings::mcp_settings::{FolderRefusal, McpSettings, McpSettingsFile, check_folder};
use pr_core::text::untrusted::clean_text;

use super::assistant_undo::{LogRow, LogSettled, LogState};
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::assistant_texts::{self, AssistantText};
use crate::workspace::panels::PanelKind;

const LOAD_THREAD: &str = "PhotoReviewRs.AssistantLoad";
const SAVE_THREAD: &str = "PhotoReviewRs.AssistantSave";

/// Where the assistant access settings are kept. Both calls run on a worker thread.
pub trait AssistantStore: Send + Sync {
    fn load(&self) -> McpSettingsFile;
    /// Reads the file afresh, applies `change` and saves it. `named`: the settings a question named before a change
    /// that lets an app see or do more; when the file no longer holds them, nothing is saved.
    ///
    /// # Errors
    /// A file that must be left as it is, a folder that cannot be listed, or what the write gives.
    fn change(&self, change: &AssistantChange, named: Option<&McpSettings>) -> io::Result<AssistantSaved>;
}

/// What a change did. Both hold the file as it is now.
#[derive(Debug)]
pub enum AssistantSaved {
    Saved(McpSettingsFile),
    /// The file no longer held what the question named; it is left as it is.
    Outdated(McpSettingsFile),
}

/// One change of the settings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssistantChange {
    Enabled(bool),
    Pictures(bool),
    Writes(bool),
    Texts(bool),
    AddFolder(String),
    RemoveFolder(String),
}

/// [`AssistantStore`] over `mcp-settings.json`.
pub struct FileAssistantStore {
    pub file_system: Arc<dyn FileSystem>,
    pub path: PathBuf,
}

impl fmt::Debug for FileAssistantStore {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileAssistantStore").finish_non_exhaustive()
    }
}

impl AssistantStore for FileAssistantStore {
    fn load(&self) -> McpSettingsFile {
        McpSettingsFile::load(self.file_system.as_ref(), &self.path)
    }

    fn change(&self, change: &AssistantChange, named: Option<&McpSettings>) -> io::Result<AssistantSaved> {
        let mut file = self.load();
        // Another window or a hand edit may have changed the file behind the panel.
        if named.is_some_and(|named| *named != file.settings) {
            return Ok(AssistantSaved::Outdated(file));
        }
        let settings = &mut file.settings;
        match change {
            AssistantChange::Enabled(on) => settings.enabled = *on,
            AssistantChange::Pictures(on) => settings.allow_pictures = *on,
            AssistantChange::Writes(on) => settings.allow_writes = *on,
            AssistantChange::Texts(on) => settings.allow_texts = *on,
            AssistantChange::AddFolder(folder) => match check_folder(&settings.folders, folder) {
                Ok(folder) => settings.folders.push(folder),
                Err(FolderRefusal::AlreadyThere) => return Ok(AssistantSaved::Saved(file)),
                Err(_) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "the folder cannot be added to the list",
                    ));
                }
            },
            AssistantChange::RemoveFolder(folder) => settings.folders.retain(|listed| listed != folder),
        }
        if let Some(folder) = self.path.parent().filter(|folder| !folder.as_os_str().is_empty()) {
            self.file_system.create_directory(folder)?;
        }
        file.save(self.file_system.as_ref(), &self.path)?;
        Ok(AssistantSaved::Saved(file))
    }
}

/// What the composition root connects.
pub struct AssistantDeps {
    pub store: Arc<dyn AssistantStore>,
    /// What the server recorded of its changes. Read and written on workers only.
    pub log: Arc<AssistantLog>,
    /// The full path of the server program beside the app; `None` when it is not there.
    pub server_exe: Option<String>,
}

impl fmt::Debug for AssistantDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AssistantDeps").finish_non_exhaustive()
    }
}

/// What a worker of the assistant access reports.
#[derive(Debug)]
pub enum AssistantEvent {
    /// `request`: the newest load or change when this load was started; an older answer is dropped.
    Loaded {
        request: u64,
        file: McpSettingsFile,
    },
    Changed(Result<AssistantSaved, String>),
    /// The list of changes, newest first. `request`: as for `Loaded`.
    Listed {
        request: u64,
        entries: Result<Vec<Listed>, String>,
    },
    /// The list read again before an Undo writes.
    Checked(Result<Vec<Listed>, String>),
    Settled(LogSettled),
    Cleared {
        cleared: Result<(), String>,
        entries: Option<Vec<Listed>>,
    },
}

/// What a click of the panel asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AssistantRequest {
    TurnOn,
    TurnOff,
    Pictures(bool),
    Writes(bool),
    Texts(bool),
    AddFolder,
    RemoveFolder(String),
    CopyClaudeCode,
    CopyClaudeDesktop,
    /// Takes back the change of the entry with this id.
    Undo(String),
    ClearList,
}

/// What the panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssistantView {
    /// False for a file that cannot be read and is not overwritten.
    pub writable: bool,
    pub settings: McpSettings,
    /// A change is being saved.
    pub busy: bool,
    pub server_exe: bool,
    pub problem: Option<String>,
    /// The newest changes of the assistant.
    pub changes: Arc<[LogRow]>,
    /// An Undo or a Clear is running.
    pub changes_busy: bool,
    /// The list holds an ended entry.
    pub clearable: bool,
    pub changes_problem: Option<String>,
}

#[derive(Default)]
pub(super) struct AssistantState {
    pub(super) deps: Option<AssistantDeps>,
    pub(super) log: LogState,
    file: Option<McpSettingsFile>,
    /// The open panel was on screen at the last ask.
    shown: bool,
    changing: bool,
    /// The running change came from the Tools menu: its end is said on the status line.
    announce_off: bool,
    /// Counts the loads and changes started.
    request: u64,
    problem: Option<String>,
}

impl AssistantState {
    pub(super) fn is_idle(&self) -> bool {
        !self.changing && self.log.is_idle()
    }

    pub(super) fn undo_running(&self) -> bool {
        self.log.undo_running()
    }
}

/// The command that registers the server with Claude Code.
pub fn claude_code_command(server_exe: &str) -> String {
    format!("claude mcp add --scope user photoreview -- \"{server_exe}\"")
}

/// The entry for the settings file of Claude Desktop.
pub fn claude_desktop_settings(server_exe: &str) -> String {
    let value = serde_json::json!({"mcpServers": {"photoreview": {"command": server_exe, "args": []}}});
    format!("{value:#}")
}

/// A folder as a question or a row names it.
fn shown_folder(folder: &str) -> String {
    clean_text(folder, usize::MAX)
}

impl MainViewModel {
    /// Connects the assistant access panel; without it the panel has no items. Nothing is read here.
    pub fn set_assistant(&mut self, deps: AssistantDeps) {
        self.assistant.deps = Some(deps);
    }

    pub fn assistant_connected(&self) -> bool {
        self.assistant.deps.is_some()
    }

    /// Reads the file once at startup: the Tools menu of a layout without the panel offers the off switch only while
    /// access may be on.
    pub fn read_assistant_settings(&mut self) {
        self.load_assistant();
    }

    /// What the panel shows; `None` while nothing was read.
    pub fn assistant_view(&self) -> Option<AssistantView> {
        let deps = self.assistant.deps.as_ref()?;
        let file = self.assistant.file.as_ref()?;
        Some(AssistantView {
            writable: file.is_writable(),
            settings: file.settings.clone(),
            busy: self.assistant.changing,
            server_exe: deps.server_exe.is_some(),
            problem: self.assistant.problem.clone(),
            changes: Arc::clone(&self.assistant.log.rows),
            changes_busy: !self.assistant.log.is_idle(),
            clearable: self.assistant.log.clearable(),
            changes_problem: self.assistant.log.problem.clone(),
        })
    }

    /// Reads the file each time the open panel comes on screen.
    pub(crate) fn assistant_want(&mut self, visible: bool) -> ChangeSet {
        let came = visible && !self.assistant.shown;
        self.assistant.shown = visible;
        // A running change brings the file itself.
        if came && !self.assistant.changing {
            self.load_assistant();
        }
        if came {
            self.load_assistant_log();
        }
        ChangeSet::default()
    }

    fn load_assistant(&mut self) {
        let Some(deps) = &self.assistant.deps else {
            return;
        };
        let store = Arc::clone(&deps.store);
        self.assistant.request = self.assistant.request.wrapping_add(1);
        let request = self.assistant.request;
        let inbox = self.inbox.clone();
        self.runner.run(
            LOAD_THREAD,
            Box::new(move || {
                if let Some(file) = catch_job(|| Some(store.load()), |_| None) {
                    inbox.send(MainEvent::Assistant(AssistantEvent::Loaded { request, file }));
                }
            }),
        );
    }

    pub(super) fn handle_assistant_event(&mut self, event: AssistantEvent) -> ChangeSet {
        match event {
            AssistantEvent::Loaded { request, file } => {
                if request != self.assistant.request {
                    return ChangeSet::default();
                }
                self.assistant.file = Some(file);
            }
            AssistantEvent::Listed { request, entries } => return self.assistant_listed(request, entries),
            AssistantEvent::Checked(entries) => return self.assistant_checked(entries),
            AssistantEvent::Settled(settled) => return self.assistant_settled(settled),
            AssistantEvent::Cleared { cleared, entries } => return self.assistant_cleared(cleared, entries),
            AssistantEvent::Changed(result) => {
                self.assistant.changing = false;
                let mut said = ChangeSet::default();
                if std::mem::take(&mut self.assistant.announce_off) {
                    let code = self.assistant_language();
                    said = match &result {
                        Ok(_) => self.set_status_text(&assistant_texts::now_off(&code)),
                        Err(detail) => self.set_failure_status(&assistant_texts::not_saved(&code, detail)),
                    };
                }
                match result {
                    Ok(AssistantSaved::Saved(file)) => self.assistant.file = Some(file),
                    Ok(AssistantSaved::Outdated(file)) => {
                        self.assistant.file = Some(file);
                        let text = assistant_texts::text(&self.assistant_language(), AssistantText::Outdated);
                        self.assistant.problem = Some(text);
                    }
                    Err(detail) => {
                        let text = assistant_texts::not_saved(&self.assistant_language(), &detail);
                        self.assistant.problem = Some(text);
                        // The file may not be what the panel still shows.
                        self.load_assistant();
                    }
                }
                said.merge(self.note_panel_data(PanelKind::Assistant));
                return said;
            }
        }
        self.note_panel_data(PanelKind::Assistant)
    }

    /// The language of the Tools menu entry that switches assistant access off, in every layout and in Basic mode;
    /// `None` without the store or while the file, as last read, allows nothing. Not read yet: offered, as the access
    /// may be on.
    pub fn assistant_off_switch(&self) -> Option<String> {
        self.assistant.deps.as_ref()?;
        let may_be_on = self
            .assistant
            .file
            .as_ref()
            .is_none_or(|file| file.is_writable() && file.settings.enabled);
        (may_be_on && !self.assistant.changing).then(|| self.assistant_language())
    }

    /// Switches assistant access off. Nothing is asked: switching off gives an app less.
    pub fn turn_assistant_off(&mut self) -> ChangeSet {
        if self.is_closed || self.assistant.changing || self.assistant.deps.is_none() {
            return ChangeSet::default();
        }
        self.assistant.announce_off = true;
        self.change_assistant(AssistantChange::Enabled(false), None)
    }

    /// A click of the panel.
    pub fn assistant_request(&mut self, request: &AssistantRequest) -> ChangeSet {
        // The user's own commands: they need neither the settings file nor its switches.
        match request {
            AssistantRequest::Undo(id) => return self.ask_assistant_undo(id),
            AssistantRequest::ClearList => return self.ask_assistant_clear(),
            _ => {}
        }
        if self.is_closed || self.assistant.changing {
            return ChangeSet::default();
        }
        match request {
            AssistantRequest::CopyClaudeCode => return self.copy_for_assistant(claude_code_command),
            AssistantRequest::CopyClaudeDesktop => return self.copy_for_assistant(claude_desktop_settings),
            _ => {}
        }
        let Some(named) = self
            .assistant
            .file
            .as_ref()
            .filter(|file| file.is_writable())
            .map(|file| file.settings.clone())
        else {
            return ChangeSet::default();
        };
        let code = self.assistant_language();
        match request {
            AssistantRequest::TurnOn if !named.enabled => {
                let question = turn_on_question(&code, &named);
                if self.assistant_confirmed(&named, &question) {
                    return self.change_assistant(AssistantChange::Enabled(true), Some(named));
                }
            }
            AssistantRequest::TurnOff if named.enabled => {
                return self.change_assistant(AssistantChange::Enabled(false), None);
            }
            AssistantRequest::Pictures(on) if named.enabled && *on != named.allow_pictures => {
                let question = assistant_texts::text(&code, AssistantText::PicturesQuestion);
                if !*on || self.assistant_confirmed(&named, &question) {
                    return self.change_assistant(AssistantChange::Pictures(*on), on.then_some(named));
                }
            }
            AssistantRequest::Writes(on) if named.enabled && *on != named.allow_writes => {
                let question = assistant_texts::text(&code, AssistantText::WritesQuestion);
                if !*on || self.assistant_confirmed(&named, &question) {
                    return self.change_assistant(AssistantChange::Writes(*on), on.then_some(named));
                }
            }
            AssistantRequest::Texts(on) if named.enabled && *on != named.allow_texts => {
                let question = assistant_texts::text(&code, AssistantText::TextsQuestion);
                if !*on || self.assistant_confirmed(&named, &question) {
                    return self.change_assistant(AssistantChange::Texts(*on), on.then_some(named));
                }
            }
            AssistantRequest::AddFolder if named.enabled => return self.add_assistant_folder(&named),
            AssistantRequest::RemoveFolder(folder) if named.folders.contains(folder) => {
                return self.change_assistant(AssistantChange::RemoveFolder(folder.clone()), None);
            }
            _ => {}
        }
        ChangeSet::default()
    }

    fn add_assistant_folder(&mut self, named: &McpSettings) -> ChangeSet {
        let Some(picked) = self.pick_library_folder() else {
            return ChangeSet::default();
        };
        if !self.assistant_still(named) {
            return ChangeSet::default();
        }
        let code = self.assistant_language();
        match check_folder(&named.folders, &picked) {
            Ok(folder) => {
                let mut question = assistant_texts::folder_question(&code, &shown_folder(&folder));
                push_also_allowed(&code, named, &mut question);
                if self.assistant_confirmed(named, &question) {
                    return self.change_assistant(AssistantChange::AddFolder(folder), Some(named.clone()));
                }
                ChangeSet::default()
            }
            Err(refusal) => {
                self.assistant.problem = Some(assistant_texts::refusal(&code, refusal));
                self.note_panel_data(PanelKind::Assistant)
            }
        }
    }

    /// The window is open and the settings are still the ones a question named.
    fn assistant_still(&self, named: &McpSettings) -> bool {
        !self.is_closed
            && !self.assistant.changing
            && self
                .assistant
                .file
                .as_ref()
                .is_some_and(|file| file.is_writable() && file.settings == *named)
    }

    /// Asks; the dialog runs a nested message loop, so what the question named is checked again after it.
    fn assistant_confirmed(&self, named: &McpSettings, question: &str) -> bool {
        let title = assistant_texts::text(&self.assistant_language(), AssistantText::Section);
        self.dialog_service.show_confirmation(&title, question) && self.assistant_still(named)
    }

    fn change_assistant(&mut self, change: AssistantChange, named: Option<McpSettings>) -> ChangeSet {
        let Some(deps) = &self.assistant.deps else {
            return ChangeSet::default();
        };
        let store = Arc::clone(&deps.store);
        self.assistant.changing = true;
        self.assistant.problem = None;
        // A load still on its way holds what was there before.
        self.assistant.request = self.assistant.request.wrapping_add(1);
        let inbox = self.inbox.clone();
        self.runner.run(
            SAVE_THREAD,
            Box::new(move || {
                let result = catch_job(
                    || store.change(&change, named.as_ref()).map_err(|error| error.to_string()),
                    Err,
                );
                inbox.send(MainEvent::Assistant(AssistantEvent::Changed(result)));
            }),
        );
        self.note_panel_data(PanelKind::Assistant)
    }

    fn copy_for_assistant(&mut self, text_of: fn(&str) -> String) -> ChangeSet {
        let Some(exe) = self.assistant.deps.as_ref().and_then(|deps| deps.server_exe.as_deref()) else {
            return ChangeSet::default();
        };
        let copied = self.clipboard.try_set_text(&text_of(exe));
        let code = self.assistant_language();
        if copied {
            self.set_status_text(&assistant_texts::text(&code, AssistantText::Copied))
        } else {
            self.set_failure_status(&assistant_texts::text(&code, AssistantText::NotCopied))
        }
    }

    fn assistant_language(&self) -> String {
        self.with_ctx(|ctx| ctx.texts.code().to_owned())
    }
}

/// Names the folders, and what else was already allowed when access was switched off.
fn turn_on_question(code: &str, settings: &McpSettings) -> String {
    let folders = if settings.folders.is_empty() {
        assistant_texts::text(code, AssistantText::NoFolder)
    } else {
        let lines: Vec<String> = settings.folders.iter().map(|folder| shown_folder(folder)).collect();
        lines.join("\n")
    };
    let mut question = assistant_texts::turn_on_question(code, &folders);
    push_also_allowed(code, settings, &mut question);
    question
}

/// What a connected app may already do beyond seeing names and data.
fn push_also_allowed(code: &str, settings: &McpSettings, question: &mut String) {
    for (allowed, text) in [
        (settings.allow_pictures, AssistantText::AlsoPictures),
        (settings.allow_writes, AssistantText::AlsoWrites),
        (settings.allow_texts, AssistantText::AlsoTexts),
    ] {
        if allowed {
            question.push_str("\n\n");
            question.push_str(&assistant_texts::text(code, text));
        }
    }
}
