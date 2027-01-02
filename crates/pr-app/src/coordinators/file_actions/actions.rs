//! Port of `PhotoReview.App.Shared/Coordinators/FileActionController.cs` (`RunActionAsync`, the action profiles, the second half of
//! `ExecuteFileActionCoreAsync`, `ReportLateCompletion`) plus the rename slice.
//!
//! The C# core is one `async` method with six `await` points; here it is cut at those points: `execute_core` runs up to the executor
//! call (the next photo is requested BEFORE the I/O), the worker runs it, `handle_event` handles the result, and the `await presentTask`
//! points become a parked continuation (`ParkedTail`) that `on_present_finished` resumes.
use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};

use pr_core::catalog::types::CaptureGroup;
use pr_core::file_actions::companion_texts;
use pr_core::file_actions::rename::{CaptureGroupRenamePlan, PathKeyMap, RenameNamePolicy, RenameRequest};
use pr_core::file_actions::types::{
    CaptureGroupActionRequest, CaptureGroupActionResult, CompanionReport, FileActionRequest, FileActionResult,
};
use pr_core::model::FileOperationType;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::{get_directory_name, get_file_name};
use pr_core::text::eq_ignore_case;
use pr_l10n::keys;
use pr_l10n::template::LocArg;

use super::move_copy::MoveCopyTail;
use super::recycle::{
    CorePrep, ExecOutcome, FileActionController, FileActionCx, FileActionDone, FileActionEvent, FileActionStep,
    PreparedAction, PresentState,
};
use super::undo::UndoTail;
use crate::coordinators::folder_load::state::WorkerLane;
use crate::coordinators::rename::{FileRenameResult, FileRenameStatus};
use crate::localization::cull_texts;
use crate::menus::builder::display_key_name;

/// What the core remembers between the executor call and its result (the C# locals that live across `await`).
#[derive(Debug)]
pub(super) struct InFlightAction {
    pub ticket: u64,
    pub action_name: String,
    pub operation: FileOperationType,
    pub source: String,
    /// C# `sourceIndex` (catalog index of `source` before the removal; -1 when it was not listed).
    pub source_index: i32,
    /// C# `previousPath`: the review-order neighbour before the source (Move/Recycle only).
    pub previous_path: Option<String>,
    pub group: Option<CaptureGroup>,
    /// C# `folderGen`, read AFTER `stop_for_action` (so the stale-folder guard compares with the folder the action ran in).
    pub folder_gen: i64,
    /// Move or Recycle (the entry leaves the catalog).
    pub is_remove: bool,
    pub after: AfterCore,
}

/// What runs when the core finishes (the C# caller of `ExecuteFileActionCoreAsync`).
#[derive(Debug)]
pub(super) enum AfterCore {
    /// `RunActionAsync` / `RecycleAsync`: the bool is the entry point result.
    Nothing,
    /// `MoveOrCopyToFolderAsync`: remember the folder, wait for the present, write the final status.
    MoveCopyTo(MoveCopyTail),
}

/// The recycle-failure error dialog a failure tail shows: `(source, reason)` of `report_recycle_failure`.
type RecycleFailure = Option<(String, Option<String>)>;

/// A continuation of the core that C# runs after `await presentTask`. Each variant is one `await` site of the C# core; every
/// one carries the `folder_gen` the action ran in (nothing is written into a folder opened since).
#[derive(Debug)]
pub(super) enum CoreTail {
    /// A partner file vanished; status `StatusGroupPartnerMissing(..)` (prefixed by `AllImagesProcessed + " "`
    /// when a remove left the catalog empty, decided AFTER the present), only while the folder is still current. Result `Finished{true}`.
    PartnerMissing {
        folder_gen: i64,
        file_name: String,
        missing: String,
        is_remove: bool,
        /// the journal line was not written; `StatusActionJournalNotSaved` is appended after a space.
        journal_not_saved: bool,
        /// Move-to / Copy-to: what runs after this tail ended the core (C# code after `ExecuteFileActionCoreAsync` returned true).
        then: Option<MoveCopyTail>,
        /// Rust-only (R4a): the sidecar note, appended after the warning.
        sidecars: Option<String>,
    },
    /// Rust-only (R4a): a success that left sidecars behind: the note (and the journal notice) after the presenter, only
    /// while the folder is still current. Result `Finished{true}`.
    SidecarNotice {
        folder_gen: i64,
        notice: String,
        journal_not_saved: bool,
        then: Option<MoveCopyTail>,
    },
    /// C# `else if (journalNotSaved)` branch: nothing else wrote a status for this success except the
    /// presenter, so after it finished and only while the folder is still current the status is `StatusActionJournalNotSaved`.
    /// Result `Finished{true}`.
    JournalNotice {
        folder_gen: i64,
        then: Option<MoveCopyTail>,
    },
    /// Move failed verification after the source was removed: if still current, `update_session_path`
    /// then status `StatusMoveUnverified(fileName)`. Result `Finished{false}`.
    UnverifiedMove {
        folder_gen: i64,
        source: String,
        /// Rust-only (R4a): replaces `StatusMoveUnverified` when the move had sidecars and could not be rolled back.
        status: Option<String>,
    },
    /// Failure after a (maybe faulted) present: if still current, status `ActionFailed(name, failure)` and,
    /// for a Recycle that completed no member, the `DialogRecycleFailed*` error dialog. Result `Finished{false}`.
    Failure {
        folder_gen: i64,
        status: String,
        recycle_failure: RecycleFailure,
    },
    /// The action succeeded but its bookkeeping threw: if still current, status `ActionCompleted(name)`.
    /// Result `Finished{true}` while current, else `Finished{false}`.
    CompletedAfterBookkeepingFailure { folder_gen: i64, status: String },
    /// The executor threw (the entry was restored): if still current, status `ActionFailed(name, text)`.
    ExecutorThrew {
        folder_gen: i64,
        status: String,
        recycle_failure: RecycleFailure,
    },
    /// `MoveOrCopyToFolderAsync`, run when the core returned true and a present is outstanding.
    MoveCopyFinal(MoveCopyTail),
}

/// The continuation parked while a present runs (at most one at a time: the caller's gate serializes operations).
#[derive(Debug)]
pub(super) enum ParkedTail {
    Core(CoreTail),
    /// Undo awaits the present at three places.
    Undo(UndoTail),
    /// Rename waits for a present before completing its result.
    Rename(RenameTail),
}

/// The text of a caught panic (the Rust image of `UserFacingError.Describe(ex)` for an unexpected exception).
pub(super) fn describe_panic(payload: &(dyn Any + Send)) -> String {
    if let Some(text) = payload.downcast_ref::<&str>() {
        (*text).to_string()
    } else if let Some(text) = payload.downcast_ref::<String>() {
        text.clone()
    } else {
        "unexpected error".to_string()
    }
}

fn done(succeeded: bool) -> FileActionStep {
    FileActionStep::Done(FileActionDone::Finished { succeeded })
}

/// How the success branch ended: synchronously (the core returned true) or with the step of a tail.
enum SuccessEnd {
    Sync,
    Step(FileActionStep),
}

/// The result of the executor in the shape the post-I/O code needs.
enum IoResult {
    Single(FileActionResult),
    Group(CaptureGroupActionResult),
}

impl IoResult {
    fn succeeded(&self) -> bool {
        match self {
            IoResult::Single(r) => r.succeeded,
            IoResult::Group(r) => r.succeeded,
        }
    }
}

/// Values retained between rename submission and its worker completion.
#[derive(Debug)]
pub(super) struct InFlightRename {
    pub ticket: u64,
    pub folder_gen: i64,
    pub source: String,
}

