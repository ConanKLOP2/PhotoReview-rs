//! Port of `PhotoReview.Shell.Win32/Dialogs/Native/Win32SecondaryWindowPort.cs`: `Win32SecondaryWindowPort` (lines 36-315) and
//! `SecondaryWindowRouter` (lines 321-374), plus the `BenchmarkDialogSeams` record (22-27) of the same file.
//!
//! The Win32 port is "which dialog opens which window": it runs every secondary window (Settings, Recovery, Diagnostics, Benchmark, Skipped files, Batch
//! review, the zoom prompt, Action profiles) as a native dialog on the UI thread, modal for all but Benchmark, keeps the list of the dialogs that are open, and
//! closes them all (innermost first) on `dispose`. The router in front of it answers `supports` with `true` for everything and sends a window the port cannot
//! run (Settings while a page is missing) to the retired fallback, i.e. to the "cancelled" answer.
//!
//! The C# builds each dialog from the DI container (`IServiceProvider`). Rust has no container (plan section 09): the port holds a [`SecondaryWindowDialogs`], the
//! seam that builds the dialog of each window and says how to read its result, so the whole routing, bookkeeping and dispose logic is tested with fake dialogs
//! The production implementation of that seam is one adapter in the composition.
use std::cell::{Cell, RefCell};
use std::path::Path;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use pr_core::abstractions::{
    BatchReviewItem, FormLogic, FormValues, Log, RenamePromptRequest, SettingsTarget, SkippedEntry,
};
use pr_core::edit::export_settings::{ExportDialogRequest, ExportDialogResult};
use pr_core::settings::external_editors::ExternalEditor;
use pr_core::settings::shortcuts::ReviewAction;

use super::dialog_service::{SecondaryWindowKind, SecondaryWindowPort};
use super::native::dialog::NativeDialog;
use super::native::external_editors_dialog::ExternalEditorsEdit;
use super::native::list_dialog::ListDialogContent;
use crate::host::message_loop::MessageLoop;
use crate::win32::structs::Hwnd;

/// C# `Action<NativeDialog>? ready`: called after the dialog is shown and before the modal loop (a test simulates the user there).
pub type ReadyHook = Rc<dyn Fn(&NativeDialog)>;

/// C# method group `ShowActionProfiles` handed to the Settings dialog (`options.ShowActionProfiles`): opens the Action profiles editor on top of the Settings
/// window through the same port. Holds a `Weak` of the port (no cycle); after the port is gone it answers `None`.
pub type ActionProfilesOpener = Rc<dyn Fn(Hwnd, &[ReviewAction]) -> Option<Vec<ReviewAction>>>;

/// W9-E8, C# method group `ShowExternalEditors` handed to the Settings dialog (`options.ShowExternalEditors`): opens the editors list MODAL over the Settings window
/// through the same port. Holds a `Weak` of the port like [`ActionProfilesOpener`]; after the port is gone it answers `None`.
pub type ExternalEditorsOpener = Rc<dyn Fn(Hwnd, &[ExternalEditor], Option<&str>) -> Option<ExternalEditorsEdit>>;

/// A dialog that is ready to be shown modally and the way to read what the user did. `finish` runs once with the id the dialog ended with (`ID_OK`, `ID_CANCEL`
/// or the custom ids of the dialog) and returns the value the port method must answer; it reads the state of the dialog content (C# `dialog.Saved`,
/// `dialog.Value`, `dialog.Actions`).
pub struct PreparedDialog<T> {
    /// The dialog to show (not shown yet).
    pub dialog: NativeDialog,
    /// The reading of the result.
    pub finish: Box<dyn FnOnce(i32) -> T>,
}

impl<T> std::fmt::Debug for PreparedDialog<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PreparedDialog").finish_non_exhaustive()
    }
}

impl<T> PreparedDialog<T> {
    /// A dialog with the reading of its result.
    pub fn new(dialog: NativeDialog, finish: Box<dyn FnOnce(i32) -> T>) -> Self {
        Self { dialog, finish }
    }
}

