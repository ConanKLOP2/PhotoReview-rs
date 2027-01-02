//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the Delete, Move and Copy of the selected photos and
//! their Undo.
//!
//! A batch holds one exclusive turn of the file-action gate, and the metadata writes, from the key until the catalog and
//! the Undo slot are updated. The photos are planned on a worker, asked about once, taken out of the list together
//! (a Copy takes nothing out) and then handled one job at a time, so that Esc, a window close or another folder stops it
//! between two files. Never a permanent delete and never an overwrite. Ctrl+Z restores a Delete or a Move file by file
//! in the same way; a Copy has no Undo.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use pr_l10n::keys;
use pr_l10n::template::LocArg;

use pr_core::catalog::batch_view::TakenOut;
use pr_core::catalog::types::CatalogEntry;
use pr_core::file_actions::batch::{
    BatchExclusion, BatchItem, BatchOutcome, BatchPlan, BatchStop, BatchTarget, stop_after,
};
use pr_core::file_actions::companion_texts;
use pr_core::file_actions::types::{CompanionReport, UndoResult};
use pr_core::file_actions::undo::BatchUndoItem;
use pr_core::model::FileOperationType;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::{get_directory_name, get_file_name};
use pr_core::text::ignore_case_key;

use super::collections::CollectionOp;
use super::navigation::OpenPurpose;
use super::notify_move::SinkAction;
use super::rating::AfterWrites;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::batch_files::{self, BatchFilesEvent};
use crate::coordinators::file_action_gate::GateTurn;
use crate::coordinators::file_actions::recycle::{FileActionCx, FileActionEvent, UndoOutcome};
use crate::coordinators::presenter::state::{ImagePresenter, PresentRequest};
use crate::coordinators::traits::IFolderPicker;
use crate::localization::batch_texts::{self, TransferQuestion};
use crate::localization::cull_action_texts;

const WORKER: &str = "batch-files";

#[derive(Debug, Default)]
pub(super) struct BatchState {
    files: Option<FileRun>,
    undo: Option<UndoRun>,
    /// What the batch now in the Undo slot took out of the list.
    taken: Option<TakenBatch>,
    /// The ticket of the newest confirmed batch of any kind that left nothing to undo, until Ctrl+Z has said so.
    pub(super) nothing_to_undo: Option<u64>,
}

/// A batch Delete, Move or Copy from the key to its last report.
#[derive(Debug)]
struct FileRun {
    ticket: u64,
    operation: FileOperationType,
    /// Move, Copy: the folder, as picked or as the configured action has it.
    destination: Option<String>,
    /// The folder came from Move to / Copy to: it is remembered once a photo went there.
    remember: bool,
    /// The remembered folder before this batch.
    last_folder: Option<String>,
    /// The folder load, list version and set the question is about.
    epoch: i64,
    list: i32,
    selected: Vec<String>,
    /// Folded away photos of their stacks, which the batch leaves alone.
    stacks_left: usize,
    /// Where `selected` came from.
    from: BatchPhotos,
    /// Rejected photos a filter or a stack hides: the batch leaves them and the question says so.
    hidden: usize,
    /// Rejected photos of `selected` whose flag the planning worker no longer found on disk.
    unflagged: Arc<Mutex<Vec<String>>>,
    cancel: CancelToken,
    /// `None` until the question was answered with yes.
    progress: Option<Progress>,
}

#[derive(Debug)]
struct Progress {
    items: Vec<BatchItem>,
    taken: Vec<TakenOut>,
    /// One per item that ran, in order: the running one is `items[ran.len()]`.
    ran: Vec<Ran>,
    stop: Option<BatchStop>,
    /// The photo on screen when the first file started; another one at the end means the user has moved on.
    shown: Option<String>,
    /// `ReviewCatalog::reset_count` of the list the photos were taken out of.
    resets: u64,
}

/// How one photo ended; `None`: its job panicked.
type Ran = Option<BatchOutcome>;

/// Whether the photo went; `None`: it did not run (the service refused it and touched nothing).
fn fate(ran: &Ran) -> Option<bool> {
    let (rejected, succeeded) = match ran {
        Some(BatchOutcome::Single(result)) => (result.rejected, result.succeeded),
        Some(BatchOutcome::Group(result)) => (result.rejected, result.succeeded),
        Some(BatchOutcome::Changed) | None => (false, false),
    };
    (!rejected).then_some(succeeded)
}

/// One Ctrl+Z over the pending batch.
#[derive(Debug)]
struct UndoRun {
    ticket: u64,
    /// The folder load at the key press.
    epoch: i64,
    total: usize,
    /// Calls of `undo_batch_next` still to be made.
    left: usize,
    cancel: CancelToken,
    /// Paths that are back on disk.
    back: Vec<String>,
    restored: usize,
    failed: Vec<String>,
}

#[derive(Debug)]
struct TakenBatch {
    /// What the batch did: Delete or Move.
    operation: FileOperationType,
    /// `ReviewCatalog::reset_count` of the list it was taken out of.
    resets: u64,
    entries: Vec<TakenOut>,
}

/// Which photos a batch takes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BatchPhotos {
    /// The selected ones.
    Selected,
    /// Every shown photo flagged as rejected, whatever is selected.
    Rejected,
}

/// Where a new batch puts its photos.
#[derive(Debug)]
enum BatchTo {
    /// The Recycle Bin.
    Bin,
    /// Move to / Copy to: the remembered folder or the picker.
    Picked { force_picker: bool },
    /// The destination of a configured action, maybe relative to the photo folder.
    Folder(String),
}

/// How many folders the photos of `items` are in.
fn folder_count(items: &[BatchItem]) -> usize {
    items
        .iter()
        .map(|item| ignore_case_key(get_directory_name(&item.target.source).as_deref().unwrap_or_default()))
        .collect::<HashSet<_>>()
        .len()
}

/// The image files an entry stands for.
pub(super) fn image_paths(entry: &CatalogEntry) -> Vec<String> {
    match &entry.capture_group {
        Some(group) => group.image_paths().to_vec(),
        None => vec![entry.path().to_owned()],
    }
}

impl MainViewModel {
    pub(super) fn batch_running(&self) -> bool {
        self.batch.files.is_some() || self.batch.undo.is_some() || self.batch_edit_running()
    }

