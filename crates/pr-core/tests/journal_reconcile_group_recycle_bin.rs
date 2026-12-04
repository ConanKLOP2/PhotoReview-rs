//! Port of `PhotoReview.Core.Tests/FileActions/JournalGroupRecycleBinReconcileTests.cs` (C# #546,
//! RP-RECONCILE-GROUP-BIN-01): a Prepared group Recycle is reconciled against the Recycle Bin; a line an older build
//! already committed is never re-judged. The bin is `FakeRecycleBin` (never the real one, AGENTS.md).

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_core::abstractions::RecycleBin;
use pr_core::app_paths::AppPaths;
use pr_core::file_actions::errors::{PENDING_UNCONFIRMED, SOURCE_STILL_EXISTS_AFTER_RECOVERY};
use pr_core::file_actions::journal::{AppendRetryDelay, OperationJournal, OperationJournalOptions};
use pr_core::file_actions::journal_line::{JournalDateTime, JournalEntry, JournalGroupMember};
use pr_core::model::{FileOperationType, JournalState};
use pr_core::time::{DateTimeUtc, TICKS_PER_SECOND};
use pr_test_support::{FakeClock, FakeFileSystem, FakeRecycleBin};

const JOURNAL: &str = r"C:\Users\test\AppData\Local\PhotoReview\Data\operations.jsonl";
const JPEG: &str = r"C:\photos\a.jpg";
const RAW: &str = r"C:\photos\a.cr2";

fn at(secs: i64) -> DateTimeUtc {
    let base = DateTimeUtc::parse_json("2026-11-30T00:00:00Z").expect("stamp").0;
    DateTimeUtc::from_ticks(base.ticks() + secs * TICKS_PER_SECOND).expect("stamp in range")
}

fn member(source: &str, size: i64, permanent: bool) -> JournalGroupMember {
    JournalGroupMember {
        source: source.to_owned(),
        destination: None,
        size,
        last_write_utc: JournalDateTime::utc(at(0)),
        permanent,
    }
}

fn group_line(state: JournalState, permanent_raw: bool) -> JournalEntry {
    JournalEntry {
        id: "g".to_owned(),
        op_type: FileOperationType::Recycle,
        state,
        source: JPEG.to_owned(),
        destination: None,
        size: 4,
        last_write_utc: JournalDateTime::utc(at(0)),
        timestamp_utc: JournalDateTime::utc(at(0)),
        error: None,
        error_code: None,
        permanent: None,
        undo: None,
        group_id: Some("capture-g".to_owned()),
        group_members: Some(vec![member(JPEG, 4, false), member(RAW, 8, permanent_raw)]),
    }
}

struct World {
    disk: Arc<FakeFileSystem>,
    bin: Arc<FakeRecycleBin>,
    asked: Arc<Mutex<Vec<PathBuf>>>,
    journal: OperationJournal,
}

impl World {
    fn new(wire_bin: bool) -> Self {
        let disk = Arc::new(FakeFileSystem::new());
        let bin = Arc::new(FakeRecycleBin::new(Arc::clone(&disk)));
        let asked = Arc::new(Mutex::new(Vec::new()));
        let seen = Arc::clone(&asked);
        bin.set_contains_hook(Some(Arc::new(move |path: &Path| {
            seen.lock().expect("lock").push(path.to_path_buf());
            None
        })));
        let mut paths = AppPaths::new(Path::new(r"C:\Users\test\AppData\Local"), None, false);
        paths.journal_file = JOURNAL.into();
        let delay: AppendRetryDelay = Arc::new(|_: Duration| {});
        let wired: Option<Arc<dyn RecycleBin>> = wire_bin.then(|| Arc::clone(&bin) as Arc<dyn RecycleBin>);
        let journal = OperationJournal::with_options(
            &paths,
            disk.clone(),
            Arc::new(FakeClock::at(at(60))),
            OperationJournalOptions {
                append_retry_delay: Some(delay),
                recycle_bin: wired,
                ..Default::default()
            },
        );
        Self {
            disk,
            bin,
            asked,
            journal,
        }
    }

    fn recycle(&self, path: &str, bytes: &[u8]) {
        self.disk.add_file_at(path, bytes, at(0));
        self.bin.send_to_recycle_bin(Path::new(path)).expect("recycle");
    }