/// The seam that replaces the C# `IServiceProvider` plus the `new XDialog(...)` calls of the port. Every method runs on the UI thread, returns
/// `None` when the window cannot be opened (the C# `GetService<...>() is null` returns and the unreadable journal), and never shows anything itself: the port
/// shows what it returns. The production implementation owns the services (`SettingsStore`, `LocalizationService`, `OperationJournal`, the clipboard, the file
/// and folder dialogs, the warning sink, `ReviewMetrics`, the UI scheduler) and passes the chrome to each dialog.
pub trait SecondaryWindowDialogs {
    /// C# `new SettingsDialog(store.Current, store, decoders, localization, updates, options with { Target = target, ShowActionProfiles = ... })`.
    /// `None` when there is no settings store. `show_action_profiles` is the opener for the nested Action profiles window.
    fn settings(
        &self,
        target: SettingsTarget,
        show_action_profiles: ActionProfilesOpener,
    ) -> Option<PreparedDialog<bool>>;

    /// C# `new RecoveryDialog(...)` after reading the pending and failed entries of the journal. `None` when there is no journal, or when it could not be read
    /// (the implementation reports that itself with [`try_read_recovery_entries`], and the port shows nothing).
    fn recovery(&self, owner: Hwnd) -> Option<PreparedDialog<()>>;

    /// C# `new BenchmarkDialog(folder, ...)`: MODELESS, not shown yet; the port shows it (`show_modeless`) and keeps the single instance.
    fn benchmark(&self, folder: Option<&Path>) -> Option<NativeDialog>;

    /// C# `new ActionProfilesDialog(actions, files, warnings, chrome)`; `finish(ID_OK)` is the edited list, any other id `None`.
    fn action_profiles(&self, actions: &[ReviewAction]) -> Option<PreparedDialog<Option<Vec<ReviewAction>>>>;

    /// C# `new DiagnosticsDialog(DiagnosticsPresenter.Build(snapshot, explorer), copy, chrome)`.
    fn diagnostics(&self) -> Option<PreparedDialog<()>>;

    /// C# `new ListDialog(ListDialogContent.ForSkippedFiles(entries), chrome)`.
    fn skipped_files(&self, entries: &[SkippedEntry]) -> Option<PreparedDialog<()>>;

    /// C# `new ListDialog(ListDialogContent.ForBatchReview(items), chrome)`; `finish(id)` is `id == ID_OK`.
    fn batch_review(&self, items: &[BatchReviewItem]) -> Option<PreparedDialog<bool>>;

    /// C# `new ZoomPromptDialog(currentPercent, chrome)`; `finish(ID_OK)` is `Some(value)`, any other id `None`.
    fn custom_zoom(&self, current_percent: i32) -> Option<PreparedDialog<Option<i32>>>;

    // ---- W9-E8 (FEAT-EXTERNAL-EDITORS): members with default bodies ----

    /// W9-E8: the Settings window with BOTH nested openers (C# `options with { Target, ShowActionProfiles, ShowExternalEditors }`). Default: `settings(target,
    /// show_action_profiles)`, i.e. the Files page reports "could not open the editor".
    fn settings_with_editors(
        &self,
        target: SettingsTarget,
        show_action_profiles: ActionProfilesOpener,
        _show_external_editors: ExternalEditorsOpener,
    ) -> Option<PreparedDialog<bool>> {
        self.settings(target, show_action_profiles)
    }

    /// W9-E8, C# `new ExternalEditorsDialog(editors, defaultId, files, warnings, ExternalEditorProductName.Suggest, chrome)`; `finish(ID_OK)` is `Some(outcome)`, any
    /// other id `None`. Default `None` (no such window).
    fn external_editors(
        &self,
        _editors: &[ExternalEditor],
        _default_id: Option<&str>,
    ) -> Option<PreparedDialog<Option<ExternalEditorsEdit>>> {
        None
    }

    /// W9-E8, the file-picker half of C# `PromptAddExternalEditor`: `files.PickOpenFile(owner, dialog.externalEditor.addTitle,
    /// FileFilterText.Parse(dialog.fileFilter.executable), initialFolder)`. `None` = cancelled, no file dialog service, or a blank result.
    fn pick_executable(&self, _owner: Hwnd, _initial_folder: Option<&str>) -> Option<String> {
        None
    }

    /// W9-E8, the name-prompt half: `new TextPromptDialog(dialog.externalEditor.nameTitle, dialog.externalEditor.nameLabel, initial, chrome)`; `finish(ID_OK)` is
    /// `Some(value)` (trimmed, non-blank), any other id `None`. Default `None`.
    fn text_prompt(&self, _title: &str, _label: &str, _initial: &str) -> Option<PreparedDialog<Option<String>>> {
        None
    }