/// The rename result waiting for a requested present to finish.
#[derive(Debug)]
pub(super) struct RenameTail {
    pub folder_gen: i64,
    pub result: crate::coordinators::rename::FileRenameResult,
    pub late_result: Option<crate::coordinators::rename::FileRenameResult>,
    pub status_text: Option<String>,
    /// Rust-only: `status_text` reports a failure.
    pub status_failed: bool,
    pub done: Option<FileActionDone>,
}
impl FileActionController {
    /// C# `RenameAsync`: validate without touching generations, then stop UI work before the file-action worker starts.
    pub(in crate::coordinators) fn rename_action(
        &mut self,
        cx: &mut FileActionCx<'_>,
        compare_selected_path: Option<&str>,
        current_path: Option<&str>,
        typed_name: &str,
    ) -> FileActionStep {
        let nothing = || FileRenameResult {
            status: FileRenameStatus::NothingToRename,
            new_path: None,
            problem: pr_core::file_actions::rename::RenameNameProblem::None,
            invalid_character: None,
            error: None,
        };
        let Some(executor) = self.deps.file_actions.clone() else {
            return FileActionStep::Done(FileActionDone::Renamed(nothing()));
        };
        let source = compare_selected_path.or(current_path).filter(|p| !p.is_empty());
        let Some(source) = source else {
            return FileActionStep::Done(FileActionDone::Renamed(nothing()));
        };
        let Some(entry) = cx.catalog.find(source).cloned() else {
            return FileActionStep::Done(FileActionDone::Renamed(nothing()));
        };
        if executor.is_busy() {
            return FileActionStep::Done(FileActionDone::Renamed(FileRenameResult {
                status: FileRenameStatus::Busy,
                new_path: None,
                problem: pr_core::file_actions::rename::RenameNameProblem::None,
                invalid_character: None,
                error: None,
            }));
        }
        let group = entry.capture_group;
        let check = if let Some(group) = &group {
            CaptureGroupRenamePlan::build(group, Some(typed_name), false).check
        } else {
            RenameNamePolicy::check(Some(typed_name), source, false)
        };
        let file_name = get_file_name(source).to_owned();
        if !check.is_valid() {
            cx.sink.set_failure_status(&self.status_of(
                "core.fileAction.renameInvalidName",
                &[LocArg::new("name", typed_name.to_owned())],
            ));
            return FileActionStep::Done(FileActionDone::Renamed(FileRenameResult {
                status: FileRenameStatus::Invalid,
                new_path: None,
                problem: check.problem,
                invalid_character: check.invalid_character,
                error: None,
            }));
        }
        if check.is_unchanged {
            let unchanged = self.status_of("status.renameUnchanged", &[LocArg::new("fileName", file_name)]);
            cx.sink.set_status_text(&unchanged);
            return FileActionStep::Done(FileActionDone::Renamed(FileRenameResult {
                status: FileRenameStatus::NoChange,
                new_path: Some(source.to_owned()),
                problem: check.problem,
                invalid_character: None,
                error: None,
            }));
        }

        self.deps.clock.stop_for_action();
        if let Some(preload) = &self.deps.preload_controller {
            preload.cancel();
        }
        let ticket = self.next_ticket;
        self.next_ticket = self.next_ticket.wrapping_add(1);
        let folder_gen = self.deps.clock.current_folder();
        self.rename_in_flight = Some(InFlightRename {
            ticket,
            folder_gen,
            source: source.to_owned(),
        });
        let cancel = CancelToken::none();
        let source_owned = source.to_owned();
        let request = RenameRequest {
            source: source_owned,
            new_file_name: check.new_file_name,
        };
        let typed_stem = typed_name.to_owned();
        let follower = self.collection_follower();
        let job = Box::new(move || {
            let outcome = catch_unwind(AssertUnwindSafe(|| match &group {
                Some(group) => ExecOutcome::Group(executor.rename_group(group, &typed_stem, &cancel)),
                None => ExecOutcome::Single(executor.rename(&request, &cancel)),
            }))
            .unwrap_or_else(|payload| ExecOutcome::Panicked(describe_panic(payload.as_ref())));
            if let Some(follower) = &follower {
                follower.after(&outcome);
            }
            FileActionEvent::Renamed { ticket, outcome }
        });
        self.deps.worker.submit(WorkerLane::FileAction, job);
        FileActionStep::Pending
    }

