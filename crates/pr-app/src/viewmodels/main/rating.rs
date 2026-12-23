//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R5a): the rating, flag and label commands of the view model,
//! and what waits for their writes (file actions, Undo, duplicate cleanup, the window close).

use std::cell::Cell;
use std::sync::Arc;

use pr_core::file_actions::rename::PathKeyMap;
use pr_core::metadata::{XmpChange, XmpMetadata};
use pr_core::model::FileOperationType;

use super::navigation::Deferred;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::file_actions::recycle::{ExecOutcome, FileActionEvent, UndoOutcome};
use crate::coordinators::metadata::{MetadataCoordinator, MetadataEvent, MetadataWriter};
use crate::input::review_command::ReviewCommand;
use crate::localization::feature_texts::{FeatureText, text_for};

/// The one holder of the file-action gate that waits for writes before it starts.
#[derive(Debug, Clone)]
pub(super) enum AfterWrites {
    /// A queued file command; its turn is in its record. `source` is the photo it was about to act on.
    FileTurn { ticket: u64, source: String },
    /// Undo; the turn is `active_gate_turn`. `undo_epoch` is the folder load the key was pressed in.
    Undo { undo_epoch: i64 },
    /// Duplicate cleanup; the turn is `duplicate_gate_turn`. It is dropped when the folder load `epoch` is over or Esc
    /// (or a window close) set `cancelled`.
    Duplicates {
        remove_numbered: bool,
        epoch: i64,
        cancelled: Cell<bool>,
    },
}

impl MainViewModel {
    /// Connect the writer of rating, flag and label changes. Once, before the first key.
    pub fn set_metadata_writer(&mut self, writer: Arc<dyn MetadataWriter>, rating_enabled: bool) {
        let inbox = self.inbox.clone();
        self.metadata = Some(MetadataCoordinator::new(
            writer,
            Arc::clone(&self.runner),
            move |event| inbox.send(MainEvent::Metadata(event)),
        ));
        self.rating_enabled = rating_enabled;
    }

    /// Switch the rating feature on or off; accepted changes are still written.
    pub fn set_rating_enabled(&mut self, enabled: bool) {
        self.rating_enabled = enabled;
    }

    /// True when the rating keys, badge and menu are on.
    pub fn rating_enabled(&self) -> bool {
        self.rating_enabled && self.metadata.is_some()
    }

    /// Rating, flag and label to show for `photo`: what this window saved and what its keys asked for since. `None` in a
    /// field means "not set by this window" (the sidecar is not read here).
    pub fn metadata_value(&self, photo: &str) -> XmpMetadata {
        self.metadata
            .as_ref()
            .map(|metadata| metadata.value(photo))
            .unwrap_or_default()
    }

    /// Change the photo on screen (the selected cell of Compare), fixed now; with `advance` show the next one at once.
    /// The write happens later on a worker. While commands wait for the Explorer order the key waits behind them, so it
    /// changes the photo they lead to.
    pub fn apply_metadata(&mut self, change: XmpChange, advance: bool) -> ChangeSet {
        if !self.rating_enabled() {
            return ChangeSet::default();
        }
        if !self.deferred.is_empty() {
            self.deferred
                .push_back((self.next_ticket, Deferred::Metadata { change, advance }));
            return ChangeSet::default();
        }
        if self.submit_metadata(change) && advance {
            self.next()
        } else {
            ChangeSet::default()
        }
    }

    /// Queues `change` for the photo on screen. False when there is none.
    pub(super) fn submit_metadata(&mut self, change: XmpChange) -> bool {
        let Some(photo) = self.action_source() else {
            return false;
        };
        let Some(metadata) = self.metadata.as_mut() else {
            return false;
        };
        self.library.note_change(&photo, &change);
        metadata.submit(&photo, change);
        true
    }

    /// [`apply_metadata`](Self::apply_metadata) for a routed `SetRating` / `SetFlag` / `SetLabel` command.
    pub fn apply_metadata_command(&mut self, command: ReviewCommand) -> ChangeSet {
        match command.metadata_change() {
            Some((change, advance)) => self.apply_metadata(change, advance),
            None => ChangeSet::default(),
        }
    }

    /// The photo a file command or a rating key acts on now.
    pub(super) fn action_source(&self) -> Option<String> {
        self.presenter
            .multi_selected_path()
            .or_else(|| self.catalog.current().map(pr_core::catalog::types::CatalogEntry::path))
            .filter(|path| !path.is_empty())
            .map(str::to_owned)
    }

