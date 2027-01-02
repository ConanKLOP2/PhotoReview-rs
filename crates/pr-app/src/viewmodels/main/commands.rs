//! Port of `PhotoReview.App.Shared/ViewModels/MainViewModel.cs` lines 565 to 854: `RunActionAsync`,
//! `WaitForQueuedTurnAsync`, `RecycleAsync`, the file-action gate members, `UndoAsync` / `UndoCoreAsync`, the zoom / fit /
//! fullscreen / info-overlay commands, `RefreshView`, the external editor, the clipboard copies, `PickAndOpenFolderAsync`, the
//! duplicate commands, `ClearCacheAsync` and the dialog shortcuts.
//! External editor members port MainViewModel.cs lines774-880 at7eaee2a2.
//!
//! The file-action gate is held by the view model, not by the controllers.
//! - A queued command (`RunActionAsync`, `RecycleAsync`, move/copy-to) is registered under a ticket and handed to
//!   `FileActionGate::run_queued`, whose closure only sends `MainEvent::GateTurn { ticket, turn }` into the inbox. The command then
//!   runs in `on_gate_turn` on the UI thread and keeps the [`GateTurn`] until the controller reports `Done` (INV-4: the gate
//!   covers the catalog / undo update that follows the file operation).
//! - Undo and duplicate cleanup use `run_exclusive`; their turns are kept until their last step.

use std::cell::Cell;
use std::fmt;
use std::os::windows::process::CommandExt;
use std::path::Path;
use std::sync::PoisonError;

use pr_core::abstractions::{SettingsTarget, UiAction};
use pr_core::catalog::types::is_video_path;
use pr_core::file_actions::types::UndoResult;
use pr_core::file_actions::undo::UndoActionIdentity;
use pr_core::model::{FileOperationType, ScalingQuality};
use pr_core::settings::external_editors::{ExternalEditor, ExternalEditors};
use pr_core::text::dotnet_path::{get_directory_name, get_file_name};
use pr_core::text::eq_ignore_case;
use pr_l10n::template::LocArg;

use super::batch_collection::UndoKind;
use super::collections::CollectionOp;
use super::navigation::{Deferred, OpenPurpose};
use super::rating::AfterWrites;
use super::selection::PhotoCommand;
use super::state::{ChangeSet, MainEvent, MainProperty, MainViewModel};
use crate::coordinators::duplicate_cleanup::{
    DuplicateCleanupCx, DuplicateCleanupEvent, DuplicateCleanupStep, RecycleOutcome,
};
use crate::coordinators::file_action_gate::{GateTurn, QueuedOutcome};
use crate::coordinators::file_actions::recycle::{
    FileActionController, FileActionCx, FileActionDone, FileActionEvent, FileActionStep,
};
use crate::coordinators::file_actions::undo::ViewScope;
use crate::coordinators::rename::FileRenameStatus;
use crate::localization::batch_texts;
use crate::localization::feature_texts::ExportText;
use crate::services::contracts::ClipboardService;
use crate::viewmodels::viewer_state::{ViewerChanges, ViewerProperty, ViewerUpdate};
use crate::viewport::fit::{ViewRefreshOutcome, ZoomDetailRefreshResult};

// ---- seams -------------------------------------------------------------------------------------------------------------------

/// Why an external-editor launch did not happen. C# catches `Win32Exception`, `InvalidOperationException` and `FileNotFoundException`
/// (shown in an error dialog) and lets every other exception escape (`OpenInExternalEditor_WhenTheLaunchThrowsSomethingUnexpected_DoesNotHideIt`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExternalEditorFailure {
    /// An expected failure: the text is shown in the error dialog `dialog.externalEditor.failedTitle`.
    Expected { message: String },
    /// A bug (C# `ArgumentException` in the test): no dialog; `open_in_external_editor` returns it as `Err`.
    Unexpected { message: String },
}

/// C# `StartExternalEditor` test seam (`Action<string, string, string>` = exePath, filePath, commandLine since W9-E5; default starts the process).
pub trait ExternalEditorLauncher {
    /// C# default: `Process.Start(new ProcessStartInfo(exePath) { UseShellExecute = false, Arguments = commandLine, WorkingDirectory = Path.GetDirectoryName(exePath) ?? "" })`.
    /// `file_path` is the file that is sent (a fake records it); `command_line` is the finished `ExternalEditors::build_arguments` text.
    fn launch(&mut self, exe_path: &str, file_path: &str, command_line: &str) -> Result<(), ExternalEditorFailure>;
}

/// The production launcher: `std::process::Command::new(exe).arg(file)` without a shell; every `io::Error` is `Expected`.
#[derive(Debug, Default, Clone, Copy)]
pub struct ProcessEditorLauncher;

impl ExternalEditorLauncher for ProcessEditorLauncher {
    fn launch(&mut self, exe_path: &str, _file_path: &str, command_line: &str) -> Result<(), ExternalEditorFailure> {
        // No shell. W9-E5: the command line is the finished `ExternalEditors::build_arguments` text, passed VERBATIM (`raw_arg`: std must not quote it again),
        // and the working directory is the editor's folder (C# `Path.GetDirectoryName(exePath) ?? ""`; no parent = the current directory).
        let mut command = std::process::Command::new(exe_path);
        command.raw_arg(command_line);
        if let Some(folder) = std::path::Path::new(exe_path)
            .parent()
            .filter(|folder| !folder.as_os_str().is_empty())
        {
            command.current_dir(folder);
        }
        match command.spawn() {
            // C# disposes the process handle at once; the editor keeps running.
            Ok(child) => {
                drop(child);
                Ok(())
            }
            Err(error) => Err(ExternalEditorFailure::Expected {
                message: error.to_string(),
            }),
        }
    }
}

/// An `Unexpected` launch failure that C# would let escape.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExternalEditorBug(pub String);

impl fmt::Display for ExternalEditorBug {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for ExternalEditorBug {}

// ---- queued file commands ------------------------------------------------------------------------------------------------------

/// Which controller entry point a queued command calls.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum QueuedKind {
    /// W9-R6: same gate/Explorer-order wait as the other file commands.
    /// `typed_for` is the photo the name prompt was opened for: the rename is refused for any other (Rust-only).
    /// `None` (`rename_current`): the live selection, as C#.
    Rename {
        new_name: String,
        typed_for: Option<String>,
    },
    /// `FileActionController::run_action(index, compare_selected, current)`.
    RunAction { index: i32 },
    /// `FileActionController::recycle(compare_selected, current)`.
    Recycle,
    /// `FileActionController::move_or_copy_to_folder(picker, operation, force_picker, get_source)`.
    MoveCopy {
        operation: FileOperationType,
        force_picker: bool,
    },
}

/// Rust-only (C7): the survey cell a file command was pressed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct SurveyTarget {
    /// [`ImagePresenter::survey_id`](crate::coordinators::presenter::state::ImagePresenter::survey_id) at the press.
    pub survey: i64,
    pub path: String,
}

/// The photo a queued command acts on when its turn comes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) enum QueuedSource {
    /// The live selection (C#); `None` without a photo.
    Live(Option<String>),
    /// The survey cell the command was pressed on.
    Cell(String),
    /// The cell, or its survey, is gone: the command must not run.
    Gone,
}

impl QueuedSource {
    pub(super) fn path(&self) -> Option<&str> {
        match self {
            Self::Live(path) => path.as_deref(),
            Self::Cell(path) => Some(path),
            Self::Gone => None,
        }
    }
}

/// A command waiting for, or holding, its gate turn.
#[derive(Debug)]
pub(super) struct QueuedFileCommand {
    pub kind: QueuedKind,
    /// C# `epoch = _folderLoadEpoch` captured at submission (R02).
    pub epoch: i64,
    /// Set while the command is parked behind a pending Explorer order.
    pub turn: Option<GateTurn>,
    /// Rust-only (C7): set for a command pressed in the survey; it never acts on another photo.
    pub survey: Option<SurveyTarget>,
}