    /// Rust-only: [`text_prompt`](Self::text_prompt) that also takes a blank box, as `Some("")`. Default `None`.
    fn text_prompt_allow_empty(
        &self,
        _title: &str,
        _label: &str,
        _initial: &str,
    ) -> Option<PreparedDialog<Option<String>>> {
        None
    }

    /// W9-E8, C# `new ListDialog(content, chrome)` over a choice list (`ListDialogContent::for_choice`); `finish(ID_OK)` is `Some(selected_index)` (a valid index), any
    /// other id `None`. Default `None`.
    fn choice_list(&self, _content: ListDialogContent) -> Option<PreparedDialog<Option<usize>>> {
        None
    }

    /// Rust-only (E6): the export options dialog; `finish` answers as [`DialogService::show_export_options`]. The default
    /// shows the real dialog with the default chrome.
    ///
    /// [`DialogService::show_export_options`]: pr_core::abstractions::DialogService::show_export_options
    fn export_options(&self, request: &ExportDialogRequest) -> Option<PreparedDialog<Option<ExportDialogResult>>> {
        Some(super::export_options::ExportOptionsDialog::prepare(
            request.clone(),
            None,
        ))
    }

    /// Rust-only: the form dialog of `logic`; `finish` answers as [`DialogService::show_form`]. The default shows the
    /// real dialog with the default chrome.
    ///
    /// [`DialogService::show_form`]: pr_core::abstractions::DialogService::show_form
    fn form(&self, title: &str, logic: Rc<dyn FormLogic>) -> Option<PreparedDialog<Option<FormValues>>> {
        Some(super::form::FormDialog::prepare(title, logic, None))
    }

    /// W9-R8, C# `new RenamePromptDialog(request, chrome)`; `finish(ID_OK)` is `Some(trimmed name part)`, any other id `None`. The default shows the real dialog with
    /// the default chrome (production has no other chrome to give); tests override it to see the request without a window.
    fn rename_prompt(&self, request: &RenamePromptRequest) -> Option<PreparedDialog<Option<String>>> {
        Some(super::rename_prompt::RenamePromptDialog::prepare(
            RenamePromptRequest {
                initial_name: request.initial_name.clone(),
                extension: request.extension.clone(),
                validate: Arc::clone(&request.validate),
            },
            None,
        ))
    }
}

/// The optional constructor arguments of the C# `Win32SecondaryWindowPort` (`ready`, `loop`, `settingsEnabled`; `chrome`, `warnings`, `benchmark`, `settings`
/// and `recovery` seams belong to the [`SecondaryWindowDialogs`] implementation).
#[derive(Default)]
pub struct PortOptions {
    /// C# `ready`.
    pub ready: Option<ReadyHook>,
    /// C# `loop`: the shell loop; the modal loops run nested in it. `None` = the plain loop of `NativeDialog`.
    pub message_loop: Option<Rc<MessageLoop>>,
    /// C# `settingsEnabled`: overrides `settings::catalog::is_complete()`.
    pub settings_enabled: Option<Box<dyn Fn() -> bool>>,
}

impl std::fmt::Debug for PortOptions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PortOptions").finish_non_exhaustive()
    }
}

/// Dialogs the port has opened and not seen closed. `id` identifies one without comparing handles (a closed dialog has `hwnd == 0`).
struct OpenDialog {
    id: u64,
    dialog: NativeDialog,
}

/// The state shared with the `closed` callback of the modeless Benchmark window (the callback holds a `Weak<PortState>`: the dialog owns the callback and the
/// port owns the dialog, so a strong reference would be a cycle for as long as the window stays open).
struct PortState {
    open: RefCell<Vec<OpenDialog>>,
    benchmark: RefCell<Option<OpenDialog>>,
    next_id: Cell<u64>,
    disposed: Cell<bool>,
}

struct OpenDialogGuard {
    state: Rc<PortState>,
    id: u64,
}

impl Drop for OpenDialogGuard {
    fn drop(&mut self) {
        self.state.open.borrow_mut().retain(|entry| entry.id != self.id);
    }
}

/// C# `Win32SecondaryWindowPort : ISecondaryWindowPort, IDisposable`. UI thread only (`!Send`: the C# `VerifyUiThread` is a compile-time property here).
pub struct Win32SecondaryWindowPort {
    dialogs: Rc<dyn SecondaryWindowDialogs>,
    options: PortOptions,
    log: Arc<dyn Log>,
    state: Rc<PortState>,
    me: Weak<Win32SecondaryWindowPort>,
}