    pub(super) fn metadata_busy(&self) -> bool {
        self.metadata.as_ref().is_some_and(MetadataCoordinator::is_busy)
    }

    /// An accepted change is not written yet, or a key still waits for the photo it changes.
    pub(super) fn metadata_outstanding(&self) -> bool {
        self.metadata_busy()
            || self
                .deferred
                .iter()
                .any(|(_, command)| matches!(command, Deferred::Metadata { .. }))
    }

    /// A worker report: tell the user about a failure, start what waited, and let a deferred close go on.
    pub(super) fn handle_metadata_event(&mut self, event: MetadataEvent) -> ChangeSet {
        let Some(metadata) = self.metadata.as_mut() else {
            return ChangeSet::default();
        };
        let mut result = ChangeSet::default();
        let written = event.written_label();
        let not_saved = metadata.complete(event);
        // Rust-only (L5): the index reads the written text from the file instead of guessing it.
        if let Some((photo, change)) = written
            && !metadata.has_newer_write(&photo, &change)
        {
            self.forget_noted_change(&photo, &change);
        }
        if let Some(not_saved) = not_saved {
            self.forget_noted_change(&not_saved.photo, &not_saved.change);
            let text = self.with_ctx(|ctx| not_saved.message(ctx.texts.code()));
            self.log.error(&text, None);
            result.merge(self.set_failure_status(&text));
            if self.close_deferred.get() {
                self.close_failures.push(text);
            }
        }
        // Before anything can release a gate: a waiting close must not run under the dialog.
        self.show_close_failures();
        result.merge(self.resume_after_writes());
        // The keys held behind a file command that waited.
        result.merge(self.run_parked());
        self.release_idle_waiters();
        result
    }

