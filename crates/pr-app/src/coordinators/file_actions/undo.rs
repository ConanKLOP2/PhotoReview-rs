//! Port of `PhotoReview.App.Shared/Coordinators/FileActionController.cs` (remembered Move positions, `InsertRestoredMove`,
//! `SortedInsertIndex`, `UndoLastAsync`).
//!
//! `UndoService::undo_last` blocks (file moves), so it runs on `WorkerLane::FileAction`; the result handling and the three
//! `await _sink.PresentAsync(..)` sites of the C# method run on the UI thread, the awaits become parked continuations
//! (`UndoTail`) resumed by `on_present_finished`.
// The three variants all end in `Presented` because each names the present they wait for.
#![allow(clippy::enum_variant_names)]

use std::cmp::{Ordering, max};
use std::collections::HashSet;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;

use pr_core::catalog::sorting::sort_entries;
use pr_core::catalog::types::{CaptureGroup, CatalogEntry};
use pr_core::file_actions::companions::is_companion_path;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::file_actions::types::UndoResult;
use pr_core::model::{FileOperationType, ImageSortMode};
use pr_core::text::dotnet_path::{get_directory_name, get_file_name};
use pr_core::text::{cmp_ignore_case, eq_ignore_case, ignore_case_key};
use pr_l10n::keys;

use super::actions::{ParkedTail, describe_panic};
use super::recycle::{
    FileActionController, FileActionCx, FileActionDone, FileActionEvent, FileActionStep, PresentState, UndoOutcome,
};
use crate::coordinators::folder_load::state::WorkerLane;

/// C# `MaxRememberedMovePositions`: when the map reaches this size it is cleared before the next insert.
pub const MAX_REMEMBERED_MOVE_POSITIONS: usize = 256;

/// C# `MovePosition(PreviousPath, Group)`: where a moved/recycled photo sat. `previous_path == None` means "it was first".
#[derive(Debug, Clone, PartialEq)]
pub struct MovePosition {
    pub previous_path: Option<String>,
    pub group: Option<CaptureGroup>,
}

/// Rust-only: the photos the window shows, as an undo asks about them.
#[derive(Debug, Clone)]
pub enum ViewScope {
    /// The files of one folder.
    Folder(String),
    /// A list from several folders: `ignore_case_key` of its photos, also of the paths a listed photo left.
    List(Arc<HashSet<String>>),
}

impl ViewScope {
    pub fn list<'a>(paths: impl IntoIterator<Item = &'a String>) -> Self {
        Self::List(Arc::new(paths.into_iter().map(|path| ignore_case_key(path)).collect()))
    }

    /// Whether the file at `path` is in the view by itself.
    pub fn contains(&self, path: &str) -> bool {
        match self {
            Self::Folder(folder) => FileActionController::is_in_folder(path, Some(folder)),
            Self::List(keys) => keys.contains(&ignore_case_key(path)),
        }
    }

    /// Whether `path`, a file of the undone action, belongs to the view. The files of one action are one photo of a
    /// list, so there one listed file (a capture partner or a sidecar is not listed by itself) brings the others.
    /// A list read after the action has the photo where the Undo takes it from.
    fn holds(&self, result: &UndoResult, path: &str) -> bool {
        match self {
            Self::Folder(_) => self.contains(path),
            Self::List(_) => {
                self.contains(path)
                    || self.contains(&result.source)
                    || result.destination.as_deref().is_some_and(|at| self.contains(at))
                    || restored_from(result, None).iter().any(|(was, _)| self.contains(was))
                    || result
                        .restored_paths
                        .iter()
                        .flatten()
                        .any(|restored| self.contains(restored))
            }
        }
    }
}

