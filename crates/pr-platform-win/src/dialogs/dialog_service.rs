//! Port of `PhotoReview.Shell.Win32/Dialogs/Win32DialogService.cs` (172 lines: the `ISecondaryWindowPort` and `SecondaryWindowKind` declarations and the service) and
//! `SecondaryWindowPortHost.cs` (19 lines), baseline `d92d6aae`.
//!
//! `pr_core::abstractions::DialogService` for the Win32 shell (C-13): confirmations, messages and errors through `task_dialog`, the folder picker through
//! `folder_dialog::FolderPicker`, every other window through the lazily created `SecondaryWindowPort` (its implementation is `secondary_window_port`).
//! The WPF `SecondaryWindowFallback` (117 lines) is retired, so a missing port means "false / nothing happens".
use std::cell::{OnceCell, RefCell};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use pr_core::abstractions::{
    BatchReviewItem, DialogService, FormLogic, FormValues, Log, RenamePromptRequest, SettingsTarget, SkippedEntry,
};
use pr_core::edit::export_settings::{ExportDialogRequest, ExportDialogResult};
use pr_core::settings::external_editors::ExternalEditor;
use pr_core::settings::shortcuts::ReviewAction;
use pr_l10n::localizer::Localizer;

use super::file_dialog::{FileDialogFilter, NativeShellFileDialog, ShellFileDialog};
use super::folder_dialog::FolderPicker;
use super::native::external_editors_dialog::ExternalEditorsEdit;
use super::task_dialog::{NativeTaskDialogPort, TaskDialogKind, TaskDialogPort};
use crate::win32::messages::IDYES;
use crate::win32::structs::Hwnd;

/// C# `SecondaryWindowKind`: the windows a `SecondaryWindowPort` can run (the router asks `supports` per kind).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SecondaryWindowKind {
    Settings,
    Recovery,
    Diagnostics,
    Benchmark,
    SkippedFiles,
    BatchReview,
    ZoomPrompt,
    /// The Action profiles editor (modal, nestable in Settings).
    ActionProfiles,
    /// FEAT-EXTERNAL-EDITORS: the editors list and the two small dialogs of the context menu.
    ExternalEditors,
    /// FEAT-RENAME: the one-line box of "Rename..." / F2.
    RenamePrompt,
}

