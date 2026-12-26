//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the copied edit, its lens correction alone or a preset
//! on the selected photos, and its Undo.
//!
//! Tone, colour and curve change, or only the lens correction; the crop, the turns and the straighten angle of each
//! photo stay. A batch never queues:
//! with anything else under way it is refused. It asks once, then one job reads the identity of every photo and writes
//! `edits.json` once, holding the file-action turn, so a window close waits for it. Esc stops before the write. The Undo
//! puts back the recipe from before, only where the photo still has the recipe that was written.

use std::collections::{HashMap, HashSet};

use pr_core::edit::preset::PresetValues;
use pr_core::edit::recipe::{EditRecipe, LensRecipe};
use pr_core::edit::store::{EditBatch, EditFailure, EditTarget, EditUpdate};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::{eq_ignore_case, ignore_case_key};

use super::edit::with_grain_seed;
use super::notify_move::SinkAction;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::develop::{EditLook, EditSource};
use crate::coordinators::file_action_gate::GateTurn;
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::{batch_edit_texts, batch_texts};
use crate::menus::edit::EditAction;

const WORKER: &str = "PhotoReviewRs.BatchEdit";

#[derive(Debug, Default)]
pub(super) struct BatchEditState {
    run: Option<EditRun>,
    /// The last paste or preset, for one Ctrl+Z.
    undo: Option<PastedUndo>,
}

/// One paste or preset that Ctrl+Z can take back.
#[derive(Debug)]
struct PastedUndo {
    /// The ticket of its key: it orders this Undo against those of files and ratings.
    stamp: u64,
    updates: Vec<EditUpdate>,
    /// Its Undo already failed to write once.
    retried: bool,
}

#[derive(Debug)]
struct EditRun {
    ticket: u64,
    /// The folder load it was started in.
    epoch: i64,
    cancel: CancelToken,
    kind: RunKind,
}

#[derive(Debug)]
enum RunKind {
    /// (listed path, file whose edit changes) of every selected photo; true when the lens database is switched on for
    /// them.
    Apply(Vec<(String, String)>, bool),
    Undo(PastedUndo),
}

/// What the job of a batch edit reports.
#[derive(Debug)]
pub struct BatchEditEvent {
    ticket: u64,
    /// `None`: stopped before the write. `Err`: nothing was written.
    outcome: Result<Option<EditBatch>, String>,
}

/// `recipe` with the copied lens correction. A pasted database switch switches the lens profile of the file off.
pub(super) fn with_lens(recipe: &EditRecipe, lens: LensRecipe) -> EditRecipe {
    let mut next = EditRecipe { lens, ..recipe.clone() };
    if lens.database > 0 {
        next.raw.profile = 0;
    }
    next
}

/// What a batch gives to each photo.
#[derive(Debug, Clone)]
enum Change {
    Preset(PresetValues),
    Paste(PresetValues),
    Lens(LensRecipe),
}

impl Change {
    fn apply_to(&self, recipe: &EditRecipe) -> EditRecipe {
        match self {
            Self::Preset(values) | Self::Paste(values) => values.apply_to(recipe),
            Self::Lens(lens) => with_lens(recipe, *lens),
        }
    }

    fn title(&self, code: &str) -> String {
        match self {
            Self::Preset(_) => batch_edit_texts::preset_title(code),
            Self::Paste(_) => batch_edit_texts::paste_title(code),
            Self::Lens(_) => batch_edit_texts::paste_lens_title(code),
        }
    }

    fn question(&self, code: &str, photos: usize) -> String {
        match self {
            Self::Preset(_) => batch_edit_texts::confirm_preset(code, photos),
            Self::Paste(_) => batch_edit_texts::confirm_paste(code, photos),
            Self::Lens(_) => batch_edit_texts::confirm_paste_lens(code, photos),
        }
    }
}

