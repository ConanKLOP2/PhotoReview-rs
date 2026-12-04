//! Port of `PhotoReview.Core.Tests/FileActions/UndoSingleRecycleJournalTests.cs` (C# #546 RP-UNDO-RECYCLE-JOURNAL-01
//! and #547): undoing a single Recycle is journaled Prepared -> Committed/Failed before the bin is touched, and a retry
//! reuses the journal Id. Fakes only (never the real Recycle Bin, AGENTS.md).

mod undo_support;

use std::io;
use std::sync::{Arc, Mutex};

use pr_core::file_actions::journal_line::JournalEntry;
use pr_core::file_actions::types::FileActionResult;
use pr_core::file_actions::undo::UndoService;
use pr_core::model::{FileOperationType, JournalState};
use undo_support::*;

const SOURCE: &str = r"C:\photos\deleted.jpg";

fn world() -> (Fixture, UndoService) {
    let f = Fixture::new();
    let mut undo = f.undo();
    undo.register(&FileActionResult::new(
        true,
        FileOperationType::Recycle,
        SOURCE,
        None,
        100,
        write_time(),
        None,
    ));
    (f, undo)
}

/// The latest line of every Id that is still Prepared or Failed.
fn open_lines(f: &Fixture) -> Vec<JournalEntry> {
    let mut latest: Vec<JournalEntry> = Vec::new();
    f.journal
        .read_entries(&mut |entry| {
            latest.retain(|known| known.id != entry.id);
            latest.push(entry.clone());
        })
        .expect("read journal");
    latest.retain(|entry| matches!(entry.state, JournalState::Prepared | JournalState::Failed));
    latest
}

// C#: Undo_WritesAPreparedUndoLineBeforeTheBinIsTouched
#[test]
fn undo_writes_a_prepared_undo_line_before_the_bin_is_touched() {
    let (f, mut undo) = world();
    let seen = Arc::new(Mutex::new(Vec::new()));
    let (journal, disk, sink) = (Arc::clone(&f.journal), Arc::clone(f.fs.disk()), Arc::clone(&seen));
    f.bin.plant_instead_of_restore(Some(Arc::new(move |path, size, stamp| {
        journal
            .read_entries(&mut |entry| sink.lock().expect("lock").push(entry.clone()))
            .expect("read journal");
        disk.add_file_at(path, &vec![b'x'; usize::try_from(size).expect("size")], stamp);
    })));

    let result = undo.undo_last();

    assert!(result.succeeded, "{:?}", result.error_message);
    let seen = seen.lock().expect("lock");
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].state, JournalState::Prepared);
    assert_eq!(seen[0].op_type, FileOperationType::Recycle);
    assert_eq!(seen[0].undo, Some(true));
    let members = seen[0].group_members.as_ref().expect("members");
    assert_eq!(members.len(), 1);
    assert_eq!(members[0].source, SOURCE);
    assert!(open_lines(&f).is_empty(), "it ended Committed");
}

// C#: Undo_WhenTheRestoreFails_LeavesAFailedUndoLineAndKeepsTheAction
#[test]
fn undo_when_the_restore_fails_leaves_a_failed_undo_line_and_keeps_the_action() {
    let (f, mut undo) = world();
    f.bin.set_default(BinMode::Fail);
    assert!(!undo.undo_last().succeeded);
    let open = open_lines(&f);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].state, JournalState::Failed);
    assert_eq!(open[0].undo, Some(true));
    assert!(undo.has_last_undo_action(), "still retryable");
}

// C#: Undo_FailedThenRetrySucceeds_LeavesNoPendingOrFailedLine
#[test]
fn undo_failed_then_retry_succeeds_leaves_no_pending_or_failed_line() {
    let (f, mut undo) = world();
    f.bin.set_default(BinMode::Fail);
    assert!(!undo.undo_last().succeeded);
    assert_eq!(open_lines(&f).len(), 1);

    f.bin.set_default(BinMode::Restore);
    let retry = undo.undo_last();

    assert!(retry.succeeded, "{:?}", retry.error_message);
    assert!(open_lines(&f).is_empty(), "the earlier Failed line is superseded");
    assert!(!undo.has_last_undo_action());
}

// C#: Undo_RepeatedFailures_KeepASingleFailedLine
#[test]
fn undo_repeated_failures_keep_a_single_failed_line() {
    let (f, mut undo) = world();
    f.bin.set_default(BinMode::Fail);
    for _ in 0..3 {
        assert!(!undo.undo_last().succeeded);
    }
    assert_eq!(open_lines(&f).len(), 1);
}

// C#: Undo_WhenTheBinThrows_IsJournaledFailed
#[test]
fn undo_when_the_bin_throws_is_journaled_failed() {
    let (f, mut undo) = world();
    f.bin.set_default(BinMode::Throw("shell unavailable".to_owned()));
    assert!(!undo.undo_last().succeeded);
    let open = open_lines(&f);
    assert_eq!(open.len(), 1);
    assert_eq!(open[0].state, JournalState::Failed);
    assert_eq!(open[0].source, SOURCE);
}

// C#: Undo_WhenTheJournalCannotBeWritten_NeverTouchesTheBin
#[test]
fn undo_when_the_journal_cannot_be_written_never_touches_the_bin() {
    let (f, mut undo) = world();
    f.fs.on_open_append(|_| Some(io::Error::other("journal unavailable")));
    assert!(!undo.undo_last().succeeded);
    assert_eq!(f.bin.restore_calls(), 0);
    assert!(undo.has_last_undo_action());
}

// C#: Undo_WhenAnotherFileSitsAtTheSource_WritesNoJournalLine
#[test]
fn undo_when_another_file_sits_at_the_source_writes_no_journal_line() {
    let (f, mut undo) = world();
    f.add(SOURCE, 12, write_time());
    assert!(!undo.undo_last().succeeded);
    assert_eq!(f.bin.restore_calls(), 0);
    assert!(open_lines(&f).is_empty());
}