/// What an undo remembers while the worker runs it.
#[derive(Debug)]
pub(super) struct InFlightUndo {
    pub ticket: u64,
    /// C# `folderGen`, read BEFORE `undo_last` started.
    pub folder_gen: i64,
    /// The `currentFolder` argument, or the list on screen.
    pub scope: Option<ViewScope>,
    pub rename_identity: Option<pr_core::file_actions::undo::UndoActionIdentity>,
}

/// The continuation after an undo's present, one per C# `await _sink.PresentAsync` site. Each first checks
/// `is_folder_current(folder_gen)` and returns the result without writing a session path or status when the folder changed.
#[derive(Debug)]
pub(super) enum UndoTail {
    /// A failed undo restored members into an EMPTY catalog and presented the restored entry.
    FailedPartialPresented { folder_gen: i64, result: UndoResult },
    /// A Recycle undone in its own folder into an empty catalog.
    RecyclePresented { folder_gen: i64, result: UndoResult },
    /// A Move undone in its own folder.
    MovePresented { folder_gen: i64, result: UndoResult },
}

fn undone(result: UndoResult) -> FileActionStep {
    FileActionStep::Done(FileActionDone::Undone(Some(result)))
}

/// Rust-only: whether the message of an undo result reports a failure (also a partial one). "Nothing to undo" has no source and
/// "busy" is a rejection: both are information.
pub fn undo_is_failure(result: &UndoResult) -> bool {
    !result.rejected && !result.source.is_empty() && result.error_message.as_deref().is_some_and(|m| !m.is_empty())
}

impl FileActionController {
    /// C# `UndoLastAsync(currentFolder)`. `None` undo service -> `Done(Undone(None))`. Otherwise `folder_gen =
    /// clock.current_folder()`, submit `undo_service.lock().undo_last()` on `WorkerLane::FileAction`, return `Pending`
    /// (a poisoned lock is recovered with `PoisonError::into_inner`).
    pub fn undo_last(&mut self, cx: &mut FileActionCx<'_>, current_folder: Option<&str>) -> FileActionStep {
        let scope = current_folder.map(|folder| ViewScope::Folder(folder.to_owned()));
        self.undo_last_in(cx, scope)
    }

    /// [`Self::undo_last`] for what the window shows: a folder or a list from several folders.
    pub fn undo_last_in(&mut self, _cx: &mut FileActionCx<'_>, scope: Option<ViewScope>) -> FileActionStep {
        let Some(undo) = self.deps.undo_service.clone() else {
            return FileActionStep::Done(FileActionDone::Undone(None));
        };
        let rename_identity = {
            let guard = undo.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let current = guard.last_undo_action_identity();
            let is_rename = self
                .last_rename_undo_action
                .as_ref()
                .zip(current.as_ref())
                .is_some_and(|(a, b)| a == b);
            if is_rename && !guard.is_busy() {
                self.deps.clock.stop_for_action();
                if let Some(preload) = &self.deps.preload_controller {
                    preload.cancel();
                }
                current
            } else {
                None
            }
        };
        let is_rename = rename_identity.is_some();
        let folder_gen = self.deps.clock.current_folder();
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.undo_in_flight = Some(InFlightUndo {
            ticket,
            folder_gen,
            scope,
            rename_identity,
        });
        // Rust-only (L7): the names a rename undo goes back from are known here only.
        let follower = self.collection_follower();
        let renamed_to = (follower.is_some() && is_rename).then(|| self.renamed_to.clone());
        let job = Box::new(move || {
            let run = catch_unwind(AssertUnwindSafe(|| {
                let mut guard = undo.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
                guard.undo_last()
            }));
            let outcome = match run {
                Ok(result) => UndoOutcome::Result(result),
                Err(payload) => UndoOutcome::Panicked(describe_panic(payload.as_ref())),
            };
            if let Some(follower) = &follower
                && let UndoOutcome::Result(result) = &outcome
                // The undo of a Copy removes the copy; its source never left.
                && result.operation != Some(FileOperationType::Copy)
            {
                follower.follow(&restored_from(&with_unverified(result), renamed_to.as_ref()));
            }
            FileActionEvent::Undone { ticket, outcome }
        });
        self.deps.worker.submit(WorkerLane::FileAction, job);
        FileActionStep::Pending
    }