    /// UI-thread half of C# `RenameAsync`, after the worker completed.
    pub(super) fn on_renamed(
        &mut self,
        cx: &mut FileActionCx<'_>,
        ticket: u64,
        outcome: ExecOutcome,
    ) -> FileActionStep {
        if !self
            .rename_in_flight
            .as_ref()
            .is_some_and(|flight| flight.ticket == ticket)
        {
            return FileActionStep::Pending;
        }
        let Some(flight) = self.rename_in_flight.take() else {
            return FileActionStep::Pending;
        };
        let source_name = get_file_name(&flight.source).to_owned();
        let (succeeded, error, mut renames, single, grouped) = match outcome {
            ExecOutcome::Single(result) => {
                let mut changed = PathKeyMap::new();
                let on_disk = if result.succeeded {
                    !result.no_change
                } else {
                    result.source_removed
                };
                if on_disk {
                    if let Some(destination) = result.destination_path.as_ref().filter(|path| !path.is_empty()) {
                        changed.insert(flight.source.clone(), destination.clone());
                    }
                }
                (result.succeeded, result.error.clone(), changed, Some(result), None)
            }
            ExecOutcome::Group(result) => {
                let mut changed = PathKeyMap::new();
                for member in &result.members {
                    if member.completed {
                        if let Some(destination) = member.member.destination.as_ref().filter(|path| !path.is_empty()) {
                            changed.insert(member.member.source.clone(), destination.clone());
                        }
                    }
                }
                (result.succeeded, result.error.clone(), changed, None, Some(result))
            }
            ExecOutcome::Canceled => {
                self.deps.log.error("Rename canceled", None);
                cx.sink.notify_navigation_state_changed();
                return FileActionStep::Done(FileActionDone::Canceled);
            }
            ExecOutcome::Panicked(error) => {
                self.deps.log.error(&format!("Rename threw: {}", flight.source), None);
                let text = self.status_of(
                    "status.renameFailed",
                    &[
                        LocArg::new("fileName", source_name),
                        LocArg::new("message", error.clone()),
                    ],
                );
                let mut kept = true;
                if self.deps.clock.is_folder_current(flight.folder_gen) {
                    kept = cx.sink.on_files_renamed(&PathKeyMap::new());
                }
                if self.deps.clock.is_folder_current(flight.folder_gen) && cx.catalog.count() > 0 {
                    if !kept {
                        cx.sink.present(cx.catalog.current_index().max(0));
                        self.present = PresentState::Running;
                        self.parked = Some(ParkedTail::Rename(RenameTail {
                            folder_gen: flight.folder_gen,
                            late_result: None,
                            result: FileRenameResult {
                                status: FileRenameStatus::Failed,
                                new_path: None,
                                problem: pr_core::file_actions::rename::RenameNameProblem::None,
                                invalid_character: None,
                                error: Some(error),
                            },
                            status_text: Some(text),
                            status_failed: true,
                            done: None,
                        }));
                        return FileActionStep::Pending;
                    }
                    if let Some(preload) = &self.deps.preload_controller {
                        drop(preload.preload_around(cx.catalog.current_index().max(0)));
                    }
                }
                if self.deps.clock.is_folder_current(flight.folder_gen) {
                    cx.sink.set_failure_status(&text);
                }
                cx.sink.notify_navigation_state_changed();
                return FileActionStep::Done(FileActionDone::Renamed(FileRenameResult {
                    status: FileRenameStatus::Failed,
                    new_path: None,
                    problem: pr_core::file_actions::rename::RenameNameProblem::None,
                    invalid_character: None,
                    error: Some(error),
                }));
            }
        };
        // C# has no notice for a rename: the files are renamed but the journal line is missing. Before the
        // folder check and the conflict branch, which can both leave without a status.
        let unsaved = single
            .as_ref()
            .filter(|r| r.succeeded && !r.journal_persisted)
            .map(|r| r.journal_error.as_deref())
            .or_else(|| {
                grouped
                    .as_ref()
                    .filter(|r| r.succeeded && !r.journal_persisted)
                    .map(|r| r.journal_error.as_deref())
            });
        if let Some(journal_error) = unsaved {
            self.deps.log.error(
                &format!(
                    "Rename of {source_name} succeeded but its journal entry could not be saved: {}",
                    journal_error.unwrap_or_default()
                ),
                None,
            );
            cx.sink.note_journal_not_saved();
        }
        // A failed rename keeps its Prepared line, which Recovery reconciles: logged only.
        let unsaved_failure = single
            .as_ref()
            .filter(|r| !r.succeeded)
            .and_then(|r| r.journal_error.as_deref())
            .or_else(|| {
                grouped
                    .as_ref()
                    .filter(|r| !r.succeeded)
                    .and_then(|r| r.journal_error.as_deref())
            });
        if let Some(journal_error) = unsaved_failure {
            self.deps.log.error(
                &format!("Rename of {source_name} failed and its journal entry could not be saved: {journal_error}"),
                None,
            );
        }
        // Rust-only (R4c): sidecars that did not take the new name, and a failed rename that left files half way.
        let sidecars = self.sidecar_notice(
            single
                .as_ref()
                .and_then(|r| r.companions.as_deref())
                .or_else(|| grouped.as_ref().and_then(|r| r.companions.as_deref())),
        );
        let incomplete = single.as_ref().is_some_and(|r| r.rollback_incomplete)
            || grouped.as_ref().is_some_and(|r| r.rollback_incomplete);
        if incomplete {
            self.deps.log.error(
                &format!(
                    "Rename of {} failed and left files out of place: {}",
                    flight.source,
                    error.as_deref().unwrap_or_default()
                ),
                None,
            );
        }
        if !self.deps.clock.is_folder_current(flight.folder_gen) {
            if incomplete && !succeeded {
                let text = self.status_of(
                    "status.renameFailed",
                    &[
                        LocArg::new("fileName", source_name.clone()),
                        LocArg::new("message", error.clone().unwrap_or_default()),
                    ],
                );
                cx.sink.show_late_failure_status(&text);
            }
            if succeeded && !renames.is_empty() {
                self.register_rename(single.as_ref(), grouped.as_ref(), &renames);
                let new_path = Some(
                    renames
                        .get(&flight.source)
                        .cloned()
                        .unwrap_or_else(|| flight.source.clone()),
                );
                let text = self.status_of(
                    "status.renamed",
                    &[
                        LocArg::new("oldName", source_name),
                        LocArg::new("newName", new_path.as_deref().map(get_file_name).unwrap_or_default()),
                    ],
                );
                cx.sink.show_late_action_status(&with_note(text, sidecars.as_deref()));
                cx.sink.notify_navigation_state_changed();
                return FileActionStep::Done(FileActionDone::Renamed(FileRenameResult {
                    status: FileRenameStatus::Renamed,
                    new_path,
                    problem: pr_core::file_actions::rename::RenameNameProblem::None,
                    invalid_character: None,
                    error,
                }));
            }
            cx.sink.notify_navigation_state_changed();
            return FileActionStep::Done(FileActionDone::Renamed(FileRenameResult {
                status: if succeeded {
                    FileRenameStatus::NoChange
                } else {
                    FileRenameStatus::Failed
                },
                new_path: None,
                problem: pr_core::file_actions::rename::RenameNameProblem::None,
                invalid_character: None,
                error,
            }));
        }

        let mut conflict = false;
        let new_shown_path = renames
            .get(&flight.source)
            .cloned()
            .unwrap_or_else(|| flight.source.clone());
        if !renames.is_empty() && !cx.catalog.rename_entries(&renames) {
            conflict = true;
            let error = std::io::Error::other(new_shown_path.clone());
            self.deps.log.error(
                &format!(
                    "Rename: the catalog already lists the new name of {}; dropping the old entry",
                    flight.source
                ),
                Some(&error),
            );
            cx.catalog.remove(&flight.source);
            cx.sink.on_catalog_changed(Some(&flight.source));
            renames = PathKeyMap::new();
        }
        if succeeded && !renames.is_empty() {
            self.register_rename(single.as_ref(), grouped.as_ref(), &renames);
        }
        let no_change = single
            .as_ref()
            .is_some_and(|result| result.succeeded && result.no_change)
            || (grouped.as_ref().is_some_and(|result| result.succeeded) && renames.is_empty() && !conflict);
        let status = if no_change {
            self.status_of("status.renameUnchanged", &[LocArg::new("fileName", source_name)])
        } else if succeeded {
            let renamed = self.status_of(
                "status.renamed",
                &[
                    LocArg::new("oldName", source_name),
                    LocArg::new("newName", get_file_name(&new_shown_path)),
                ],
            );
            with_note(renamed, sidecars.as_deref())
        } else {
            self.status_of(
                "status.renameFailed",
                &[
                    LocArg::new("fileName", source_name),
                    LocArg::new("message", error.clone().unwrap_or_default()),
                ],
            )
        };
        let failed = !no_change && !succeeded;
        let kept = cx.sink.on_files_renamed(&renames);
        if conflict {
            cx.sink
                .update_session_path(cx.catalog.current().map_or(&flight.source, |e| e.path()));
        }
        if cx.catalog.count() > 0 {
            if !kept || conflict {
                cx.sink.present(cx.catalog.current_index().max(0));
                self.present = PresentState::Running;
                self.parked = Some(ParkedTail::Rename(RenameTail {
                    folder_gen: flight.folder_gen,
                    status_text: Some(status),
                    status_failed: failed,
                    done: None,
                    late_result: Some(FileRenameResult {
                        status: if succeeded {
                            FileRenameStatus::Renamed
                        } else {
                            FileRenameStatus::Failed
                        },
                        new_path: Some(new_shown_path.clone()),
                        problem: pr_core::file_actions::rename::RenameNameProblem::None,
                        invalid_character: None,
                        error: error.clone(),
                    }),
                    result: FileRenameResult {
                        status: if no_change {
                            FileRenameStatus::NoChange
                        } else if succeeded {
                            FileRenameStatus::Renamed
                        } else {
                            FileRenameStatus::Failed
                        },
                        new_path: succeeded.then(|| new_shown_path.clone()),
                        problem: pr_core::file_actions::rename::RenameNameProblem::None,
                        invalid_character: None,
                        error,
                    },
                }));
                return FileActionStep::Pending;
            }
            if let Some(preload) = &self.deps.preload_controller {
                drop(preload.preload_around(cx.catalog.current_index().max(0)));
            }
        }
        if self.deps.clock.is_folder_current(flight.folder_gen) {
            show_status(cx, &status, failed);
        }
        cx.sink.notify_navigation_state_changed();
        let new_path = if !succeeded {
            None
        } else {
            Some(if no_change { flight.source } else { new_shown_path })
        };
        FileActionStep::Done(FileActionDone::Renamed(FileRenameResult {
            status: if no_change {
                FileRenameStatus::NoChange
            } else if succeeded {
                FileRenameStatus::Renamed
            } else {
                FileRenameStatus::Failed
            },
            new_path,
            problem: pr_core::file_actions::rename::RenameNameProblem::None,
            invalid_character: None,
            error,
        }))
    }

    fn register_rename(
        &mut self,
        single: Option<&FileActionResult>,
        grouped: Option<&CaptureGroupActionResult>,
        renames: &PathKeyMap,
    ) {
        if self.deps.undo_service.is_none() {
            return;
        }
        if let Some(single) = single {
            self.with_undo(|undo| undo.register(single));
        } else if let Some(grouped) = grouped {
            self.with_undo(|undo| undo.register_group(grouped));
        }
        self.last_rename_undo_action = self.with_undo(|undo| undo.last_undo_action_identity()).flatten();
        if self.renamed_to.len().saturating_add(renames.len()) > 512 {
            self.renamed_to = PathKeyMap::new();
        }
        for (old, new) in renames.iter() {
            self.renamed_to.insert(old.clone(), new.clone());
        }
    }

    /// Complete the status/navigation tail after a rename-triggered present.
    pub(super) fn finish_rename_tail(&mut self, cx: &mut FileActionCx<'_>, tail: RenameTail) -> FileActionStep {
        let current = self.deps.clock.is_folder_current(tail.folder_gen);
        if current {
            if let Some(status) = tail.status_text.as_deref() {
                show_status(cx, status, tail.status_failed);
            }
        }
        // RenameAsync's finally always notifies. TryHandleRenameUndoAsync returns before
        // notification when its awaited present became stale.
        if current || tail.done.is_none() {
            cx.sink.notify_navigation_state_changed();
        }
        let result = if current {
            tail.result
        } else {
            tail.late_result.unwrap_or(tail.result)
        };
        FileActionStep::Done(tail.done.unwrap_or(FileActionDone::Renamed(result)))
    }

