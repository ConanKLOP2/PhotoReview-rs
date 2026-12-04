//! Port of `PhotoReview.Core.Tests/FileActions/MutationRestatTests.cs` (C# #545, RP-MUTATE-RESTAT-01): Move and Copy
//! re-check the preflight fingerprint of the source right before the mutation. Fakes only.

mod common_file_actions;

use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use common_file_actions::{Fixture, english_code_text, group, journal_path, last_write_plus, single};
use pr_core::abstractions::FileSystem;
use pr_core::file_actions::errors::VERIFY_SIZE_CHANGED;
use pr_core::file_actions::journal_line::JournalEntry;
use pr_core::model::{FileOperationType, JournalState};

use FileOperationType::{Copy, Move};

const SOURCE: &str = r"C:\photos\a.jpg";
const DEST: &str = r"C:\photos\selected\a.jpg";
const JPEG: &str = r"C:\photos\g.jpg";
const RAW: &str = r"C:\photos\g.cr2";
const MOVED_RAW: &str = r"C:\photos\selected\g.cr2";

/// Runs `change` once, when the journal appends its Prepared line (after the preflight, before the mutation).
fn change_after_prepared(fx: &Fixture, change: impl Fn() + Send + Sync + 'static) {
    let done = AtomicBool::new(false);
    let journal = journal_path();
    fx.hooks.set_open_append_hook(Some(Arc::new(move |path: &Path| {
        if path.to_string_lossy().eq_ignore_ascii_case(&journal) && !done.swap(true, Ordering::SeqCst) {
            change();
        }
        None
    })));
}

fn world() -> Fixture {
    let fx = Fixture::new();
    fx.add_file(SOURCE, 5);
    fx
}

fn last_entry(fx: &Fixture) -> JournalEntry {
    fx.journal_entries().pop().expect("an outcome line")
}

// C#: MutationRestatTests.ExecuteAsync_SourceReplacedAfterPrepared_IsNeitherMovedNorCopiedAndFailsWithVerifyError
#[test]
fn execute_source_replaced_after_prepared_is_neither_moved_nor_copied_and_fails_with_verify_error() {
    for op in [Move, Copy] {
        let fx = world();
        let disk = fx.disk.clone();
        change_after_prepared(&fx, move || {
            disk.add_file_at(Path::new(SOURCE), b"a different, longer photo", last_write_plus(300));
        });
        let result = fx.run(&single(SOURCE, op, Some("selected")));
        assert!(!result.succeeded, "{op:?}");
        let last = last_entry(&fx);
        assert_eq!(last.state, JournalState::Failed, "{op:?}");
        assert_eq!(last.error_code.as_deref(), Some(VERIFY_SIZE_CHANGED), "{op:?}");
        assert!(!fx.file_exists(DEST), "{op:?}");
        assert_eq!(fx.stat(SOURCE).expect("source").length, 25, "{op:?}");
    }
}

// C#: MutationRestatTests.ExecuteAsync_OnlyWriteTimeChangedAfterPrepared_IsRefused
#[test]
fn execute_only_write_time_changed_after_prepared_is_refused() {
    for op in [Move, Copy] {
        let fx = world();
        let bytes = fx.content(SOURCE).expect("bytes");
        let disk = fx.disk.clone();
        change_after_prepared(&fx, move || {
            disk.add_file_at(Path::new(SOURCE), &bytes, last_write_plus(1));
        });
        let result = fx.run(&single(SOURCE, op, Some("selected")));
        assert!(!result.succeeded, "{op:?}");
        assert!(!fx.file_exists(DEST), "{op:?}");
    }
}

// C#: MutationRestatTests.ExecuteAsync_SourceRemovedAfterPrepared_FailsWithSourceMissing
#[test]
fn execute_source_removed_after_prepared_fails_with_source_missing() {
    for op in [Move, Copy] {
        let fx = world();
        let disk = fx.disk.clone();
        change_after_prepared(&fx, move || disk.delete(Path::new(SOURCE)).expect("delete"));
        let result = fx.run(&single(SOURCE, op, Some("selected")));
        assert!(!result.succeeded, "{op:?}");
        let error = result.error.expect("error");
        assert!(
            error.contains(SOURCE) && error != english_code_text(VERIFY_SIZE_CHANGED),
            "{op:?}: {error}"
        );
        assert_eq!(last_entry(&fx).state, JournalState::Failed, "{op:?}");
        assert!(!fx.file_exists(DEST), "{op:?}");
    }
}

// C#: MutationRestatTests.ExecuteAsync_SourceUnchanged_StillSucceeds
#[test]
fn execute_source_unchanged_still_succeeds() {
    for op in [Move, Copy] {
        let fx = world();
        let result = fx.run(&single(SOURCE, op, Some("selected")));
        assert!(result.succeeded, "{op:?}");
        assert!(fx.file_exists(DEST), "{op:?}");
        assert_eq!(fx.file_exists(SOURCE), op == Copy, "{op:?}");
    }
}

// C#: MutationRestatTests.ExecuteGroupAsync_SecondMemberReplacedWhileFirstIsMoved_StopsBeforeTouchingIt
#[test]
fn execute_group_second_member_replaced_while_first_is_mutated_stops_before_touching_it() {
    for op in [Move, Copy] {
        let fx = Fixture::new();
        fx.add_file(JPEG, 4);
        fx.add_file(RAW, 8);
        let disk = fx.disk.clone();
        let replace = Arc::new(move |source: &Path| {
            if source == Path::new(JPEG) {
                disk.add_file_at(Path::new(RAW), b"edited meanwhile, longer", last_write_plus(60));
            }
        });
        let on_move = Arc::clone(&replace);
        fx.hooks.set_move_hook(Some(Arc::new(move |source: &Path, _: &Path| {
            on_move(source);
            None
        })));
        fx.hooks.set_copy_hook(Some(Arc::new(move |source: &Path, _: &Path| {
            replace(source);
            None
        })));

        let result = fx.run_group(&group(JPEG, RAW, None, op, Some("selected")));

        assert!(!result.succeeded, "{op:?}");
        assert!(!fx.file_exists(MOVED_RAW), "{op:?}");
        assert_eq!(fx.stat(RAW).expect("raw").length, 24, "{op:?}");
        assert!(fx.file_exists(JPEG), "{op:?}");
        assert_eq!(result.error, Some(english_code_text(VERIFY_SIZE_CHANGED)), "{op:?}");
        assert_eq!(
            last_entry(&fx).error_code.as_deref(),
            Some(VERIFY_SIZE_CHANGED),
            "{op:?}"
        );
    }
}