    /// The status line goes with the window, so what failed during a deferred close is also shown in a dialog, once
    /// nothing is left to write.
    pub(super) fn show_close_failures(&mut self) {
        if self.close_failures.is_empty() || self.metadata_outstanding() {
            return;
        }
        let message = std::mem::take(&mut self.close_failures).join("\n");
        let title = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::NotSavedTitle));
        self.dialog_service.show_error(&title, &message);
    }

    /// Hands the waiters of a window close to the gate once nothing is left to write.
    pub(super) fn release_idle_waiters(&mut self) {
        if self.metadata_outstanding() {
            return;
        }
        if let Some(metadata) = self.metadata.as_mut() {
            for waiter in metadata.take_idle_waiters() {
                self.file_action_gate.when_released(waiter);
            }
        }
    }

    /// A file command of the folder on screen waits for writes: the parked commands behind it must not overtake it.
    pub(super) fn file_turn_waiting(&self) -> bool {
        matches!(
            &self.after_writes,
            Some(AfterWrites::FileTurn { ticket, .. })
                if self
                    .queued_file_commands
                    .get(ticket)
                    .is_some_and(|record| record.epoch == self.folder_load_epoch)
        )
    }

    /// A file command pressed before the key with `pressed_at` has not run yet: it waits for the gate.
    pub(super) fn file_command_queued_before(&self, pressed_at: u64) -> bool {
        self.queued_file_commands
            .iter()
            .any(|(ticket, record)| *ticket < pressed_at && record.epoch == self.folder_load_epoch)
    }

    /// A file command ended without doing its work: the keys held behind it were meant for what it would have shown,
    /// so none of them runs.
    pub(super) fn drop_held_keys(&mut self) -> ChangeSet {
        if self.deferred.is_empty() {
            return ChangeSet::default();
        }
        self.deferred.clear();
        self.show_action_not_run()
    }

    pub(super) fn show_action_not_run(&mut self) -> ChangeSet {
        let text = self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::ActionNotRun));
        self.set_failure_status(&text)
    }

    /// Starts what waits for writes, once its writes are done.
    fn resume_after_writes(&mut self) -> ChangeSet {
        let Some(waiting) = self.after_writes.take() else {
            return ChangeSet::default();
        };
        match waiting {
            AfterWrites::FileTurn { ticket, source } => {
                if self
                    .metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata.has_writes_for(&source))
                {
                    self.after_writes = Some(AfterWrites::FileTurn { ticket, source });
                    return ChangeSet::default();
                }
                let same_folder = self
                    .queued_file_commands
                    .get(&ticket)
                    .is_some_and(|record| record.epoch == self.folder_load_epoch);
                // Never act on another photo than the one the command was about to act on.
                if same_folder && self.action_source().as_deref() != Some(source.as_str()) {
                    if let Some(turn) = self.queued_file_commands.remove(&ticket).and_then(|record| record.turn) {
                        turn.finish();
                    }
                    // The keys behind it were meant to follow it: on this photo they would change the wrong one.
                    self.deferred.clear();
                    return self.show_action_not_run();
                }
                self.resume_file_turn(ticket)
            }
            AfterWrites::Undo { undo_epoch } => self.undo_after_writes(undo_epoch),
            AfterWrites::Duplicates {
                remove_numbered,
                epoch,
                cancelled,
            } => {
                // Never offer to delete the files of a folder the cleanup was not asked for.
                let key = if epoch != self.folder_load_epoch {
                    "status.duplicateCheckCanceledFolderChanged"
                } else if cancelled.get() {
                    "status.duplicateCheckCanceled"
                } else {
                    // Waits again while writes are left; nothing it remembers has changed.
                    return self.remove_duplicates_after_writes(remove_numbered);
                };
                if let Some(turn) = self.duplicate_gate_turn.take() {
                    turn.finish();
                }
                let text = self.with_ctx(|ctx| ctx.texts.get(key));
                self.set_status_text(&text)
            }
        }
    }

    /// A file action is over: the writes it held back may run.
    pub(super) fn release_metadata_hold(&mut self) {
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.release();
        }
    }

    /// Writes that wait for a rename or an undo follow the files to their new names, whether or not their folder is
    /// still shown.
    pub(super) fn retarget_metadata_for(&mut self, event: &FileActionEvent) {
        let outcome = match event {
            FileActionEvent::Renamed { outcome, .. } => outcome,
            FileActionEvent::Undone {
                outcome: UndoOutcome::Result(result),
                ..
            } => {
                let restored = self.file_action_controller.undone_paths(result);
                if let Some(metadata) = self.metadata.as_mut() {
                    metadata.retarget(&restored);
                }
                self.library.retarget(&restored);
                return;
            }
            FileActionEvent::Executed { outcome, .. } => return self.forget_removed_by(outcome),
            _ => return,
        };
        let mut renames = PathKeyMap::new();
        match outcome {
            ExecOutcome::Single(result) => {
                let on_disk = if result.succeeded {
                    !result.no_change
                } else {
                    result.source_removed
                };
                if on_disk && let Some(destination) = result.destination_path.as_ref() {
                    renames.insert(result.source.clone(), destination.clone());
                }
            }
            ExecOutcome::Group(result) => {
                for member in result.members.iter().filter(|member| member.completed) {
                    if let Some(destination) = member.member.destination.as_ref() {
                        renames.insert(member.member.source.clone(), destination.clone());
                    }
                }
            }
            ExecOutcome::Canceled | ExecOutcome::Panicked(_) => {}
        }
        if let Some(metadata) = self.metadata.as_mut() {
            metadata.retarget(&renames);
        }
        self.library.retarget(&renames);
    }

    /// Rust-only (L5): the files a Move or Delete took out of their folder. An Undo that brings one back reads it anew.
    fn forget_removed_by(&mut self, outcome: &ExecOutcome) {
        match outcome {
            ExecOutcome::Single(result) => {
                let left = result.succeeded && !result.no_change && result.operation != FileOperationType::Copy;
                if left || result.source_removed {
                    self.forget_removed_photo(&result.source);
                }
            }
            ExecOutcome::Group(result) if result.operation != FileOperationType::Copy => {
                for member in result.members.iter().filter(|member| member.completed) {
                    self.forget_removed_photo(&member.member.source);
                }
            }
            ExecOutcome::Group(_) | ExecOutcome::Canceled | ExecOutcome::Panicked(_) => {}
        }
    }

    /// `photo` is gone from its folder.
    pub(super) fn forget_removed_photo(&mut self, photo: &str) {
        // A key pressed while the action ran is for a file that stays under the same base name.
        let waiting = self
            .metadata
            .as_ref()
            .is_some_and(|metadata| metadata.has_writes_for(photo));
        self.library.forget_removed(photo, waiting);
    }
}