    /// Esc: the running batch or Undo stops after its current file. False when none runs.
    pub fn cancel_batch(&mut self) -> bool {
        self.cancel_file_batch() || self.cancel_rating_batch() || self.cancel_edit_batch()
    }

    /// What a window close stops: the file batch or its Undo. The close waits for the writes of a rating batch.
    pub(super) fn cancel_file_batch(&self) -> bool {
        let cancel = match (&self.batch.files, &self.batch.undo) {
            (Some(run), _) => &run.cancel,
            (None, Some(run)) => &run.cancel,
            (None, None) => return false,
        };
        cancel.cancel();
        true
    }

    /// The window is closed: no further file, and no restore session left open.
    pub(super) fn close_batch(&mut self) {
        self.cancel_file_batch();
        self.cancel_edit_batch();
        if self.batch.undo.is_some() {
            self.end_batch_undo_session();
        }
    }

    fn end_batch_undo_session(&self) {
        self.undo_service
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .end_batch_undo();
    }

    fn language_text(&self, text: impl FnOnce(&str) -> String) -> String {
        self.with_ctx(|ctx| text(ctx.texts.code()))
    }

    // ---- delete, move and copy ----

    /// The Delete key with photos selected.
    pub(super) fn recycle_selection(&mut self) -> ChangeSet {
        self.begin_file_batch(FileOperationType::Recycle, BatchTo::Bin, BatchPhotos::Selected)
    }

    /// Move to / Copy to with photos selected.
    pub(super) fn transfer_selection(&mut self, operation: FileOperationType, force_picker: bool) -> ChangeSet {
        self.begin_file_batch(operation, BatchTo::Picked { force_picker }, BatchPhotos::Selected)
    }

    /// The configured action `index` with photos selected. Its own confirmation gives way to the one of the batch.
    pub(super) fn run_action_on_selection(&mut self, index: i32) -> ChangeSet {
        let settings = self.settings.current();
        let Some(action) = usize::try_from(index).ok().and_then(|i| settings.actions.get(i)) else {
            return ChangeSet::default();
        };
        if action.operation == FileOperationType::Recycle {
            return self.recycle_selection();
        }
        if action.destination.trim().is_empty() {
            let text = self.with_ctx(|ctx| {
                ctx.texts.format_with(
                    keys::STATUS_ACTION_NO_DESTINATION,
                    &[LocArg::new("actionName", action.name.as_str())],
                    ctx.numbers,
                )
            });
            return self.set_failure_status(&text);
        }
        let to = BatchTo::Folder(action.destination.clone());
        self.begin_file_batch(action.operation, to, BatchPhotos::Selected)
    }

    /// The shown rejected photos go to the Recycle Bin, as one batch with its question and one Undo.
    pub(super) fn recycle_rejected(&mut self) -> ChangeSet {
        self.begin_file_batch(FileOperationType::Recycle, BatchTo::Bin, BatchPhotos::Rejected)
    }

    /// The shown rejected photos move to a folder that is always asked for.
    pub(super) fn move_rejected(&mut self) -> ChangeSet {
        let to = BatchTo::Picked { force_picker: true };
        self.begin_file_batch(FileOperationType::Move, to, BatchPhotos::Rejected)
    }

    /// The photos `from` names now.
    fn batch_photos(&self, from: BatchPhotos) -> Vec<String> {
        match from {
            BatchPhotos::Selected => self.selected_photos(),
            BatchPhotos::Rejected => self.rejected_photos().map(|found| found.shown).unwrap_or_default(),
        }
    }

    /// The set the question is about is still what the command would take.
    fn file_batch_unchanged(&self, from: BatchPhotos, epoch: i64, list: i32, photos: &[String]) -> bool {
        match from {
            BatchPhotos::Selected => self.batch_set_unchanged(epoch, list, photos),
            BatchPhotos::Rejected => {
                epoch == self.folder_load_epoch
                    && list == self.catalog.structural_version()
                    && self.batch_photos(from) == photos
            }
        }
    }