impl Win32SecondaryWindowPort {
    /// C# constructor. Returns an `Rc` because the Settings window needs a `Weak` of the port to reach the Action profiles editor (`Rc::new_cyclic`).
    pub fn new(dialogs: Rc<dyn SecondaryWindowDialogs>, log: Arc<dyn Log>, options: PortOptions) -> Rc<Self> {
        Rc::new_cyclic(|me| Self {
            dialogs,
            options,
            log,
            state: Rc::new(PortState {
                open: RefCell::new(Vec::new()),
                benchmark: RefCell::new(None),
                next_id: Cell::new(1),
                disposed: Cell::new(false),
            }),
            me: me.clone(),
        })
    }

    /// C# `OpenCount`: the number of dialogs that are open now (nested ones included; the modeless Benchmark counts).
    pub fn open_count(&self) -> usize {
        self.state.open.borrow().len()
    }

    /// C# `IsBenchmarkOpen`: the Benchmark window exists and is not closed.
    pub fn is_benchmark_open(&self) -> bool {
        self.state
            .benchmark
            .borrow()
            .as_ref()
            .is_some_and(|entry| !entry.dialog.is_closed())
    }

    /// C# `SettingsEnabled`: `options.settings_enabled` when given, else `settings::catalog::is_complete()`.
    pub fn settings_enabled(&self) -> bool {
        self.options
            .settings_enabled
            .as_ref()
            .map_or_else(crate::dialogs::settings::catalog::is_complete, |enabled| enabled())
    }

    /// C# `Run(dialog, owner)` (lines 272-290): disposed -> `ID_CANCEL` without showing. Else registers the dialog in `open`, `dialog.show_modal(owner,
    /// ready, message_loop)`, removes it from `open` on every path (also when `show_modal` fails or a hook panics: a guard). `Err(DialogError)` is logged
    /// (`"Secondary window failed"`) and answers `ID_CANCEL` (the C# exception reached the guarded caller). A pending panic is NOT caught here.
    fn run(&self, dialog: &NativeDialog, owner: Hwnd) -> i32 {
        if self.state.disposed.get() {
            return super::native::dialog::ID_CANCEL;
        }
        let id = self.state.next_id.get();
        self.state.next_id.set(id.wrapping_add(1));
        self.state.open.borrow_mut().push(OpenDialog {
            id,
            dialog: dialog.clone(),
        });
        let _guard = OpenDialogGuard {
            state: Rc::clone(&self.state),
            id,
        };
        match dialog.show_modal(owner, self.options.ready.as_deref(), self.options.message_loop.as_ref()) {
            Ok(result) => result,
            Err(error) => {
                self.log.error("Secondary window failed", Some(&error));
                super::native::dialog::ID_CANCEL
            }
        }
    }

    /// `run` + `finish`: the result of a `PreparedDialog`.
    fn run_prepared<T>(&self, prepared: PreparedDialog<T>, owner: Hwnd) -> T {
        (prepared.finish)(self.run(&prepared.dialog, owner))
    }
}

impl std::fmt::Debug for Win32SecondaryWindowPort {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Win32SecondaryWindowPort").finish_non_exhaustive()
    }
}

impl SecondaryWindowPort for Win32SecondaryWindowPort {
    /// C# `Supports(kind)`: `true` for Diagnostics, SkippedFiles, BatchReview, ZoomPrompt, Benchmark, ActionProfiles, Recovery; `settings_enabled()`
    /// for Settings; ExternalEditors and RenamePrompt are supported.
    fn supports(&self, kind: SecondaryWindowKind) -> bool {
        match kind {
            SecondaryWindowKind::Settings => self.settings_enabled(),
            SecondaryWindowKind::Recovery
            | SecondaryWindowKind::Diagnostics
            | SecondaryWindowKind::Benchmark
            | SecondaryWindowKind::SkippedFiles
            | SecondaryWindowKind::BatchReview
            | SecondaryWindowKind::ZoomPrompt
            | SecondaryWindowKind::ActionProfiles
            | SecondaryWindowKind::ExternalEditors
            | SecondaryWindowKind::RenamePrompt => true,
        }
    }