    /// One `Undone` event: failed undo (partial restore into the catalog, status
    /// `error_message` or `StatusNothingToUndo`), stale folder (return the result untouched), restores outside the folder
    /// (`take_move_position`; session path + `on_catalog_changed(None)` only when the SOURCE is in the folder), Recycle undone in
    /// place (`insert_restored_move`, present only when the catalog was empty, else `preload.preload_around`), Move undone in
    /// place (`insert_restored_move`, present the restored entry); finally `error_message` as status and
    /// `sink.notify_navigation_state_changed()`. A cancelled undo ends `Done(Canceled)` without touching anything.
    pub(super) fn on_undone(&mut self, cx: &mut FileActionCx<'_>, ticket: u64, outcome: UndoOutcome) -> FileActionStep {
        if !self.undo_in_flight.as_ref().is_some_and(|f| f.ticket == ticket) {
            return FileActionStep::Pending; // INV-9: a result of an older operation
        }
        let Some(flight) = self.undo_in_flight.take() else {
            return FileActionStep::Pending;
        };
        let panicked = matches!(outcome, UndoOutcome::Panicked(_));
        let result = match outcome {
            UndoOutcome::Result(result) => result,
            UndoOutcome::Canceled => return FileActionStep::Done(FileActionDone::Canceled),
            UndoOutcome::Panicked(text) => {
                self.deps.log.error(&format!("Undo threw: {text}"), None);
                UndoResult::new(false, None, "", None, Some(text))
            }
        };
        // the files are back but the journal line of the undo is missing. Before every early return.
        if let Some(journal_error) = result.journal_error.as_deref() {
            self.deps.log.error(
                &format!(
                    "Undo of {} succeeded but its journal entry could not be saved: {journal_error}",
                    get_file_name(&result.source)
                ),
                None,
            );
            cx.sink.note_journal_not_saved();
        }
        let folder_gen = flight.folder_gen;
        let scope = flight.scope.as_ref();
        let holds = |result: &UndoResult, path: &str| scope.is_some_and(|scope| scope.holds(result, path));
        // A panicked undo has no source, so it needs its own flag.
        let failed = panicked || undo_is_failure(&result);

        let rename_undo = flight.rename_identity.is_some();
        if rename_undo && !self.deps.clock.is_folder_current(folder_gen) {
            return undone(result);
        }
        let in_folder = !result.source.is_empty() && holds(&result, &result.source);
        // C# TryHandleRenameUndoAsync returns false for a successful restore outside this folder;
        // continue through the generic path below so its move-position/session handling still runs.
        if rename_undo && (in_folder || !result.succeeded) {
            let renames = restored_from(&result, Some(&self.renamed_to));
            let _ = self.apply_rename_undo(cx, &renames, in_folder);
            if self.present == PresentState::Running {
                self.parked = Some(ParkedTail::Rename(super::actions::RenameTail {
                    folder_gen,
                    late_result: None,
                    status_failed: failed,
                    done: Some(FileActionDone::Undone(Some(result.clone()))),
                    result: crate::coordinators::rename::FileRenameResult {
                        status: if result.succeeded {
                            crate::coordinators::rename::FileRenameStatus::Renamed
                        } else {
                            crate::coordinators::rename::FileRenameStatus::Failed
                        },
                        new_path: Some(result.source.clone()),
                        problem: pr_core::file_actions::rename::RenameNameProblem::None,
                        invalid_character: None,
                        error: result.error_message.clone(),
                    },
                    status_text: Some(if !result.succeeded {
                        result
                            .error_message
                            .clone()
                            .unwrap_or_else(|| self.deps.texts.get(keys::STATUS_NOTHING_TO_UNDO))
                    } else if let Some(message) = result.error_message.clone().filter(|m| !m.is_empty()) {
                        message
                    } else {
                        self.deps.texts.format(
                            "status.renameUndone",
                            &[pr_l10n::template::LocArg::new(
                                "fileName",
                                get_file_name(&result.source).to_owned(),
                            )],
                        )
                    }),
                }));
                return FileActionStep::Pending;
            }
            let text = if !result.succeeded {
                result
                    .error_message
                    .clone()
                    .unwrap_or_else(|| self.deps.texts.get(keys::STATUS_NOTHING_TO_UNDO))
            } else if let Some(message) = result.error_message.clone().filter(|m| !m.is_empty()) {
                message
            } else {
                self.deps.texts.format(
                    "status.renameUndone",
                    &[pr_l10n::template::LocArg::new(
                        "fileName",
                        get_file_name(&result.source).to_owned(),
                    )],
                )
            };
            super::actions::show_status(cx, &text, failed);
            cx.sink.notify_navigation_state_changed();
            return undone(result);
        }

        if !result.succeeded {
            // A capture undo that failed half way still put some members back: show them now instead of at the next reload.
            if self.deps.clock.is_folder_current(folder_gen)
                && let Some(partial) = result.restored_paths.as_ref().filter(|p| !p.is_empty())
                && !result.source.is_empty()
                && holds(&result, &result.source)
            {
                let in_folder: Vec<String> = partial.iter().filter(|p| holds(&result, p)).cloned().collect();
                if !in_folder.is_empty() {
                    // Move and Recycle both go back to their remembered review position. When the catalog was empty nothing is
                    // on screen: present the restored entry, otherwise keep showing the current photo.
                    Self::drop_left_places(cx, scope, &result);
                    let was_empty = cx.catalog.count() == 0;
                    self.insert_restored_move(cx, scope, &result.source, Some(&in_folder), true);
                    cx.sink.on_catalog_changed(None);
                    if was_empty && cx.catalog.count() > 0 {
                        cx.sink.present(max(cx.catalog.current_index(), 0));
                        self.present = PresentState::Running;
                        self.parked = Some(ParkedTail::Undo(UndoTail::FailedPartialPresented {
                            folder_gen,
                            result,
                        }));
                        return FileActionStep::Pending;
                    }
                    Self::failed_partial_session(cx, &result);
                }
            }
            return self.failed_status(cx, folder_gen, result, failed);
        }

        if !self.deps.clock.is_folder_current(folder_gen) {
            return undone(result);
        }

        // a Move/Recycle made in another folder is restored there, not into this folder's catalog; the caller opens that
        // folder at the restored file (see `restores_outside_folder`).
        if Self::restores_outside_view(Some(&result), scope) {
            // The caller reloads the folder, which rebuilds the catalog from disk and presents the restored photo once.
            self.take_move_position(&result.source);
            if holds(&result, &result.source) {
                cx.sink.on_catalog_changed(None);
                cx.sink.update_session_path(&result.source);
            }
        } else if result.operation == Some(FileOperationType::Recycle)
            && !result.source.is_empty()
            && holds(&result, &result.source)
        {
            // A Recycle undone in the folder it was made in: the photo goes back to its remembered review position without
            // reloading, and the photo on screen stays the one the user is reviewing. Only an empty catalog presents.
            let restored = Self::in_view_paths(&result, scope);
            let was_empty = cx.catalog.count() == 0;
            self.insert_restored_move(cx, scope, &result.source, restored.as_deref(), false);
            cx.sink.on_catalog_changed(None);
            if was_empty && cx.catalog.count() > 0 {
                let reload = Self::reload_path_after_undo(&result).unwrap_or_else(|| result.source.clone());
                let restored_index = cx.catalog.index_of(&reload);
                cx.sink.present(if restored_index >= 0 {
                    restored_index
                } else {
                    max(cx.catalog.current_index(), 0)
                });
                self.present = PresentState::Running;
                self.parked = Some(ParkedTail::Undo(UndoTail::RecyclePresented { folder_gen, result }));
                return FileActionStep::Pending;
            }
            // The neighbour window shifted by one: warm the restored photo (fire and forget, the handle is dropped).
            if let Some(preload) = &self.deps.preload_controller {
                preload.catalog_changed(cx.catalog);
                drop(preload.preload_around(max(cx.catalog.current_index(), 0)));
            }
            let session = cx
                .catalog
                .current()
                .map_or_else(|| result.source.clone(), |e| e.path().to_string());
            cx.sink.update_session_path(&session);
        } else if result.operation == Some(FileOperationType::Move)
            && !result.source.is_empty()
            && holds(&result, &result.source)
        {
            let restored = Self::in_view_paths(&result, scope);
            Self::drop_left_places(cx, scope, &result);
            self.insert_restored_move(cx, scope, &result.source, restored.as_deref(), false);
            cx.sink.on_catalog_changed(None);
            let index = cx.catalog.index_of(&result.source);
            if index >= 0 {
                cx.sink.present(index);
                self.present = PresentState::Running;
                self.parked = Some(ParkedTail::Undo(UndoTail::MovePresented { folder_gen, result }));
                return FileActionStep::Pending;
            }
            cx.sink.update_session_path(&result.source);
        }

        Self::finish_undo(cx, result)
    }