    /// Nothing is queued: with anything else under way a batch is refused.
    fn begin_file_batch(&mut self, operation: FileOperationType, to: BatchTo, from: BatchPhotos) -> ChangeSet {
        if self.is_closed {
            return ChangeSet::default();
        }
        // Rust-only: no file action while a list is being read.
        if self.files_are_refused() {
            return self.show_not_in_list();
        }
        if self.batch_running()
            || !self.queued_file_commands.is_empty()
            || !self.deferred.is_empty()
            // The list of the folder being left stays shown under the new load's epoch until the scan ends.
            || self.pending_open.is_some()
            || self.folder_coordinator.pending_order()
            || self.is_library_view_pending()
            || self.metadata_outstanding()
            || self.collections_outstanding()
            || self.edit_outstanding()
            || self.versions_writing()
            || self.is_exporting()
            || self.is_merging()
            || self.features_heavy()
        {
            return self.show_operation_busy();
        }
        let Some(executor) = self.file_action_controller.executor() else {
            return ChangeSet::default();
        };
        if executor.is_busy() {
            return self.show_operation_busy();
        }
        let mut hidden = 0;
        let selected = match from {
            BatchPhotos::Selected => self.selected_photos(),
            BatchPhotos::Rejected => {
                // With a flag not read yet nothing is taken: a part of the rejected photos is not what was asked.
                let Some(found) = self.rejected_photos() else {
                    return self.read_flags_first();
                };
                if found.shown.is_empty() {
                    return self.show_no_rejected(found.hidden);
                }
                hidden = found.hidden;
                found.shown
            }
        };
        let targets: Vec<BatchTarget> = selected
            .iter()
            .filter_map(|path| self.catalog.find(path))
            .map(|entry| BatchTarget {
                source: entry.path().to_owned(),
                group: entry.capture_group.clone(),
            })
            .collect();
        if targets.is_empty() {
            return ChangeSet::default();
        }
        let mut turn: Option<GateTurn> = None;
        let gate = self.file_action_gate.clone();
        if !gate.run_exclusive(|held| turn = Some(held)) {
            return self.show_operation_busy();
        }
        self.active_gate_turn = turn;
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        // R6: a rating made after this key is undone before the batch.
        self.active_command = Some((ticket, self.undo_slot()));
        // The set the question is about, read before any dialog.
        let (epoch, list) = (self.folder_load_epoch, self.catalog.structural_version());
        let mut result = ChangeSet::default();
        let (destination, remember, last_folder) = match to {
            BatchTo::Bin => (None, false, None),
            BatchTo::Folder(folder) => (Some(folder), false, None),
            BatchTo::Picked { force_picker } => {
                let (chosen, changes) = self.choose_batch_folder(operation, force_picker);
                result.merge(changes);
                let Some((folder, last_folder)) = chosen else {
                    self.release_active_turn();
                    return result;
                };
                (Some(folder), true, last_folder)
            }
        };
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.hold_all();
        }
        // Rust-only: the player and our readers let the selected videos go before the batch starts.
        let video_held = self.video_holds(&selected);
        self.batch.files = Some(FileRun {
            ticket,
            operation,
            destination,
            remember,
            last_folder,
            epoch,
            list,
            stacks_left: self.stacks_left(&selected),
            from,
            hidden,
            unflagged: Arc::default(),
            selected,
            cancel: CancelToken::new(),
            progress: None,
        });
        if video_held {
            self.after_writes = Some(AfterWrites::Batch { ticket, targets });
        } else {
            result.merge(self.start_batch_plan(ticket, targets));
        }
        let text = self.language_text(batch_texts::preparing);
        result.merge(self.set_status_text(&text));
        result
    }

    /// Plans the batch `ticket` on a worker; its turn is in `active_gate_turn`.
    pub(super) fn start_batch_plan(&mut self, ticket: u64, targets: Vec<BatchTarget>) -> ChangeSet {
        let Some(run) = self.batch.files.as_ref().filter(|run| run.ticket == ticket) else {
            return ChangeSet::default();
        };
        let (operation, destination, cancel) = (run.operation, run.destination.clone(), run.cancel.clone());
        let Some(executor) = self.file_action_controller.executor() else {
            self.drop_batch();
            return ChangeSet::default();
        };
        // Rust-only: the rejected photos were picked from values read earlier, so the disk is asked again.
        let recheck = (run.from == BatchPhotos::Rejected)
            .then(|| self.rejected_recheck())
            .flatten()
            .map(|check| (check, run.selected.clone(), Arc::clone(&run.unflagged)));
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                if let Some((check, selected, unflagged)) = recheck {
                    *unflagged.lock().unwrap_or_else(PoisonError::into_inner) = check(&selected);
                }
                let event = batch_files::plan(executor.as_ref(), ticket, targets, operation, destination, &cancel);
                inbox.send(MainEvent::BatchFiles(event));
            }),
        );
        ChangeSet::default()
    }

    /// The folder of Move to / Copy to, chosen and checked as for one photo, with the remembered folder it replaces.
    /// `None`: cancelled or refused.
    fn choose_batch_folder(
        &mut self,
        operation: FileOperationType,
        force_picker: bool,
    ) -> (Option<(String, Option<String>)>, ChangeSet) {
        let Some(photo_folder) = self
            .catalog
            .current()
            .and_then(|entry| get_directory_name(entry.path()))
            .filter(|folder| !folder.is_empty())
        else {
            return (None, ChangeSet::default());
        };
        let chosen = {
            let mut cx = FileActionCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            let picker = self
                .folder_picker
                .as_mut()
                .map(|picker| picker.as_mut() as &mut dyn IFolderPicker);
            // This view model is borrowed: its photos cannot change behind the picker.
            self.file_action_controller.choose_destination(
                &mut cx,
                picker,
                operation,
                force_picker,
                &photo_folder,
                &|_| true,
            )
        };
        let changes = self.apply_sink_actions();
        (chosen.map(|chosen| (chosen.folder, chosen.last_folder)), changes)
    }

    pub(super) fn handle_batch_event(&mut self, event: BatchFilesEvent) -> ChangeSet {
        match event {
            BatchFilesEvent::Planned { ticket, plan } => self.on_batch_planned(ticket, plan),
            BatchFilesEvent::Item { ticket, index, outcome } => self.on_batch_item(ticket, index, outcome),
            BatchFilesEvent::Undone { ticket, result } => self.on_batch_undone(ticket, result),
        }
    }

    /// The set the question is about is still what a command would act on.
    pub(super) fn batch_set_unchanged(&self, epoch: i64, list: i32, selected: &[String]) -> bool {
        epoch == self.folder_load_epoch
            && list == self.catalog.structural_version()
            && self.selected_photos() == selected
    }

    /// Ends a batch that touched nothing.
    fn drop_batch(&mut self) {
        self.batch.files = None;
        self.release_active_turn();
    }

    fn on_batch_planned(&mut self, ticket: u64, plan: Result<BatchPlan, String>) -> ChangeSet {
        let Some(run) = self
            .batch
            .files
            .as_ref()
            .filter(|run| run.ticket == ticket && run.progress.is_none())
        else {
            return ChangeSet::default();
        };
        let (epoch, list, selected, cancel) = (run.epoch, run.list, run.selected.clone(), run.cancel.clone());
        let (from, hidden) = (run.from, run.hidden);
        let unflagged = std::mem::take(&mut *run.unflagged.lock().unwrap_or_else(PoisonError::into_inner));
        let (operation, destination) = (run.operation, run.destination.clone().unwrap_or_default());
        if cancel.is_canceled() || self.is_closed {
            self.drop_batch();
            return self.set_status_text("");
        }
        if !unflagged.is_empty() {
            self.drop_batch();
            self.reread_changed_flags(&unflagged);
            let text = self.language_text(|code| cull_action_texts::flags_changed(code, unflagged.len()));
            return self.set_failure_status(&text);
        }
        let plan = match plan {
            Ok(plan) => plan,
            Err(text) => {
                self.log
                    .error(&format!("Planning a batch {operation:?} threw: {text}"), None);
                self.drop_batch();
                return self.set_failure_status(&text);
            }
        };
        if !self.file_batch_unchanged(from, epoch, list, &selected) {
            return self.refuse_changed_batch(operation);
        }
        let missing = plan
            .excluded
            .iter()
            .filter(|(_, reason)| *reason == BatchExclusion::Missing)
            .count();
        let left_out = |wanted: BatchExclusion| -> Vec<String> {
            plan.excluded
                .iter()
                .filter(|(_, reason)| *reason == wanted)
                .map(|(photo, _)| get_file_name(photo).to_owned())
                .collect()
        };
        let no_bin = left_out(BatchExclusion::NoRecycleBin).len();
        let name_taken = left_out(BatchExclusion::NameTaken);
        let same_name = left_out(BatchExclusion::SameNameInBatch);
        let transfer = TransferQuestion {
            operation,
            photos: plan.items.len(),
            files: plan.files,
            folder: &destination,
            missing,
            name_taken: &name_taken,
            same_name: &same_name,
            sidecars: plan.sidecars_travel,
        };
        let title = self.batch_title(operation);
        if let Some(photo) = &plan.bin_overflow {
            let text = self.language_text(|code| batch_texts::bin_too_small(code, get_file_name(photo)));
            self.drop_batch();
            self.dialog_service.show_error(&title, &text);
            return self.set_failure_status(&text);
        }
        if plan.items.is_empty() {
            let text = self.language_text(|code| match operation {
                FileOperationType::Recycle => batch_texts::nothing_to_delete(code, missing, no_bin),
                FileOperationType::Move | FileOperationType::Copy => batch_texts::nothing_to_transfer(code, &transfer),
            });
            self.drop_batch();
            self.dialog_service.show_error(&title, &text);
            return self.set_failure_status(&text);
        }
        let mut question = self.language_text(|code| match operation {
            FileOperationType::Recycle => batch_texts::confirm_delete(
                code,
                plan.items.len(),
                plan.files,
                missing,
                no_bin,
                plan.sidecars_travel,
            ),
            FileOperationType::Move | FileOperationType::Copy => batch_texts::confirm_transfer(code, &transfer),
        });
        if self.is_list_view() {
            let folders = folder_count(&plan.items);
            question.push_str(&self.language_text(|code| batch_texts::folders_line(code, folders)));
        }
        if hidden > 0 {
            question.push_str(&self.language_text(|code| cull_action_texts::hidden_stay(code, hidden)));
        }
        let folder_before = self.clock.current_folder();
        if !self.dialog_service.show_confirmation(&title, &question) {
            self.drop_batch();
            return self.set_status_text("");
        }
        // The dialog ran a nested loop.
        if cancel.is_canceled()
            || self.clock.current_folder() != folder_before
            || !self.file_batch_unchanged(from, epoch, list, &selected)
            || self
                .file_action_controller
                .executor()
                .is_none_or(|executor| executor.is_busy())
        {
            return self.refuse_changed_batch(operation);
        }
        self.start_batch(plan)
    }

    fn batch_title(&self, operation: FileOperationType) -> String {
        self.language_text(|code| match operation {
            FileOperationType::Recycle => batch_texts::delete_title(code),
            FileOperationType::Move | FileOperationType::Copy => batch_texts::transfer_title(code, operation),
        })
    }

    fn refuse_changed_batch(&mut self, operation: FileOperationType) -> ChangeSet {
        self.drop_batch();
        let text = self.language_text(|code| match operation {
            FileOperationType::Recycle => batch_texts::list_changed(code),
            FileOperationType::Move | FileOperationType::Copy => batch_texts::transfer_list_changed(code, operation),
        });
        self.set_failure_status(&text)
    }

    /// Delete, Move: takes the photos out of the list and shows the next one (INV-3: before the file work). Then starts
    /// the first file.
    fn start_batch(&mut self, plan: BatchPlan) -> ChangeSet {
        let mut result = ChangeSet::default();
        let mut taken = Vec::new();
        if plan.operation != FileOperationType::Copy {
            self.clock.stop_for_action();
            if let Some(preload) = &self.preload_controller {
                preload.cancel();
            }
            let sources: Vec<String> = plan.items.iter().map(|item| item.target.source.clone()).collect();
            taken = self.catalog.take_out(&sources);
            // While the turn is held, so that a view this emptied is remembered.
            result.merge(self.settle_dropped_view());
            let gone: Vec<String> = taken.iter().flat_map(|item| image_paths(&item.entry)).collect();
            result.merge(self.apply_sink_action(SinkAction::CatalogChanged { removed_path: None }));
            result.merge(self.apply_sink_action(SinkAction::EvictPaths(gone)));
            if self.catalog.count() > 0 {
                result.merge(self.present_request(PresentRequest::new(self.catalog.current_index())));
            } else {
                let changes = self.with_presenter(ImagePresenter::clear_presentation);
                result.merge(self.finish_presenter_call(changes));
            }
            result.merge(self.notify_navigation_state_changed());
        }
        let shown = self.current_path();
        if let Some(run) = self.batch.files.as_mut() {
            run.progress = Some(Progress {
                items: plan.items,
                taken,
                ran: Vec::new(),
                stop: None,
                shown,
                resets: self.catalog.reset_count(),
            });
        }
        result.merge(self.submit_batch_item());
        result
    }

    fn current_path(&self) -> Option<String> {
        self.catalog.current().map(|entry| entry.path().to_owned())
    }

    fn submit_batch_item(&mut self) -> ChangeSet {
        let Some(executor) = self.file_action_controller.executor() else {
            return self.finish_file_batch();
        };
        let Some((ticket, operation, destination, index, of, item)) = self.batch.files.as_ref().and_then(|run| {
            let progress = run.progress.as_ref()?;
            let index = progress.ran.len();
            let item = progress.items.get(index)?.clone();
            let destination = run.destination.clone();
            Some((
                run.ticket,
                run.operation,
                destination,
                index,
                progress.items.len(),
                item,
            ))
        }) else {
            return self.finish_file_batch();
        };
        let follower = self.file_action_controller.collection_follower();
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let event = batch_files::item(
                    executor.as_ref(),
                    follower.as_ref(),
                    ticket,
                    index,
                    operation,
                    destination.as_deref(),
                    &item,
                );
                inbox.send(MainEvent::BatchFiles(event));
            }),
        );
        let text = self.language_text(|code| match operation {
            FileOperationType::Recycle => batch_texts::deleting(code, index + 1, of),
            FileOperationType::Move | FileOperationType::Copy => {
                batch_texts::transferring(code, operation, index + 1, of)
            }
        });
        self.set_status_text(&text)
    }

    fn on_batch_item(&mut self, ticket: u64, index: usize, outcome: Result<BatchOutcome, String>) -> ChangeSet {
        let expected = self.batch.files.as_ref().is_some_and(|run| {
            run.ticket == ticket
                && run
                    .progress
                    .as_ref()
                    .is_some_and(|progress| progress.ran.len() == index)
        });
        if !expected {
            return ChangeSet::default();
        }
        let mut result = ChangeSet::default();
        let (ran, mut stop) = match outcome {
            Ok(outcome) => {
                result.merge(self.note_batch_outcome(ticket, &outcome));
                let stop = stop_after(&outcome);
                (Some(outcome), stop)
            }
            Err(text) => {
                self.log.error(&format!("A batch file action threw: {text}"), None);
                (None, Some(BatchStop::Panicked))
            }
        };
        let Some(run) = self.batch.files.as_mut() else {
            return result;
        };
        if stop.is_none() {
            if run.epoch != self.folder_load_epoch {
                stop = Some(BatchStop::FolderChanged);
            } else if run.cancel.is_canceled() || self.is_closed {
                stop = Some(BatchStop::Cancelled);
            }
        }
        let Some(progress) = run.progress.as_mut() else {
            return result;
        };
        progress.ran.push(ran);
        // A stop after the last file left nothing out.
        let more = progress.ran.len() < progress.items.len();
        progress.stop = stop.filter(|stop| more || !matches!(stop, BatchStop::Cancelled | BatchStop::FolderChanged));
        if more && stop.is_none() {
            result.merge(self.submit_batch_item());
        } else {
            result.merge(self.finish_file_batch());
        }
        result
    }

    /// What follows one file, as after a single action: what is known about the removed files, and the journal warning.
    fn note_batch_outcome(&mut self, ticket: u64, outcome: &BatchOutcome) -> ChangeSet {
        let Some(exec) = batch_files::exec_outcome(outcome) else {
            return ChangeSet::default();
        };
        self.retarget_metadata_for(&FileActionEvent::Executed { ticket, outcome: exec });
        let (succeeded, persisted, source, journal_error, error, incomplete) = match outcome {
            BatchOutcome::Single(single) => (
                single.succeeded,
                single.journal_persisted,
                single.source.clone(),
                single.journal_error.clone(),
                single.error.clone(),
                single.rollback_incomplete,
            ),
            BatchOutcome::Group(group) => (
                group.succeeded,
                group.journal_persisted,
                group
                    .members
                    .first()
                    .map(|member| member.member.source.clone())
                    .unwrap_or_default(),
                group.journal_error.clone(),
                group.error.clone(),
                group.rollback_incomplete,
            ),
            BatchOutcome::Changed => return ChangeSet::default(),
        };
        if !succeeded || incomplete {
            self.log.error(
                &format!("Batch action on {source} failed: {}", error.unwrap_or_default()),
                None,
            );
        }
        if persisted {
            return ChangeSet::default();
        }
        self.log.error(
            &format!(
                "Batch action on {source}: its journal entry could not be saved: {}",
                journal_error.unwrap_or_default()
            ),
            None,
        );
        self.apply_sink_action(SinkAction::JournalNotSaved)
    }

    /// Lists again what of `taken` is still on disk. Returns the paths listed and the entries that are not wholly back.
    /// A capture with only some of its files left returns as those files (`restore_members`). A file whose key is in
    /// `known` is not looked at: this runs on the UI thread and a folder on a network drive answers slowly.
    fn put_back_existing(&mut self, taken: Vec<TakenOut>, known: &HashSet<String>) -> (Vec<String>, Vec<TakenOut>) {
        let mut listed = Vec::new();
        let mut whole = Vec::new();
        let mut partly = Vec::new();
        let mut not_back = Vec::new();
        for item in taken {
            let images = image_paths(&item.entry);
            let existing: Vec<String> = images
                .iter()
                .filter(|path| known.contains(&ignore_case_key(path)) || self.file_system.file_exists(Path::new(path)))
                .cloned()
                .collect();
            if existing.len() == images.len() {
                listed.extend(images);
                whole.push(item);
                continue;
            }
            if !existing.is_empty() {
                listed.extend(existing.iter().cloned());
                partly.push((item.clone(), existing));
            }
            not_back.push(item);
        }
        self.catalog.put_back(whole);
        let raw = self.settings.current().raw_support_enabled;
        for (item, existing) in partly {
            self.catalog
                .restore_members(&existing, item.index, item.entry.capture_group.as_ref(), raw);
        }
        (listed, not_back)
    }

    /// Registers the Undo, lists the failed and unrun photos again, selects them, reports and frees the gate.
    fn finish_file_batch(&mut self) -> ChangeSet {
        let Some(run) = self.batch.files.take() else {
            return ChangeSet::default();
        };
        let Some(progress) = run.progress else {
            self.release_active_turn();
            return ChangeSet::default();
        };
        let Progress {
            items,
            taken,
            ran,
            stop,
            shown,
            resets,
        } = progress;
        // Read before anything returns to the list: what the user did while the files ran.
        let stayed = self.current_path() == shown;
        let set = self.selected_photos();
        // Delete and Move took the old set out, so any set now is a new one.
        let set_untouched = if run.operation == FileOperationType::Copy {
            set == run.selected
        } else {
            set.is_empty()
        };
        let same_folder = !self.is_closed && run.epoch == self.folder_load_epoch;
        // Also true after a newer open that failed or still scans: the list the photos left is then still on screen.
        let same_list = !self.is_closed && resets == self.catalog.reset_count();
        let undoable: Vec<BatchUndoItem<'_>> = ran
            .iter()
            .filter_map(|ran| match ran {
                Some(BatchOutcome::Single(result)) => Some(BatchUndoItem::Single(result)),
                Some(BatchOutcome::Group(result)) => Some(BatchUndoItem::Group(result)),
                Some(BatchOutcome::Changed) | None => None,
            })
            .collect();
        let registered = self
            .undo_service
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .register_batch(&undoable);
        if registered == 0 {
            self.note_nothing_to_undo(run.ticket);
        }

        let operation = run.operation;
        // `None`: the photo never ran.
        let fates: HashMap<String, Option<bool>> = items
            .iter()
            .enumerate()
            .map(|(index, item)| (ignore_case_key(&item.target.source), ran.get(index).and_then(fate)))
            .collect();
        let went = fates.values().any(|fate| *fate == Some(true));
        if went {
            self.stacks_action_done(run.stacks_left);
        }
        let mut gone = Vec::new();
        let mut failed = Vec::new();
        let mut unrun = Vec::new();
        for item in taken {
            match fates.get(&ignore_case_key(item.entry.path())).copied().flatten() {
                Some(true) => gone.push(item),
                Some(false) => failed.push(item),
                None => unrun.push(item),
            }
        }

        let mut result = ChangeSet::default();
        let mut listed = Vec::new();
        let was_empty = self.catalog.count() == 0;
        if same_list {
            // Untouched, so listed again without looking.
            listed.extend(unrun.iter().flat_map(|item| image_paths(&item.entry)));
            self.catalog.put_back(unrun);
            let (back, not_back) = self.put_back_existing(failed, &HashSet::new());
            listed.extend(back);
            gone.extend(not_back);
            if registered > 0 && listed.is_empty() {
                self.library.park_dropped_view();
            }
        } else {
            gone.extend(failed);
        }
        if operation == FileOperationType::Copy && same_folder {
            // A Copy took nothing out: what failed or did not run is still listed.
            listed.extend(
                items
                    .iter()
                    .map(|item| &item.target.source)
                    .filter(|source| fates.get(&ignore_case_key(source)).copied().flatten() != Some(true))
                    .cloned(),
            );
        }
        if registered > 0 {
            self.batch.taken = Some(TakenBatch {
                operation,
                resets,
                entries: gone,
            });
        }
        if run.remember
            && went
            && let Some(folder) = &run.destination
        {
            self.file_action_controller
                .remember_destination(operation, folder, run.last_folder.as_deref());
        }
        self.release_active_turn();
        self.flush_library_follow();

        if operation == FileOperationType::Copy && same_folder && listed.is_empty() && set_untouched {
            result.merge(self.clear_selection());
        }
        if same_folder && !listed.is_empty() {
            result.merge(self.apply_sink_action(SinkAction::CatalogChanged { removed_path: None }));
            // A view these emptied comes back before the selection is made in it.
            result.merge(self.try_apply_view());
            // D5 gives way to a user who has moved on: the next key must not land on another photo.
            if stayed && set_untouched {
                result.merge(self.select_after_batch(&listed));
            } else if !set.is_empty() {
                result.merge(self.select_again(&set));
            }
            result.merge(self.notify_navigation_state_changed());
        } else if same_list && !listed.is_empty() {
            result.merge(self.apply_sink_action(SinkAction::CatalogChanged { removed_path: None }));
            if was_empty && self.pending_open.is_none() {
                result.merge(self.present_request(PresentRequest::new(self.catalog.current_index().max(0))));
            }
            result.merge(self.notify_navigation_state_changed());
        }
        if operation != FileOperationType::Recycle {
            // The job moved the members with the files; read them again. Only now: a view of a collection waits for
            // the read, and applying it after the selection was made would end the selection.
            self.queue_collection_op(CollectionOp::Load);
        }
        result.workspace = self.workspace_layout_on();
        result.merge(self.report_file_batch(operation, &items, &ran, stop, same_folder));
        result
    }

    /// Shows the first of `paths` in shown order, then selects them.
    pub(super) fn select_after_batch(&mut self, paths: &[String]) -> ChangeSet {
        let keys: HashSet<String> = paths.iter().map(|path| ignore_case_key(path)).collect();
        let shown: Vec<String> = self
            .catalog
            .paths()
            .iter()
            .filter(|path| keys.contains(&ignore_case_key(path)))
            .cloned()
            .collect();
        let Some(first) = shown.first() else {
            return ChangeSet::default();
        };
        let index = self.catalog.index_of(first);
        self.catalog.set_current(index);
        let mut result = self.present_request(PresentRequest::new(index));
        result.merge(self.select_again(&shown));
        result
    }

    /// The status line, and one dialog that names what failed. A photo left out by the plan was named by the question.
    fn report_file_batch(
        &mut self,
        operation: FileOperationType,
        items: &[BatchItem],
        ran: &[Ran],
        stop: Option<BatchStop>,
        same_folder: bool,
    ) -> ChangeSet {
        let done = ran.iter().filter(|ran| fate(ran) == Some(true)).count();
        let failed = ran.iter().filter(|ran| fate(ran) == Some(false)).count();
        let not_run = items.len() - done - failed;
        let mut sidecars = batch_sidecars(ran);
        // The dialog names only the first files of each kind: the log is where the others are found.
        self.log_batch_sidecars(&sidecars);
        cut_notes(&mut sidecars);
        let noted = self.with_ctx(|ctx| companion_texts::report_notice(ctx.texts.code(), &sidecars));
        let summary = self.language_text(|code| {
            let mut text = match operation {
                FileOperationType::Recycle => batch_texts::delete_summary(code, done, failed, not_run),
                FileOperationType::Move | FileOperationType::Copy => {
                    batch_texts::transfer_summary(code, operation, done, failed, not_run)
                }
            };
            if let Some(stop) = stop {
                text.push(' ');
                text.push_str(&batch_texts::stop_reason(code, stop));
            }
            text
        });
        let status_line = match &noted {
            Some(_) => self.language_text(|code| format!("{summary} {}", batch_texts::sidecar_notes(code))),
            None => summary.clone(),
        };
        let names: Vec<String> = items
            .iter()
            .zip(ran)
            .filter(|(_, ran)| fate(ran) == Some(false))
            .map(|(item, ran)| {
                let name = get_file_name(&item.target.source);
                match ran {
                    Some(BatchOutcome::Changed) => self.language_text(|code| match operation {
                        FileOperationType::Recycle => batch_texts::changed_since(code, name),
                        FileOperationType::Move | FileOperationType::Copy => {
                            batch_texts::changed_before_transfer(code, operation, name)
                        }
                    }),
                    Some(BatchOutcome::Single(result)) => with_reason(name, result.error.as_deref()),
                    Some(BatchOutcome::Group(result)) => with_reason(name, result.error.as_deref()),
                    None => name.to_owned(),
                }
            })
            .collect();
        let bad = failed > 0 || stop.is_some_and(|stop| stop != BatchStop::Cancelled);
        let status = match (same_folder, bad) {
            (true, true) => self.set_failure_status(&status_line),
            (true, false) => self.set_status_text(&status_line),
            // Never over what the folder opened since shows.
            (false, true) => self.apply_sink_action(SinkAction::LateFailure(status_line)),
            (false, false) => self.apply_sink_action(SinkAction::LateStatus(status_line)),
        };
        // A note about sidecars needs the user's eye as a failed photo does: a status line is soon gone.
        if !names.is_empty() || noted.is_some() {
            let title = self.batch_title(operation);
            let summary = match &noted {
                Some(noted) => format!("{summary} {noted}"),
                None => summary,
            };
            let message = if names.is_empty() {
                summary
            } else {
                self.language_text(|code| format!("{summary}\n\n{}", batch_texts::listed(code, &names)))
            };
            self.dialog_service.show_error(&title, &message);
        }
        status
    }

    fn log_batch_sidecars(&self, notes: &CompanionReport) {
        for (kind, paths) in [
            ("left behind", &notes.left_behind),
            ("name taken", &notes.name_taken),
            ("already there", &notes.already_there),
            ("taken over", &notes.adopted),
            ("shared there", &notes.shared_there),
            ("not recycled", &notes.not_recycled),
            ("recycle unconfirmed", &notes.recycle_unconfirmed),
        ] {
            if !paths.is_empty() {
                self.log.warn(&format!("Batch sidecars {kind}: {}", paths.join(" | ")));
            }
        }
    }

    // ---- undo ----

    /// Ctrl+Z with a batch in the Undo slot, with its turn in `active_gate_turn`: one question, then one job per file.
    pub(super) fn begin_batch_undo(&mut self, epoch: i64, photos: usize) -> ChangeSet {
        let operation = self.batch_undo_operation();
        let title = self.batch_undo_title(operation);
        let question = self.language_text(|code| match operation {
            FileOperationType::Move => batch_texts::confirm_undo_move(code, photos),
            FileOperationType::Copy | FileOperationType::Recycle => batch_texts::confirm_undo(code, photos),
        });
        if self.is_closed
            || !self.dialog_service.show_confirmation(&title, &question)
            || epoch != self.folder_load_epoch
        {
            self.release_active_turn();
            return ChangeSet::default();
        }
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.hold_all();
        }
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.batch.undo = Some(UndoRun {
            ticket,
            epoch,
            total: photos,
            left: photos,
            cancel: CancelToken::new(),
            back: Vec::new(),
            restored: 0,
            failed: Vec::new(),
        });
        self.submit_batch_undo()
    }

    /// What the batch in the Undo slot did.
    fn batch_undo_operation(&self) -> FileOperationType {
        self.batch
            .taken
            .as_ref()
            .map_or(FileOperationType::Recycle, |taken| taken.operation)
    }

    fn batch_undo_title(&self, operation: FileOperationType) -> String {
        self.language_text(|code| match operation {
            FileOperationType::Move => batch_texts::undo_move_title(code),
            FileOperationType::Copy | FileOperationType::Recycle => batch_texts::undo_title(code),
        })
    }

    fn submit_batch_undo(&mut self) -> ChangeSet {
        let Some(run) = self.batch.undo.as_ref() else {
            return ChangeSet::default();
        };
        let (ticket, cancel) = (run.ticket, run.cancel.clone());
        let (at, of) = (run.total - run.left + 1, run.total);
        let service = Arc::clone(&self.undo_service);
        let follower = self.file_action_controller.collection_follower();
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let event = batch_files::undo(&service, follower.as_ref(), ticket, &cancel);
                inbox.send(MainEvent::BatchFiles(event));
            }),
        );
        let text = self.language_text(|code| batch_texts::restoring(code, at, of));
        self.set_status_text(&text)
    }

    fn on_batch_undone(&mut self, ticket: u64, outcome: Result<Option<UndoResult>, String>) -> ChangeSet {
        if self.batch.undo.as_ref().is_none_or(|run| run.ticket != ticket) {
            return ChangeSet::default();
        }
        let mut result = ChangeSet::default();
        let mut stop = false;
        let mut back = Vec::new();
        let mut restored = false;
        let mut failure = None;
        match outcome {
            Err(text) => {
                self.log.error(&format!("A batch Undo threw: {text}"), None);
                failure = Some(text);
                stop = true;
            }
            Ok(None) => stop = true,
            Ok(Some(undone)) if undone.rejected => {
                failure = undone.error_message;
                stop = true;
            }
            Ok(Some(undone)) => {
                self.retarget_metadata_for(&FileActionEvent::Undone {
                    ticket,
                    outcome: UndoOutcome::Result(undone.clone()),
                });
                // D14: nothing more once a journal line was lost.
                if let Some(error) = undone.journal_error.as_deref() {
                    self.log.error(
                        &format!(
                            "Undo of {} succeeded but its journal entry could not be saved: {error}",
                            get_file_name(&undone.source)
                        ),
                        None,
                    );
                    result.merge(self.apply_sink_action(SinkAction::JournalNotSaved));
                    stop = true;
                }
                match &undone.restored_paths {
                    Some(paths) => back.extend(paths.iter().cloned()),
                    None if undone.succeeded => back.push(undone.source.clone()),
                    None => {}
                }
                back.extend(undone.returned_unverified.iter().cloned());
                restored = undone.succeeded;
                if let Some(error) = undone.error_message.filter(|error| !error.is_empty()) {
                    failure = Some(with_reason(get_file_name(&undone.source), Some(&error)));
                }
            }
        }
        let here = self.folder_load_epoch;
        let closed = self.is_closed;
        let Some(run) = self.batch.undo.as_mut() else {
            return result;
        };
        run.back.append(&mut back);
        run.restored += usize::from(restored);
        run.failed.extend(failure);
        run.left = run.left.saturating_sub(1);
        if run.left > 0 && !stop && !run.cancel.is_canceled() && !closed && run.epoch == here {
            result.merge(self.submit_batch_undo());
        } else {
            result.merge(self.finish_batch_undo());
        }
        result
    }

    /// The end of one Ctrl+Z, on every path: the restored photos are listed again, or their folder is opened once.
    fn finish_batch_undo(&mut self) -> ChangeSet {
        let operation = self.batch_undo_operation();
        let pending = {
            let mut undo = self.undo_service.lock().unwrap_or_else(PoisonError::into_inner);
            undo.end_batch_undo();
            undo.pending_batch()
        };
        let Some(run) = self.batch.undo.take() else {
            return ChangeSet::default();
        };
        self.flush_library_follow();
        let still_here = !self.is_closed && run.epoch == self.folder_load_epoch;
        // Also true after a newer open that failed or still scans, as for the batch itself.
        let same_list = !self.is_closed
            && self
                .batch
                .taken
                .as_ref()
                .is_some_and(|taken| taken.resets == self.catalog.reset_count());
        let summary = self.language_text(|code| batch_texts::undo_summary(code, run.restored, run.total));
        // A list that holds a returned photo has its files read once more instead of opening a folder. A search run
        // again since the batch does not hold them, although it has the same name.
        let read_again = still_here && !same_list && self.shown_list_holds(&run.back);
        let mut result = ChangeSet::default();
        if same_list && let Some(taken) = self.batch.taken.take() {
            let keys: HashSet<String> = run.back.iter().map(|path| ignore_case_key(path)).collect();
            let (returned, mut kept): (Vec<TakenOut>, Vec<TakenOut>) = taken.entries.into_iter().partition(|item| {
                image_paths(&item.entry)
                    .iter()
                    .any(|path| keys.contains(&ignore_case_key(path)))
            });
            let was_empty = self.catalog.count() == 0;
            let (listed, not_back) = self.put_back_existing(returned, &keys);
            kept.extend(not_back);
            self.batch.taken = Some(TakenBatch {
                operation: taken.operation,
                resets: taken.resets,
                entries: kept,
            });
            if !listed.is_empty() {
                self.library.unpark_dropped_view();
                result.merge(self.apply_sink_action(SinkAction::CatalogChanged { removed_path: None }));
                if was_empty && self.catalog.count() > 0 && self.pending_open.is_none() {
                    result.merge(self.present_request(PresentRequest::new(self.catalog.current_index().max(0))));
                } else if let Some(preload) = &self.preload_controller {
                    // The photo on screen stays; its neighbours changed.
                    preload.catalog_changed(&self.catalog);
                    drop(preload.preload_around(self.catalog.current_index().max(0)));
                }
                result.merge(self.notify_navigation_state_changed());
                result.workspace = self.workspace_layout_on();
            }
        }
        if pending.is_none() {
            self.batch.taken = None;
        }
        if !run.failed.is_empty() {
            let title = self.batch_undo_title(operation);
            let message = self.language_text(|code| format!("{summary}\n\n{}", batch_texts::listed(code, &run.failed)));
            self.dialog_service.show_error(&title, &message);
        }
        let complete = run.failed.is_empty() && run.restored == run.total;

        // The photos belong to another folder load: open their folder once; the turn is held until that is over.
        if still_here
            && !same_list
            && !read_again
            && let Some(path) = run.back.first()
            && let Some(folder) = get_directory_name(path).filter(|folder| !folder.is_empty())
        {
            let error_message = (!complete).then(|| summary.clone());
            let leaves_list = self.is_list_view();
            match self.open_folder_core(
                &folder,
                Some(path),
                Some(run.epoch),
                OpenPurpose::UndoReopen {
                    error_message,
                    leaves_list,
                },
            ) {
                Ok(changes) => {
                    result.merge(changes);
                    return result;
                }
                Err(error) => self.log.error("The folder reopen after an undo failed", Some(&error)),
            }
        }
        self.release_active_turn();
        if operation != FileOperationType::Recycle {
            self.queue_collection_op(CollectionOp::Load);
        }
        result.merge(self.try_apply_view());
        if read_again {
            result.merge(self.read_shown_list_again());
        }
        if still_here {
            result.merge(if complete {
                self.set_status_text(&summary)
            } else {
                self.set_failure_status(&summary)
            });
        } else if !self.is_closed {
            let text = if run.left > 0 {
                let reason = self.language_text(|code| batch_texts::stop_reason(code, BatchStop::FolderChanged));
                format!("{summary} {reason}")
            } else {
                summary
            };
            // Never over what the folder opened since shows.
            result.merge(self.apply_sink_action(if complete {
                SinkAction::LateStatus(text)
            } else {
                SinkAction::LateFailure(text)
            }));
        }
        result
    }
}