    /// C# `ShowSettings` (lines 90-115): disposed -> `false`; `dialogs.settings(target, opener)` is `None` -> `false`; else `run_prepared` (`finish` reads
    /// `Saved`).
    fn show_settings(&self, owner: Hwnd, target: SettingsTarget) -> bool {
        if self.state.disposed.get() {
            return false;
        }
        let weak = self.me.clone();
        let opener: ActionProfilesOpener = Rc::new(move |owner, actions| {
            weak.upgrade()
                .and_then(|port| port.show_action_profiles(owner, actions))
        });
        let weak = self.me.clone();
        let editors: ExternalEditorsOpener = Rc::new(move |owner, editors, default| {
            weak.upgrade()
                .and_then(|port| port.show_external_editors(owner, editors, default))
        });
        self.dialogs
            .settings_with_editors(target, opener, editors)
            .is_some_and(|prepared| self.run_prepared(prepared, owner))
    }

    /// C# `ShowRecovery` (lines 123-160): disposed -> nothing; `dialogs.recovery(owner)` is `None` -> nothing; else `run_prepared`.
    fn show_recovery(&self, owner: Hwnd) {
        if !self.state.disposed.get() {
            if let Some(prepared) = self.dialogs.recovery(owner) {
                self.run_prepared(prepared, owner);
            }
        }
    }

    /// C# `ShowDiagnostics` (lines 241-252): disposed -> nothing; `dialogs.diagnostics()`; `run_prepared`.
    fn show_diagnostics(&self, owner: Hwnd) {
        if !self.state.disposed.get() {
            if let Some(prepared) = self.dialogs.diagnostics() {
                self.run_prepared(prepared, owner);
            }
        }
    }

    /// C# `ShowBenchmark` (lines 181-228): disposed -> nothing. A Benchmark window that is open -> `activate()` it and return. Else `dialogs.benchmark(folder)`
    /// (`None` -> nothing); the dialog is stored as the single instance and registered in `open`; `show_modeless(owner, message_loop, ready, closed)` where
    /// `closed` removes it from `open` and clears the single instance when it is still this one; when `show_modeless` fails the dialog is removed and the
    /// instance cleared (the C# `catch { ...; throw; }`) and the error is logged.
    fn show_benchmark(&self, owner: Hwnd, folder: Option<&Path>) {
        if self.state.disposed.get() {
            return;
        }
        let existing = self
            .state
            .benchmark
            .borrow()
            .as_ref()
            .filter(|entry| !entry.dialog.is_closed())
            .map(|entry| entry.dialog.clone());
        if let Some(dialog) = existing {
            dialog.activate();
            return;
        }
        if let Some(dialog) = self.dialogs.benchmark(folder) {
            let id = self.state.next_id.get();
            self.state.next_id.set(id.wrapping_add(1));
            self.state.open.borrow_mut().push(OpenDialog {
                id,
                dialog: dialog.clone(),
            });
            *self.state.benchmark.borrow_mut() = Some(OpenDialog {
                id,
                dialog: dialog.clone(),
            });
            let weak = Rc::downgrade(&self.state);
            let closed = Box::new(move || {
                if let Some(state) = weak.upgrade() {
                    state.open.borrow_mut().retain(|entry| entry.id != id);
                    if state.benchmark.borrow().as_ref().is_some_and(|entry| entry.id == id) {
                        state.benchmark.borrow_mut().take();
                    }
                }
            });
            if let Err(error) = dialog.show_modeless(
                owner,
                self.options.message_loop.clone(),
                self.options.ready.as_deref(),
                Some(closed),
            ) {
                self.state.open.borrow_mut().retain(|entry| entry.id != id);
                if self
                    .state
                    .benchmark
                    .borrow()
                    .as_ref()
                    .is_some_and(|entry| entry.id == id)
                {
                    self.state.benchmark.borrow_mut().take();
                }
                self.log.error("Secondary window failed", Some(&error));
            }
        }
    }

    /// C# `ShowSkippedFiles` (lines 254-258).
    fn show_skipped_files(&self, owner: Hwnd, entries: &[SkippedEntry]) {
        if !self.state.disposed.get() {
            if let Some(prepared) = self.dialogs.skipped_files(entries) {
                self.run_prepared(prepared, owner);
            }
        }
    }

    /// C# `ShowBatchReview` (lines 260-264): `true` only for `ID_OK`; disposed -> `false`.
    fn show_batch_review(&self, owner: Hwnd, items: &[BatchReviewItem]) -> bool {
        if self.state.disposed.get() {
            return false;
        }
        self.dialogs
            .batch_review(items)
            .is_some_and(|prepared| self.run_prepared(prepared, owner))
    }

