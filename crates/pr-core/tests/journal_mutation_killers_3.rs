//! Tests (part 3) for `file_actions/journal.rs` (append, torn tail, readers, reverse tail reader, `append_if*`).
//! `FakeFileSystem` only: no real disk, no Recycle Bin, no sleeps.

use std::sync::Arc;

use pr_core::app_paths::AppPaths;
use pr_core::file_actions::journal::{OperationJournal, REVERSE_READ_INITIAL_WINDOW};
use pr_core::file_actions::journal_line::{JournalDateTime, JournalEntry};
use pr_core::model::{FileOperationType, JournalState};
use pr_core::time::DateTimeUtc;
use pr_test_support::{FakeClock, FakeFileSystem};

fn base() -> DateTimeUtc {
    DateTimeUtc::parse_json("2026-09-25T00:00:00Z")
        .expect("base stamp parses")
        .0
}

fn fake_paths() -> AppPaths {
    AppPaths::new(std::path::Path::new(r"C:\Users\test\AppData\Local"), None, false)
}

fn entry(id: &str, state: JournalState, op: FileOperationType) -> JournalEntry {
    JournalEntry {
        id: id.to_owned(),
        op_type: op,
        state,
        source: format!(r"C:\photos\{id}.jpg"),
        destination: Some(format!(r"C:\sel\{id}.jpg")),
        size: 5,
        last_write_utc: JournalDateTime::utc(base()),
        timestamp_utc: JournalDateTime::utc(base()),
        error: None,
        error_code: None,
        permanent: None,
        undo: None,
        group_id: None,
        group_members: None,
    }
}

fn rig() -> (Arc<FakeClock>, Arc<FakeFileSystem>, OperationJournal) {
    let clock = Arc::new(FakeClock::at(base()));
    let fs = Arc::new(FakeFileSystem::with_clock(clock.clone()));
    let journal = OperationJournal::new(&fake_paths(), fs.clone(), clock.clone());
    (clock, fs, journal)
}

// The Debug output of `OperationJournal` is not empty.
#[test]
fn operation_journal_debug_names_the_type_the_path_and_the_compaction_flag() {
    let (_clock, _fs, journal) = rig();
    let text = format!("{journal:?}");
    assert!(text.contains("OperationJournal"), "{text}");
    assert!(text.contains("operations.jsonl"), "{text}");
    assert!(text.contains("compaction: false"), "{text}");
}

fn seed_journal(fs: &FakeFileSystem, lines: &[String]) {
    let mut text = String::new();
    for line in lines {
        text.push_str(line);
        text.push_str("\r\n");
    }
    fs.add_file(fake_paths().journal_file, text.as_bytes());
}

// Window widening of read_committed_moves_reverse: a journal over 1 MiB whose five committed moves sit at the head behind
// filler needs several widening passes and must still return all five.
#[test]
fn read_committed_moves_big_journal_with_moves_only_at_the_head_widens_until_it_finds_them() {
    let (_clock, fs, journal) = rig();
    let mut lines: Vec<String> = Vec::new();
    for i in 0..5 {
        lines.push(entry(&format!("mv{i}"), JournalState::Committed, FileOperationType::Move).to_line());
    }
    let filler = entry("filler", JournalState::Prepared, FileOperationType::Copy).to_line();
    let mut total: usize = lines.iter().map(|l| l.len() + 2).sum();
    while total < 1_100_000 {
        total += filler.len() + 2;
        lines.push(filler.clone());
    }
    seed_journal(&fs, &lines);
    let moves = journal.read_committed_moves().expect("read committed moves");
    let ids: Vec<&str> = moves.iter().map(|e| e.id.as_str()).collect();
    assert_eq!(ids, ["mv0", "mv1", "mv2", "mv3", "mv4"]);
}

// `REVERSE_READ_INITIAL_WINDOW` is pinned to the C# 256 * 1024: the window only sizes the first reverse read, so results do not depend on it.
#[test]
fn reverse_read_initial_window_is_256_kib() {
    assert_eq!(REVERSE_READ_INITIAL_WINDOW, 262_144);
}