    /// Rust-only (R5a): where the files the running undo put back were, mapped to where they are now, whether or not
    /// this window still shows their folder.
    pub(crate) fn undone_paths(&self, result: &UndoResult) -> PathKeyMap {
        let rename = self
            .undo_in_flight
            .as_ref()
            .is_some_and(|flight| flight.rename_identity.is_some());
        restored_from(result, rename.then_some(&self.renamed_to))
    }

    /// The restored paths of a capture undo that belong to the view (`None` when the result lists none).
    fn in_view_paths(result: &UndoResult, scope: Option<&ViewScope>) -> Option<Vec<String>> {
        result.restored_paths.as_ref().filter(|p| !p.is_empty()).map(|paths| {
            paths
                .iter()
                .filter(|p| scope.is_some_and(|scope| scope.holds(result, p)))
                .cloned()
                .collect()
        })
    }

    /// Rust-only: [`Self::restores_outside_folder`] for what the window shows. A list holds a photo of any folder.
    pub fn restores_outside_view(result: Option<&UndoResult>, scope: Option<&ViewScope>) -> bool {
        let Some(result) = result else {
            return false;
        };
        match scope {
            Some(ViewScope::Folder(folder)) => Self::restores_outside_folder(Some(result), Some(folder)),
            Some(scope @ ViewScope::List(_)) => {
                Self::restores_outside_folder(Some(result), None) && !scope.holds(result, &result.source)
            }
            None => Self::restores_outside_folder(Some(result), None),
        }
    }

