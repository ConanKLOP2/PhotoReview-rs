//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): adding the selected photos to a collection, its Undo,
//! and which Undo Ctrl+Z takes (D17).
//!
//! A batch only adds. It asks once, then writes the store in one job of the collection queue; what was not a member yet
//! is what Ctrl+Z takes out again. That Undo has one level, and any later change of one photo that has no Library Undo (a
//! single collection toggle, an edit) drops it.

use std::collections::HashSet;
use std::sync::PoisonError;

use pr_core::file_actions::rename::PathKeyMap;
use pr_core::text::{eq_ignore_case, ignore_case_key};

use super::batch::image_paths;
use super::collections::CollectionOp;
use super::state::{ChangeSet, MainViewModel};
use crate::coordinators::metadata::MetadataCoordinator;
use crate::localization::batch_collection_texts as texts;
use crate::menus::collections::display_name;

/// What Ctrl+Z can take back in the Library.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum UndoKind {
    File,
    Collection,
    Paste,
    /// A batch with nothing to take back: Ctrl+Z says so and takes nothing older.
    Nothing,
    /// Develop settings written to a sidecar.
    Settings,
    Metadata,
}

/// The offer with the highest ticket; `None` without one. Of equal tickets the first listed wins: a single rating does
/// not use up its ticket, so the file action or batch with the same number came after it.
fn newest(offers: &[(UndoKind, Option<u64>)]) -> Option<UndoKind> {
    offers
        .iter()
        .filter_map(|&(kind, ticket)| Some((kind, ticket?)))
        .reduce(|best, next| if next.1 > best.1 { next } else { best })
        .map(|(kind, _)| kind)
}

/// Photos of one batch, each with its image files.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct CollectionBatch {
    /// The ticket of the key that started the batch.
    pub(super) stamp: u64,
    pub(super) name: String,
    pub(super) photos: Vec<Vec<String>>,
    /// Its Undo already failed to write once.
    retried: bool,
}

impl CollectionBatch {
    pub(super) fn files(&self) -> Vec<String> {
        self.photos.iter().flatten().cloned().collect()
    }
}

/// The batch whose Undo is on offer.
#[derive(Debug, Default)]
pub(super) struct CollectionUndo {
    /// Holds what the batch really added.
    batch: Option<CollectionBatch>,
    /// A batch with a smaller ticket has no Undo: a change without one came after it.
    void_before: u64,
}

impl CollectionUndo {
    pub(super) fn offer(&mut self, batch: CollectionBatch) {
        if batch.stamp >= self.void_before {
            self.batch = Some(batch);
        }
    }

    /// An Undo that could not be written comes back once: offered for good, it would hide every older Undo.
    pub(super) fn offer_again(&mut self, batch: CollectionBatch) {
        if !batch.retried {
            self.offer(CollectionBatch { retried: true, ..batch });
        }
    }

    fn stamp(&self) -> Option<u64> {
        self.batch.as_ref().map(|batch| batch.stamp)
    }

    fn void(&mut self, next_ticket: u64) {
        self.batch = None;
        self.void_before = next_ticket;
    }

    /// Files were moved or renamed.
    pub(super) fn retarget(&mut self, moves: &PathKeyMap) {
        for path in self
            .batch
            .iter_mut()
            .flat_map(|batch| batch.photos.iter_mut().flatten())
        {
            if let Some(new) = moves.get(path) {
                path.clone_from(new);
            }
        }
    }

    pub(super) fn rename(&mut self, from: &str, to: &str) {
        if let Some(batch) = self.batch.as_mut().filter(|batch| eq_ignore_case(&batch.name, from)) {
            to.clone_into(&mut batch.name);
        }
    }

    /// The collection `name` was deleted.
    pub(super) fn forget(&mut self, name: &str) {
        if self
            .batch
            .as_ref()
            .is_some_and(|batch| eq_ignore_case(&batch.name, name))
        {
            self.batch = None;
        }
    }
}

impl MainViewModel {
    /// D17: Ctrl+Z takes the newest of the file action or batch, the collection batch, the paste and the rating. The one
    /// place of that rule.
    pub(super) fn newest_undo(&self) -> Option<UndoKind> {
        let file = self.file_undo_ticket.filter(|_| {
            self.undo_service
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .has_last_undo_action()
        });
        let metadata = self
            .metadata
            .as_ref()
            .filter(|_| self.rating_enabled())
            .and_then(MetadataCoordinator::undo_stamp);
        let settings = self
            .metadata
            .as_ref()
            .filter(|_| self.settings_xmp)
            .and_then(MetadataCoordinator::settings_undo_stamp);
        newest(&[
            (UndoKind::File, file),
            (UndoKind::Collection, self.collections.undo.stamp()),
            // Before the rating: one pressed just before the paste or batch carries the same number.
            (UndoKind::Paste, self.pasted_undo_stamp()),
            (UndoKind::Nothing, self.batch.nothing_to_undo),
            // Before the rating, as the paste: a rating pressed just before carries the same number.
            (UndoKind::Settings, settings),
            (UndoKind::Metadata, metadata),
        ])
    }