    /// C# `PromptCustomZoom` (lines 266-270): `Some(value)` for `ID_OK`; disposed or cancelled -> `None`.
    fn prompt_custom_zoom(&self, owner: Hwnd, current_percent: i32) -> Option<i32> {
        if self.state.disposed.get() {
            return None;
        }
        self.dialogs
            .custom_zoom(current_percent)
            .and_then(|prepared| self.run_prepared(prepared, owner))
    }

    /// C# `ShowActionProfiles` (lines 234-239): the edited list for `ID_OK`, else `None`.
    fn show_action_profiles(&self, owner: Hwnd, actions: &[ReviewAction]) -> Option<Vec<ReviewAction>> {
        if self.state.disposed.get() {
            return None;
        }
        self.dialogs
            .action_profiles(actions)
            .and_then(|prepared| self.run_prepared(prepared, owner))
    }

    fn show_external_editors(
        &self,
        owner: Hwnd,
        editors: &[ExternalEditor],
        default: Option<&str>,
    ) -> Option<ExternalEditorsEdit> {
        if self.state.disposed.get() {
            return None;
        }
        self.dialogs
            .external_editors(editors, default)
            .and_then(|prepared| self.run_prepared(prepared, owner))
    }

    fn prompt_add_external_editor(&self, owner: Hwnd, initial: Option<&Path>) -> Option<ExternalEditor> {
        use pr_core::settings::external_editors::ExternalEditors;
        use pr_l10n::tr;
        if self.state.disposed.get() {
            return None;
        }
        let initial = initial.map(|path| path.to_string_lossy().into_owned());
        let picked = self
            .dialogs
            .pick_executable(owner, initial.as_deref())
            .filter(|path| !path.trim().is_empty())?;
        let suggested = super::native::external_editor_product_name::suggest(&picked)
            .unwrap_or_else(|| ExternalEditors::name_from_path(Some(&picked)));
        let prepared = self.dialogs.text_prompt(
            &tr::dialog_external_editor_name_title(),
            &tr::dialog_external_editor_name_label(),
            &suggested,
        )?;
        let name = self.run_prepared(prepared, owner)?;
        Some(ExternalEditor {
            name,
            path: picked,
            ..ExternalEditor::new()
        })
    }

    fn prompt_default_external_editor(
        &self,
        owner: Hwnd,
        editors: &[ExternalEditor],
        current: Option<&str>,
    ) -> Option<String> {
        use pr_l10n::{localizer::Localizer, tr};
        if self.state.disposed.get() || editors.is_empty() {
            return None;
        }
        let selected = editors
            .iter()
            .position(|editor| Some(editor.id.as_str()) == current)
            .and_then(|index| i32::try_from(index).ok())
            .unwrap_or(0);
        let names = editors.iter().map(ExternalEditor::display_name).collect::<Vec<_>>();
        let content = ListDialogContent::for_choice(
            &tr::dialog_external_editor_set_default_title(),
            &tr::dialog_external_editor_set_default_intro(),
            &names,
            selected,
            &Localizer::current(),
        );
        let prepared = self.dialogs.choice_list(content)?;
        let index = self.run_prepared(prepared, owner)?;
        editors.get(index).map(|editor| editor.id.clone())
    }

    /// C# `PromptRename` (lines 323-329): disposed -> `None` (C# `Run` answers cancel); else the dialog runs modally over `owner` and the accepted name part is returned.
    fn prompt_rename(&self, owner: Hwnd, request: &RenamePromptRequest) -> Option<String> {
        if self.state.disposed.get() {
            return None;
        }
        self.dialogs
            .rename_prompt(request)
            .and_then(|prepared| self.run_prepared(prepared, owner))
    }

    /// Rust-only (L8): disposed -> `None`; else the text box of `text_prompt` runs modally over `owner`.
    fn prompt_text(&self, owner: Hwnd, title: &str, label: &str, initial: &str) -> Option<String> {
        if self.state.disposed.get() {
            return None;
        }
        self.dialogs
            .text_prompt(title, label, initial)
            .and_then(|prepared| self.run_prepared(prepared, owner))
    }

    /// Rust-only: disposed -> `None`; else the box of `text_prompt_allow_empty` runs modally over `owner`.
    fn prompt_text_allow_empty(&self, owner: Hwnd, title: &str, label: &str, initial: &str) -> Option<String> {
        if self.state.disposed.get() {
            return None;
        }
        self.dialogs
            .text_prompt_allow_empty(title, label, initial)
            .and_then(|prepared| self.run_prepared(prepared, owner))
    }