    /// Rust-only: a list read again after a Move shows the photo at the destination. The Undo took the file from
    /// there, so that entry goes before the photo is listed at its old path. A folder never lists both.
    fn drop_left_places(cx: &mut FileActionCx<'_>, scope: Option<&ViewScope>, result: &UndoResult) {
        if !matches!(scope, Some(ViewScope::List(_))) {
            return;
        }
        for (left, restored) in restored_from(result, None).iter() {
            if eq_ignore_case(left, restored) {
                continue;
            }
            // Also an entry a filter hides.
            let listed = (cx.catalog.count(), cx.catalog.hidden_count());
            cx.catalog.remove(left);
            if (cx.catalog.count(), cx.catalog.hidden_count()) != listed {
                cx.sink.on_catalog_changed(Some(left));
            }
        }
    }

    /// `UpdateSessionPath(current ?? source)` + `NotifyNavigationStateChanged` of the failed-undo branch.
    fn failed_partial_session(cx: &mut FileActionCx<'_>, result: &UndoResult) {
        let session = cx
            .catalog
            .current()
            .map_or_else(|| result.source.clone(), |e| e.path().to_string());
        cx.sink.update_session_path(&session);
        cx.sink.notify_navigation_state_changed();
    }

    /// The end of the failed-undo branch: a status about the old folder must not overwrite the new folder's line.
    fn failed_status(
        &mut self,
        cx: &mut FileActionCx<'_>,
        folder_gen: i64,
        result: UndoResult,
        failed: bool,
    ) -> FileActionStep {
        if self.deps.clock.is_folder_current(folder_gen) {
            let text = match result.error_message.as_deref() {
                Some(message) => message.to_string(),
                None => self.deps.texts.get(keys::STATUS_NOTHING_TO_UNDO),
            };
            super::actions::show_status(cx, &text, failed);
        }
        undone(result)
    }