/// Gives the change to the edits of `photos`; `None` when stopped before the write.
fn write_change(
    source: &dyn EditSource,
    photos: &[String],
    change: Change,
    cancel: &CancelToken,
) -> Result<Option<EditBatch>, String> {
    let mut targets = Vec::new();
    let mut unread = Vec::new();
    for photo in photos {
        if cancel.is_canceled() {
            return Ok(None);
        }
        match source.identity(photo) {
            Ok(identity) => targets.push(EditTarget {
                path: photo.clone(),
                identity,
            }),
            Err(_) => unread.push((photo.clone(), EditFailure::Unreadable)),
        }
    }
    if cancel.is_canceled() {
        return Ok(None);
    }
    let mut batch = source
        .update_many(&targets, &|target, before| {
            let after = change.apply_to(before);
            Some(match change {
                // Each photo gets its own grain.
                Change::Preset(_) | Change::Paste(_) => with_grain_seed(after, target.identity.fingerprint),
                Change::Lens(_) => after,
            })
        })
        .map_err(|error| error.to_string())?;
    batch.failed.extend(unread);
    Ok(Some(batch))
}

/// Puts back what `updates` replaced, where it is still there.
fn write_back(
    source: &dyn EditSource,
    updates: &[EditUpdate],
    cancel: &CancelToken,
) -> Result<Option<EditBatch>, String> {
    if cancel.is_canceled() {
        return Ok(None);
    }
    let written: HashMap<&str, &EditUpdate> = updates
        .iter()
        .map(|update| (update.target.path.as_str(), update))
        .collect();
    let targets: Vec<EditTarget> = updates.iter().map(|update| update.target.clone()).collect();
    source
        .update_many(&targets, &|photo, now| {
            written
                .get(photo.path.as_str())
                // The store compares its values only: it never holds the masks.
                .filter(|update| update.after.without_locals() == *now)
                .map(|update| update.before.clone())
        })
        .map(Some)
        .map_err(|error| error.to_string())
}

impl MainViewModel {
    pub(super) fn batch_edit_running(&self) -> bool {
        self.batch_edit.run.is_some()
    }

    /// Esc: stops the job before its write. False when none runs.
    pub(super) fn cancel_edit_batch(&self) -> bool {
        let Some(run) = self.batch_edit.run.as_ref() else {
            return false;
        };
        run.cancel.cancel();
        true
    }

    /// D17: a later single edit ends the Undo of a paste.
    pub(super) fn forget_pasted_undo(&mut self) {
        self.batch_edit.undo = None;
    }

    /// The Undo of a paste follows renamed files. A running job needs nothing: a rename is refused while it runs.
    pub(super) fn retarget_pasted_undo(&mut self, renames: &PathKeyMap) {
        let Some(undo) = self.batch_edit.undo.as_mut() else {
            return;
        };
        for update in &mut undo.updates {
            if let Some(renamed) = renames.get(&update.target.path) {
                update.target.path.clone_from(renamed);
            }
        }
    }

    fn edit_text(&self, text: impl FnOnce(&str) -> String) -> String {
        self.with_ctx(|ctx| text(ctx.texts.code()))
    }

    fn edit_batch_refused(&self) -> bool {
        self.batch_running()
            || self.rating_batch.is_some()
            || self.is_file_action_in_progress()
            || !self.queued_file_commands.is_empty()
            || !self.deferred.is_empty()
            || self.pending_open.is_some()
            || self.folder_coordinator.pending_order()
            || self.is_library_view_pending()
            || self.metadata_outstanding()
            || self.collections_outstanding()
            || self.edit_outstanding()
            || self.is_exporting()
            || self.is_merging()
    }