/// What `UndoCoreAsync` remembers across the undo's `await` (C# locals `currentFolder`, `undoEpoch`).
#[derive(Debug, Clone)]
pub(super) struct UndoContext {
    pub undo_epoch: i64,
    pub scope: Option<ViewScope>,
}

impl MainViewModel {
    // ---- queued file commands ----

    /// C# `RunActionAsync(index)` (line 568): registers `QueuedKind::RunAction { index }` with the current epoch and submits it with
    /// `submit_queued`. A rejected submission (an exclusive holder owns the gate) drops the command but shows the busy status (Rust-only; C# is silent).
    pub fn run_action(&mut self, index: i32) -> ChangeSet {
        self.submit_queued(QueuedKind::RunAction { index })
    }

    /// C# `RecycleAsync()` (line 600): as `run_action`, `QueuedKind::Recycle`. Rust-only (multi-select): with photos
    /// selected it deletes them all as one batch.
    pub fn recycle(&mut self) -> ChangeSet {
        if self.selected_count() > 0 {
            return self.recycle_selection();
        }
        self.submit_queued(QueuedKind::Recycle)
    }

    /// Registers the command under a new ticket and calls `file_action_gate.run_queued(move |turn| inbox.send(GateTurn { ticket, turn }))`
    /// (`Send + 'static`: only the inbox clone and the ticket are captured). `Rejected` removes the command; `StartedNow` has already
    /// sent the event inside the call, so the inbox is drained at once (the confirmation dialog of the C# prefix appears without a
    /// dispatcher hop); `Queued` waits for the successor post.
    pub(super) fn submit_queued(&mut self, kind: QueuedKind) -> ChangeSet {
        // Rust-only: every kind here acts on files, and none may while a list is being read.
        if self.files_are_refused() {
            return self.show_not_in_list();
        }
        // Rust-only (multi-select): Move to, Copy to and the configured actions take the whole selection.
        if self.selected_count() > 0 {
            match kind {
                QueuedKind::MoveCopy {
                    operation,
                    force_picker,
                } => return self.transfer_selection(operation, force_picker),
                QueuedKind::RunAction { index } => return self.run_action_on_selection(index),
                QueuedKind::Rename { .. } | QueuedKind::Recycle => {}
            }
        }
        if let Some(refused) = self.route_photo_command(PhotoCommand::File) {
            return refused;
        }
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        // R02: the identity of the folder load the user was looking at.
        let epoch = self.folder_load_epoch;
        // Rust-only (C7): in the survey the command is for the cell selected at the key press.
        let survey = self
            .presenter
            .survey_id()
            .zip(self.presenter.survey().selected_path().map(str::to_owned))
            .map(|(survey, path)| SurveyTarget { survey, path });
        self.queued_file_commands.insert(
            ticket,
            QueuedFileCommand {
                kind,
                epoch,
                turn: None,
                survey,
            },
        );
        let inbox = self.inbox.clone();
        let gate = self.file_action_gate.clone();
        match gate.run_queued(move |turn| inbox.send(MainEvent::GateTurn { ticket, turn })) {
            QueuedOutcome::Rejected => {
                self.queued_file_commands.remove(&ticket);
                // Rust-only (C# has none): tell the user the key press was refused instead of dropping it silently.
                self.show_operation_busy()
            }
            QueuedOutcome::StartedNow => self.drain_inbox(),
            QueuedOutcome::Queued => ChangeSet::default(),
        }
    }

    /// The photo the command `ticket` acts on now. Without a survey target it is the live selection; with one it is that
    /// cell while the same survey still shows it and the catalog lists it, else nothing (never another photo).
    pub(super) fn queued_source(&self, ticket: u64) -> QueuedSource {
        match self
            .queued_file_commands
            .get(&ticket)
            .map(|record| record.survey.as_ref())
        {
            None => QueuedSource::Live(self.action_source()),
            // `open_survey` refuses while commands wait; refuse rather than act on a cell the command never saw.
            Some(None) if self.presenter.survey().is_open() => QueuedSource::Gone,
            Some(None) => QueuedSource::Live(self.action_source()),
            Some(Some(target)) => {
                let alive = self.presenter.survey_id() == Some(target.survey)
                    && self
                        .presenter
                        .survey()
                        .cells()
                        .iter()
                        .any(|cell| eq_ignore_case(cell.path(), &target.path))
                    && self.catalog.index_of(&target.path) >= 0;
                if alive {
                    QueuedSource::Cell(target.path.clone())
                } else {
                    QueuedSource::Gone
                }
            }
        }
    }

    /// Applies the events that are already in the inbox, in arrival order, until it stays empty (no presenter work: `pump` does that).
    fn drain_inbox(&mut self) -> ChangeSet {
        let mut result = ChangeSet::default();
        loop {
            let events = self.inbox.drain();
            if events.is_empty() {
                return result;
            }
            for event in events {
                result.merge(self.dispatch(event));
            }
        }
    }

    /// The turn arrived. C# `WaitForQueuedTurnAsync(epoch)` (line 590): a command whose `epoch != folder_load_epoch` is dropped (its turn
    /// finishes at once, R02); else, if the Explorer order is pending, the command is parked (`Deferred::FileTurn`, the turn stored in the
    /// record) and resumed later; else `run_queued_command`.
    pub(super) fn on_gate_turn(&mut self, ticket: u64, turn: GateTurn) -> ChangeSet {
        let Some(epoch) = self.queued_file_commands.get(&ticket).map(|record| record.epoch) else {
            turn.finish();
            return ChangeSet::default();
        };
        if epoch != self.folder_load_epoch {
            self.queued_file_commands.remove(&ticket);
            turn.finish();
            return ChangeSet::default();
        }
        if self.park_if_order_pending(Deferred::FileTurn { ticket }) {
            if let Some(record) = self.queued_file_commands.get_mut(&ticket) {
                record.turn = Some(turn);
            }
            return ChangeSet::default();
        }
        self.run_queued_command(ticket, turn)
    }

    /// A queued file command parked behind the Explorer order (`Deferred::FileTurn`) is resumed: the epoch is compared AGAIN
    /// (C# `WaitForQueuedTurnAsync` after the wait), then `run_queued_command`.
    pub(super) fn resume_file_turn(&mut self, ticket: u64) -> ChangeSet {
        let Some(record) = self.queued_file_commands.get_mut(&ticket) else {
            return ChangeSet::default();
        };
        let Some(turn) = record.turn.take() else {
            return ChangeSet::default();
        };
        if record.epoch != self.folder_load_epoch {
            self.queued_file_commands.remove(&ticket);
            turn.finish();
            // Rust-only (R5a): the keys held since before the current load belong to the folder that was left.
            return self.drop_keys_of_left_folder();
        }
        self.run_queued_command(ticket, turn)
    }

