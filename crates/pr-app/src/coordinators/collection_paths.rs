//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, L7): collection members follow a Move, a Rename and their
//! Undo. It runs in the file-action job, after the files moved: off the UI thread, in the order of the actions, and
//! over before a window close that waits for the action.
//!
//! Only what really moved is followed, so a failed or rolled-back action changes nothing. Copy keeps the source and
//! Delete keeps the member. A store that cannot be written is logged and never fails the file action; the failure is
//! kept for the view model, which tells the user once the action is over (L8).
//!
//! The stored versions of the edits follow the same way, and a Copy also gives the new file its own copy of them.

use std::sync::{Arc, Mutex, PoisonError};

use pr_core::abstractions::Log;
use pr_core::edit::store::EditStore;
use pr_core::edit::versions::VersionError;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::collections::CollectionStore;
use pr_core::library::json_store::StoreError;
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

/// `source -> copy` of the files a Copy duplicated.
fn copied_paths(outcome: &ExecOutcome) -> Vec<(&str, &str)> {
    match outcome {
        ExecOutcome::Single(result)
            if result.operation == FileOperationType::Copy && result.succeeded && !result.no_change =>
        {
            let destination = result.destination_path.as_deref().filter(|path| !path.is_empty());
            destination
                .map(|destination| (result.source.as_str(), destination))
                .into_iter()
                .collect()
        }
        ExecOutcome::Group(result) if result.operation == FileOperationType::Copy => result
            .members
            .iter()
            .filter(|member| member.completed)
            .filter_map(|member| {
                let destination = member.member.destination.as_deref().filter(|path| !path.is_empty())?;
                Some((member.member.source.as_str(), destination))
            })
            .collect(),
        _ => Vec::new(),
    }
}

/// The stores of one window that follow the files, and where their failures are reported.
#[derive(Clone)]
pub(crate) struct CollectionFollower {
    pub store: Option<Arc<CollectionStore>>,
    /// The versions of the edits, which are stored by path.
    pub versions: Option<Arc<EditStore>>,
    pub log: Arc<dyn Log>,
    pub failures: FollowFailures,
    pub version_failures: FollowFailures,
}

impl CollectionFollower {
    /// After a Move, a Copy or a Rename.
    pub fn after(&self, outcome: &ExecOutcome) {
        self.follow(&moved_paths(outcome));
        let Some(versions) = &self.versions else {
            return;
        };
        for (from, to) in copied_paths(outcome) {
            if self.may_have_versions(versions, from)
                && let Err(error) = versions.copy_versions(from, to)
            {
                self.version_failed(&error);
            }
        }
    }

    /// After an Undo: `moves` are the paths it took files from and back to.
    pub fn follow(&self, moves: &PathKeyMap) {
        self.follow_collections(moves);
        self.follow_versions(moves);
    }

    /// [`Self::follow`] for a result that may be the Undo of a Copy: that removes the copy, so its versions do not go
    /// over to the source, which kept its own.
    pub fn follow_undone(&self, operation: Option<FileOperationType>, moves: &PathKeyMap) {
        self.follow_collections(moves);
        if operation != Some(FileOperationType::Copy) {
            self.follow_versions(moves);
        }
    }

    fn follow_collections(&self, moves: &PathKeyMap) {
        let Some(store) = &self.store else {
            return;
        };
        if let Err(error) = store.follow(moves) {
            self.log
                .error(&format!("Collections did not follow a moved file: {error}"), None);
            self.failures
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(error.to_string());
        }
    }

    fn follow_versions(&self, moves: &PathKeyMap) {
        let Some(versions) = &self.versions else {
            return;
        };
        for (from, to) in moves.iter() {
            if self.may_have_versions(versions, from)
                && let Err(error) = versions.follow_versions(from, to)
            {
                self.version_failed(&error);
            }
        }
    }

    /// Whether `from` may have versions to take along. A damaged or newer file tells nothing and could not be changed
    /// either: it is only logged, so that a user without versions is not told after every file action.
    fn may_have_versions(&self, versions: &EditStore, from: &str) -> bool {
        match versions.has_version_records(from) {
            Ok(found) => found,
            Err(error @ (StoreError::Damaged | StoreError::Newer)) => {
                self.log.error(
                    &format!("Versions were not looked for after a file action: {error}"),
                    None,
                );
                false
            }
            // A busy file or a read error may pass: the change itself tries, and reports what it finds.
            Err(_) => true,
        }
    }

    fn version_failed(&self, error: &VersionError) {
        self.log
            .error(&format!("Versions did not follow a file: {error}"), None);
        self.version_failures
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(error.to_string());
    }
}
