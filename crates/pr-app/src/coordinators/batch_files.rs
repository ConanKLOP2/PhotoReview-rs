//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the worker jobs of an action over the selected
//! photos. One job per step, so that the view model can stop between two files and the undo lock is free between them.

use std::sync::{Arc, Mutex, PoisonError};

use pr_core::file_actions::batch::{BatchItem, BatchOutcome, BatchPlan, BatchTarget};
use pr_core::file_actions::types::UndoResult;
use pr_core::file_actions::undo::UndoService;
use pr_core::model::FileOperationType;
use pr_core::sync::CancelToken;

use crate::coordinators::collection_paths::{CollectionFollower, moved_paths};
use crate::coordinators::file_actions::recycle::ExecOutcome;
use crate::coordinators::file_actions::undo::{restored_from, with_unverified};
use crate::coordinators::traits::IFileActionExecutor;
use crate::coordinators::zoom_detail::catch_job;

/// What a job reports. `Err` is the text of a panic.
#[derive(Debug)]
pub enum BatchFilesEvent {
    Planned {
        ticket: u64,
        plan: Result<BatchPlan, String>,
    },
    Item {
        ticket: u64,
        index: usize,
        outcome: Result<BatchOutcome, String>,
    },
    Undone {
        ticket: u64,
        result: Result<Option<UndoResult>, String>,
    },
}

/// One result of a batch in the shape the single actions report theirs.
pub(crate) fn exec_outcome(outcome: &BatchOutcome) -> Option<ExecOutcome> {
    match outcome {
        BatchOutcome::Single(result) => Some(ExecOutcome::Single(result.clone())),
        BatchOutcome::Group(result) => Some(ExecOutcome::Group(result.clone())),
        BatchOutcome::Changed => None,
    }
}

pub(crate) fn plan(
    executor: &dyn IFileActionExecutor,
    ticket: u64,
    targets: Vec<BatchTarget>,
    operation: FileOperationType,
    destination: Option<String>,
    cancel: &CancelToken,
) -> BatchFilesEvent {
    let plan = catch_job(|| Ok(executor.plan_batch(targets, operation, destination, cancel)), Err);
    BatchFilesEvent::Planned { ticket, plan }
}

pub(crate) fn item(
    executor: &dyn IFileActionExecutor,
    follower: Option<&CollectionFollower>,
    ticket: u64,
    index: usize,
    operation: FileOperationType,
    destination: Option<&str>,
    item: &BatchItem,
) -> BatchFilesEvent {
    let outcome = catch_job(|| Ok(executor.execute_batch_item(operation, destination, item)), Err);
    if let Some(follower) = follower
        && let Ok(outcome) = &outcome
        && let Some(outcome) = exec_outcome(outcome)
    {
        follower.follow(&moved_paths(&outcome));
    }
    BatchFilesEvent::Item { ticket, index, outcome }
}

/// Undoes the next action of the pending batch. A cancelled Ctrl+Z closes its restore session here, so that it is
/// closed also when nobody reads the report any more.
pub(crate) fn undo(
    service: &Arc<Mutex<UndoService>>,
    follower: Option<&CollectionFollower>,
    ticket: u64,
    cancel: &CancelToken,
) -> BatchFilesEvent {
    let result = catch_job(
        || {
            let mut guard = service.lock().unwrap_or_else(PoisonError::into_inner);
            let result = guard.undo_batch_next();
            if cancel.is_canceled() {
                guard.end_batch_undo();
            }
            Ok(result)
        },
        Err,
    );
    if let Some(follower) = follower
        && let Ok(Some(result)) = &result
    {
        follower.follow(&restored_from(&with_unverified(result), None));
    }
    BatchFilesEvent::Undone { ticket, result }
}