    /// Runs the command body with its turn (after the second epoch check that follows the Explorer wait). Builds the controller call from
    /// `multi_selected_path()` and `catalog.current().path` read NOW (the live selection when the turn comes), a `FileActionCx` over
    /// the catalog and the sink recorder, then `handle_step`.
    ///
    /// Rust-only (C7): a command pressed in the survey acts on its cell instead ([`queued_source`](Self::queued_source));
    /// when that cell is gone it is refused and the keys held behind it are dropped. A rename typed in the name prompt is
    /// refused the same way when its turn finds another photo than the one the name was typed for.
    ///
    /// Rust-only (R5a): while a rating of that photo (or of a file with its base name) is being written, the command keeps
    /// its turn and waits (`AfterWrites::FileTurn`); once it runs, later writes of that base name wait for it. It waits
    /// the same way for a running collection toggle (L8), which would else write the path the photo had, and for a
    /// change of the versions.
    pub(super) fn run_queued_command(&mut self, ticket: u64, turn: GateTurn) -> ChangeSet {
        // Rust-only: a list is on its way now.
        if self.files_are_refused() {
            self.queued_file_commands.remove(&ticket);
            turn.finish();
            self.deferred.clear();
            return self.show_not_in_list();
        }
        // Rust-only (multi-select): photos were selected while the command waited for its turn.
        if self.selected_count() > 0 {
            return self.refuse_queued_command(ticket, turn);
        }
        let (source, compare_selected) = match self.queued_source(ticket) {
            QueuedSource::Gone => return self.refuse_queued_command(ticket, turn),
            QueuedSource::Cell(path) => (Some(path.clone()), Some(path)),
            QueuedSource::Live(source) => (source, self.presenter.multi_selected_path().map(str::to_owned)),
        };
        let renames_another = self.queued_file_commands.get(&ticket).is_some_and(|record| {
            matches!(&record.kind, QueuedKind::Rename { typed_for: Some(typed), .. }
                if !source.as_deref().is_some_and(|source| eq_ignore_case(source, typed)))
        });
        if renames_another {
            return self.refuse_queued_command(ticket, turn);
        }
        // Rust-only: a video is let go by our own player and readers first.
        let video_held = source
            .as_ref()
            .is_some_and(|source| self.video_holds(std::slice::from_ref(source)));
        if let Some(source) = source.as_ref()
            && (video_held
                || self.collections.toggle_running()
                || self.versions_writing()
                || self
                    .metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata.has_writes_for(source)))
            && let Some(record) = self.queued_file_commands.get_mut(&ticket)
        {
            record.turn = Some(turn);
            self.after_writes = Some(AfterWrites::FileTurn {
                ticket,
                source: source.clone(),
            });
            return ChangeSet::default();
        }
        let Some(record) = self.queued_file_commands.remove(&ticket) else {
            turn.finish();
            return ChangeSet::default();
        };
        if let (Some(source), Some(metadata)) = (source.as_ref(), self.metadata.as_mut()) {
            metadata.hold_for(source);
        }
        // Rust-only: the status line will say how many folded away photos of a stack the command leaves alone.
        self.stacks_command_starts(match record.kind {
            QueuedKind::Rename { .. } => None,
            _ => source.as_deref(),
        });
        // INV-4: the gate stays held until the controller reports `Done`, i.e. until the catalog update after the file operation.
        self.active_gate_turn = Some(turn);
        self.active_command = Some((ticket, self.undo_slot()));
        let reverts_files = self.undo_key_reverts_files();
        self.sink.prepare_undo_hint(reverts_files);
        self.sink
            .prepare_rename_keep(!self.presenter.is_compare_visible() && !self.presenter.is_present_in_flight());
        let step = match record.kind {
            QueuedKind::Rename { new_name, .. } => {
                let current = self.catalog.current().map(|entry| entry.path().to_owned());
                let mut cx = FileActionCx {
                    catalog: &mut self.catalog,
                    sink: &mut self.sink,
                };
                self.file_action_controller
                    .rename(&mut cx, compare_selected.as_deref(), current.as_deref(), &new_name)
            }
            QueuedKind::MoveCopy {
                operation,
                force_picker,
            } => self.begin_move_copy(operation, force_picker, compare_selected),
            kind => {
                let current = self.catalog.current().map(|entry| entry.path().to_owned());
                let mut cx = FileActionCx {
                    catalog: &mut self.catalog,
                    sink: &mut self.sink,
                };
                match kind {
                    QueuedKind::RunAction { index } => self.file_action_controller.run_action(
                        &mut cx,
                        index,
                        compare_selected.as_deref(),
                        current.as_deref(),
                    ),
                    _ => self
                        .file_action_controller
                        .recycle(&mut cx, compare_selected.as_deref(), current.as_deref()),
                }
            }
        };
        // Rust-only (R5a): a refusal or a cancel leaves the photo the held keys were not meant for.
        let not_done = match &step {
            FileActionStep::Pending | FileActionStep::Done(FileActionDone::Undone(_)) => false,
            FileActionStep::Done(FileActionDone::Finished { succeeded }) => !succeeded,
            FileActionStep::Done(FileActionDone::Canceled) => true,
            FileActionStep::Done(FileActionDone::Renamed(result)) => {
                !matches!(result.status, FileRenameStatus::Renamed | FileRenameStatus::NoChange)
            }
        };
        let mut result = self.handle_step(step);
        if not_done {
            result.merge(self.drop_held_keys());
        }
        result
    }

    /// The command must not run: its turn ends and the keys behind it are dropped.
    fn refuse_queued_command(&mut self, ticket: u64, turn: GateTurn) -> ChangeSet {
        self.queued_file_commands.remove(&ticket);
        turn.finish();
        // The keys behind it were meant to follow it: here they would change another photo.
        self.deferred.clear();
        self.show_action_not_run()
    }

    /// Delivers an executor / undo result: `file_action_controller.handle_event(cx, event)` then `handle_step`.
    pub(super) fn handle_file_action_event(&mut self, event: FileActionEvent) -> ChangeSet {
        self.retarget_metadata_for(&event);
        let reverts_files = self.undo_key_reverts_files();
        self.sink.prepare_undo_hint(reverts_files);
        self.sink
            .prepare_rename_keep(!self.presenter.is_compare_visible() && !self.presenter.is_present_in_flight());
        let step = {
            let mut cx = FileActionCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            self.file_action_controller.handle_event(&mut cx, event)
        };
        let result = self.handle_step(step);
        // Rust-only (L8): the job moved the members with the files; read them again.
        self.queue_collection_op(CollectionOp::Load);
        result
    }

    /// Applies a controller step after the sink calls were replayed: `Pending` keeps the turn in `active_gate_turn`; `Done(Finished)`
    /// finishes it; `Done(Canceled)` finishes it (the C# exception escaped, nothing restored); `Done(Undone(result))` runs the second half of
    /// `UndoCoreAsync` (`finish_undo`).
    pub(super) fn handle_step(&mut self, step: FileActionStep) -> ChangeSet {
        // The sink calls the controller recorded (and the debt of a finished present) are replayed BEFORE the turn is released.
        let mut result = self.apply_sink_actions();
        if let FileActionStep::Done(done) = &step {
            self.stacks_command_ended(matches!(done, FileActionDone::Finished { succeeded: true }));
        }
        match step {
            FileActionStep::Pending => {}
            FileActionStep::Done(
                FileActionDone::Finished { .. } | FileActionDone::Canceled | FileActionDone::Renamed(_),
            ) => {
                self.undo_context = None;
                self.release_active_turn();
            }
            FileActionStep::Done(FileActionDone::Undone(undone)) => match self.undo_context.take() {
                Some(context) => result.merge(self.finish_undo(context, undone)),
                None => self.release_active_turn(),
            },
        }
        result
    }

    /// Finishes the gate turn of the running file action or undo (C# `finally` of `RunQueuedAsync` / `RunExclusiveAsync`).
    pub(super) fn release_active_turn(&mut self) {
        if let Some((ticket, before)) = self.active_command.take() {
            let after = self.undo_slot();
            if after.is_some() && after != before {
                self.file_undo_ticket = Some(ticket);
            }
        }
        if let Some(turn) = self.active_gate_turn.take() {
            turn.finish();
            self.release_metadata_hold();
        }
    }

    /// What the file Undo would take now.
    pub(super) fn undo_slot(&self) -> Option<UndoActionIdentity> {
        self.undo_service
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .last_undo_action_identity()
    }

    /// The gate became completely free (`MainEvent::GateReleased`): continues a settings reload that waited for it.
    pub(super) fn on_gate_released(&mut self) -> ChangeSet {
        self.settings_reloads_waiting = self.settings_reloads_waiting.saturating_sub(1);
        self.continue_settings_reload()
    }

    /// C# `IsFileActionInProgress` (line 618): `file_action_gate.is_held()`.
    pub fn is_file_action_in_progress(&self) -> bool {
        self.file_action_gate.is_held()
    }

    /// C# `WhenFileActionIdleAsync()` (line 621): `file_action_gate.when_released(waiter)`; true when the gate was already free and the
    /// waiter ran inline. The window close waits with it (R7-7).
    ///
    /// Rust-only (R5a): while rating writes are outstanding the waiter is kept until they are done, then handed to the gate.
    /// The same for collection writes (L8).
    /// Rust-only (E4): the same for a quick edit not stored yet.
    pub fn when_file_action_idle(&self, waiter: UiAction) -> bool {
        if self.collections_outstanding() {
            self.hold_for_collections(waiter);
            return false;
        }
        if self.searches_outstanding() {
            self.hold_for_searches(waiter);
            return false;
        }
        // Rust-only: a scan is stopped and writes the index it holds.
        if self.library_outstanding() {
            self.hold_for_library(waiter);
            return false;
        }
        if let Some(metadata) = self.metadata.as_ref().filter(|_| self.metadata_outstanding()) {
            metadata.add_idle_waiter(waiter);
            return false;
        }
        // Rust-only: the analysis results are being written.
        if self.analysis_outstanding() {
            self.hold_for_analysis(waiter);
            return false;
        }
        // Rust-only (E6): a running export holds the waiter until its `Done`.
        if self.is_exporting() {
            self.keep_export_waiter(waiter);
            return false;
        }
        // Rust-only (E4): the export options are being written.
        if self.export_settings_writing() {
            self.keep_export_settings_waiter(waiter);
            return false;
        }
        // Rust-only: so does a running blend.
        if self.is_merging() {
            self.keep_merge_waiter(waiter);
            return false;
        }
        // Rust-only: and a heavy job of a feature, or a change of stacks or people not written yet.
        if self.features_heavy() || self.features_writes_pending() {
            self.keep_feature_waiter(waiter);
            return false;
        }
        if self.edit_outstanding() {
            self.add_edit_waiter(waiter);
            return false;
        }
        // Rust-only (W4): the workspace settings are being written.
        if self.workspace_outstanding() {
            self.hold_for_workspace(waiter);
            return false;
        }
        // Rust-only: the stored faces follow the last moves before the window goes.
        let waiter = match self.hold_for_faces(waiter) {
            Ok(()) => return false,
            Err(waiter) => waiter,
        };
        // Rust-only: the index of the library folders is written before the window goes.
        match self.hold_for_library_follow(waiter) {
            Ok(()) => false,
            Err(waiter) => self.file_action_gate.when_released(waiter),
        }
    }

    // ---- undo ----

    /// C# `UndoAsync()` (line 640): `file_action_gate.run_exclusive(..)`; nothing happens (no-op) while anything holds the gate (OC14).
    /// With the turn: `current_folder = session.folder`, `undo_epoch = folder_load_epoch`, `file_action_controller.undo_last(cx, current_folder)`,
    /// `handle_step`.
    pub fn undo(&mut self) -> ChangeSet {
        self.touch_library_search();
        // Rust-only (R6): a rating key that still waits for its photo is the newest operation and is not there yet.
        if self
            .deferred
            .iter()
            .any(|(_, command)| matches!(command, Deferred::Metadata { .. }))
            // Rust-only (multi-select): nor is a collection batch still being written.
            || self.collections.batch_outstanding()
        {
            return self.show_operation_busy();
        }
        let gate = self.file_action_gate.clone();
        let mut result = ChangeSet::default();
        let started = gate.run_exclusive(|turn| {
            self.active_gate_turn = Some(turn);
            // Rust-only (C7): an Undo changes the list the cells came from, so it leaves the survey first.
            result = self.close_survey();
            self.undo_pressed_on = self.catalog.current().map(|entry| entry.path().to_owned());
            result.merge(self.undo_after_writes(self.folder_load_epoch));
        });
        if !started {
            // Rust-only: an Undo refused by the busy gate says so.
            return self.show_operation_busy();
        }
        result
    }

    /// The body of [`undo`](Self::undo) with its turn in `active_gate_turn`. Rust-only (R5a): it first waits for every
    /// accepted rating write and holds later ones back until it is over. `undo_epoch` is the folder load at the key
    /// press: a folder opened during the wait is not replaced by the reopen of [`finish_undo`](Self::finish_undo).
    pub(super) fn undo_after_writes(&mut self, undo_epoch: i64) -> ChangeSet {
        if self.metadata_busy() {
            self.after_writes = Some(AfterWrites::Undo { undo_epoch });
            return ChangeSet::default();
        }
        // Rust-only (multi-select, D17): a newer collection batch, paste or rating change is undone instead.
        match self.newest_undo() {
            Some(UndoKind::Collection) => return self.undo_collection_batch(),
            // It keeps the turn until written.
            Some(UndoKind::Paste) => return self.begin_edit_undo(),
            // Said once; the Ctrl+Z after this one takes what is older.
            Some(UndoKind::Nothing) => {
                self.batch.nothing_to_undo = None;
                self.release_active_turn();
                let text = self.with_ctx(|ctx| batch_texts::nothing_to_undo(ctx.texts.code()));
                return self.set_status_text(&text);
            }
            // An ordinary write, so the turn ends here.
            Some(UndoKind::Settings) => {
                self.release_active_turn();
                return self.undo_settings_xmp();
            }
            // Rust-only (R6): it is an ordinary write, so the turn ends here.
            Some(UndoKind::Metadata) => {
                if let Some(changes) = self.undo_metadata() {
                    self.release_active_turn();
                    return changes;
                }
            }
            Some(UndoKind::File) | None => {}
        }
        // Rust-only: what is left to undo moves files.
        if self.files_are_refused() {
            self.release_active_turn();
            return self.show_not_in_list();
        }
        // Rust-only (L8): the undo moves files back; a running collection toggle is over first. So is a video the
        // player still holds.
        let played = self.video_player_paths();
        if self.video_holds(&played) || self.collections.toggle_running() || self.versions_writing() {
            self.after_writes = Some(AfterWrites::Undo { undo_epoch });
            return ChangeSet::default();
        }
        // Rust-only (multi-select): the pending batch is undone file by file.
        let batch = self
            .undo_service
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .pending_batch();
        if let Some(photos) = batch {
            return self.begin_batch_undo(undo_epoch, photos);
        }
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.hold_all();
        }
        self.sink
            .prepare_rename_keep(!self.presenter.is_compare_visible() && !self.presenter.is_present_in_flight());
        let scope = self.view_scope();
        self.undo_context = Some(UndoContext {
            undo_epoch,
            scope: scope.clone(),
        });
        let step = {
            let mut cx = FileActionCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            self.file_action_controller.undo_last_in(&mut cx, scope)
        };
        self.handle_step(step)
    }

    /// Rust-only: the window close was deferred because a file action holds the gate; the status line says an operation
    /// is still running, so the window does not look hung. The returned change set goes through the window's `apply_changes`.
    pub fn show_close_deferred_status(&mut self) -> ChangeSet {
        // Rust-only: a window that waits to close plays nothing.
        let mut result = self.video_stop();
        // Rust-only (multi-select): the close waits for the running file only, not for the rest of a batch.
        self.cancel_file_batch();
        self.cancel_auto_batch();
        // Rust-only (E4): the close must not wait for the save delay.
        self.flush_edit();
        let only_job = (self.is_exporting() || self.is_merging())
            && !self.is_file_action_in_progress()
            && !self.metadata_outstanding()
            && !self.edit_outstanding()
            && !self.workspace_outstanding();
        let text = if !only_job {
            self.with_ctx(crate::viewmodels::format::status::file_action_still_running)
        } else if self.is_merging() {
            self.merge_closing_text()
        } else {
            self.export_sentence(ExportText::Closing)
        };
        result.merge(self.set_status_text(&text));
        result
    }

    /// Rust-only: the launch path does not exist (deleted file, unplugged drive, typo); shows "Could not open the folder: PATH"
    /// instead of leaving a blank window. The returned change set goes through the window's `apply_changes`. Like a failed folder load it is
    /// kept until the next open (and the overlay shows it as an error).
    pub fn show_launch_path_missing(&mut self, path: &str) -> ChangeSet {
        self.folder_open_error = self.with_ctx(|ctx| crate::viewmodels::format::status::folder_open_failed(path, ctx));
        ChangeSet::of(MainProperty::StatusText)
    }

    /// Sets the "another operation is in progress" status line for a command the gate refused.
    pub(super) fn show_operation_busy(&mut self) -> ChangeSet {
        let text = self.with_ctx(crate::viewmodels::format::status::operation_busy);
        self.set_status_text(&text)
    }

    /// C# `UndoCoreAsync` lines 647 to 663, run when the controller reports `Done(Undone(result))`: when
    /// `FileActionController::restores_outside_folder(result, current_folder)`: `reload_path = reload_path_after_undo(result)`,
    /// `folder = parent directory of reload_path` (non-empty), then `open_folder_core(folder, Some(reload_path), Some(undo_epoch),
    /// OpenPurpose::UndoReopen { .. })` and the gate turn stays held until that open finishes (`finish_open` releases it);
    /// otherwise the turn finishes now.
    pub(super) fn finish_undo(&mut self, ctx: UndoContext, result: Option<UndoResult>) -> ChangeSet {
        let UndoContext { undo_epoch, scope } = ctx;
        if FileActionController::restores_outside_view(result.as_ref(), scope.as_ref()) {
            // Open at a member that really came back: `source` (first manifest member) may be a permanently deleted one.
            let reload_path = result.as_ref().and_then(FileActionController::reload_path_after_undo);
            let folder = reload_path
                .as_deref()
                .filter(|path| !path.is_empty())
                .and_then(get_directory_name)
                .filter(|folder| !folder.is_empty());
            if let (Some(folder), Some(reload_path)) = (folder, reload_path) {
                // R09: the undo awaited; a folder the user opened meanwhile must not be replaced by the undo's source folder (the file
                // is restored on disk either way), nor get this undo's status.
                let error_message = result.and_then(|undone| undone.error_message);
                let leaves_list = matches!(scope, Some(ViewScope::List(_)));
                match self.open_folder_core(
                    &folder,
                    Some(&reload_path),
                    Some(undo_epoch),
                    OpenPurpose::UndoReopen {
                        error_message,
                        leaves_list,
                    },
                ) {
                    Ok(changes) => return changes,
                    Err(error) => self.log.error("The folder reopen after an undo failed", Some(&error)),
                }
            }
        }
        self.release_active_turn();
        ChangeSet::default()
    }

    /// The follow-up of `OpenPurpose::UndoReopen` (C# lines 659 to 661, run when the reopen finished or was dropped): when `epoch ==
    /// Some(folder_load_epoch)` and the undo's `error_message` is non-empty it becomes the event status (the reload wrote its own);
    /// then the undo's gate turn is released (the gate stayed held until the reopen finished).
    pub(super) fn on_undo_reopen_finished(&mut self, epoch: Option<i64>, error_message: Option<String>) -> ChangeSet {
        let mut result = ChangeSet::default();
        if epoch == Some(self.folder_load_epoch)
            && let Some(message) = error_message.filter(|message| !message.is_empty())
        {
            // A note on a succeeded undo: part of it was not restored.
            result.merge(self.set_failure_status(&message));
        }
        self.release_active_turn();
        result
    }

    /// The follow-up of `OpenPurpose::DuplicateReload` (C# `ReloadFolderAsync` result): `duplicate_controller.on_reload_finished(cx,
    /// still_current)`, the recorded sink calls are replayed and the gate turn of the batch is released when the step is over.
    pub(super) fn on_duplicate_reload_finished(&mut self, still_current: bool) -> ChangeSet {
        let step = {
            let mut cx = DuplicateCleanupCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            self.duplicate_controller.on_reload_finished(&mut cx, still_current)
        };
        self.handle_duplicate_step(step, true)
    }

    /// A `DuplicateReload` dropped as superseded while it negotiated: `duplicate_controller.on_reload_dropped(cx)`, then as
    /// [`Self::on_duplicate_reload_finished`].
    pub(super) fn on_duplicate_reload_dropped(&mut self) -> ChangeSet {
        let step = {
            let mut cx = DuplicateCleanupCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            self.duplicate_controller.on_reload_dropped(&mut cx)
        };
        self.handle_duplicate_step(step, true)
    }

    // ---- viewer commands ----

    /// C# `ToggleFit()` (line 666): `viewer.reset_fit(0.0, 0.0)` (C# defaults), then `apply_viewer_update`.
    pub fn toggle_fit(&mut self) -> ChangeSet {
        let update = self.viewer.borrow_mut().reset_fit(0.0, 0.0);
        self.apply_viewer_update(update)
    }

    /// C# `ZoomIn()`.
    pub fn zoom_in(&mut self) -> ChangeSet {
        let update = self.viewer.borrow_mut().zoom_in();
        self.apply_viewer_update(update)
    }

    /// C# `ZoomOut()`.
    pub fn zoom_out(&mut self) -> ChangeSet {
        let update = self.viewer.borrow_mut().zoom_out();
        self.apply_viewer_update(update)
    }

    /// C# `ZoomActualSize()` (line 671): no-op without images; else `viewer.zoom_to_actual_size()`.
    pub fn zoom_actual_size(&mut self) -> ChangeSet {
        if !self.has_images() {
            return ChangeSet::default();
        }
        let update = self.viewer.borrow_mut().zoom_to_actual_size();
        self.apply_viewer_update(update)
    }

    /// C# `ViewerState.ZoomModeChanged` handler (MainViewModel line 117) for a change made outside the view model (the shell input: D1, wheel, keys,
    /// click zoom, Fit): `presenter.set_viewer_zoom(viewer.effective_zoom())`, which lets the zoom detail loader start or drop the full-resolution decode.
    pub fn on_viewer_zoom_mode_changed(&mut self) -> ChangeSet {
        // The displayed zoom percent changed with the zoom (C# `MainViewModel.cs` lines 140 to 143: `DisplayZoomPercent` -> `InfoOverlay.Refresh()`),
        let mut changes = ViewerChanges::default();
        changes.insert(ViewerProperty::DisplayZoomPercent);
        // Rust-only: a video is not zoomed or panned, so whatever zoomed its poster is undone.
        if self.video_in_loupe().is_some() && !self.viewer.borrow().is_fit() {
            let reset = self.viewer.borrow_mut().reset_fit(0.0, 0.0);
            changes = changes.union(reset.changes);
        }
        self.apply_viewer_update(ViewerUpdate {
            changes,
            zoom_mode_changed: true,
        })
    }

    /// C# `ToggleFullscreen()` (line 697).
    pub fn toggle_fullscreen(&mut self) -> ChangeSet {
        let update = self.viewer.borrow_mut().toggle_fullscreen();
        self.apply_viewer_update(update)
    }

    /// C# `ExitFullscreen()` (line 698).
    pub fn exit_fullscreen(&mut self) -> ChangeSet {
        let update = self.viewer.borrow_mut().exit_fullscreen();
        self.apply_viewer_update(update)
    }

    /// C# `ToggleInfoOverlay()` (line 681). `show_info_overlay` is flipped in a copy of the CURRENT settings that is installed as the
    /// override BEFORE the overlay refresh and `notify_exif_line_changed` (they must read the new value); then the copy is saved with
    /// `store.save`. Save OK: the override is cleared again when it was not installed before (the store now holds the value). Save error
    /// (C# IOException, UnauthorizedAccess, NotSupported, Argument): logged `Could not save the info overlay setting`; the override stays
    /// (`SettingsSource::commit_edit` marks it provisional) so the overlay still toggles for this session.
    pub fn toggle_info_overlay(&mut self) -> ChangeSet {
        let edit = self
            .settings
            .begin_edit(|settings| settings.show_info_overlay = !settings.show_info_overlay);
        let mut result = self.refresh_overlay();
        result.merge(self.notify_exif_line_changed());
        if let Err(error) = self.settings.commit_edit(edit) {
            // The overlay still toggles for this session; only persisting failed.
            self.log.error("Could not save the info overlay setting", Some(&error));
        }
        result
    }

    /// C# `RefreshView()` (line 706): `None` without images. Else `scaling_changed = viewer.effective_scaling_quality() != HighQuality`;
    /// `viewer.set_force_high_quality_scaling(true)`; `effective_zoom = if viewer.is_fit() { fit_zoom } else { zoom }`;
    /// `(resolution, presenter_changes) = presenter.refresh_zoom_detail(effective_zoom)`; when the log is enabled one info line
    /// `Refresh view: scalingChanged=.. resolution=.. effectiveZoom=<0.####, invariant> fit=..`; returns the outcome and the changes.
    pub fn refresh_view(&mut self) -> (Option<ViewRefreshOutcome>, ChangeSet) {
        if !self.has_images() {
            return (None, ChangeSet::default());
        }
        let (scaling_changed, is_fit, effective_zoom) = {
            let viewer = self.viewer.borrow();
            let zoom = if viewer.is_fit() {
                viewer.fit_zoom()
            } else {
                viewer.zoom()
            };
            (
                viewer.effective_scaling_quality() != ScalingQuality::HighQuality,
                viewer.is_fit(),
                zoom,
            )
        };
        let forced = self.viewer.borrow_mut().set_force_high_quality_scaling(true);
        let (resolution, presenter_changes) = self.presenter.refresh_zoom_detail(effective_zoom);
        let resolution = ZoomDetailRefreshResult::from(resolution);
        if self.log.enabled() {
            self.log.info(&format!(
                "Refresh view: scalingChanged={} resolution={resolution:?} effectiveZoom={} fit={}",
                pascal_bool(scaling_changed),
                format_zoom(effective_zoom),
                pascal_bool(is_fit),
            ));
        }
        let mut result = ChangeSet {
            viewer: forced,
            ..ChangeSet::default()
        };
        result.merge(self.finish_presenter_call(presenter_changes));
        (
            Some(ViewRefreshOutcome {
                scaling_changed,
                resolution,
            }),
            result,
        )
    }

    // ---- external editor and clipboard ----

    /// Replaces the launcher (C# `StartExternalEditor` setter).
    pub fn set_external_editor_launcher(&mut self, launcher: Box<dyn ExternalEditorLauncher>) {
        self.external_editor = launcher;
    }

    /// C# `CanOpenInExternalEditor` at 7eaee2a2: an effective editor and an open image.
    pub fn can_open_in_external_editor(&self) -> bool {
        ExternalEditors::effective_default(&self.settings.current()).is_some() && self.has_images()
    }

    /// C# `OpenInExternalEditor()`: launch the effective default; no editor opens Settings at its editor field.
    pub fn open_in_external_editor(&mut self) -> Result<ChangeSet, ExternalEditorBug> {
        let Some(editor) = ExternalEditors::effective_default(&self.settings.current()) else {
            return Ok(self.show_settings_at(SettingsTarget::ExternalEditor));
        };
        self.launch_external_editor(&editor)
    }

    /// Port of MainViewModel.LaunchExternalEditor, C# 7eaee2a2 lines805-829.
    fn launch_external_editor(&mut self, editor: &ExternalEditor) -> Result<ChangeSet, ExternalEditorBug> {
        if let Some(refused) = self.route_photo_command(PhotoCommand::ExternalEditor) {
            return Ok(refused);
        }
        let Some(shown) = self.current_file_path() else {
            return Ok(ChangeSet::default());
        };
        // Rust-only: an editor of pictures gets no video.
        if is_video_path(&shown) {
            return Ok(self.refuse_video());
        }
        let title = self.with_ctx(|ctx| ctx.texts.get("dialog.externalEditor.failedTitle"));
        if !self.file_system.file_exists(Path::new(&shown)) {
            let message = self.with_ctx(|ctx| {
                ctx.texts.format_with(
                    "dialog.externalEditor.fileMissing",
                    &[LocArg::new("fileName", get_file_name(&shown))],
                    ctx.numbers,
                )
            });
            self.dialog_service.show_error(&title, &message);
            return Ok(ChangeSet::default());
        }
        let paired = self
            .catalog
            .find(&shown)
            .and_then(|entry| entry.capture_group.as_ref())
            .map(pr_core::catalog::types::CaptureGroup::raw_path);
        let path = ExternalEditors::resolve_file_to_send(
            &shown,
            paired,
            self.settings.current().external_editor_sends_raw_original,
            &|path| self.file_system.file_exists(Path::new(path)),
        );
        if editor.path.trim().is_empty() || !self.file_system.file_exists(Path::new(&editor.path)) {
            let message = self.with_ctx(|ctx| {
                ctx.texts.format_with(
                    "dialog.externalEditor.exeMissing",
                    &[LocArg::new("path", editor.path.as_str())],
                    ctx.numbers,
                )
            });
            self.dialog_service.show_error(&title, &message);
            return Ok(ChangeSet::default());
        }
        let command_line = ExternalEditors::build_arguments(Some(&editor.arguments), &path)
            .ok_or_else(|| ExternalEditorBug("Cannot build external editor arguments for an empty path".into()))?;
        match self.external_editor.launch(&editor.path, &path, &command_line) {
            Ok(()) => Ok(ChangeSet::default()),
            Err(ExternalEditorFailure::Expected { message }) => {
                self.dialog_service.show_error(&title, &message);
                Ok(ChangeSet::default())
            }
            Err(ExternalEditorFailure::Unexpected { message }) => Err(ExternalEditorBug(message)),
        }
    }

    /// Replaces the clipboard (C# `Clipboard` setter).
    pub fn set_clipboard(&mut self, clipboard: Box<dyn ClipboardService>) {
        self.clipboard = clipboard;
    }

    /// C# `CanCopyCurrentFilePath` (line 762): `has_images && current_file_path().is_some()`.
    pub fn can_copy_current_file_path(&self) -> bool {
        self.has_images() && self.current_file_path().is_some()
    }

    /// C# `CurrentFilePath()` (line 764): `multi_selected_path() or else presenter.current_presented_path() or else catalog.current().path`,
    /// `None` when empty.
    pub(super) fn current_file_path(&self) -> Option<String> {
        self.presenter
            .multi_selected_path()
            .or_else(|| self.presenter.current_presented_path())
            .or_else(|| self.catalog.current().map(pr_core::catalog::types::CatalogEntry::path))
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
    }

    /// Rust-only (L6): what a file command of the right-click menu acts on now: the photo of Recycle and Rename, and the
    /// one of copy and the external editor. The menu compares it at open and at choice, as a filter or a folder change
    /// can swap the photo while it is modal. `None`: nothing, or keys wait to move on.
    pub fn menu_file_target(&self) -> Option<(String, Option<String>)> {
        if !self.deferred.is_empty() {
            return None;
        }
        self.action_source().map(|source| (source, self.current_file_path()))
    }

    /// Rust-only (L6): a command of the right-click menu was dropped, its photo being no longer certain.
    pub fn report_menu_action_not_run(&mut self) -> ChangeSet {
        self.show_action_not_run()
    }

    /// C# `CopyFileName()` (line 771): file name with extension to the clipboard; the event status becomes `status.copiedFileName`
    /// on success or `status.clipboardCopyFailed` on failure. No path -> nothing.
    pub fn copy_file_name(&mut self) -> ChangeSet {
        let Some(path) = self.current_file_path() else {
            return ChangeSet::default();
        };
        let name = get_file_name(&path).to_owned();
        let copied = self.clipboard.try_set_text(&name);
        let text = if copied {
            self.with_ctx(|ctx| {
                ctx.texts.format_with(
                    "status.copiedFileName",
                    &[LocArg::new("fileName", name.as_str())],
                    ctx.numbers,
                )
            })
        } else {
            self.with_ctx(|ctx| ctx.texts.get("status.clipboardCopyFailed"))
        };
        if copied {
            self.set_status_text(&text)
        } else {
            self.set_failure_status(&text)
        }
    }

    /// C# `CopyFullPathname()` (line 780): as `copy_file_name` with the full path and `status.copiedFullPath {path}`.
    pub fn copy_full_pathname(&mut self) -> ChangeSet {
        let Some(path) = self.current_file_path() else {
            return ChangeSet::default();
        };
        let copied = self.clipboard.try_set_text(&path);
        let text = if copied {
            self.with_ctx(|ctx| {
                ctx.texts.format_with(
                    "status.copiedFullPath",
                    &[LocArg::new("path", path.as_str())],
                    ctx.numbers,
                )
            })
        } else {
            self.with_ctx(|ctx| ctx.texts.get("status.clipboardCopyFailed"))
        };
        if copied {
            self.set_status_text(&text)
        } else {
            self.set_failure_status(&text)
        }
    }

    // ---- folder picker, duplicates, cache ----

    /// The folder the dialogs start in (C# `_currentSession?.Folder ?? Path.GetDirectoryName(_catalog.Current.Path)`): the session folder when
    /// a session exists (an EMPTY one stays empty, the C# null-coalescing operator tests for null only), else the catalog folder.
    fn start_folder(&self) -> Option<String> {
        match &self.current_session {
            Some(session) => Some(session.folder.clone()),
            None => self
                .catalog
                .current()
                .and_then(|entry| get_directory_name(entry.path()))
                // Rust-only: nothing is open yet.
                .or_else(|| self.recent_start_folder()),
        }
    }

    /// C# `PickAndOpenFolderAsync()` (line 790): `dialog.pick_folder(start)` with `start = session.folder or else parent of the catalog current
    /// path`; a non-blank selection -> `open_folder(selection, None)`.
    pub fn pick_and_open_folder(&mut self) -> ChangeSet {
        // Rust-only: a slideshow ends before the dialog covers it.
        let mut stopped = self.slideshow_stop_for_dialog();
        let start = self.start_folder();
        let selected = self.dialog_service.pick_folder(start.as_deref().map(Path::new));
        let Some(selected) = selected else {
            return stopped;
        };
        // ST-PATHLOSSY: a picked folder whose name holds an unpaired surrogate would open another folder (lossy name).
        let Ok(selected) = pr_core::file_actions::errors::path_to_journal_string(&selected) else {
            self.log
                .error("The picked folder has an unrepresentable name; it was not opened", None);
            return stopped;
        };
        if selected.trim().is_empty() {
            return stopped;
        }
        match self.open_folder(&selected, None) {
            Ok(changes) => stopped.merge(changes),
            Err(error) => self.log.error("Could not open the picked folder", Some(&error)),
        }
        stopped
    }

    /// C# `RemoveDuplicatesAsync(removeNumbered)` (line 804): `file_action_gate.run_exclusive`; with the turn
    /// `duplicate_controller.remove_duplicates(cx, remove_numbered)`; `Pending` keeps the turn in `duplicate_gate_turn` until the
    /// controller reports `Done` / `Canceled`. No-op while anything holds the gate.
    pub fn remove_duplicates(&mut self, remove_numbered: bool) -> ChangeSet {
        // Rust-only: duplicates are looked for in one folder.
        if self.files_are_refused() || self.is_list_view() {
            return self.show_not_in_list();
        }
        let gate = self.file_action_gate.clone();
        let mut result = ChangeSet::default();
        gate.run_exclusive(|turn| {
            self.duplicate_gate_turn = Some(turn);
            result = self.remove_duplicates_after_writes(remove_numbered);
        });
        result
    }

    /// The body of [`remove_duplicates`](Self::remove_duplicates) with its turn in `duplicate_gate_turn`. Rust-only
    /// (R5a): as [`undo_after_writes`](Self::undo_after_writes), it waits for the rating writes and holds later ones back.
    pub(super) fn remove_duplicates_after_writes(&mut self, remove_numbered: bool) -> ChangeSet {
        if self.metadata_busy() {
            self.after_writes = Some(AfterWrites::Duplicates {
                remove_numbered,
                epoch: self.folder_load_epoch,
                cancelled: Cell::new(false),
            });
            return ChangeSet::default();
        }
        // Rust-only: a list was asked for while the rating writes ran.
        if self.files_are_refused() || self.is_list_view() {
            if let Some(turn) = self.duplicate_gate_turn.take() {
                turn.finish();
            }
            return self.show_not_in_list();
        }
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.hold_all();
        }
        let step = {
            let mut cx = DuplicateCleanupCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            self.duplicate_controller.remove_duplicates(&mut cx, remove_numbered)
        };
        self.handle_duplicate_step(step, true)
    }

    /// Delivers a hash / recycle / cache-clear result: `duplicate_controller.handle_event(cx, event)`, replay, release the gate turn on
    /// `Done` / `Canceled`.
    pub(super) fn handle_duplicate_event(&mut self, event: DuplicateCleanupEvent) -> ChangeSet {
        // "Clear cache" is not under the gate: its completion must not release the turn of a duplicate check that runs meanwhile.
        let releases_turn = !matches!(event, DuplicateCleanupEvent::CacheCleared { .. });
        if let DuplicateCleanupEvent::Recycled {
            outcome: RecycleOutcome::Result(recycled),
            ..
        } = &event
            && recycled.succeeded
        {
            self.forget_removed_photo(&recycled.source);
        }
        let step = {
            let mut cx = DuplicateCleanupCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            self.duplicate_controller.handle_event(&mut cx, event)
        };
        self.handle_duplicate_step(step, releases_turn)
    }

    /// Replays what a duplicate-cleanup step recorded, then releases the gate turn when the step is over and `releases_turn`.
    fn handle_duplicate_step(&mut self, step: DuplicateCleanupStep, releases_turn: bool) -> ChangeSet {
        let result = self.apply_sink_actions();
        if releases_turn && step != DuplicateCleanupStep::Pending {
            if let Some(turn) = self.duplicate_gate_turn.take() {
                turn.finish();
                self.release_metadata_hold();
            }
        }
        result
    }

    /// C# `CancelDuplicateCheck()` (line 812): true while a check is hashing (Esc is consumed). Rust-only (R5a): also
    /// cancels, once, a check that still waits for rating writes.
    pub fn cancel_duplicate_check(&self) -> bool {
        if let Some(AfterWrites::Duplicates { cancelled, .. }) = &self.after_writes {
            return !cancelled.replace(true);
        }
        self.duplicate_controller.cancel_duplicate_check()
    }

    /// C# `DeferCloseForFileAction()` (line 818): false when no file action holds the gate; else cancels a hashing duplicate check and
    /// returns true (the window close waits with `when_file_action_idle`). Rust-only (R5a): also true while rating, flag or
    /// label writes are outstanding, so a close never drops an accepted one; a write that then fails is shown in a dialog.
    pub fn defer_close_for_file_action(&self) -> bool {
        // Rust-only (E6): a running export is cancelled, and the close waits until it has cleaned up.
        let exporting = self.is_exporting();
        if exporting {
            self.cancel_export();
        }
        // Rust-only: so is a running blend.
        let merging = self.is_merging();
        if merging {
            self.cancel_merge();
        }
        // Rust-only: so is a heavy job of a feature.
        let heavy = self.features_heavy();
        if heavy {
            self.features_stop_jobs();
        }
        // Rust-only: a photo analysis is cancelled; the close does not wait for it.
        self.stop_analysis();
        // Rust-only: a library scan is stopped, and the close waits until it has written what it holds.
        let library = self.library_outstanding();
        if library {
            self.stop_library_scan();
        }
        let defer = if self.is_file_action_in_progress() {
            self.cancel_duplicate_check();
            true
        } else {
            // Rust-only (E4): a failed save is tried once more, by `show_close_deferred_status`.
            self.metadata_outstanding()
                || self.collections_outstanding()
                || self.searches_outstanding()
                // Rust-only: a paid result must not be left with a stale stat, nor a forgotten one on disk.
                || self.analysis_outstanding()
                || self.edit_outstanding()
                || self.edit_retry_waiting()
                // Rust-only (W4).
                || self.workspace_outstanding()
                // Rust-only (E4): the export options.
                || self.export_settings_writing()
                || self.library_follow().is_some_and(|follow| follow.is_outstanding())
                || self.faces_outstanding()
                || self.features_writes_pending()
        };
        let defer = defer || exporting || merging || heavy || library;
        self.close_deferred.set(self.close_deferred.get() || defer);
        defer
    }

    /// C# `ClearCacheAsync()` (line 828): `duplicate_controller.clear_cache(cx)` (NOT under the gate, as C#).
    pub fn clear_cache(&mut self) -> ChangeSet {
        let step = {
            let mut cx = DuplicateCleanupCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            self.duplicate_controller.clear_cache(&mut cx)
        };
        self.handle_duplicate_step(step, false)
    }

    // ---- dialogs ----

    /// C# `ShowRecovery()`.
    pub fn show_recovery(&self) {
        self.dialog_service.show_recovery();
    }

    /// C# `ShowDiagnostics()`.
    pub fn show_diagnostics(&self) {
        self.dialog_service.show_diagnostics();
    }

    /// C# `ShowSkippedFiles()`: `dialog.show_skipped_files(skipped_entries)`.
    pub fn show_skipped_files(&self) {
        self.dialog_service.show_skipped_files(&self.skipped_entries);
    }

    /// C# `ShowBenchmark()` (line 849): `dialog.show_benchmark(session.folder or else parent of the catalog current path)`.
    pub fn show_benchmark(&self) {
        let folder = self.start_folder();
        self.dialog_service.show_benchmark(folder.as_deref().map(Path::new));
    }
}