/// C# `ISecondaryWindowPort` (C-13b): the door to the secondary windows. Implemented by `secondary_window_port::SecondaryWindowRouter`; the tests use fakes.
/// Every method runs on the UI thread of the owner window. `owner` is the shell window's `HWND` (0 when it is gone).
///
/// Also `show_external_editors`, `prompt_add_external_editor`, `prompt_default_external_editor` (FEAT-EXTERNAL-EDITORS) and `PromptRename` (FEAT-RENAME): defaults `None`, C# default interface members.
pub trait SecondaryWindowPort {
    /// `true` when the user saved changes.
    fn show_settings(&self, owner: Hwnd, target: SettingsTarget) -> bool;
    fn show_recovery(&self, owner: Hwnd);
    fn show_diagnostics(&self, owner: Hwnd);
    /// C# `ShowBenchmark(nint, string? folder)`.
    fn show_benchmark(&self, owner: Hwnd, folder: Option<&Path>);
    fn show_skipped_files(&self, owner: Hwnd, entries: &[SkippedEntry]);
    /// `true` when the user confirmed the batch.
    fn show_batch_review(&self, owner: Hwnd, items: &[BatchReviewItem]) -> bool;
    /// The custom click-zoom prompt (`IZoomPromptService`); `None` when cancelled.
    fn prompt_custom_zoom(&self, owner: Hwnd, current_percent: i32) -> Option<i32>;
    /// C# default interface method (`true`): does this port run the window itself? The router asks to choose per window.
    fn supports(&self, _kind: SecondaryWindowKind) -> bool {
        true
    }
    /// The Action profiles editor. The edited list when the user applies, `None` when cancelled or when the port does not have it (C# default `null`).
    fn show_action_profiles(&self, _owner: Hwnd, _actions: &[ReviewAction]) -> Option<Vec<ReviewAction>> {
        None
    }
    /// FEAT-EXTERNAL-EDITORS: shows the editor manager; `None` means cancelled or unsupported.
    fn show_external_editors(
        &self,
        _owner: Hwnd,
        _editors: &[ExternalEditor],
        _default_id: Option<&str>,
    ) -> Option<ExternalEditorsEdit> {
        None
    }
    /// FEAT-EXTERNAL-EDITORS: prompts for an editor; `None` means cancelled or unsupported.
    fn prompt_add_external_editor(&self, _owner: Hwnd, _initial_folder: Option<&Path>) -> Option<ExternalEditor> {
        None
    }
    /// FEAT-EXTERNAL-EDITORS: prompts for the default editor ID.
    fn prompt_default_external_editor(
        &self,
        _owner: Hwnd,
        _editors: &[ExternalEditor],
        _current_id: Option<&str>,
    ) -> Option<String> {
        None
    }
    /// FEAT-RENAME (C# `PromptRename(nint, RenamePromptRequest)`): the modal one-line rename box over `owner`.
    /// The typed name part when accepted, `None` when cancelled or when the port does not have it (C# default `null`).
    fn prompt_rename(&self, _owner: Hwnd, _request: &RenamePromptRequest) -> Option<String> {
        None
    }
    /// Rust-only (L8): the modal one-line text box over `owner`; `None` when cancelled or when the port does not have it.
    fn prompt_text(&self, _owner: Hwnd, _title: &str, _label: &str, _initial: &str) -> Option<String> {
        None
    }
    /// Rust-only: [`prompt_text`](Self::prompt_text) that also takes a blank box, as `""`.
    fn prompt_text_allow_empty(&self, _owner: Hwnd, _title: &str, _label: &str, _initial: &str) -> Option<String> {
        None
    }
    /// Rust-only (E6): the modal export options dialog over `owner`; `None` as [`DialogService::show_export_options`].
    fn show_export_options(&self, _owner: Hwnd, _request: &ExportDialogRequest) -> Option<ExportDialogResult> {
        None
    }
    /// Rust-only: the modal form dialog over `owner`; `None` as [`DialogService::show_form`].
    fn show_form(&self, _owner: Hwnd, _title: &str, _logic: Rc<dyn FormLogic>) -> Option<FormValues> {
        None
    }
    /// C# `IDisposable.Dispose` of the router (`SecondaryWindowPortHost` calls it when the port was created): closes every secondary dialog that is still open. Default: nothing.
    fn dispose(&self) {}
}

/// The factory of the lazy port (the C# `Func<ISecondaryWindowPort?>`): may answer `None` (no port).
pub type PortFactory = Box<dyn FnOnce() -> Option<Rc<dyn SecondaryWindowPort>>>;

/// C# `Lazy<ISecondaryWindowPort?>`: the factory runs on the first `get`, at most once; its answer (a port or `None`) is kept. Shared (`Rc`) by the dialog service,
/// the zoom prompt service and the `SecondaryWindowPortHost`, like the one C# `Lazy` instance. Single-threaded (the UI thread), so a `OnceCell`.
pub struct LazySecondaryPort {
    factory: RefCell<Option<PortFactory>>,
    /// Rust only: while it answers `false` the factory has nothing to build from yet, so `get` answers `None` WITHOUT running the factory or keeping that answer.
    ready: Option<Box<dyn Fn() -> bool>>,
    value: OnceCell<Option<Rc<dyn SecondaryWindowPort>>>,
}

impl LazySecondaryPort {
    /// C# `new Lazy<ISecondaryWindowPort?>(factory)`.
    pub fn new(factory: PortFactory) -> Self {
        Self {
            factory: RefCell::new(Some(factory)),
            ready: None,
            value: OnceCell::new(),
        }
    }

    /// Like [`new`](Self::new), but the factory only runs once `ready()` is `true`; an earlier `get` answers `None` and is not kept (the Rust service
    /// graph is bound after the root is built, and a request in between must not lock the port at `None` for the whole session; C# resolved it through DI where the graph always exists).
    pub fn new_when_ready(ready: Box<dyn Fn() -> bool>, factory: PortFactory) -> Self {
        Self {
            factory: RefCell::new(Some(factory)),
            ready: Some(ready),
            value: OnceCell::new(),
        }
    }

    /// An already known answer (tests; the composition root when the router exists).
    pub fn from_value(port: Option<Rc<dyn SecondaryWindowPort>>) -> Self {
        let value = OnceCell::new();
        let _ = value.set(port);
        Self {
            factory: RefCell::new(None),
            ready: None,
            value,
        }
    }