    /// C# TryHandleRenameUndoAsync: forget remembered names only after this listing re-keyed.
    /// Partial failed undo results can restore members too; overall success is not the criterion.
    pub(super) fn apply_rename_undo(
        &mut self,
        cx: &mut FileActionCx<'_>,
        renames: &PathKeyMap,
        in_folder: bool,
    ) -> FileActionStep {
        let mut actual = renames.clone();
        if !actual.is_empty() && in_folder {
            if cx.catalog.rename_entries(&actual) {
                let mut retained = PathKeyMap::new();
                for (old, new) in self.renamed_to.iter() {
                    if !actual.iter().any(|(_, restored)| eq_ignore_case(old, restored)) {
                        retained.insert(old.clone(), new.clone());
                    }
                }
                self.renamed_to = retained;
            } else {
                actual = PathKeyMap::new();
            }
        }
        let kept = cx.sink.on_files_renamed(&actual);
        if cx.catalog.count() > 0 {
            if !kept {
                cx.sink.present(cx.catalog.current_index().max(0));
                self.present = PresentState::Running;
            } else if let Some(preload) = &self.deps.preload_controller {
                drop(preload.preload_around(cx.catalog.current_index().max(0)));
            }
        }
        FileActionStep::Done(FileActionDone::Finished { succeeded: true })
    }

    fn status_of(&self, key: &str, args: &[LocArg]) -> String {
        self.deps.texts.format(key, args)
    }

    /// `StatusActionFailed(actionName, message)`.
    fn action_failed_status(&self, action_name: &str, message: Option<&str>) -> String {
        self.status_of(
            keys::STATUS_ACTION_FAILED,
            &[
                LocArg::new("actionName", action_name.to_string()),
                LocArg::new("message", message.unwrap_or_default().to_string()),
            ],
        )
    }

    /// Rust-only (R4a): what to tell the user about sidecars that did not travel; `None` when all did or there were none.
    fn sidecar_notice(&self, report: Option<&CompanionReport>) -> Option<String> {
        companion_texts::report_notice(self.deps.texts.localizer().code(), report?)
    }

    /// `status` followed by a space and `StatusActionJournalNotSaved` when the journal line was not written.
    fn with_journal_notice(&self, status: String, journal_not_saved: bool) -> String {
        if journal_not_saved {
            format!(
                "{status} {}",
                self.deps.texts.get(keys::STATUS_ACTION_JOURNAL_NOT_SAVED)
            )
        } else {
            status
        }
    }

    /// Runs `f` on the undo service when there is one (a poisoned lock is recovered). Never call the sink inside `f`.
    pub(super) fn with_undo<R>(&self, f: impl FnOnce(&mut pr_core::file_actions::undo::UndoService) -> R) -> Option<R> {
        let undo = self.deps.undo_service.as_ref()?;
        let mut guard = undo.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        Some(f(&mut guard))
    }

    /// C# `RunActionAsync(index, compareSelectedPath, currentPath)`. Returns `Done(Finished{false})` (C# `return`) when:
    /// the catalog is empty; `index` is outside the settings' action list; a Recycle that `refuse_recycle_without_bin`; the
    /// generic confirmation (`action.confirm`, a dialog service, no permanent and no group prompt coming) is declined or the
    /// state changed during it; the source is empty; a Move/Copy has a blank destination (status `StatusActionNoDestination(name)`).
    /// Otherwise the core runs (`Recycle` ignores the destination).
    ///
    /// The C# `Enum.IsDefined(action.Operation)` arm (status `StatusActionInvalidOperation`) does not exist here:
    /// `FileOperationType` is a closed Rust enum and the settings loader maps an unknown value to Move.
    pub fn run_action(
        &mut self,
        cx: &mut FileActionCx<'_>,
        index: i32,
        compare_selected_path: Option<&str>,
        current_path: Option<&str>,
    ) -> FileActionStep {
        if cx.catalog.count() == 0 {
            return done(false);
        }
        // Read at use time: Settings > Save replaces the AppSettings instance.
        let settings = (self.deps.get_settings)();
        let Some(action) = usize::try_from(index).ok().and_then(|i| settings.actions.get(i)) else {
            return done(false);
        };

        let target = compare_selected_path.or(current_path);
        // A Delete that will be refused anyway (no Recycle Bin, permanent delete off) is refused before any confirmation.
        if action.operation == FileOperationType::Recycle && self.refuse_recycle_without_bin(cx, target) {
            return done(false);
        }

        // a permanent delete gets its own explicit confirmation (in the core step), which replaces the generic one.
        let permanent_prompt = action.operation == FileOperationType::Recycle && self.will_ask_permanent_delete(target);
        // A capture that gets its own confirmation in the core step must not be asked twice.
        let group_prompt = self.will_ask_group_confirmation(cx, action.operation, compare_selected_path, target);
        if action.confirm
            && !permanent_prompt
            && !group_prompt
            && let Some(dialog) = self.deps.dialog_service.clone()
        {
            // the dialog runs a nested loop (a forwarded open can switch the folder meanwhile): re-check afterwards.
            let folder_before = self.deps.clock.current_folder();
            let ok = dialog.show_confirmation(
                &self.deps.texts.get(keys::DIALOG_CONFIRM_ACTION_TITLE),
                &self.status_of(
                    keys::DIALOG_CONFIRM_ACTION_MESSAGE,
                    &[LocArg::new("actionName", action.name.clone())],
                ),
            );
            if !ok {
                return done(false);
            }
            if self.deps.clock.current_folder() != folder_before
                || self.deps.file_actions.as_ref().is_some_and(|f| f.is_busy())
                || target.is_some_and(|t| cx.catalog.index_of(t) < 0)
            {
                return done(false);
            }
        }

        if action.operation == FileOperationType::Recycle {
            return match self.prepare_core(
                cx,
                &action.name,
                FileOperationType::Recycle,
                None,
                compare_selected_path,
                current_path,
            ) {
                CorePrep::Refused => done(false),
                CorePrep::Ready(prepared) => self.execute_core(cx, prepared, AfterCore::Nothing),
            };
        }

        if target.is_none_or(str::is_empty) {
            return done(false);
        }
        if action.destination.trim().is_empty() {
            cx.sink.set_failure_status(&self.status_of(
                keys::STATUS_ACTION_NO_DESTINATION,
                &[LocArg::new("actionName", action.name.clone())],
            ));
            return done(false);
        }

        match self.prepare_core(
            cx,
            &action.name,
            action.operation,
            Some(&action.destination),
            compare_selected_path,
            current_path,
        ) {
            CorePrep::Refused => done(false),
            CorePrep::Ready(prepared) => self.execute_core(cx, prepared, AfterCore::Nothing),
        }
    }

    /// C# `ExecuteFileActionCoreAsync` from `sourceIndex` on after `prepare_core` returned `Ready`:
    /// 1. `isRemove` -> `clock.stop_for_action()` and `preload.cancel()` (a Copy does neither).
    /// 2. `folder_gen = clock.current_folder()`; remember it as `last_action_folder_gen`.
    /// 3. `previous_path` = the neighbour before the source in the unfiltered order (remove only).
    /// 4. remove only: `next = catalog.remove(source)`, `sink.on_catalog_changed(Some(source))`, evict the other members of a
    ///    capture (`sink.evict_cached_paths`), then `sink.present(next)` (state `Running`) or, when nothing is left, status
    ///    `AllImagesProcessed` (INV-3: BEFORE the I/O).
    /// 5. submit the executor call on `WorkerLane::FileAction` with `CancelToken::none()`; returns `Pending`.
    pub(super) fn execute_core(
        &mut self,
        cx: &mut FileActionCx<'_>,
        prepared: PreparedAction,
        after: AfterCore,
    ) -> FileActionStep {
        let Some(executor) = self.deps.file_actions.clone() else {
            return done(false);
        };
        let PreparedAction {
            action_name,
            operation,
            destination,
            source,
            group,
            allow_permanent,
        } = prepared;
        let source_index = cx.catalog.index_of(&source);
        let is_remove = matches!(operation, FileOperationType::Move | FileOperationType::Recycle);
        // Only a Move/Recycle takes the file out of the catalog and re-presents the next photo (which also restarts preload).
        // A Copy changes nothing on screen, so it must not invalidate the in-flight present or the preload window.
        if is_remove {
            self.deps.clock.stop_for_action();
            if let Some(preload) = &self.deps.preload_controller {
                preload.cancel();
            }
        }

        let folder_gen = self.deps.clock.current_folder();
        self.last_action_folder_gen = folder_gen;
        // Neighbour that precedes the source in the review order: Undo of a Move puts the photo back after it.
        let previous_path = if is_remove {
            cx.catalog.previous_path_in_order(&source)
        } else {
            None
        };

        if is_remove {
            let next_index = cx.catalog.remove(&source);
            cx.sink.on_catalog_changed(Some(&source));
            // A capture leaves the catalog as a whole: its partner members' cached previews go with it.
            if let Some(group) = &group {
                let partners: Vec<String> = group
                    .paths()
                    .iter()
                    .filter(|p| !eq_ignore_case(p, &source))
                    .cloned()
                    .collect();
                cx.sink.evict_cached_paths(&partners);
            }
            // INV-3: present the next photo BEFORE the file operation completes, without waiting.
            if next_index >= 0 {
                cx.sink.present(next_index);
                self.present = PresentState::Running;
            } else {
                cx.sink
                    .set_status_text(&self.deps.texts.get(keys::STATUS_ALL_IMAGES_PROCESSED));
            }
        }

        let ticket = self.next_ticket;
        self.next_ticket += 1;
        self.in_flight = Some(InFlightAction {
            ticket,
            action_name,
            operation,
            source: source.clone(),
            source_index,
            previous_path,
            group: group.clone(),
            folder_gen,
            is_remove,
            after,
        });

        let follower = self.collection_follower();
        let job = Box::new(move || {
            let run = catch_unwind(AssertUnwindSafe(|| {
                let cancel = CancelToken::none();
                match group {
                    None => {
                        let request = FileActionRequest {
                            source,
                            operation,
                            destination,
                            allow_permanent_delete: allow_permanent,
                        };
                        ExecOutcome::Single(executor.execute(&request, &cancel))
                    }
                    Some(group) => {
                        let request = CaptureGroupActionRequest {
                            group,
                            operation,
                            destination,
                            allow_permanent_delete: allow_permanent,
                            destination_file_names: None,
                        };
                        ExecOutcome::Group(executor.execute_group(&request, &cancel))
                    }
                }
            }));
            let outcome = run.unwrap_or_else(|payload| ExecOutcome::Panicked(describe_panic(payload.as_ref())));
            if let Some(follower) = &follower {
                follower.after(&outcome);
            }
            FileActionEvent::Executed { ticket, outcome }
        });
        self.deps.worker.submit(WorkerLane::FileAction, job);
        FileActionStep::Pending
    }