    /// Rust-only (E6): disposed -> `None`; else the export options dialog runs modally over `owner`.
    fn show_export_options(&self, owner: Hwnd, request: &ExportDialogRequest) -> Option<ExportDialogResult> {
        if self.state.disposed.get() {
            return None;
        }
        self.dialogs
            .export_options(request)
            .and_then(|prepared| self.run_prepared(prepared, owner))
    }

    /// Rust-only: disposed -> `None`; else the form dialog runs modally over `owner`.
    fn show_form(&self, owner: Hwnd, title: &str, logic: Rc<dyn FormLogic>) -> Option<FormValues> {
        if self.state.disposed.get() {
            return None;
        }
        self.dialogs
            .form(title, logic)
            .and_then(|prepared| self.run_prepared(prepared, owner))
    }

    /// C# `Dispose` (lines 301-314): idempotent. `disposed = true`; snapshot of `open`; `close()` each from the LAST to the first (innermost first; a modeless
    /// dialog removes itself from `open` when it closes, hence the snapshot). After it every command answers as "cancelled".
    fn dispose(&self) {
        if self.state.disposed.replace(true) {
            return;
        }
        let mut dialogs = self
            .state
            .open
            .borrow()
            .iter()
            .map(|entry| entry.dialog.clone())
            .collect::<Vec<_>>();
        dialogs.reverse();
        for dialog in dialogs {
            dialog.close();
        }
        // Modal registrations are removed by their Run guards after the nested loops return.
        // Modeless Benchmark removes itself through its closed callback, as in C# Dispose.
    }
}

/// C# `SecondaryWindowRouter : ISecondaryWindowPort, IDisposable` (lines 321-374) without the retired `SecondaryWindowFallback`: a window the native port cannot
/// run answers as cancelled (`false`, `None`, nothing happens), which is what the C# did with a null fallback.
pub struct SecondaryWindowRouter {
    native: Rc<dyn SecondaryWindowPort>,
}

impl SecondaryWindowRouter {
    /// C# constructor.
    pub fn new(native: Rc<dyn SecondaryWindowPort>) -> Self {
        Self { native }
    }

    /// C# `Pick(kind)`: the native port when `native.supports(kind)`, else `None`.
    fn pick(&self, kind: SecondaryWindowKind) -> Option<&Rc<dyn SecondaryWindowPort>> {
        if self.native.supports(kind) {
            Some(&self.native)
        } else {
            None
        }
    }
}

impl std::fmt::Debug for SecondaryWindowRouter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SecondaryWindowRouter").finish_non_exhaustive()
    }
}

impl SecondaryWindowPort for SecondaryWindowRouter {
    /// C# `Supports(kind) => true`.
    fn supports(&self, kind: SecondaryWindowKind) -> bool {
        let _ = kind;
        true
    }

    /// `pick(Settings)` -> `native.show_settings`, else `false`.
    fn show_settings(&self, owner: Hwnd, target: SettingsTarget) -> bool {
        self.pick(SecondaryWindowKind::Settings)
            .is_some_and(|port| port.show_settings(owner, target))
    }

    fn show_recovery(&self, owner: Hwnd) {
        if let Some(port) = self.pick(SecondaryWindowKind::Recovery) {
            port.show_recovery(owner);
        }
    }

    fn show_diagnostics(&self, owner: Hwnd) {
        if let Some(port) = self.pick(SecondaryWindowKind::Diagnostics) {
            port.show_diagnostics(owner);
        }
    }

    fn show_benchmark(&self, owner: Hwnd, folder: Option<&Path>) {
        if let Some(port) = self.pick(SecondaryWindowKind::Benchmark) {
            port.show_benchmark(owner, folder);
        }
    }

    fn show_skipped_files(&self, owner: Hwnd, entries: &[SkippedEntry]) {
        if let Some(port) = self.pick(SecondaryWindowKind::SkippedFiles) {
            port.show_skipped_files(owner, entries);
        }
    }

    /// `pick(BatchReview)` -> `native.show_batch_review`, else `false`.
    fn show_batch_review(&self, owner: Hwnd, items: &[BatchReviewItem]) -> bool {
        self.pick(SecondaryWindowKind::BatchReview)
            .is_some_and(|port| port.show_batch_review(owner, items))
    }

    /// `pick(ZoomPrompt)` -> `native.prompt_custom_zoom`, else `None`.
    fn prompt_custom_zoom(&self, owner: Hwnd, current_percent: i32) -> Option<i32> {
        self.pick(SecondaryWindowKind::ZoomPrompt)
            .and_then(|port| port.prompt_custom_zoom(owner, current_percent))
    }

