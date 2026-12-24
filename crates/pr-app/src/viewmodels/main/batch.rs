//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the Delete of the selected photos and its Undo.
//!
//! A batch holds one exclusive turn of the file-action gate, and the metadata writes, from the key until the catalog and
//! the Undo slot are updated. The photos are planned on a worker, asked about once, taken out of the list together and
//! then recycled one job at a time, so that Esc, a window close or another folder stops it between two files. Never a
//! permanent delete. Ctrl+Z restores file by file in the same way.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, PoisonError};

use pr_core::catalog::batch_view::TakenOut;
use pr_core::catalog::types::CatalogEntry;
use pr_core::file_actions::batch::{
    BatchExclusion, BatchItem, BatchOutcome, BatchPlan, BatchStop, BatchTarget, stop_after,
};
use pr_core::file_actions::types::UndoResult;
use pr_core::file_actions::undo::BatchUndoItem;
use pr_core::model::FileOperationType;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::{get_directory_name, get_file_name};
use pr_core::text::ignore_case_key;

use super::navigation::OpenPurpose;
use super::notify_move::SinkAction;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::batch_files::{self, BatchFilesEvent};
use crate::coordinators::file_action_gate::GateTurn;
use crate::coordinators::file_actions::recycle::{FileActionEvent, UndoOutcome};
use crate::coordinators::presenter::state::{ImagePresenter, PresentRequest};
use crate::localization::batch_texts;

const WORKER: &str = "batch-files";

#[derive(Debug, Default)]
pub(super) struct BatchState {
    delete: Option<DeleteRun>,
    undo: Option<UndoRun>,
    /// What the batch now in the Undo slot took out of the list.
    taken: Option<TakenBatch>,
}

/// A batch Delete from the key to its last report.
#[derive(Debug)]
struct DeleteRun {
    ticket: u64,
    /// The folder load, list version and set the question is about.
    epoch: i64,
    list: i32,
    selected: Vec<String>,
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
}

/// How one photo ended; `None`: its job panicked.
type Ran = Option<BatchOutcome>;

fn deleted(ran: &Ran) -> bool {
    match ran {
        Some(BatchOutcome::Single(result)) => result.succeeded,
        Some(BatchOutcome::Group(result)) => result.succeeded,
        Some(BatchOutcome::Changed) | None => false,
    }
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
    /// The folder load it was taken out of.
    epoch: i64,
    entries: Vec<TakenOut>,
}

/// The image files an entry stands for.
fn image_paths(entry: &CatalogEntry) -> Vec<String> {
    match &entry.capture_group {
        Some(group) => group.image_paths().to_vec(),
        None => vec![entry.path().to_owned()],
    }
}

impl MainViewModel {
    pub(super) fn batch_running(&self) -> bool {
        self.batch.delete.is_some() || self.batch.undo.is_some()
    }

    /// Esc and a window close: the running batch or Undo stops after its current file. False when none runs.
    pub fn cancel_batch(&self) -> bool {
        let cancel = match (&self.batch.delete, &self.batch.undo) {
            (Some(run), _) => &run.cancel,
            (None, Some(run)) => &run.cancel,
            (None, None) => return false,
        };
        cancel.cancel();
        true
    }

    /// The window is closed: no further file, and no restore session left open.
    pub(super) fn close_batch(&mut self) {
        self.cancel_batch();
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

    // ---- delete ----

    /// The Delete key with photos selected. Nothing is queued: with anything else under way it is refused.
    pub(super) fn recycle_selection(&mut self) -> ChangeSet {
        if self.is_closed {
            return ChangeSet::default();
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
            || self.is_exporting()
        {
            return self.show_operation_busy();
        }
        let Some(executor) = self.file_action_controller.executor() else {
            return ChangeSet::default();
        };
        if executor.is_busy() {
            return self.show_operation_busy();
        }
        let selected = self.selected_photos();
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
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.hold_all();
        }
        let cancel = CancelToken::new();
        self.batch.delete = Some(DeleteRun {
            ticket,
            epoch: self.folder_load_epoch,
            list: self.catalog.structural_version(),
            selected,
            cancel: cancel.clone(),
            progress: None,
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let event = batch_files::plan(executor.as_ref(), ticket, targets, FileOperationType::Recycle, &cancel);
                inbox.send(MainEvent::BatchFiles(event));
            }),
        );
        let text = self.language_text(batch_texts::preparing);
        self.set_status_text(&text)
    }