    /// Paste, its lens part or a preset with photos selected.
    pub(super) fn edit_selection(&mut self, action: &EditAction) -> ChangeSet {
        if self.is_closed {
            return ChangeSet::default();
        }
        let Some(source) = self.edit.source.clone() else {
            return ChangeSet::default();
        };
        let change = match action {
            EditAction::ApplyPreset(values) => Some(Change::Preset(values.clone())),
            EditAction::Paste => self.copied_values().map(Change::Paste),
            EditAction::PasteLens => self.copied_lens().map(Change::Lens),
            EditAction::Toggle
            | EditAction::Turn(_)
            | EditAction::Copy
            | EditAction::SavePreset
            | EditAction::Merge(_)
            | EditAction::ToggleSettingsXmp
            | EditAction::SaveSettingsXmp
            | EditAction::RemoveSettingsXmp => {
                return ChangeSet::default();
            }
        };
        let Some(change) = change else {
            let text = self.edit_text(batch_edit_texts::nothing_copied);
            return self.set_status_text(&text);
        };
        // A change of this window goes to the store first.
        self.flush_edit();
        if self.edit_batch_refused() {
            return self.show_operation_busy();
        }
        let selected = self.selected_photos();
        if selected.is_empty() {
            return ChangeSet::default();
        }
        let (epoch, list) = (self.folder_load_epoch, self.catalog.structural_version());
        let current = self.catalog.current().map(|entry| entry.path().to_owned());
        // Of the current capture, the member on screen.
        let shown = self.presented_path_of_current_entry();
        let photos: Vec<(String, String)> = selected
            .iter()
            .map(|entry| {
                let is_current = current.as_deref().is_some_and(|path| eq_ignore_case(path, entry));
                let file = shown.clone().filter(|_| is_current).unwrap_or_else(|| entry.clone());
                (entry.clone(), file)
            })
            .collect();
        let count = photos.len();
        let title = self.edit_text(|code| change.title(code));
        let question = self.edit_text(|code| change.question(code, count));
        let folder_before = self.clock.current_folder();
        if !self.dialog_service.show_confirmation(&title, &question) {
            return self.set_status_text("");
        }
        // The dialog ran a nested loop.
        if self.is_closed
            || self.clock.current_folder() != folder_before
            || epoch != self.folder_load_epoch
            || list != self.catalog.structural_version()
            || self.selected_photos() != selected
            || self.edit_batch_refused()
        {
            let text = self.edit_text(batch_edit_texts::list_changed);
            return self.set_failure_status(&text);
        }
        let mut turn: Option<GateTurn> = None;
        let gate = self.file_action_gate.clone();
        if !gate.run_exclusive(|held| turn = Some(held)) {
            return self.show_operation_busy();
        }
        self.active_gate_turn = turn;
        let files: Vec<String> = photos.iter().map(|(_, file)| file.clone()).collect();
        let database = matches!(&change, Change::Lens(lens) if lens.database > 0);
        self.start_edit_job(RunKind::Apply(photos, database), move |cancel| {
            write_change(source.as_ref(), &files, change, cancel)
        })
    }