    /// The common end of a succeeded undo: a capture restored only in part succeeds with a note, then the navigation refresh.
    fn finish_undo(cx: &mut FileActionCx<'_>, result: UndoResult) -> FileActionStep {
        if let Some(message) = result.error_message.as_deref().filter(|m| !m.is_empty()) {
            super::actions::show_status(cx, message, undo_is_failure(&result));
        }
        cx.sink.notify_navigation_state_changed();
        undone(result)
    }

    /// Resumes a parked undo continuation.
    pub(super) fn run_undo_tail(&mut self, cx: &mut FileActionCx<'_>, tail: UndoTail) -> FileActionStep {
        match tail {
            UndoTail::FailedPartialPresented { folder_gen, result } => {
                if !self.deps.clock.is_folder_current(folder_gen) {
                    return undone(result);
                }
                Self::failed_partial_session(cx, &result);
                // A panicked undo restores nothing, so it is never parked here.
                let failed = undo_is_failure(&result);
                self.failed_status(cx, folder_gen, result, failed)
            }
            UndoTail::RecyclePresented { folder_gen, result } => {
                // The present awaited: the folder may have changed meanwhile.
                if !self.deps.clock.is_folder_current(folder_gen) {
                    return undone(result);
                }
                let session = cx
                    .catalog
                    .current()
                    .map_or_else(|| result.source.clone(), |e| e.path().to_string());
                cx.sink.update_session_path(&session);
                Self::finish_undo(cx, result)
            }
            UndoTail::MovePresented { folder_gen, result } => {
                if !self.deps.clock.is_folder_current(folder_gen) {
                    return undone(result);
                }
                cx.sink.update_session_path(&result.source);
                Self::finish_undo(cx, result)
            }
        }
    }

    /// C# `RememberMovePosition(source, previousPath, group)`: clears the map when it holds `MAX_REMEMBERED_MOVE_POSITIONS`
    /// entries, then stores the position under `ignore_case_key(source)` and, for a capture, under EVERY member path.
    pub(super) fn remember_move_position(
        &mut self,
        source: &str,
        previous_path: Option<&str>,
        group: Option<&CaptureGroup>,
    ) {
        if self.move_positions.len() >= MAX_REMEMBERED_MOVE_POSITIONS {
            self.move_positions.clear();
        }
        let position = MovePosition {
            previous_path: previous_path.map(str::to_string),
            group: group.cloned(),
        };
        self.move_positions.insert(ignore_case_key(source), position.clone());
        if let Some(group) = group {
            for path in group.paths() {
                self.move_positions.insert(ignore_case_key(path), position.clone());
            }
        }
    }