/// C# `bool.ToString()`: `True` / `False`.
fn pascal_bool(value: bool) -> &'static str {
    if value { "True" } else { "False" }
}

/// C# `double.ToString("0.####", InvariantCulture)`: at most four decimals, no trailing zeros.
fn format_zoom(value: f64) -> String {
    let text = format!("{value:.4}");
    let trimmed = text.trim_end_matches('0').trim_end_matches('.');
    if trimmed.is_empty() || trimmed == "-" || trimmed == "-0" {
        "0".to_owned()
    } else {
        trimmed.to_owned()
    }
}

impl From<crate::coordinators::zoom_detail::ZoomDetailRefreshResult> for ZoomDetailRefreshResult {
    /// The presenter returns the loader's enum, `ViewRefreshOutcome` carries the `viewport::fit` one:
    /// two definitions with the same variants.
    fn from(value: crate::coordinators::zoom_detail::ZoomDetailRefreshResult) -> Self {
        use crate::coordinators::zoom_detail::ZoomDetailRefreshResult as Loader;
        match value {
            Loader::AlreadyFullResolution => Self::AlreadyFullResolution,
            Loader::PreviewSufficient => Self::PreviewSufficient,
            Loader::ShowedOriginal => Self::ShowedOriginal,
            Loader::LoadingOriginal => Self::LoadingOriginal,
            Loader::RetryingOriginal => Self::RetryingOriginal,
        }
    }
}