    /// C# `Lazy.Value`: runs the factory once, then returns the kept answer. A factory that panics answers `None` like C# `Port()` (kept, never retried). A re-entrant `get` from inside the factory returns `None` (never panics, never runs it twice). Store the answer with `OnceCell::set`, never `get_or_init` (it panics on a re-entrant init).
    pub fn get(&self) -> Option<Rc<dyn SecondaryWindowPort>> {
        if let Some(value) = self.value.get() {
            return value.clone();
        }
        if let Some(ready) = &self.ready
            && !ready()
        {
            return None;
        }
        let factory = self.factory.borrow_mut().take();
        let factory = factory?;
        // C# `Port()` answers null when the factory throws: a panic is kept as `None` and the factory is not retried (it was taken above).
        let answer = catch_unwind(AssertUnwindSafe(factory)).unwrap_or(None);
        let _ = self.value.set(answer.clone());
        self.value.get().cloned().flatten()
    }

    /// C# `Lazy.IsValueCreated`.
    pub fn is_value_created(&self) -> bool {
        self.value.get().is_some()
    }
}

/// C# `SecondaryWindowPortHost`: owns the lazy port; `dispose` (the container, or `ShellStartup` before the owner window is destroyed) closes every secondary dialog
/// still open, only when the port was already created (it never creates one just to close it). UI thread.
pub struct SecondaryWindowPortHost {
    pub port: Rc<LazySecondaryPort>,
}

impl SecondaryWindowPortHost {
    pub fn new(port: Rc<LazySecondaryPort>) -> Self {
        Self { port }
    }

    /// C# `Dispose`.
    pub fn dispose(&self) {
        if self.port.is_value_created() {
            if let Some(port) = self.port.get() {
                port.dispose();
            }
        }
    }
}

/// C# `Win32DialogService : IDialogService`.
pub struct Win32DialogService {
    owner: Box<dyn Fn() -> Hwnd>,
    task_dialogs: Box<dyn TaskDialogPort>,
    folder_picker: FolderPicker,
    secondary: Rc<LazySecondaryPort>,
    localizer: Box<dyn Fn() -> Arc<Localizer>>,
    log: Option<Arc<dyn Log>>,
}

impl Win32DialogService {
    /// C# public ctor (`NativeTaskDialogPort` for the message boxes). The pick-folder title comes from `Localizer::current()` at call time.
    pub fn new(owner: Box<dyn Fn() -> Hwnd>, folder_picker: FolderPicker, secondary: Rc<LazySecondaryPort>) -> Self {
        Self::with_task_dialogs(owner, Box::new(NativeTaskDialogPort::new()), folder_picker, secondary)
    }

    /// C# internal ctor: the task-dialog seam is injected.
    pub fn with_task_dialogs(
        owner: Box<dyn Fn() -> Hwnd>,
        task_dialogs: Box<dyn TaskDialogPort>,
        folder_picker: FolderPicker,
        secondary: Rc<LazySecondaryPort>,
    ) -> Self {
        Self {
            owner,
            task_dialogs,
            folder_picker,
            secondary,
            localizer: Box::new(Localizer::current),
            log: None,
        }
    }

    /// Replaces the localizer source (tests choose the language without global state).
    pub fn with_localizer(self, localizer: Box<dyn Fn() -> Arc<Localizer>>) -> Self {
        Self { localizer, ..self }
    }

    /// Where a real `pick_folder` failure (the C# `COMException` escaping `PickFolder`) is written.
    pub fn with_log(self, log: Arc<dyn Log>) -> Self {
        Self { log: Some(log), ..self }
    }

    /// C# `ShowBatchReview(IReadOnlyList<string> paths)`: the path-only overload, every item with an unknown length (`BatchReviewItem { length: None }`).
    pub fn show_batch_review_paths(&self, paths: &[PathBuf]) -> bool {
        let items = paths
            .iter()
            .map(|path| BatchReviewItem {
                path: path.clone(),
                length: None,
            })
            .collect::<Vec<_>>();
        self.show_batch_review(&items)
    }
}

impl DialogService for Win32DialogService {
    fn show_confirmation(&self, title: &str, message: &str) -> bool {
        self.task_dialogs
            .show((self.owner)(), title, message, TaskDialogKind::Confirmation)
            == IDYES
    }

    fn show_message(&self, title: &str, message: &str) {
        let _ = self
            .task_dialogs
            .show((self.owner)(), title, message, TaskDialogKind::Information);
    }