    /// Delivers a worker result (UI thread). A ticket other than the in-flight one is dropped (returns `Pending`).
    /// `Executed` -> `on_executed` (this file); `Undone` -> `on_undone` (`undo.rs`).
    pub fn handle_event(&mut self, cx: &mut FileActionCx<'_>, event: FileActionEvent) -> FileActionStep {
        match event {
            FileActionEvent::Executed { ticket, outcome } => self.on_executed(cx, ticket, outcome),
            FileActionEvent::Undone { ticket, outcome } => self.on_undone(cx, ticket, outcome),
            FileActionEvent::Renamed { ticket, outcome } => self.on_renamed(cx, ticket, outcome),
        }
    }

    /// The shell reports that the `sink.present(..)` this controller requested has finished (`faulted` = the present failed;
    /// a fault is logged, never shown). Resumes the parked continuation when there is one; otherwise only records the state
    /// and returns `Pending` (nothing for the caller to release: its `Done` already came, or the action is still running).
    pub fn on_present_finished(&mut self, cx: &mut FileActionCx<'_>, faulted: bool) -> FileActionStep {
        self.present = PresentState::Finished { faulted };
        if faulted {
            self.deps.log.error("Present after failed file action threw", None);
        }
        match self.parked.take() {
            Some(ParkedTail::Core(tail)) => self.run_core_tail(cx, tail),
            Some(ParkedTail::Undo(tail)) => self.run_undo_tail(cx, tail),
            Some(ParkedTail::Rename(tail)) => self.finish_rename_tail(cx, tail),
            None => FileActionStep::Pending,
        }
    }

    /// `await presentTask` (C#): run the tail now when the present is over or was never requested, else park it.
    fn await_present(&mut self, cx: &mut FileActionCx<'_>, tail: CoreTail) -> FileActionStep {
        if self.present == PresentState::Running {
            self.parked = Some(ParkedTail::Core(tail));
            FileActionStep::Pending
        } else {
            self.run_core_tail(cx, tail)
        }
    }

    /// The part after `await _fileActions.Execute..`: the stale-folder guard (late completion: register the
    /// result for undo, `ReportLateCompletion`/group texts, no catalog change, `Done(false)`); success (register undo, remember
    /// the move position, `update_session_path`, partner-missing status, `AllImagesProcessed`/`ActionCompleted`/`CopiedTo`);
    /// unverified Move; failure (INV-5: `catalog.restore` / `restore_members`, `sink.on_catalog_changed(None)` for a group);
    /// executor panic (restore only when the folder is still current and the action had not succeeded);
    /// `finally`: `sink.notify_navigation_state_changed()` on every path that ends the core.
    pub(super) fn on_executed(
        &mut self,
        cx: &mut FileActionCx<'_>,
        ticket: u64,
        outcome: ExecOutcome,
    ) -> FileActionStep {
        if !self.in_flight.as_ref().is_some_and(|f| f.ticket == ticket) {
            return FileActionStep::Pending; // INV-9: a result of an older operation
        }
        let Some(flight) = self.in_flight.take() else {
            return FileActionStep::Pending;
        };
        let result = match outcome {
            // A cancelled executor is not a failure: no restore, no status (C# lets the exception escape; `finally` still runs).
            ExecOutcome::Canceled => {
                cx.sink.notify_navigation_state_changed();
                return FileActionStep::Done(FileActionDone::Canceled);
            }
            ExecOutcome::Panicked(text) => return self.executor_threw(cx, flight, &text, false),
            ExecOutcome::Single(r) => IoResult::Single(r),
            ExecOutcome::Group(r) => IoResult::Group(r),
        };
        let succeeded = result.succeeded();
        let operation = flight.operation;
        // the action is real on disk but its journal line was not written, so Undo/Recovery may not see it.
        let journal_not_saved = succeeded
            && match &result {
                IoResult::Group(g) => !g.journal_persisted,
                IoResult::Single(s) => !s.journal_persisted,
            };
        if journal_not_saved {
            let journal_error = match &result {
                IoResult::Group(g) => g.journal_error.as_deref(),
                IoResult::Single(s) => s.journal_error.as_deref(),
            };
            self.deps.log.error(
                &format!(
                    "File action {operation:?} on {} succeeded but its journal entry could not be saved: {}",
                    get_file_name(&flight.source),
                    journal_error.unwrap_or_default()
                ),
                None,
            );
            // latched before the folder check and the success statuses, so nothing can drop or replace it.
            cx.sink.note_journal_not_saved();
        }
        // A failed action keeps its Prepared line, which Recovery reconciles: logged only.
        let unsaved_failure = match &result {
            IoResult::Group(g) => g.journal_error.as_deref(),
            IoResult::Single(s) => s.journal_error.as_deref(),
        };
        if let Some(journal_error) = unsaved_failure.filter(|_| !succeeded) {
            self.deps.log.error(
                &format!(
                    "File action {operation:?} on {} failed and its journal entry could not be saved: {journal_error}",
                    get_file_name(&flight.source)
                ),
                None,
            );
        }
        let (incomplete, left_error) = match &result {
            IoResult::Single(single) => (single.rollback_incomplete, single.error.as_deref()),
            IoResult::Group(group) => (group.rollback_incomplete, group.error.as_deref()),
        };
        if incomplete {
            self.deps.log.error(
                &format!(
                    "File action {operation:?} on {} failed and left files out of place: {}",
                    flight.source,
                    left_error.unwrap_or_default()
                ),
                None,
            );
        }
        let source_removed = match &result {
            IoResult::Group(g) => {
                g.members.iter().any(|m| m.completed)
                    && matches!(operation, FileOperationType::Move | FileOperationType::Recycle)
            }
            IoResult::Single(s) => s.source_removed,
        };

        // Stale Folder Guard: the user switched folder while the I/O ran. The new folder's catalog, session path, current image
        // and gate state must not be touched. a SUCCESSFUL action is real on disk, so it is registered for Undo
        // and the user is told. On failure nothing changed on disk (except an unverified Move, or R4a
        // `rollback_incomplete`: those two are reported): no undo, no INV-5 restore.
        if !self.deps.clock.is_folder_current(flight.folder_gen) {
            self.report_late(cx, &flight, &result, source_removed, journal_not_saved);
            cx.sink.notify_navigation_state_changed();
            return done(false);
        }

        if succeeded {
            // A throw in the bookkeeping must not be treated as a failed action: the file operation is already real.
            let attempt = catch_unwind(AssertUnwindSafe(|| {
                self.finish_success(cx, &flight, &result, journal_not_saved)
            }));
            return match attempt {
                Ok(SuccessEnd::Step(step)) => step,
                // The core returned true: Move-to / Copy-to continues with its own final steps (outside the `try`, like C#).
                Ok(SuccessEnd::Sync) => match flight.after {
                    AfterCore::MoveCopyTo(tail) => self.move_copy_after_core(cx, tail),
                    AfterCore::Nothing => done(true),
                },
                Err(payload) => self.executor_threw(cx, flight, &describe_panic(payload.as_ref()), true),
            };
        }

        // a Move that failed verification (size differs) after the source was already removed. It must NOT go back into
        // the catalog; no Undo is registered.
        if let IoResult::Single(single) = &result {
            if operation == FileOperationType::Move && source_removed {
                // R4a: a move with sidecars that could not be undone has its own error; "size differs" would be wrong.
                let status = single
                    .rollback_incomplete
                    .then(|| self.action_failed_status(&flight.action_name, single.error.as_deref()));
                let tail = CoreTail::UnverifiedMove {
                    folder_gen: flight.folder_gen,
                    source: flight.source.clone(),
                    status,
                };
                return self.await_present(cx, tail);
            }
        }

        // A Delete that failed part-way: the members already in the Recycle Bin get a Ctrl+Z (INV-6), BEFORE the catalog restore.
        if let IoResult::Group(group_result) = &result {
            self.with_undo(|u| u.register_group(group_result));
        }

        // INV-5: on failure the source goes back into the catalog.
        if flight.is_remove && flight.source_index >= 0 {
            match (&result, &flight.group) {
                (IoResult::Group(group_result), Some(group)) => {
                    // No member state at all: nothing changed on disk, the whole capture returns as one grouped entry. Otherwise
                    // exactly the image members still on disk return (a member whose state is unknown also returns).
                    let available: Vec<String> = if group_result.members.is_empty() {
                        group.image_paths().to_vec()
                    } else {
                        group_result
                            .members
                            .iter()
                            .filter(|m| {
                                group.image_paths().iter().any(|p| eq_ignore_case(p, &m.member.source))
                                    && (!m.state_known || m.source_exists)
                            })
                            .map(|m| m.member.source.clone())
                            .collect()
                    };
                    let raw = (self.deps.get_settings)().raw_support_enabled;
                    cx.catalog
                        .restore_members(&available, flight.source_index, Some(group), raw);
                    cx.sink.on_catalog_changed(None);
                }
                // Hardening (no C# twin: intentional divergence): a single Recycle that errored AFTER the file was already
                // gone (core `source_removed`) must not bring a phantom entry back into the catalog; the failure status
                // below is still shown and no Undo is registered. There is no dedicated "outcome unknown" text, so the
                // existing failure status/dialog carries it. The Move case is handled by the F3 branch above.
                _ if operation == FileOperationType::Recycle && source_removed => {}
                _ => {
                    cx.catalog.restore(&flight.source, flight.source_index);
                }
            }
        }

        let (failure, completed_any) = match &result {
            IoResult::Group(g) => (g.error.clone(), g.members.iter().any(|m| m.completed)),
            IoResult::Single(s) => (s.error.clone(), false),
        };
        let status = self.action_failed_status(&flight.action_name, failure.as_deref());
        // Only when nothing at all was deleted: a capture whose members partly reached the Recycle Bin keeps its status text.
        let recycle_failure =
            (operation == FileOperationType::Recycle && !completed_any).then(|| (flight.source.clone(), failure));
        self.await_present(
            cx,
            CoreTail::Failure {
                folder_gen: flight.folder_gen,
                status,
                recycle_failure,
            },
        )
    }