    pub(super) fn handle_batch_event(&mut self, event: BatchFilesEvent) -> ChangeSet {
        match event {
            BatchFilesEvent::Planned { ticket, plan } => self.on_batch_planned(ticket, plan),
            BatchFilesEvent::Item { ticket, index, outcome } => self.on_batch_item(ticket, index, outcome),
            BatchFilesEvent::Undone { ticket, result } => self.on_batch_undone(ticket, result),
        }
    }

    /// The set the question is about is still what a command would act on.
    fn batch_set_unchanged(&self, epoch: i64, list: i32, selected: &[String]) -> bool {
        epoch == self.folder_load_epoch
            && list == self.catalog.structural_version()
            && self.selected_photos() == selected
    }

    /// Ends a batch that touched nothing.
    fn drop_batch_delete(&mut self) {
        self.batch.delete = None;
        self.release_active_turn();
    }

    fn on_batch_planned(&mut self, ticket: u64, plan: Result<BatchPlan, String>) -> ChangeSet {
        let Some(run) = self
            .batch
            .delete
            .as_ref()
            .filter(|run| run.ticket == ticket && run.progress.is_none())
        else {
            return ChangeSet::default();
        };
        let (epoch, list, selected, cancel) = (run.epoch, run.list, run.selected.clone(), run.cancel.clone());
        if cancel.is_canceled() || self.is_closed {
            self.drop_batch_delete();
            return self.set_status_text("");
        }
        let plan = match plan {
            Ok(plan) => plan,
            Err(text) => {
                self.log.error(&format!("Planning a batch Delete threw: {text}"), None);
                self.drop_batch_delete();
                return self.set_failure_status(&text);
            }
        };
        if !self.batch_set_unchanged(epoch, list, &selected) {
            return self.refuse_changed_batch();
        }
        let missing = plan
            .excluded
            .iter()
            .filter(|(_, reason)| *reason == BatchExclusion::Missing)
            .count();
        let no_bin = plan.excluded.len() - missing;
        let title = self.language_text(batch_texts::delete_title);
        if let Some(photo) = &plan.bin_overflow {
            let text = self.language_text(|code| batch_texts::bin_too_small(code, get_file_name(photo)));
            self.drop_batch_delete();
            self.dialog_service.show_error(&title, &text);
            return self.set_failure_status(&text);
        }
        if plan.items.is_empty() {
            let text = self.language_text(|code| batch_texts::nothing_to_delete(code, missing, no_bin));
            self.drop_batch_delete();
            self.dialog_service.show_error(&title, &text);
            return self.set_failure_status(&text);
        }
        let question = self.language_text(|code| {
            batch_texts::confirm_delete(
                code,
                plan.items.len(),
                plan.files,
                missing,
                no_bin,
                plan.sidecars_travel,
            )
        });
        let folder_before = self.clock.current_folder();
        if !self.dialog_service.show_confirmation(&title, &question) {
            self.drop_batch_delete();
            return self.set_status_text("");
        }
        // The dialog ran a nested loop.
        if cancel.is_canceled()
            || self.clock.current_folder() != folder_before
            || !self.batch_set_unchanged(epoch, list, &selected)
            || self
                .file_action_controller
                .executor()
                .is_none_or(|executor| executor.is_busy())
        {
            return self.refuse_changed_batch();
        }
        self.start_batch_delete(plan)
    }

    fn refuse_changed_batch(&mut self) -> ChangeSet {
        self.drop_batch_delete();
        let text = self.language_text(batch_texts::list_changed);
        self.set_failure_status(&text)
    }

    /// Takes the photos out of the list, shows the next one (INV-3: before the file work) and starts the first file.
    fn start_batch_delete(&mut self, plan: BatchPlan) -> ChangeSet {
        self.clock.stop_for_action();
        if let Some(preload) = &self.preload_controller {
            preload.cancel();
        }
        let sources: Vec<String> = plan.items.iter().map(|item| item.target.source.clone()).collect();
        let taken = self.catalog.take_out(&sources);
        // While the turn is held, so that a view this emptied is remembered.
        let mut result = self.settle_dropped_view();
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
        if let Some(run) = self.batch.delete.as_mut() {
            run.progress = Some(Progress {
                items: plan.items,
                taken,
                ran: Vec::new(),
                stop: None,
            });
        }
        result.merge(self.submit_batch_item());
        result
    }