impl MainViewModel {
    /// W9-E5, C# `OpenInExternalEditor(string editorId)`: sends the photo to the declared editor with this id (ordinal) among `ExternalEditors::effective`;
    /// an unknown id does nothing. Same `Result` contract as `open_in_external_editor` (`Err` only for an `Unexpected` launch failure).
    pub fn open_in_external_editor_by_id(&mut self, editor_id: &str) -> Result<ChangeSet, ExternalEditorBug> {
        match ExternalEditors::effective(&self.settings.current())
            .into_iter()
            .find(|editor| editor.id == editor_id)
        {
            Some(editor) => self.launch_external_editor(&editor),
            None => Ok(ChangeSet::default()),
        }
    }

    /// C# `AddExternalEditor()` ("Add more editors..."): (dialog prompt, legacy materialisation, 32 cap, fresh id, `reconcile`, save).
    pub fn add_external_editor(&mut self) -> ChangeSet {
        let initial = ExternalEditors::effective_default(&self.settings.current())
            .filter(|editor| !editor.path.trim().is_empty())
            .and_then(|editor| get_directory_name(&editor.path));
        // Rust-only: a slideshow ends before the dialog covers it.
        let stopped = self.slideshow_stop_for_dialog();
        let Some(mut added) = self
            .dialog_service
            .prompt_add_external_editor(initial.as_deref().map(Path::new))
        else {
            return stopped;
        };
        if added.path.trim().is_empty() {
            return stopped;
        }
        let mut settings = (*self.settings.current()).clone();
        Self::materialize_legacy_editor(&mut settings);
        if settings.external_editors.len() >= ExternalEditors::MAX_EDITORS {
            return stopped;
        }
        added.id = ExternalEditor::new_id();
        settings.external_editors.push(added);
        ExternalEditors::reconcile(&mut settings);
        self.save_external_editor_settings(settings);
        stopped
    }

