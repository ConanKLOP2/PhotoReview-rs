//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, L7): collection members follow a Move, a Rename and their
//! Undo. It runs in the file-action job, after the files moved: off the UI thread, in the order of the actions, and
//! over before a window close that waits for the action.
//!
//! Only what really moved is followed, so a failed or rolled-back action changes nothing. Copy keeps the source and
//! Delete keeps the member. A store that cannot be written is logged and never fails the file action; the failure is
//! kept for the view model, which tells the user once the action is over (L8).
//!
//! The stacks of photos follow like the collections.
//!
//! The stored versions of the edits follow the same way, and a Copy also gives the new file its own copy of them.
//! The index of the library folders follows the moves too; it notes them here ([`LibraryFollow`]) and
//! marks its folders on a job of its own. The stored faces follow on a job of their own as well ([`FaceFollow`]).

use std::sync::{Arc, Mutex, PoisonError};

use pr_core::abstractions::Log;
use pr_core::edit::store::EditStore;
use pr_core::edit::versions::VersionError;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::collections::CollectionStore;
use pr_core::library::index::LibraryFollow;
use pr_core::library::json_store::StoreError;
use pr_core::library::stacks::StackStore;
use pr_core::model::FileOperationType;

use crate::coordinators::faces::FaceFollow;
use crate::coordinators::file_actions::recycle::ExecOutcome;
use crate::coordinators::zoom_detail::BackgroundRunner;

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

/// The files a Delete took away.
fn recycled_paths(outcome: &ExecOutcome) -> Vec<String> {
    match outcome {
        ExecOutcome::Single(result) if result.operation == FileOperationType::Recycle && result.succeeded => {
            vec![result.source.clone()]
        }
        ExecOutcome::Group(result) if result.operation == FileOperationType::Recycle => result
            .members
            .iter()
            .filter(|member| member.completed)
            .map(|member| member.member.source.clone())
            .collect(),
        _ => Vec::new(),
    }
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

/// Runs [`LibraryFollow::mark`] on a job of its own when something noted asks for it: the index may be locked for
/// seconds, and no file action or write waits for it.
pub(crate) fn mark_library_later(library: &Arc<LibraryFollow>, runner: &dyn BackgroundRunner) {
    if library.claim_mark() {
        let library = Arc::clone(library);
        runner.run("library-mark", Box::new(move || library.mark()));
    }
}

/// The stores of one window that follow the files, and where their failures are reported.
#[derive(Clone)]
pub(crate) struct CollectionFollower {
    pub store: Option<Arc<CollectionStore>>,
    pub stacks: Option<Arc<StackStore>>,
    /// The versions of the edits, which are stored by path.
    pub versions: Option<Arc<EditStore>>,
    /// The index of the library folders, and where its folders are marked.
    pub library: Option<(Arc<LibraryFollow>, Arc<dyn BackgroundRunner>)>,
    /// The stored faces, and where their moves are applied.
    pub faces: Option<(Arc<FaceFollow>, Arc<dyn BackgroundRunner>)>,
    pub log: Arc<dyn Log>,
    pub failures: FollowFailures,
    pub version_failures: FollowFailures,
    pub stack_failures: FollowFailures,
}

impl CollectionFollower {
    /// After a Move, a Copy, a Rename or a Delete. Only the index of the library heeds a Delete.
    pub fn after(&self, outcome: &ExecOutcome) {
        self.follow(&moved_paths(outcome));
        self.note_recycled(&recycled_paths(outcome));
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
        self.follow_stacks(moves);
        self.follow_versions(moves);
        self.follow_library(moves);
        self.follow_faces(moves);
    }

    /// [`Self::follow`] for a result that may be the Undo of a Copy: that removes the copy, so its versions do not go
    /// over to the source, which kept its own.
    pub fn follow_undone(&self, operation: Option<FileOperationType>, moves: &PathKeyMap) {
        self.follow_collections(moves);
        // The Undo of a Copy removes the copy; the source never left its stack.
        if operation != Some(FileOperationType::Copy) {
            self.follow_stacks(moves);
        }
        if operation != Some(FileOperationType::Copy) {
            self.follow_versions(moves);
            self.follow_library(moves);
            self.follow_faces(moves);
        }
    }

    /// Noted; the folders are marked on another job, and the index is written at the next flush.
    fn follow_library(&self, moves: &PathKeyMap) {
        if let Some((library, runner)) = self.library.as_ref().filter(|_| !moves.is_empty()) {
            library.moved(moves);
            mark_library_later(library, runner.as_ref());
        }
    }

    /// Noted; whether the store is on is read on the other job.
    fn follow_faces(&self, moves: &PathKeyMap) {
        let Some((faces, runner)) = &self.faces else {
            return;
        };
        if faces.note(moves) {
            let (faces, log) = (Arc::clone(faces), Arc::clone(&self.log));
            runner.run(
                "face-follow",
                Box::new(move || {
                    if let Err(error) = faces.apply() {
                        log.error(&format!("Faces did not follow a moved file: {error}"), None);
                    }
                }),
            );
        }
    }

    fn note_recycled(&self, paths: &[String]) {
        if let Some((library, runner)) = self.library.as_ref().filter(|_| !paths.is_empty()) {
            library.recycled(paths);
            mark_library_later(library, runner.as_ref());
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

    /// A damaged or newer file is only logged, like the versions: it is never rewritten, so the user would be told
    /// after every file action.
    fn follow_stacks(&self, moves: &PathKeyMap) {
        let Some(stacks) = &self.stacks else {
            return;
        };
        if let Err(error) = stacks.follow(moves) {
            self.log
                .error(&format!("Stacks did not follow a moved file: {error}"), None);
            if !matches!(error, StoreError::Damaged | StoreError::Newer) {
                self.stack_failures
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .push(error.to_string());
            }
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