    fn submit_batch_item(&mut self) -> ChangeSet {
        let Some(executor) = self.file_action_controller.executor() else {
            return self.finish_batch_delete();
        };
        let Some((ticket, index, of, item)) = self.batch.delete.as_ref().and_then(|run| {
            let progress = run.progress.as_ref()?;
            let index = progress.ran.len();
            let item = progress.items.get(index)?.clone();
            Some((run.ticket, index, progress.items.len(), item))
        }) else {
            return self.finish_batch_delete();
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
                    FileOperationType::Recycle,
                    &item,
                );
                inbox.send(MainEvent::BatchFiles(event));
            }),
        );
        let text = self.language_text(|code| batch_texts::deleting(code, index + 1, of));
        self.set_status_text(&text)
    }

    fn on_batch_item(&mut self, ticket: u64, index: usize, outcome: Result<BatchOutcome, String>) -> ChangeSet {
        let expected = self.batch.delete.as_ref().is_some_and(|run| {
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
                self.log.error(&format!("A batch Delete threw: {text}"), None);
                (None, Some(BatchStop::Panicked))
            }
        };
        let Some(run) = self.batch.delete.as_mut() else {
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
            result.merge(self.finish_batch_delete());
        }
        result
    }

    /// What follows one file, as after a single Delete: what is known about the removed files, and the journal warning.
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
                &format!("Batch Delete of {source} failed: {}", error.unwrap_or_default()),
                None,
            );
        }
        if persisted {
            return ChangeSet::default();
        }
        self.log.error(
            &format!(
                "Batch Delete of {source}: its journal entry could not be saved: {}",
                journal_error.unwrap_or_default()
            ),
            None,
        );
        self.apply_sink_action(SinkAction::JournalNotSaved)
    }

    /// Lists again what of `taken` is still on disk. Returns the paths listed and the entries that are not wholly back.
    /// A capture with only some of its files left returns as those files (`restore_members`).
    fn put_back_existing(&mut self, taken: Vec<TakenOut>) -> (Vec<String>, Vec<TakenOut>) {
        let mut listed = Vec::new();
        let mut whole = Vec::new();
        let mut partly = Vec::new();
        let mut not_back = Vec::new();
        for item in taken {
            let images = image_paths(&item.entry);
            let existing: Vec<String> = images
                .iter()
                .filter(|path| self.file_system.file_exists(Path::new(path)))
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
    fn finish_batch_delete(&mut self) -> ChangeSet {
        let Some(run) = self.batch.delete.take() else {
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
        } = progress;
        let same_folder = !self.is_closed && run.epoch == self.folder_load_epoch;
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

        // `None`: the photo never ran.
        let fates: HashMap<String, Option<bool>> = items
            .iter()
            .enumerate()
            .map(|(index, item)| (ignore_case_key(&item.target.source), ran.get(index).map(deleted)))
            .collect();
        let mut deleted = Vec::new();
        let mut failed = Vec::new();
        let mut unrun = Vec::new();
        for item in taken {
            match fates.get(&ignore_case_key(item.entry.path())).copied().flatten() {
                Some(true) => deleted.push(item),
                Some(false) => failed.push(item),
                None => unrun.push(item),
            }
        }

        let mut result = ChangeSet::default();
        let mut listed = Vec::new();
        if same_folder {
            // Untouched, so listed again without looking.
            listed.extend(unrun.iter().flat_map(|item| image_paths(&item.entry)));
            self.catalog.put_back(unrun);
            let (back, not_back) = self.put_back_existing(failed);
            listed.extend(back);
            deleted.extend(not_back);
            if registered > 0 && listed.is_empty() {
                self.library.park_dropped_view();
            }
        } else {
            deleted.extend(failed);
        }
        if registered > 0 {
            self.batch.taken = Some(TakenBatch {
                epoch: run.epoch,
                entries: deleted,
            });
        }
        self.release_active_turn();

        if same_folder && !listed.is_empty() {
            result.merge(self.apply_sink_action(SinkAction::CatalogChanged { removed_path: None }));
            // A view these emptied comes back before the selection is made in it.
            result.merge(self.try_apply_view());
            result.merge(self.select_after_batch(&listed));
            result.merge(self.notify_navigation_state_changed());
        }
        result.workspace = self.workspace_layout_on();
        result.merge(self.report_batch_delete(&items, &ran, stop, same_folder));
        result
    }

    /// Shows the first of `paths` in shown order, then selects them.
    fn select_after_batch(&mut self, paths: &[String]) -> ChangeSet {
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
    fn report_batch_delete(
        &mut self,
        items: &[BatchItem],
        ran: &[Ran],
        stop: Option<BatchStop>,
        same_folder: bool,
    ) -> ChangeSet {
        let done = ran.iter().filter(|ran| deleted(ran)).count();
        let failed = ran.len() - done;
        let not_run = items.len() - ran.len();
        let summary = self.language_text(|code| {
            let mut text = batch_texts::delete_summary(code, done, failed, not_run);
            if let Some(stop) = stop {
                text.push(' ');
                text.push_str(&batch_texts::stop_reason(code, stop));
            }
            text
        });
        let names: Vec<String> = items
            .iter()
            .zip(ran)
            .filter(|(_, ran)| !deleted(ran))
            .map(|(item, ran)| {
                let name = get_file_name(&item.target.source);
                match ran {
                    Some(BatchOutcome::Changed) => self.language_text(|code| batch_texts::changed_since(code, name)),
                    Some(BatchOutcome::Single(result)) => with_reason(name, result.error.as_deref()),
                    Some(BatchOutcome::Group(result)) => with_reason(name, result.error.as_deref()),
                    None => name.to_owned(),
                }
            })
            .collect();
        let bad = failed > 0 || stop.is_some_and(|stop| stop != BatchStop::Cancelled);
        let status = match (same_folder, bad) {
            (true, true) => self.set_failure_status(&summary),
            (true, false) => self.set_status_text(&summary),
            // Never over what the folder opened since shows.
            (false, true) => self.apply_sink_action(SinkAction::LateFailure(summary.clone())),
            (false, false) => self.apply_sink_action(SinkAction::LateStatus(summary.clone())),
        };
        if !names.is_empty() {
            let title = self.language_text(batch_texts::delete_title);
            let message = self.language_text(|code| format!("{summary}\n\n{}", batch_texts::listed(code, &names)));
            self.dialog_service.show_error(&title, &message);
        }
        status
    }

    // ---- undo ----

    /// Ctrl+Z with a batch in the Undo slot, with its turn in `active_gate_turn`: one question, then one job per file.
    pub(super) fn begin_batch_undo(&mut self, epoch: i64, photos: usize) -> ChangeSet {
        let title = self.language_text(batch_texts::undo_title);
        let question = self.language_text(|code| batch_texts::confirm_undo(code, photos));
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
        let pending = {
            let mut undo = self.undo_service.lock().unwrap_or_else(PoisonError::into_inner);
            undo.end_batch_undo();
            undo.pending_batch()
        };
        let Some(run) = self.batch.undo.take() else {
            return ChangeSet::default();
        };
        let still_here = !self.is_closed && run.epoch == self.folder_load_epoch;
        let same_list = still_here
            && self
                .batch
                .taken
                .as_ref()
                .is_some_and(|taken| taken.epoch == self.folder_load_epoch);
        let summary = self.language_text(|code| batch_texts::undo_summary(code, run.restored, run.total));
        let mut result = ChangeSet::default();
        if same_list && let Some(taken) = self.batch.taken.take() {
            let keys: HashSet<String> = run.back.iter().map(|path| ignore_case_key(path)).collect();
            let (returned, mut kept): (Vec<TakenOut>, Vec<TakenOut>) = taken.entries.into_iter().partition(|item| {
                image_paths(&item.entry)
                    .iter()
                    .any(|path| keys.contains(&ignore_case_key(path)))
            });
            let was_empty = self.catalog.count() == 0;
            let (listed, not_back) = self.put_back_existing(returned);
            kept.extend(not_back);
            self.batch.taken = Some(TakenBatch {
                epoch: taken.epoch,
                entries: kept,
            });
            if !listed.is_empty() {
                self.library.unpark_dropped_view();
                result.merge(self.apply_sink_action(SinkAction::CatalogChanged { removed_path: None }));
                if was_empty && self.catalog.count() > 0 {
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
            let title = self.language_text(batch_texts::undo_title);
            let message = self.language_text(|code| format!("{summary}\n\n{}", batch_texts::listed(code, &run.failed)));
            self.dialog_service.show_error(&title, &message);
        }
        let complete = run.failed.is_empty() && run.restored == run.total;

        // The photos belong to another folder load: open their folder once; the turn is held until that is over.
        if still_here
            && !same_list
            && let Some(path) = run.back.first()
            && let Some(folder) = get_directory_name(path).filter(|folder| !folder.is_empty())
        {
            let error_message = (!complete).then(|| summary.clone());
            match self.open_folder_core(
                &folder,
                Some(path),
                Some(run.epoch),
                OpenPurpose::UndoReopen { error_message },
            ) {
                Ok(changes) => {
                    result.merge(changes);
                    return result;
                }
                Err(error) => self.log.error("The folder reopen after an undo failed", Some(&error)),
            }
        }
        self.release_active_turn();
        result.merge(self.try_apply_view());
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

fn with_reason(name: &str, reason: Option<&str>) -> String {
    match reason.filter(|reason| !reason.is_empty()) {
        Some(reason) => format!("{name}: {reason}"),
        None => name.to_owned(),
    }
}