    /// C# `ChooseDefaultExternalEditor()` ("Set default editor...").
    pub fn choose_default_external_editor(&mut self) -> ChangeSet {
        let mut settings = (*self.settings.current()).clone();
        if Self::materialize_legacy_editor(&mut settings) {
            // C# materializes the live legacy list before the modal, even on Cancel; no save yet.
            self.settings.begin_edit(|current| *current = settings.clone());
        }
        if settings.external_editors.is_empty() {
            return ChangeSet::default();
        }
        let default = ExternalEditors::default(&settings);
        // Rust-only: a slideshow ends before the dialog covers it.
        let stopped = self.slideshow_stop_for_dialog();
        let chosen = self.dialog_service.prompt_default_external_editor(
            &settings.external_editors,
            default.as_ref().map(|editor| editor.id.as_str()),
        );
        let Some(chosen) = chosen.filter(|id| ExternalEditors::find(&settings, Some(id)).is_some()) else {
            return stopped;
        };
        // Read again: the end of a show saved the overlay setting after the list was read.
        let mut settings = (*self.settings.current()).clone();
        settings.default_external_editor_id = chosen;
        ExternalEditors::reconcile(&mut settings);
        self.save_external_editor_settings(settings);
        stopped
    }

    fn materialize_legacy_editor(settings: &mut pr_core::settings::app_settings::AppSettings) -> bool {
        if !settings.external_editors.is_empty() || settings.external_editor_path.trim().is_empty() {
            return false;
        }
        ExternalEditors::reconcile(settings);
        true
    }

    fn save_external_editor_settings(&self, settings: pr_core::settings::app_settings::AppSettings) {
        let edit = self.settings.begin_edit(|current| *current = settings);
        if let Err(error) = self.settings.commit_edit(edit) {
            self.log
                .error("Could not save the external editors setting", Some(&error));
        }
    }
}