    /// Starts `work` on a worker, with the turn in `active_gate_turn` and the ticket of the key.
    fn start_edit_job(
        &mut self,
        kind: RunKind,
        work: impl FnOnce(&CancelToken) -> Result<Option<EditBatch>, String> + Send + 'static,
    ) -> ChangeSet {
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        let files: Vec<String> = match &kind {
            RunKind::Apply(photos, _) => photos.iter().map(|(_, file)| file.clone()).collect(),
            RunKind::Undo(undo) => undo.updates.iter().map(|update| update.target.path.clone()).collect(),
        };
        // The edit steps of these photos did not lead to what they are about to get.
        for file in &files {
            self.edit_written_elsewhere(file);
        }
        let cancel = CancelToken::new();
        self.batch_edit.run = Some(EditRun {
            ticket,
            epoch: self.folder_load_epoch,
            cancel: cancel.clone(),
            kind,
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let outcome = catch_job(|| work(&cancel), Err);
                inbox.send(MainEvent::BatchEdit(BatchEditEvent { ticket, outcome }));
            }),
        );
        let text = self.edit_text(|code| batch_edit_texts::writing(code, files.len()));
        self.set_status_text(&text)
    }

    /// The ticket of the paste that Ctrl+Z may take back (`newest_undo` compares it with the other kinds).
    pub(super) fn pasted_undo_stamp(&self) -> Option<u64> {
        self.batch_edit.undo.as_ref().map(|undo| undo.stamp)
    }

    /// Ctrl+Z with a paste as the newest Undo and its turn in `active_gate_turn`: one question, then one write.
    pub(super) fn begin_edit_undo(&mut self) -> ChangeSet {
        self.flush_edit();
        // An export or a blend reads each look as its photo starts: an Undo under it would mix the two.
        let idle = !self.edit_outstanding() && !self.is_exporting() && !self.is_merging();
        let Some(source) = self.edit.source.clone().filter(|_| idle) else {
            self.release_active_turn();
            return self.show_operation_busy();
        };
        let photos = self.batch_edit.undo.as_ref().map_or(0, |undo| undo.updates.len());
        let title = self.edit_text(batch_edit_texts::undo_title);
        let question = self.edit_text(|code| batch_edit_texts::confirm_undo(code, photos));
        if self.is_closed || !self.dialog_service.show_confirmation(&title, &question) {
            self.release_active_turn();
            return ChangeSet::default();
        }
        let Some(undo) = self.batch_edit.undo.take() else {
            self.release_active_turn();
            return ChangeSet::default();
        };
        let updates = undo.updates.clone();
        self.start_edit_job(RunKind::Undo(undo), move |cancel| {
            write_back(source.as_ref(), &updates, cancel)
        })
    }

    pub(super) fn handle_batch_edit_event(&mut self, event: BatchEditEvent) -> ChangeSet {
        let Some(run) = self.batch_edit.run.take_if(|run| run.ticket == event.ticket) else {
            return ChangeSet::default();
        };
        // Before the turn ends: the waiting window close must not run over the report.
        if self.close_deferred.get() {
            self.report_lost_edits(&event.outcome);
        }
        self.release_active_turn();
        let mut given_up = false;
        let batch = match event.outcome {
            Ok(Some(batch)) => batch,
            outcome => {
                // Nothing was written: an Undo is still on offer.
                match run.kind {
                    // Offered for good, a write that always fails would hide every older Undo.
                    RunKind::Undo(undo) if outcome.is_ok() => self.batch_edit.undo = Some(undo),
                    RunKind::Undo(undo) if !undo.retried => {
                        self.batch_edit.undo = Some(PastedUndo { retried: true, ..undo });
                    }
                    RunKind::Undo(_) => given_up = true,
                    RunKind::Apply(..) => self.note_nothing_to_undo(run.ticket),
                }
                if self.is_closed {
                    return ChangeSet::default();
                }
                return match outcome {
                    Err(detail) => {
                        self.log.error(&format!("A batch edit was not saved: {detail}"), None);
                        let mut text = self.edit_text(|code| batch_edit_texts::not_saved(code, &detail));
                        if given_up {
                            text.push(' ');
                            text.push_str(&self.edit_text(batch_edit_texts::undo_given_up));
                        }
                        self.set_failure_status(&text)
                    }
                    Ok(_) => {
                        let text = self.edit_text(batch_edit_texts::stopped);
                        self.set_status_text(&text)
                    }
                };
            }
        };
        let mut result = self.show_written_edits(&batch.updates);
        let failed: HashSet<String> = batch.failed.iter().map(|(path, _)| ignore_case_key(path)).collect();
        let names: Vec<String> = batch
            .failed
            .iter()
            .map(|(path, _)| get_file_name(path).to_owned())
            .collect();
        for name in &names {
            self.log.error(&format!("The edit of {name} was not changed"), None);
        }
        let same_folder = !self.is_closed && run.epoch == self.folder_load_epoch;
        let written = batch.updates.len();
        let (title, summary, again) = match run.kind {
            RunKind::Apply(photos, database) => {
                if batch.updates.is_empty() {
                    self.note_nothing_to_undo(run.ticket);
                } else {
                    self.batch_edit.undo = Some(PastedUndo {
                        stamp: run.ticket,
                        updates: batch.updates,
                        retried: false,
                    });
                }
                let unchanged = photos.len().saturating_sub(written + failed.len());
                let title = self.edit_text(batch_edit_texts::paste_title);
                let mut summary =
                    self.edit_text(|code| batch_edit_texts::summary(code, written, unchanged, failed.len()));
                if database && written + unchanged > 0 {
                    summary.push(' ');
                    summary.push_str(&self.edit_text(batch_edit_texts::lens_database_note));
                }
                // D5: what failed is selected again, while the set of the key is still the selection.
                let unsaved: Vec<String> = photos
                    .iter()
                    .filter(|(_, file)| failed.contains(&ignore_case_key(file)))
                    .map(|(entry, _)| entry.clone())
                    .collect();
                let selected: Vec<String> = photos.into_iter().map(|(entry, _)| entry).collect();
                let again =
                    (!unsaved.is_empty() && unsaved.len() < selected.len() && self.selected_photos() == selected)
                        .then_some(unsaved);
                (title, summary, again)
            }
            RunKind::Undo(undo) => {
                let kept = undo.updates.len().saturating_sub(written + failed.len());
                // What failed stays for the next Ctrl+Z.
                let left: Vec<EditUpdate> = undo
                    .updates
                    .into_iter()
                    .filter(|update| failed.contains(&ignore_case_key(&update.target.path)))
                    .collect();
                if !left.is_empty() {
                    if undo.retried {
                        given_up = true;
                    } else {
                        self.batch_edit.undo = Some(PastedUndo {
                            stamp: undo.stamp,
                            updates: left,
                            retried: true,
                        });
                    }
                }
                let title = self.edit_text(batch_edit_texts::undo_title);
                let mut summary =
                    self.edit_text(|code| batch_edit_texts::undo_summary(code, written, kept, failed.len()));
                if given_up {
                    summary.push(' ');
                    summary.push_str(&self.edit_text(batch_edit_texts::undo_given_up));
                }
                (title, summary, None)
            }
        };
        if self.is_closed {
            return result;
        }
        if same_folder && let Some(unsaved) = again {
            result.merge(self.select_after_batch(&unsaved));
        }
        result.merge(match (same_folder, names.is_empty()) {
            (true, true) => self.set_status_text(&summary),
            (true, false) => self.set_failure_status(&summary),
            // Never over what the folder opened since shows.
            (false, true) => self.apply_sink_action(SinkAction::LateStatus(summary.clone())),
            (false, false) => self.apply_sink_action(SinkAction::LateFailure(summary.clone())),
        });
        if !names.is_empty() && !self.close_deferred.get() {
            let message = self.edit_text(|code| format!("{summary}\n\n{}", batch_texts::listed(code, &names)));
            self.dialog_service.show_error(&title, &message);
        }
        result
    }

    /// The status line goes with a closing window, so what was not written is shown in a dialog.
    fn report_lost_edits(&mut self, outcome: &Result<Option<EditBatch>, String>) {
        let text = match outcome {
            Err(detail) => self.edit_text(|code| batch_edit_texts::not_saved(code, detail)),
            Ok(Some(batch)) if !batch.failed.is_empty() => {
                let names: Vec<String> = batch
                    .failed
                    .iter()
                    .map(|(path, _)| get_file_name(path).to_owned())
                    .collect();
                self.edit_text(|code| batch_edit_texts::not_changed(code, &batch_texts::listed(code, &names)))
            }
            Ok(_) => return,
        };
        self.close_failures.push(text);
        self.show_close_failures();
    }

    /// The window learns what one write stored: the screen, the thumbnails, a later export and an open edit session.
    fn show_written_edits(&mut self, updates: &[EditUpdate]) -> ChangeSet {
        if updates.is_empty() || self.is_closed {
            return ChangeSet::default();
        }
        let looks: Vec<(String, EditLook)> = updates
            .iter()
            .map(|update| (update.target.path.clone(), EditLook::of(&update.after)))
            .collect();
        let changes = self.presenter.edits_stored(&looks);
        let mut result = if changes.is_empty() {
            ChangeSet::default()
        } else {
            self.finish_presenter_call(changes)
        };
        for (file, _) in &looks {
            self.edit_written_elsewhere(file);
        }
        self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        result.metadata = true;
        result.workspace = self.workspace_layout_on();
        result
    }
}
