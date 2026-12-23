//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, L7): collection members follow a Move, a Rename and their
//! Undo. It runs in the file-action job, after the files moved: off the UI thread, in the order of the actions, and
//! over before a window close that waits for the action.
//!
//! Only what really moved is followed, so a failed or rolled-back action changes nothing. Copy keeps the source and
//! Delete keeps the member. A store that cannot be written is logged and never fails the file action; the failure is
//! kept for the view model, which tells the user once the action is over (L8).

use std::sync::{Arc, Mutex, PoisonError};

use pr_core::abstractions::Log;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::collections::CollectionStore;
use pr_core::model::FileOperationType;

use crate::coordinators::file_actions::recycle::ExecOutcome;

/// `old path -> new path` of the files a Move or a Rename took away.
pub(crate) fn moved_paths(outcome: &ExecOutcome) -> PathKeyMap {
    let mut moves = PathKeyMap::new();
    match outcome {
        ExecOutcome::Single(result) if result.operation == FileOperationType::Move => {
            // `source_removed`: a failed verification, but the file is at the destination.
            let left = (result.succeeded && !result.no_change) || result.source_removed;
            if left && let Some(destination) = result.destination_path.as_ref().filter(|path| !path.is_empty()) {
                moves.insert(result.source.clone(), destination.clone());
            }
        }
        ExecOutcome::Group(result) if result.operation == FileOperationType::Move => {
            for member in result.members.iter().filter(|member| member.completed) {
                if let Some(destination) = member.member.destination.as_ref().filter(|path| !path.is_empty()) {
                    moves.insert(member.member.source.clone(), destination.clone());
                }
            }
        }
        _ => {}
    }
    moves
}

/// What the jobs could not write, in order, not told to the user yet.
pub(crate) type FollowFailures = Arc<Mutex<Vec<String>>>;

/// The store of one window and where its failures are reported.
#[derive(Clone)]
pub(crate) struct CollectionFollower {
    pub store: Arc<CollectionStore>,
    pub log: Arc<dyn Log>,
    pub failures: FollowFailures,
}

impl CollectionFollower {
    pub fn follow(&self, moves: &PathKeyMap) {
        if let Err(error) = self.store.follow(moves) {
            self.log
                .error(&format!("Collections did not follow a moved file: {error}"), None);
            self.failures
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(error.to_string());
        }
    }
}