    /// `pick(ActionProfiles)` -> `native.show_action_profiles`, else `None`.
    fn show_action_profiles(&self, owner: Hwnd, actions: &[ReviewAction]) -> Option<Vec<ReviewAction>> {
        self.pick(SecondaryWindowKind::ActionProfiles)
            .and_then(|port| port.show_action_profiles(owner, actions))
    }

    /// C# editor members delegate through `pick(ExternalEditors)`.
    fn show_external_editors(
        &self,
        owner: Hwnd,
        editors: &[ExternalEditor],
        default: Option<&str>,
    ) -> Option<ExternalEditorsEdit> {
        self.pick(SecondaryWindowKind::ExternalEditors)
            .and_then(|port| port.show_external_editors(owner, editors, default))
    }

    fn prompt_add_external_editor(&self, owner: Hwnd, initial: Option<&Path>) -> Option<ExternalEditor> {
        self.pick(SecondaryWindowKind::ExternalEditors)
            .and_then(|port| port.prompt_add_external_editor(owner, initial))
    }

    fn prompt_default_external_editor(
        &self,
        owner: Hwnd,
        editors: &[ExternalEditor],
        current: Option<&str>,
    ) -> Option<String> {
        self.pick(SecondaryWindowKind::ExternalEditors)
            .and_then(|port| port.prompt_default_external_editor(owner, editors, current))
    }

    /// C# `PromptRename`: `pick(RenamePrompt)` -> `native.prompt_rename`, else `None`.
    fn prompt_rename(&self, owner: Hwnd, request: &RenamePromptRequest) -> Option<String> {
        self.pick(SecondaryWindowKind::RenamePrompt)
            .and_then(|port| port.prompt_rename(owner, request))
    }

    /// Rust-only (L8): the same one-line box as the rename prompt, so it is picked with that kind.
    fn prompt_text(&self, owner: Hwnd, title: &str, label: &str, initial: &str) -> Option<String> {
        self.pick(SecondaryWindowKind::RenamePrompt)
            .and_then(|port| port.prompt_text(owner, title, label, initial))
    }

    /// Rust-only: picked like [`prompt_text`](Self::prompt_text).
    fn prompt_text_allow_empty(&self, owner: Hwnd, title: &str, label: &str, initial: &str) -> Option<String> {
        self.pick(SecondaryWindowKind::RenamePrompt)
            .and_then(|port| port.prompt_text_allow_empty(owner, title, label, initial))
    }

    /// Rust-only (E6): picked like [`prompt_text`](Self::prompt_text), so that the kinds stay those of C#.
    fn show_export_options(&self, owner: Hwnd, request: &ExportDialogRequest) -> Option<ExportDialogResult> {
        self.pick(SecondaryWindowKind::RenamePrompt)
            .and_then(|port| port.show_export_options(owner, request))
    }

    /// Rust-only: picked like [`prompt_text`](Self::prompt_text).
    fn show_form(&self, owner: Hwnd, title: &str, logic: Rc<dyn FormLogic>) -> Option<FormValues> {
        self.pick(SecondaryWindowKind::RenamePrompt)
            .and_then(|port| port.show_form(owner, title, logic))
    }

    /// C# `Dispose() => (_native as IDisposable)?.Dispose()`.
    fn dispose(&self) {
        self.native.dispose()
    }
}

/// C# `TryReadRecoveryEntries(read, showError)` (lines 163-175, `internal static`): `Ok(entries)` -> `Some(entries)`; an `io::Error` (the C#
/// `IOException` and `UnauthorizedAccessException`) -> `log.error("Could not read the operation journal for the Recovery window", Some(&error))`, then
/// `show_error(&tr::recovery_title(), &tr::recovery_read_failed(error.to_string()))` and `None`. For the production [`SecondaryWindowDialogs::recovery`].
pub fn try_read_recovery_entries<E>(
    read: impl FnOnce() -> Result<Vec<E>, std::io::Error>,
    log: &dyn Log,
    show_error: &dyn Fn(&str, &str),
) -> Option<Vec<E>> {
    match read() {
        Ok(entries) => Some(entries),
        Err(error) => {
            log.error(
                "Could not read the operation journal for the Recovery window",
                Some(&error),
            );
            show_error(
                &pr_l10n::tr::recovery_title(),
                &pr_l10n::tr::recovery_read_failed(error.to_string()),
            );
            None
        }
    }
}