    /// The late-completion branch of the core. Writes no catalog change, no session path.
    fn report_late(
        &mut self,
        cx: &mut FileActionCx<'_>,
        flight: &InFlightAction,
        result: &IoResult,
        source_removed: bool,
        journal_not_saved: bool,
    ) {
        let operation = flight.operation;
        let name = get_file_name(&flight.source).to_string();
        match result {
            IoResult::Group(group_result) => {
                self.with_undo(|u| u.register_group(group_result)); // also the completed members of a part-way failed Delete
                let sidecars = self.sidecar_notice(group_result.companions.as_deref());
                if group_result.succeeded && journal_not_saved {
                    // More important than "press Ctrl+Z": Undo may not see this action.
                    cx.sink
                        .show_late_failure_status(&self.deps.texts.get(keys::STATUS_ACTION_JOURNAL_NOT_SAVED));
                } else if group_result.succeeded {
                    let target = group_result.entry.as_ref().and_then(|e| e.destination.clone());
                    if operation == FileOperationType::Move && target.is_some() {
                        let folder = target.as_deref().and_then(get_directory_name).unwrap_or_default();
                        let text = self.status_of(
                            keys::STATUS_LATE_MOVE_UNDOABLE,
                            &[LocArg::new("fileName", name.clone()), LocArg::new("folder", folder)],
                        );
                        cx.sink.show_late_action_status(&with_note(text, sidecars.as_deref()));
                    } else if operation == FileOperationType::Recycle {
                        // `permanently_deleted` is true when ANY member went for good: say exactly which ones.
                        let permanent_names: Vec<String> = group_result
                            .members
                            .iter()
                            .filter(|m| m.completed && m.member.permanent)
                            .map(|m| get_file_name(&m.member.source).to_string())
                            .collect();
                        let recycled_any = group_result.members.iter().any(|m| m.completed && !m.member.permanent);
                        let text = if !permanent_names.is_empty() && recycled_any {
                            self.status_of(
                                keys::STATUS_LATE_DELETED_PARTLY_PERMANENTLY,
                                &[
                                    LocArg::new("fileName", name.clone()),
                                    LocArg::new("permanentFiles", permanent_names.join(", ")),
                                ],
                            )
                        } else if !permanent_names.is_empty() {
                            self.status_of(
                                keys::STATUS_LATE_DELETED_PERMANENTLY,
                                &[LocArg::new("fileName", name.clone())],
                            )
                        } else {
                            self.status_of(
                                keys::STATUS_LATE_RECYCLE_UNDOABLE,
                                &[LocArg::new("fileName", name.clone())],
                            )
                        };
                        cx.sink.show_late_action_status(&with_note(text, sidecars.as_deref()));
                    }
                }
                if !group_result.succeeded && group_result.rollback_incomplete {
                    // R4a: the switch of folder must not hide files left half way.
                    let text = self.action_failed_status(&flight.action_name, group_result.error.as_deref());
                    cx.sink.show_late_failure_status(&text);
                }
                let processed = group_result.members.iter().filter(|m| m.completed).count();
                if !group_result.succeeded && operation == FileOperationType::Recycle && processed > 0 {
                    // A Delete that failed part-way after the folder switch: the user is not looking at this folder any more.
                    cx.sink.show_late_failure_status(&self.status_of(
                        keys::STATUS_LATE_GROUP_PARTIALLY_PROCESSED,
                        &[
                            LocArg::new("fileName", name),
                            LocArg::new("done", processed as i64),
                            LocArg::new("total", group_result.members.len() as i64),
                        ],
                    ));
                }
            }
            IoResult::Single(single) => {
                if single.succeeded && journal_not_saved {
                    // Still registered for Undo (`register` ignores a rejected result); the notice replaces the Ctrl+Z hint.
                    self.with_undo(|u| u.register(single));
                    cx.sink
                        .show_late_failure_status(&self.deps.texts.get(keys::STATUS_ACTION_JOURNAL_NOT_SAVED));
                } else if single.succeeded {
                    self.report_late_completion(cx, single);
                } else if single.rollback_incomplete {
                    // R4a: the switch of folder must not hide files left half way.
                    let text = self.action_failed_status(&flight.action_name, single.error.as_deref());
                    cx.sink.show_late_failure_status(&text);
                } else if operation == FileOperationType::Move && source_removed {
                    // a Move whose destination could not be verified after the source was removed.
                    cx.sink.show_late_failure_status(
                        &self.status_of(keys::STATUS_MOVE_UNVERIFIED, &[LocArg::new("fileName", name)]),
                    );
                }
            }
        }
    }