    fn append(&self, entry: &JournalEntry) {
        self.journal.append(entry).expect("append");
    }

    fn reconcile(&self) -> Vec<JournalEntry> {
        self.journal.reconcile_pending_operations(None).expect("reconcile")
    }

    fn asked(&self) -> Vec<PathBuf> {
        self.asked.lock().expect("lock").clone()
    }

    fn states(&self) -> Vec<JournalState> {
        let mut states = Vec::new();
        self.journal
            .read_entries(&mut |entry| states.push(entry.state))
            .expect("read");
        states
    }
}

// C#: Reconcile_AllMembersGoneAndInBin_IsCommitted
#[test]
fn reconcile_all_members_gone_and_in_bin_is_committed() {
    let w = World::new(true);
    w.recycle(JPEG, b"jpeg");
    w.recycle(RAW, b"raw data");
    w.append(&group_line(JournalState::Prepared, false));
    let done = w.reconcile();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].state, JournalState::Committed);
    assert_eq!(w.asked().len(), 2);
}

// C#: Reconcile_AMemberGoneButNotInBin_IsFailedPendingUnconfirmed
#[test]
fn reconcile_a_member_gone_but_not_in_bin_is_failed_pending_unconfirmed() {
    let w = World::new(true);
    w.recycle(JPEG, b"jpeg");
    w.append(&group_line(JournalState::Prepared, false));
    let done = w.reconcile();
    assert_eq!(done.len(), 1);
    assert_eq!(done[0].state, JournalState::Failed);
    assert_eq!(done[0].error_code.as_deref(), Some(PENDING_UNCONFIRMED));
}

// C#: Reconcile_AMemberStillThere_KeepsTheSourceStillExistsCode
#[test]
fn reconcile_a_member_still_there_keeps_the_source_still_exists_code() {
    let w = World::new(true);
    w.recycle(JPEG, b"jpeg");
    w.disk.add_file_at(RAW, b"raw data", at(0));
    w.append(&group_line(JournalState::Prepared, false));
    let done = w.reconcile();
    assert_eq!(done[0].state, JournalState::Failed);
    assert_eq!(done[0].error_code.as_deref(), Some(SOURCE_STILL_EXISTS_AFTER_RECOVERY));
}

// C#: Reconcile_PermanentMemberIsNotLookedUpInTheBin
#[test]
fn reconcile_permanent_member_is_not_looked_up_in_the_bin() {
    let w = World::new(true);
    w.recycle(JPEG, b"jpeg");
    w.append(&group_line(JournalState::Prepared, true));
    let done = w.reconcile();
    assert_eq!(done[0].state, JournalState::Committed);
    assert_eq!(w.asked(), vec![PathBuf::from(JPEG)]);
}

// C#: Reconcile_WithoutABin_StaysAsBefore
#[test]
fn reconcile_without_a_bin_stays_as_before() {
    let w = World::new(false);
    w.append(&group_line(JournalState::Prepared, false));
    assert_eq!(w.reconcile()[0].state, JournalState::Committed);
}

// C#: Reconcile_BinCannotBeAsked_LeavesTheGroupPrepared
#[test]
fn reconcile_bin_cannot_be_asked_leaves_the_group_prepared() {
    let w = World::new(true);
    w.bin
        .set_contains_hook(Some(Arc::new(|_: &Path| Some(io::Error::other("shell unavailable")))));
    w.append(&group_line(JournalState::Prepared, false));
    assert!(w.reconcile().is_empty());
    assert_eq!(w.states(), vec![JournalState::Prepared]);
}

// C#: Repair_OfAnOlderBuildCommittedGroup_NeverAsksTheBin
#[test]
fn repair_of_an_older_build_committed_group_never_asks_the_bin() {
    let w = World::new(true); // nothing in the bin: the user emptied it since
    w.append(&group_line(JournalState::Prepared, false));
    let mut committed = group_line(JournalState::Committed, false);
    committed.timestamp_utc = JournalDateTime::utc(at(30));
    committed.group_id = None;
    committed.group_members = None;
    w.append(&committed);
    assert!(w.reconcile().is_empty());
    assert!(w.asked().is_empty());
    assert!(!w.states().contains(&JournalState::Failed));
}
