//! Rust-only (UI finding 101, no C# twin: C# `UndoService` drops the error, `_ = tx.Commit(out _)`): an undo that put the
//! files back but could not write its Committed line says so in `UndoResult::journal_error`. In-memory disk and fake bin
//! only (never the real Recycle Bin, AGENTS.md).

mod undo_support;

use pr_core::file_actions::types::UndoResult;
use pr_core::file_actions::undo::UndoService;
use pr_core::model::{FileOperationType, JournalState};
use undo_support::*;

const SOURCE: &str = r"C:\photos\a.jpg";
const MOVED: &str = r"C:\photos\Sorted\a.jpg";
const RAW: &str = r"C:\photos\a.cr2";
const MOVED_RAW: &str = r"C:\photos\Sorted\a.cr2";
const FAULT: &str = "journal unavailable";

#[derive(Debug, Clone, Copy)]
enum Kind {
    SingleMove,
    SingleRecycle,
    GroupMove,
    GroupRecycle,
}

const KINDS: [Kind; 4] = [
    Kind::SingleMove,
    Kind::SingleRecycle,
    Kind::GroupMove,
    Kind::GroupRecycle,
];

fn registered(kind: Kind) -> (Fixture, UndoService) {
    let f = Fixture::new();
    let mut undo = f.undo();
    let stamp = write_time();
    match kind {
        Kind::SingleMove => {
            f.add_bytes(MOVED, b"jpeg", stamp);
            undo.register(&single_result(
                true,
                FileOperationType::Move,
                SOURCE,
                Some(MOVED),
                4,
                stamp,
            ));
        }
        Kind::SingleRecycle => {
            undo.register(&single_result(true, FileOperationType::Recycle, SOURCE, None, 4, stamp));
        }
        Kind::GroupMove => {
            f.add_bytes(MOVED, b"jpeg", stamp);
            f.add_bytes(MOVED_RAW, b"raw data", stamp);
            let members = [
                member(SOURCE, Some(MOVED), 4, stamp, false),
                member(RAW, Some(MOVED_RAW), 8, stamp, false),
            ];
            undo.register_group(&group_result(FileOperationType::Move, "g", &members));
        }
        Kind::GroupRecycle => {
            let members = [
                member(SOURCE, None, 4, stamp, false),
                member(RAW, None, 8, stamp, false),
            ];
            undo.register_group(&group_result(FileOperationType::Recycle, "g", &members));
        }
    }
    (f, undo)
}

fn journal_states(f: &Fixture) -> Vec<JournalState> {
    let mut states = Vec::new();
    f.journal
        .read_entries(&mut |entry| states.push(entry.state))
        .expect("read journal");
    states
}

fn assert_files_back(f: &Fixture, kind: Kind, result: &UndoResult) {
    assert!(result.succeeded, "{kind:?}: {:?}", result.error_message);
    assert!(result.error_message.is_none(), "{kind:?}: {:?}", result.error_message);
    assert!(
        f.fs.disk().peek_stat(std::path::Path::new(SOURCE)).is_some(),
        "{kind:?}"
    );
    if matches!(kind, Kind::GroupMove | Kind::GroupRecycle) {
        assert!(f.fs.disk().peek_stat(std::path::Path::new(RAW)).is_some(), "{kind:?}");
    }
}

#[test]
fn undo_whose_committed_line_cannot_be_written_succeeds_and_reports_the_journal_error() {
    for kind in KINDS {
        let (f, mut undo) = registered(kind);
        // Append 1 is the Prepared line of the undo, append 2 its Committed line.
        f.fs.fail_appends_from(2, FAULT);

        let result = undo.undo_last();

        assert_files_back(&f, kind, &result);
        assert!(
            result.journal_error.as_deref().is_some_and(|e| e.contains(FAULT)),
            "{kind:?}: {:?}",
            result.journal_error
        );
        assert_eq!(journal_states(&f), vec![JournalState::Prepared], "{kind:?}");
        assert!(!undo.has_last_undo_action(), "{kind:?}: the undo is not offered again");
    }
}

#[test]
fn undo_whose_journal_is_written_reports_no_journal_error() {
    for kind in KINDS {
        let (f, mut undo) = registered(kind);

        let result = undo.undo_last();

        assert_files_back(&f, kind, &result);
        assert_eq!(result.journal_error, None, "{kind:?}");
        assert_eq!(
            journal_states(&f),
            vec![JournalState::Prepared, JournalState::Committed],
            "{kind:?}"
        );
    }
}