    /// The success branch. A tail may park (`SuccessEnd::Step`).
    fn finish_success(
        &mut self,
        cx: &mut FileActionCx<'_>,
        flight: &InFlightAction,
        result: &IoResult,
        journal_not_saved: bool,
    ) -> SuccessEnd {
        match result {
            IoResult::Group(g) => {
                self.with_undo(|u| u.register_group(g));
            }
            IoResult::Single(s) => {
                self.with_undo(|u| u.register(s));
            }
        }
        // Move AND Recycle remember where the entry sat: a partly failed undo puts the members back there.
        if flight.is_remove && flight.source_index >= 0 {
            self.remember_move_position(&flight.source, flight.previous_path.as_deref(), flight.group.as_ref());
        }
        let session = cx
            .catalog
            .current()
            .map_or_else(|| flight.source.clone(), |e| e.path().to_string());
        cx.sink.update_session_path(&session);

        let sidecars = self.sidecar_notice(match result {
            IoResult::Group(g) => g.companions.as_deref(),
            IoResult::Single(s) => s.companions.as_deref(),
        });
        // Move-to / Copy-to write their own final status after this one: keep the note in it.
        self.last_partner_missing_warning.clone_from(&sidecars);

        let skipped = match result {
            IoResult::Group(g) => g.skipped_missing.as_deref().filter(|s| !s.is_empty()),
            IoResult::Single(_) => None,
        };
        if let Some(skipped) = skipped {
            // A partner file vanished outside the app: the action covered the remaining files. Say so after the presenter
            // (which writes its own status when it finishes), only while this folder is still the open one.
            let missing = skipped.iter().map(|p| get_file_name(p)).collect::<Vec<_>>().join(", ");
            let then = match &flight.after {
                AfterCore::MoveCopyTo(tail) => Some(tail.clone()),
                AfterCore::Nothing => None,
            };
            return SuccessEnd::Step(self.await_present(
                cx,
                CoreTail::PartnerMissing {
                    folder_gen: flight.folder_gen,
                    file_name: get_file_name(&flight.source).to_string(),
                    missing,
                    is_remove: flight.is_remove,
                    journal_not_saved,
                    then,
                    sidecars,
                },
            ));
        }
        if cx.catalog.count() == 0 {
            let text = if flight.is_remove {
                self.deps.texts.get(keys::STATUS_ALL_IMAGES_PROCESSED)
            } else {
                self.status_of(
                    keys::STATUS_ACTION_COMPLETED,
                    &[LocArg::new("actionName", flight.action_name.clone())],
                )
            };
            show_status(
                cx,
                &self.with_journal_notice(with_note(text, sidecars.as_deref()), journal_not_saved),
                journal_not_saved,
            );
        } else if flight.operation == FileOperationType::Copy {
            let destination = match result {
                IoResult::Group(g) => g.entry.as_ref().and_then(|e| e.destination.clone()),
                IoResult::Single(s) => s.destination_path.clone(),
            }
            .unwrap_or_default();
            let copied = self.status_of(
                keys::STATUS_COPIED_TO,
                &[LocArg::new("fileName", get_file_name(&destination).to_string())],
            );
            show_status(
                cx,
                &self.with_journal_notice(with_note(copied, sidecars.as_deref()), journal_not_saved),
                journal_not_saved,
            );
        } else if let Some(notice) = sidecars {
            // Like the journal notice: the presenter writes its own status, so the note comes after it.
            let then = match &flight.after {
                AfterCore::MoveCopyTo(tail) => Some(tail.clone()),
                AfterCore::Nothing => None,
            };
            return SuccessEnd::Step(self.await_present(
                cx,
                CoreTail::SidecarNotice {
                    folder_gen: flight.folder_gen,
                    notice,
                    journal_not_saved,
                    then,
                },
            ));
        } else if journal_not_saved {
            // Nothing else wrote a status for this success except the presenter: let it finish first.
            let then = match &flight.after {
                AfterCore::MoveCopyTo(tail) => Some(tail.clone()),
                AfterCore::Nothing => None,
            };
            return SuccessEnd::Step(self.await_present(
                cx,
                CoreTail::JournalNotice {
                    folder_gen: flight.folder_gen,
                    then,
                },
            ));
        }
        // Rust-only: say what a plain Move or Delete did. Every other end has its own status.
        if matches!(flight.after, AfterCore::Nothing)
            && cx.catalog.count() > 0
            && let Some(note) = self.done_note(flight, result, cx.sink.undo_key_reverts_files())
        {
            cx.sink.note_done(&note);
        }
        cx.sink.notify_navigation_state_changed();
        SuccessEnd::Sync
    }

    /// Rust-only: "Moved x.jpg to Group-2 (Ctrl+Z to undo)" or its Recycle form; `None` for a Copy.
    /// `undo_hint`: whether the Undo key would put the file back now; in an edit it takes back an edit step.
    fn done_note(&self, flight: &InFlightAction, result: &IoResult, undo_hint: bool) -> Option<String> {
        let localizer = self.deps.texts.localizer();
        let code = localizer.code();
        let name = get_file_name(&flight.source).to_string();
        let undo = (self.deps.get_settings)().shortcuts.undo.trim().to_owned();
        let undo = (undo_hint && !undo.is_empty()).then(|| format!("Ctrl+{}", display_key_name(&undo)));
        let undo = undo.as_deref();
        match flight.operation {
            FileOperationType::Move => {
                let destination = match result {
                    IoResult::Group(g) => g.entry.as_ref().and_then(|e| e.destination.clone()),
                    IoResult::Single(s) => s.destination_path.clone(),
                }?;
                let parent = get_directory_name(&destination).unwrap_or_default();
                let folder = get_file_name(&parent).to_string();
                Some(cull_texts::moved(code, &name, &folder, undo))
            }
            FileOperationType::Recycle => {
                let permanent = match result {
                    IoResult::Group(g) => g
                        .members
                        .iter()
                        .filter(|m| m.completed && m.member.permanent)
                        .map(|m| get_file_name(&m.member.source).to_string())
                        .collect::<Vec<_>>(),
                    IoResult::Single(s) if s.permanently_deleted => vec![name.clone()],
                    IoResult::Single(_) => Vec::new(),
                };
                Some(if permanent.is_empty() {
                    cull_texts::recycled(code, &name, undo)
                } else {
                    cull_texts::deleted_permanently(code, &permanent.join(", "))
                })
            }
            FileOperationType::Copy => None,
        }
    }