    /// C# `InsertRestoredMove(source, restoredPaths, keepPosition)`: index 0 when the remembered predecessor is `None`;
    /// the index after the predecessor when it is still listed; else `sorted_insert_index(source)` (a list from several
    /// folders always takes `list_sorted_index`). `restored_paths` non-empty ->
    /// `catalog.restore_members(paths, index, position.group, settings.raw_support_enabled)`, else
    /// `catalog.restore(source, index)`. `keep_position` peeks instead of taking the remembered position (a partly failed
    /// undo is retried).
    pub(super) fn insert_restored_move(
        &mut self,
        cx: &mut FileActionCx<'_>,
        scope: Option<&ViewScope>,
        source: &str,
        restored_paths: Option<&[String]>,
        keep_position: bool,
    ) {
        let position = if keep_position {
            self.peek_move_position(source)
        } else {
            self.take_move_position(source)
        };
        // Rust-only: a list may have been sorted anew since the photo left it, so its place comes from the whole order.
        let index = match &position {
            _ if matches!(scope, Some(ViewScope::List(_))) => self.list_sorted_index(cx, source),
            Some(p) if p.previous_path.is_none() => 0,
            Some(MovePosition {
                previous_path: Some(previous),
                ..
            }) if cx.catalog.index_of(previous) >= 0 => cx.catalog.index_of(previous) + 1,
            _ => self.sorted_insert_index(cx, source),
        };
        // Rust-only (R4a): a lone photo restored with its sidecars is one plain entry again, not a set of members.
        let grouped = position.as_ref().is_some_and(|p| p.group.is_some());
        let restored_paths = restored_paths.filter(|paths| {
            grouped
                || !(paths.iter().any(|path| is_companion_path(path))
                    && paths.iter().any(|path| eq_ignore_case(path, source))
                    && paths
                        .iter()
                        .all(|path| is_companion_path(path) || eq_ignore_case(path, source)))
        });
        if cx.catalog.tracks_base_order() {
            self.remember_base_place(cx, source, restored_paths, position.as_ref());
        }
        match restored_paths.filter(|p| !p.is_empty()) {
            Some(paths) => {
                let raw = (self.deps.get_settings)().raw_support_enabled;
                cx.catalog
                    .restore_members(paths, index, position.as_ref().and_then(|p| p.group.as_ref()), raw);
            }
            None => {
                cx.catalog.restore(source, index);
            }
        }
    }

    /// Rust-only: where `path` sits in a list ordered as a list is read: by the sort mode, ties in full-path order.
    /// A view that was applied keeps its own order and ignores this index.
    fn list_sorted_index(&self, cx: &FileActionCx<'_>, path: &str) -> i32 {
        let Ok(mut restored) = CatalogEntry::new(path) else {
            return 0;
        };
        if let Some(stat) = self
            .deps
            .file_system
            .as_ref()
            .and_then(|file_system| file_system.get_file_stat(Path::new(path)))
        {
            restored.length = Some(i64::try_from(stat.length).unwrap_or(i64::MAX));
        }
        let mut entries = cx.catalog.entries_snapshot();
        entries.push(restored);
        entries.sort_by(|a, b| cmp_ignore_case(a.path(), b.path()).then_with(|| a.path().cmp(b.path())));
        let mode = match (self.deps.get_settings)().image_sort_mode_or_default() {
            ImageSortMode::Default => ImageSortMode::Name,
            mode => mode,
        };
        let index = sort_entries(&entries, mode, None)
            .iter()
            .position(|entry| entry.path() == path)
            .unwrap_or(0);
        i32::try_from(index).unwrap_or(i32::MAX)
    }