/// The sidecar notes of all photos of a batch as one report, for one notice. Each list names a file once.
fn batch_sidecars(ran: &[Ran]) -> CompanionReport {
    let mut all = CompanionReport::default();
    let mut travelled = HashSet::new();
    for outcome in ran.iter().flatten() {
        let (succeeded, report) = match outcome {
            BatchOutcome::Single(result) => (result.succeeded, result.companions.as_deref()),
            BatchOutcome::Group(result) => {
                travelled.extend(
                    result
                        .members
                        .iter()
                        .filter(|member| member.completed)
                        .map(|member| ignore_case_key(&member.member.source)),
                );
                (result.succeeded, result.companions.as_deref())
            }
            BatchOutcome::Changed => continue,
        };
        let Some(report) = report else {
            continue;
        };
        if succeeded {
            travelled.extend(report.members.iter().map(|member| ignore_case_key(&member.source)));
        }
        all.left_behind.extend_from_slice(&report.left_behind);
        all.name_taken.extend_from_slice(&report.name_taken);
        all.already_there.extend_from_slice(&report.already_there);
        all.adopted.extend_from_slice(&report.adopted);
        all.shared_there.extend_from_slice(&report.shared_there);
        all.not_recycled.extend_from_slice(&report.not_recycled);
        all.recycle_unconfirmed.extend_from_slice(&report.recycle_unconfirmed);
    }
    // A sidecar two photos share stays while the first goes and leaves with the second.
    all.left_behind
        .retain(|path| !travelled.contains(&ignore_case_key(path)));
    for paths in [
        &mut all.left_behind,
        &mut all.name_taken,
        &mut all.already_there,
        &mut all.adopted,
        &mut all.shared_there,
        &mut all.not_recycled,
        &mut all.recycle_unconfirmed,
    ] {
        let mut seen = HashSet::new();
        paths.retain(|path| seen.insert(ignore_case_key(path)));
    }
    all
}

/// Each list of `notes` down to [`batch_texts::MAX_LISTED_NAMES`] files, then how many more.
fn cut_notes(notes: &mut CompanionReport) {
    for paths in [
        &mut notes.left_behind,
        &mut notes.name_taken,
        &mut notes.already_there,
        &mut notes.adopted,
        &mut notes.shared_there,
        &mut notes.not_recycled,
        &mut notes.recycle_unconfirmed,
    ] {
        let more = paths.len().saturating_sub(batch_texts::MAX_LISTED_NAMES);
        if more > 0 {
            paths.truncate(batch_texts::MAX_LISTED_NAMES);
            paths.push(format!("(+{more})"));
        }
    }
}

fn with_reason(name: &str, reason: Option<&str>) -> String {
    match reason.filter(|reason| !reason.is_empty()) {
        Some(reason) => format!("{name}: {reason}"),
        None => name.to_owned(),
    }
}