    /// The confirmed batch with `stamp` ended and left nothing that Ctrl+Z could take back.
    pub(super) fn note_nothing_to_undo(&mut self, stamp: u64) {
        self.batch.nothing_to_undo = self.batch.nothing_to_undo.max(Some(stamp));
    }

    /// A change of one photo that Ctrl+Z cannot take back in the Library: the batch before it is not reached either.
    pub(super) fn drop_batch_undos(&mut self) {
        self.collections.undo.void(self.next_ticket);
        self.forget_pasted_undo();
    }

    /// `B` or a collection of the panel or menu with photos selected: every file of them goes into `name`.
    pub(super) fn add_selection_to_collection(&mut self, name: String) -> ChangeSet {
        if self.is_closed || !self.collections_enabled() {
            return ChangeSet::default();
        }
        if self.batch_refused_now() {
            return self.show_operation_busy();
        }
        let epoch = self.folder_load_epoch;
        let list = self.catalog.structural_version();
        let selected = self.selected_photos();
        let photos: Vec<Vec<String>> = selected
            .iter()
            .filter_map(|path| self.catalog.find(path))
            .map(image_paths)
            .collect();
        if photos.is_empty() {
            return ChangeSet::default();
        }
        let files: usize = photos.iter().map(Vec::len).sum();
        let (title, question) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            let shown = display_name(&name, code);
            (texts::title(code), texts::confirm(code, &shown, photos.len(), files))
        });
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
            || self.batch_refused_now()
        {
            let text = self.with_ctx(|ctx| texts::list_changed(ctx.texts.code()));
            return self.set_failure_status(&text);
        }
        let stamp = self.next_ticket;
        self.next_ticket += 1;
        self.queue_collection_op(CollectionOp::Add(CollectionBatch {
            stamp,
            name,
            photos,
            retried: false,
        }));
        ChangeSet::default()
    }

    /// The store added `new` of the files of `batch`.
    pub(super) fn collection_batch_added(&mut self, batch: &CollectionBatch, new: &[String]) -> ChangeSet {
        let keys: HashSet<String> = new.iter().map(|path| ignore_case_key(path)).collect();
        let added: Vec<Vec<String>> = batch
            .photos
            .iter()
            .map(|files| {
                files
                    .iter()
                    .filter(|file| keys.contains(&ignore_case_key(file)))
                    .cloned()
                    .collect::<Vec<_>>()
            })
            .filter(|files| !files.is_empty())
            .collect();
        let text = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            texts::added(code, &display_name(&batch.name, code), added.len(), batch.photos.len())
        });
        if added.is_empty() {
            self.note_nothing_to_undo(batch.stamp);
        } else {
            self.collections.undo.offer(CollectionBatch {
                stamp: batch.stamp,
                name: batch.name.clone(),
                photos: added,
                retried: false,
            });
        }
        self.set_status_text(&text)
    }

    pub(super) fn collection_batch_removed(&mut self, batch: &CollectionBatch) -> ChangeSet {
        let text = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            texts::removed(code, &display_name(&batch.name, code), batch.photos.len())
        });
        self.set_status_text(&text)
    }

    /// Ctrl+Z with a collection batch as the newest Undo and the gate turn held: one question, then one job. A No leaves
    /// it on offer.
    pub(super) fn undo_collection_batch(&mut self) -> ChangeSet {
        let asked = self.collections.undo.batch.as_ref().map(|batch| {
            let (title, question) = self.with_ctx(|ctx| {
                let code = ctx.texts.code();
                let shown = display_name(&batch.name, code);
                (
                    texts::undo_title(code),
                    texts::confirm_undo(code, &shown, batch.photos.len()),
                )
            });
            (batch.stamp, title, question)
        });
        let confirmed = asked.is_some_and(|(stamp, title, question)| {
            !self.is_closed
                && self.dialog_service.show_confirmation(&title, &question)
                && self.collections.undo.stamp() == Some(stamp)
        });
        // The collection job does not start under the gate.
        self.release_active_turn();
        if confirmed && let Some(batch) = self.collections.undo.batch.take() {
            self.queue_collection_op(CollectionOp::Remove(batch));
        }
        ChangeSet::default()
    }
}