    /// The `catch` of the C# core: the executor threw (`bookkeeping == false`) or the bookkeeping after a success threw.
    fn executor_threw(
        &mut self,
        cx: &mut FileActionCx<'_>,
        flight: InFlightAction,
        text: &str,
        bookkeeping: bool,
    ) -> FileActionStep {
        let operation = flight.operation;
        if bookkeeping {
            // The action itself succeeded on disk; only the bookkeeping after it threw. Restoring the entry would show a file
            // that is gone and ActionFailed would be wrong: log it and leave the state as-is.
            self.deps.log.error(
                &format!(
                    "File action {operation:?} succeeded but its post-processing threw: {}: {text}",
                    flight.source
                ),
                None,
            );
            let status = self.status_of(
                keys::STATUS_ACTION_COMPLETED,
                &[LocArg::new("actionName", flight.action_name.clone())],
            );
            return self.await_present(
                cx,
                CoreTail::CompletedAfterBookkeepingFailure {
                    folder_gen: flight.folder_gen,
                    status,
                },
            );
        }

        self.deps.log.error(
            &format!("File action {operation:?} threw: {}: {text}", flight.source),
            None,
        );
        // when the executor threw and the source is no longer where it was, the file may already be moved,
        // recycled or deleted: ActionFailed would claim "could not run". Say the outcome is unknown instead. Only with a file
        // system seam; a group counts when any image member is gone. Probed before the catalog restore below, which stays as is.
        let outcome_unknown = self.deps.file_system.as_ref().is_some_and(|fs| match &flight.group {
            None => !fs.file_exists(std::path::Path::new(&flight.source)),
            Some(group) => group
                .image_paths()
                .iter()
                .any(|p| !fs.file_exists(std::path::Path::new(p))),
        });
        // The entry already left the catalog before the executor ran: restore it (same as INV-5), but only into the folder the
        // action ran in.
        if flight.is_remove && flight.source_index >= 0 && self.deps.clock.is_folder_current(flight.folder_gen) {
            // DIVERGENCE from C# (data safety): C# restores unconditionally and lets the presenter heal a
            // missing entry later. A panicking executor may already have sent the file to the Recycle Bin, so with a file
            // system seam each path is asked first and a path that is no longer on disk is NOT put back in the list.
            let fs = self.deps.file_system.clone();
            let on_disk = |path: &str| fs.as_ref().is_none_or(|fs| fs.file_exists(std::path::Path::new(path)));
            match &flight.group {
                None => {
                    if on_disk(&flight.source) {
                        cx.catalog.restore(&flight.source, flight.source_index);
                    } else {
                        self.deps.log.error(
                            &format!(
                                "File action {operation:?} threw and the file is gone: {}",
                                flight.source
                            ),
                            None,
                        );
                    }
                }
                Some(group) => {
                    let available: Vec<String> = group.image_paths().iter().filter(|p| on_disk(p)).cloned().collect();
                    let raw = (self.deps.get_settings)().raw_support_enabled;
                    cx.catalog
                        .restore_members(&available, flight.source_index, Some(group), raw);
                    cx.sink.on_catalog_changed(None);
                }
            }
        }
        let status = if outcome_unknown {
            self.status_of(
                keys::STATUS_ACTION_OUTCOME_UNKNOWN,
                &[
                    LocArg::new("actionName", flight.action_name.clone()),
                    LocArg::new("fileName", get_file_name(&flight.source).to_string()),
                    LocArg::new("message", text.to_string()),
                ],
            )
        } else {
            self.status_of(
                keys::STATUS_ACTION_FAILED,
                &[
                    LocArg::new("actionName", flight.action_name.clone()),
                    LocArg::new("message", text.to_string()),
                ],
            )
        };
        let recycle_failure =
            (operation == FileOperationType::Recycle).then(|| (flight.source.clone(), Some(text.to_string())));
        self.await_present(
            cx,
            CoreTail::ExecutorThrew {
                folder_gen: flight.folder_gen,
                status,
                recycle_failure,
            },
        )
    }

    /// Runs a parked core continuation (after the present finished or when it had already finished). Every tail first checks
    /// `clock.is_folder_current(folder_gen)` before it writes a session path or a status into the (maybe new) folder.
    /// The `finally` of the C# core (`notify_navigation_state_changed`) runs when the tail ends.
    pub(super) fn run_core_tail(&mut self, cx: &mut FileActionCx<'_>, tail: CoreTail) -> FileActionStep {
        // The final status of Move-to / Copy-to runs after the core's own `finally`, which already happened.
        let tail = match tail {
            CoreTail::MoveCopyFinal(move_copy) => return self.run_move_copy_final(cx, &move_copy, true),
            other => other,
        };
        let mut follow_up: Option<MoveCopyTail> = None;
        let step = match tail {
            CoreTail::PartnerMissing {
                folder_gen,
                file_name,
                missing,
                is_remove,
                journal_not_saved,
                then,
                sidecars,
            } => {
                follow_up = then;
                if self.deps.clock.is_folder_current(folder_gen) {
                    let missing_text = self.status_of(
                        keys::STATUS_GROUP_PARTNER_MISSING,
                        &[LocArg::new("fileName", file_name), LocArg::new("missing", missing)],
                    );
                    let missing_text = with_note(missing_text, sidecars.as_deref());
                    self.last_partner_missing_warning = Some(missing_text.clone());
                    let status = if is_remove && cx.catalog.count() == 0 {
                        format!(
                            "{} {missing_text}",
                            self.deps.texts.get(keys::STATUS_ALL_IMAGES_PROCESSED)
                        )
                    } else {
                        missing_text
                    };
                    show_status(
                        cx,
                        &self.with_journal_notice(status, journal_not_saved),
                        journal_not_saved,
                    );
                }
                done(true)
            }
            CoreTail::SidecarNotice {
                folder_gen,
                notice,
                journal_not_saved,
                then,
            } => {
                follow_up = then;
                if self.deps.clock.is_folder_current(folder_gen) {
                    show_status(
                        cx,
                        &self.with_journal_notice(notice, journal_not_saved),
                        journal_not_saved,
                    );
                }
                done(true)
            }
            CoreTail::JournalNotice { folder_gen, then } => {
                follow_up = then;
                if self.deps.clock.is_folder_current(folder_gen) {
                    cx.sink
                        .set_failure_status(&self.deps.texts.get(keys::STATUS_ACTION_JOURNAL_NOT_SAVED));
                }
                done(true)
            }
            CoreTail::UnverifiedMove {
                folder_gen,
                source,
                status,
            } => {
                // the present awaited; a folder opened meanwhile must not get this old Move's session path or status.
                if self.deps.clock.is_folder_current(folder_gen) {
                    let session = cx
                        .catalog
                        .current()
                        .map_or_else(|| source.clone(), |e| e.path().to_string());
                    cx.sink.update_session_path(&session);
                    let status = status.unwrap_or_else(|| {
                        self.status_of(
                            keys::STATUS_MOVE_UNVERIFIED,
                            &[LocArg::new("fileName", get_file_name(&source).to_string())],
                        )
                    });
                    cx.sink.set_failure_status(&status);
                }
                done(false)
            }
            CoreTail::Failure {
                folder_gen,
                status,
                recycle_failure,
            }
            | CoreTail::ExecutorThrew {
                folder_gen,
                status,
                recycle_failure,
            } => {
                if self.deps.clock.is_folder_current(folder_gen) {
                    cx.sink.set_failure_status(&status);
                    if let Some((source, reason)) = recycle_failure {
                        self.report_recycle_failure(&source, reason.as_deref());
                    }
                }
                done(false)
            }
            CoreTail::CompletedAfterBookkeepingFailure { folder_gen, status } => {
                if self.deps.clock.is_folder_current(folder_gen) {
                    cx.sink.set_status_text(&status);
                    done(true)
                } else {
                    done(false)
                }
            }
            CoreTail::MoveCopyFinal(_) => done(true), // handled before the match
        };
        cx.sink.notify_navigation_state_changed();
        match follow_up {
            Some(tail) if step == done(true) => self.move_copy_after_core(cx, tail),
            _ => step,
        }
    }

    /// C# `ReportLateCompletion(result)`: a single-file Move/Recycle that finished after the folder changed.
    /// `rejected` results are ignored; otherwise `undo.register(result)` and `sink.show_late_action_status` with
    /// `StatusLateMoveUndoable(fileName, directory of destination)` (Move with a destination), `StatusLateDeletedPermanently`
    /// (permanent Recycle) or `StatusLateRecycleUndoable`. Copy is silent.
    pub(super) fn report_late_completion(&mut self, cx: &mut FileActionCx<'_>, result: &FileActionResult) {
        if result.rejected {
            return;
        }
        self.with_undo(|u| u.register(result));

        let file_name = get_file_name(&result.source).to_string();
        let sidecars = self.sidecar_notice(result.companions.as_deref());
        match result.operation {
            FileOperationType::Move => {
                if let Some(destination) = result.destination_path.as_deref().filter(|d| !d.is_empty()) {
                    let folder = get_directory_name(destination).unwrap_or_default();
                    let text = self.status_of(
                        keys::STATUS_LATE_MOVE_UNDOABLE,
                        &[LocArg::new("fileName", file_name), LocArg::new("folder", folder)],
                    );
                    cx.sink.show_late_action_status(&with_note(text, sidecars.as_deref()));
                }
            }
            FileOperationType::Recycle => {
                let key = if result.permanently_deleted {
                    keys::STATUS_LATE_DELETED_PERMANENTLY
                } else {
                    keys::STATUS_LATE_RECYCLE_UNDOABLE
                };
                let text = self.status_of(key, &[LocArg::new("fileName", file_name)]);
                cx.sink.show_late_action_status(&with_note(text, sidecars.as_deref()));
            }
            FileOperationType::Copy => {}
        }
    }
}

/// Rust-only (R4a): `text`, followed by a space and `note` when there is one.
fn with_note(text: String, note: Option<&str>) -> String {
    match note {
        Some(note) => format!("{text} {note}"),
        None => text,
    }
}

/// Rust-only: writes `text` as a failure or as information.
pub(super) fn show_status(cx: &mut FileActionCx<'_>, text: &str, failed: bool) {
    if failed {
        cx.sink.set_failure_status(text);
    } else {
        cx.sink.set_status_text(text);
    }
}