    fn show_error(&self, title: &str, message: &str) {
        let _ = self
            .task_dialogs
            .show((self.owner)(), title, message, TaskDialogKind::Error);
    }

    fn pick_folder(&self, initial_folder: Option<&Path>) -> Option<PathBuf> {
        let title = (self.localizer)().get(pr_l10n::keys::DIALOG_PICK_FOLDER_TITLE);
        match self.folder_picker.pick(&title, initial_folder.and_then(Path::to_str)) {
            Ok(Some(path)) => Some(PathBuf::from(path)),
            Ok(None) => None,
            Err(error) => {
                if let Some(log) = &self.log {
                    log.error("Folder dialog failed", Some(&error));
                }
                None
            }
        }
    }

    fn pick_file(&self, title: &str, extension: &str) -> Option<PathBuf> {
        let pattern = format!("*.{extension}");
        let filter = FileDialogFilter {
            name: pattern.clone(),
            pattern,
        };
        match NativeShellFileDialog::new().pick_open_file((self.owner)(), title, &[filter], None) {
            Ok(path) => path.map(PathBuf::from),
            Err(error) => {
                if let Some(log) = &self.log {
                    log.error("File dialog failed", Some(&error));
                }
                None
            }
        }
    }

    fn show_batch_review(&self, items: &[BatchReviewItem]) -> bool {
        let Some(port) = self.secondary.get() else {
            return false;
        };
        port.show_batch_review((self.owner)(), items)
    }

    fn show_recovery(&self) {
        if let Some(port) = self.secondary.get() {
            port.show_recovery((self.owner)());
        }
    }

    fn show_diagnostics(&self) {
        if let Some(port) = self.secondary.get() {
            port.show_diagnostics((self.owner)());
        }
    }

    fn show_settings(&self) -> bool {
        self.show_settings_at(SettingsTarget::Default)
    }

    fn show_settings_at(&self, target: SettingsTarget) -> bool {
        let Some(port) = self.secondary.get() else {
            return false;
        };
        port.show_settings((self.owner)(), target)
    }

    fn show_benchmark(&self, folder: Option<&Path>) {
        if let Some(port) = self.secondary.get() {
            port.show_benchmark((self.owner)(), folder);
        }
    }

    fn show_skipped_files(&self, entries: &[SkippedEntry]) {
        if let Some(port) = self.secondary.get() {
            port.show_skipped_files((self.owner)(), entries);
        }
    }

    fn prompt_add_external_editor(&self, initial_folder: Option<&Path>) -> Option<ExternalEditor> {
        self.secondary
            .get()?
            .prompt_add_external_editor((self.owner)(), initial_folder)
    }

    fn prompt_default_external_editor(&self, editors: &[ExternalEditor], current_id: Option<&str>) -> Option<String> {
        self.secondary
            .get()?
            .prompt_default_external_editor((self.owner)(), editors, current_id)
    }

    /// Rust-only (E6).
    fn show_export_options(&self, request: &ExportDialogRequest) -> Option<ExportDialogResult> {
        self.secondary.get()?.show_export_options((self.owner)(), request)
    }

    /// Rust-only.
    fn show_form(&self, title: &str, logic: Rc<dyn FormLogic>) -> Option<FormValues> {
        self.secondary.get()?.show_form((self.owner)(), title, logic)
    }

    /// Rust-only (L8).
    fn prompt_text(&self, title: &str, label: &str, initial: &str) -> Option<String> {
        self.secondary.get()?.prompt_text((self.owner)(), title, label, initial)
    }

    /// Rust-only.
    fn prompt_text_allow_empty(&self, title: &str, label: &str, initial: &str) -> Option<String> {
        self.secondary
            .get()?
            .prompt_text_allow_empty((self.owner)(), title, label, initial)
    }

    /// C# `PromptRename(request) => Port()?.PromptRename(_ownerProvider(), request)`.
    fn prompt_rename(&self, request: &RenamePromptRequest) -> Option<String> {
        self.secondary.get()?.prompt_rename((self.owner)(), request)
    }
}

impl std::fmt::Debug for LazySecondaryPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LazySecondaryPort").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for SecondaryWindowPortHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecondaryWindowPortHost").finish_non_exhaustive()
    }
}

impl std::fmt::Debug for Win32DialogService {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Win32DialogService").finish_non_exhaustive()
    }
}