    /// Rust-only (a view was applied, docs/LIGHTROOM-PLAN.md L2): the catalog puts a restored photo at its place in the
    /// unfiltered order. A photo removed before the view has none yet: after the remembered predecessor (the front
    /// when it was first), else by natural name.
    fn remember_base_place(
        &self,
        cx: &mut FileActionCx<'_>,
        source: &str,
        restored_paths: Option<&[String]>,
        position: Option<&MovePosition>,
    ) {
        let after = match position.map(|p| p.previous_path.as_deref()) {
            Some(None) => None,
            Some(Some(previous)) if cx.catalog.in_base_order(previous) => Some(previous.to_owned()),
            _ => {
                let wanted = get_file_name(source);
                cx.catalog
                    .base_paths()
                    .iter()
                    .take_while(|p| {
                        self.deps.natural_comparer.compare(Some(get_file_name(p)), Some(wanted)) == Ordering::Less
                    })
                    .last()
                    .cloned()
            }
        };
        let own = [source.to_owned()];
        let paths = restored_paths.filter(|p| !p.is_empty()).unwrap_or(&own);
        cx.catalog.remember_base_position(paths, after.as_deref());
    }

    /// C# `PeekMovePosition`.
    pub(super) fn peek_move_position(&self, source: &str) -> Option<MovePosition> {
        self.move_positions.get(&ignore_case_key(source)).cloned()
    }

    /// C# `TakeMovePosition`: removes the entry and, for a capture, the entries of every member path.
    pub(super) fn take_move_position(&mut self, source: &str) -> Option<MovePosition> {
        let position = self.move_positions.remove(&ignore_case_key(source))?;
        if let Some(group) = &position.group {
            for path in group.paths() {
                self.move_positions.remove(&ignore_case_key(path));
            }
        }
        Some(position)
    }

    /// C# `SortedInsertIndex(path)`: the first catalog index whose file name is NOT less than the file name of `path`
    /// under `natural_comparer.compare(Some(a), Some(b))` (file names via `get_file_name`).
    pub(super) fn sorted_insert_index(&self, cx: &FileActionCx<'_>, path: &str) -> i32 {
        let wanted = get_file_name(path);
        let mut index = 0;
        while index < cx.catalog.count()
            && self
                .deps
                .natural_comparer
                .compare(Some(get_file_name(cx.catalog.path_at(index))), Some(wanted))
                == Ordering::Less
        {
            index += 1;
        }
        i32::try_from(index).unwrap_or(i32::MAX)
    }
}

/// Rust-only (L7): `result` with the files that are back although their check failed counted as restored, for what
/// records where files are. The catalog keeps the C# handling of the failed undo.
pub(crate) fn with_unverified(result: &UndoResult) -> UndoResult {
    let mut moved = result.clone();
    if moved.returned_unverified.is_empty() {
        return moved;
    }
    if moved.restored_paths.is_none() && moved.returned_unverified == [moved.source.as_str()] {
        // A single file (also the undo of a rename): `destination -> source`.
        moved.succeeded = true;
    } else {
        moved
            .restored_paths
            .get_or_insert_with(Vec::new)
            .append(&mut moved.returned_unverified);
    }
    moved
}

/// `old path -> restored path` of an undo. `renamed_to` is given for a rename: its files are looked up in the remembered
/// new names; a Move keeps the file names, so its files were in the folder of `destination`.
pub(crate) fn restored_from(result: &UndoResult, renamed_to: Option<&PathKeyMap>) -> PathKeyMap {
    let mut paths = PathKeyMap::new();
    let destination = result.destination.as_deref().filter(|path| !path.is_empty());
    match result.restored_paths.as_ref().filter(|restored| !restored.is_empty()) {
        Some(restored) => {
            let folder = destination.and_then(get_directory_name);
            for path in restored {
                let was = match renamed_to {
                    Some(renamed_to) => renamed_to.get(path).cloned(),
                    None => folder.as_deref().map(|folder| {
                        Path::new(folder)
                            .join(get_file_name(path))
                            .to_string_lossy()
                            .into_owned()
                    }),
                };
                if let Some(was) = was {
                    paths.insert(was, path.clone());
                }
            }
        }
        None => {
            if let Some(destination) = destination.filter(|_| result.succeeded && !result.source.is_empty()) {
                paths.insert(destination.to_owned(), result.source.clone());
            }
        }
    }
    paths
}
