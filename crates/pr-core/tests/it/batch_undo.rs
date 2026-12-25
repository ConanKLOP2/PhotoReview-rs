//! Batch undo: several finished actions as one Ctrl+Z level, undone one per call. Rust-only, no C# counterpart. Fakes
//! only (never the real Recycle Bin, AGENTS.md).

use crate::undo_support;

use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pr_core::abstractions::{FileStat, RecycleBin, RestoreSession};
use pr_core::file_actions::journal_line::JournalGroupMember;
use pr_core::file_actions::types::{CaptureGroupActionResult, CaptureGroupMemberResult, FileActionResult, UndoResult};
use pr_core::file_actions::undo::{BatchUndoItem, EnglishUndoTexts, FileActionGate, UndoService};
use pr_core::model::FileOperationType;
use pr_core::time::DateTimeUtc;
use pr_test_support::FakeRecycleBin;
use undo_support::*;

const SIZE: usize = 10;

fn original(name: &str) -> String {
    format!(r"C:\photos\{name}")
}

fn sorted(name: &str) -> String {
    format!(r"C:\sorted\{name}")
}

/// A finished single Move of `name`: the file is in `sorted`.
fn moved(f: &Fixture, name: &str) -> FileActionResult {
    f.add(&sorted(name), SIZE, write_time());
    single_result(
        true,
        FileOperationType::Move,
        &original(name),
        Some(&sorted(name)),
        10,
        write_time(),
    )
}

/// A finished single Recycle of `name` (the scripted bin puts it back).
fn recycled(name: &str) -> FileActionResult {
    single_result(
        true,
        FileOperationType::Recycle,
        &original(name),
        None,
        10,
        write_time(),
    )
}

/// A finished capture-group Move of `<stem>.jpg` and `<stem>.cr2`.
fn moved_pair(f: &Fixture, stem: &str) -> CaptureGroupActionResult {
    let members: Vec<JournalGroupMember> = ["jpg", "cr2"]
        .iter()
        .map(|extension| {
            let name = format!("{stem}.{extension}");
            f.add(&sorted(&name), SIZE, write_time());
            member(&original(&name), Some(&sorted(&name)), 10, write_time(), false)
        })
        .collect();
    group_result(FileOperationType::Move, stem, &members)
}

/// One Ctrl+Z over the batch, as the app runs it.
fn ctrl_z(undo: &mut UndoService) -> Vec<UndoResult> {
    let count = undo.pending_batch().unwrap_or(0);
    let results = (0..count).filter_map(|_| undo.undo_batch_next()).collect();
    undo.end_batch_undo();
    results
}

fn sources(results: &[UndoResult]) -> Vec<String> {
    results.iter().map(|result| result.source.clone()).collect()
}

fn assert_no_open_journal_line(f: &Fixture) {
    assert!(read_pending_and_failed_operations(&f.journal).is_empty());
}

#[test]
fn all_actions_of_a_batch_return_newest_first() {
    let f = Fixture::new();
    let mut undo = f.undo();
    let first = moved(&f, "a.jpg");
    let second = recycled("b.jpg");
    let third = moved_pair(&f, "c");
    let taken = undo.register_batch(&[
        BatchUndoItem::Single(&first),
        BatchUndoItem::Single(&second),
        BatchUndoItem::Group(&third),
    ]);
    assert_eq!(taken, 3);
    assert_eq!(undo.pending_batch(), Some(3));

    let results = ctrl_z(&mut undo);

    assert!(results.iter().all(|result| result.succeeded), "{results:?}");
    assert_eq!(
        sources(&results),
        [original("c.jpg"), original("b.jpg"), original("a.jpg")]
    );
    for name in ["a.jpg", "b.jpg", "c.jpg", "c.cr2"] {
        assert!(f.exists(&original(name)), "{name}");
    }
    assert_eq!(undo.pending_batch(), None);
    assert!(!undo.has_last_undo_action());
    assert!(undo.undo_batch_next().is_none());
    assert!(undo.move_history().is_empty());
    assert_eq!(undo.move_fingerprint_count(), 0);
    assert_no_open_journal_line(&f);
}

#[test]
fn a_batch_has_one_identity_until_it_is_gone() {
    let f = Fixture::new();
    let mut undo = f.undo();
    let results = [recycled("a.jpg"), recycled("b.jpg")];
    let items: Vec<BatchUndoItem<'_>> = results.iter().map(BatchUndoItem::Single).collect();
    undo.register(&recycled("older.jpg"));
    let single = undo.last_undo_action_identity();

    undo.register_batch(&items);
    let batch = undo.last_undo_action_identity();
    assert!(undo.has_last_undo_action());
    assert!(batch.is_some() && batch != single);

    assert!(undo.undo_batch_next().is_some_and(|result| result.succeeded));
    assert_eq!(undo.last_undo_action_identity(), batch, "stable while undone");

    undo.register_batch(&items);
    assert_ne!(undo.last_undo_action_identity(), batch, "new for each batch");
}

#[test]
fn a_later_single_action_replaces_the_batch() {
    let f = Fixture::new();
    let mut undo = f.undo();
    let batch = [recycled("a.jpg"), recycled("b.jpg")];
    let items: Vec<BatchUndoItem<'_>> = batch.iter().map(BatchUndoItem::Single).collect();

    undo.register_batch(&items);
    let copy = single_result(
        true,
        FileOperationType::Copy,
        &original("x.jpg"),
        Some(&sorted("x.jpg")),
        10,
        write_time(),
    );
    undo.register(&copy);
    assert_eq!(undo.pending_batch(), Some(2), "a Copy is not undoable");

    undo.register(&recycled("later.jpg"));
    assert_eq!(undo.pending_batch(), None);
    assert_eq!(undo.undo_last().source, original("later.jpg"));
    assert!(!undo.has_last_undo_action());

    undo.register_batch(&items);
    undo.register_group(&moved_pair(&f, "p"));
    assert_eq!(undo.pending_batch(), None);
    assert_eq!(undo.undo_last().source, original("p.jpg"));
}

#[test]
fn undo_last_takes_the_newest_action_of_a_pending_batch() {
    let f = Fixture::new();
    let mut undo = f.undo();
    let results = [recycled("a.jpg"), recycled("b.jpg")];
    let items: Vec<BatchUndoItem<'_>> = results.iter().map(BatchUndoItem::Single).collect();
    undo.register_batch(&items);

    let result = undo.undo_last();

    assert!(result.succeeded, "{result:?}");
    assert_eq!(result.source, original("b.jpg"));
    assert_eq!(undo.pending_batch(), Some(1));
}

#[test]
fn a_batch_with_nothing_to_undo_keeps_the_old_action() {
    let f = Fixture::new();
    let mut undo = f.undo();
    undo.register(&recycled("older.jpg"));
    let before = undo.last_undo_action_identity();
    let failed = single_result(
        false,
        FileOperationType::Recycle,
        &original("a.jpg"),
        None,
        10,
        write_time(),
    );

    assert_eq!(undo.register_batch(&[BatchUndoItem::Single(&failed)]), 0);
    assert_eq!(undo.register_batch(&[]), 0);

    assert_eq!(undo.pending_batch(), None);
    assert_eq!(undo.last_undo_action_identity(), before);
}

#[test]
fn one_failure_does_not_stop_the_others_and_is_retried_by_the_next_undo() {
    let f = Fixture::new();
    let mut undo = f.undo();
    let results = [recycled("a.jpg"), recycled("b.jpg"), recycled("c.jpg")];
    let items: Vec<BatchUndoItem<'_>> = results.iter().map(BatchUndoItem::Single).collect();
    undo.register_batch(&items);
    f.bin.set_mode_for(&original("b.jpg"), BinMode::Fail);

    let first = ctrl_z(&mut undo);

    assert_eq!(
        first.iter().map(|result| result.succeeded).collect::<Vec<_>>(),
        [true, false, true]
    );
    assert_eq!(undo.pending_batch(), Some(1));
    assert!(f.exists(&original("a.jpg")) && f.exists(&original("c.jpg")));

    f.bin.clear_modes();
    let second = ctrl_z(&mut undo);

    assert_eq!(sources(&second), [original("b.jpg")]);
    assert!(second[0].succeeded, "{second:?}");
    assert_eq!(undo.pending_batch(), None);
    assert_no_open_journal_line(&f);
}

#[test]
fn a_retryable_failure_waits_behind_the_other_actions() {
    let f = Fixture::new();
    let mut undo = f.undo();
    let results = [recycled("a.jpg"), recycled("b.jpg")];
    let items: Vec<BatchUndoItem<'_>> = results.iter().map(BatchUndoItem::Single).collect();
    undo.register_batch(&items);
    f.bin.set_mode_for(&original("b.jpg"), BinMode::Fail);

    assert_eq!(undo.undo_batch_next().map(|r| r.source), Some(original("b.jpg")));
    assert_eq!(undo.undo_batch_next().map(|r| r.source), Some(original("a.jpg")));
    assert_eq!(undo.undo_batch_next().map(|r| r.source), Some(original("b.jpg")));
    assert_eq!(undo.pending_batch(), Some(1));
}

#[test]
fn a_partly_deleted_pair_brings_back_the_deleted_file_only() {
    let f = Fixture::new();
    let mut undo = f.undo();
    f.add(&original("p.cr2"), SIZE, write_time());
    let jpg = member(&original("p.jpg"), None, 10, write_time(), false);
    let raw = member(&original("p.cr2"), None, 10, write_time(), false);
    let pair = CaptureGroupActionResult::new(
        false,
        false,
        FileOperationType::Recycle,
        "p",
        None,
        vec![completed(&jpg), CaptureGroupMemberResult::new(raw, false, false)],
        Some("locked".to_owned()),
    );
    assert_eq!(undo.register_batch(&[BatchUndoItem::Group(&pair)]), 1);

    let results = ctrl_z(&mut undo);

    assert!(results[0].succeeded, "{results:?}");
    assert_eq!(f.bin.calls(), [original("p.jpg")]);
    assert!(f.exists(&original("p.jpg")));
    assert_eq!(undo.pending_batch(), None);
}

#[test]
fn an_existing_file_is_never_overwritten() {
    let f = Fixture::new();
    let mut undo = f.undo();
    let move_result = moved(&f, "a.jpg");
    let recycle_result = recycled("b.jpg");
    undo.register_batch(&[
        BatchUndoItem::Single(&move_result),
        BatchUndoItem::Single(&recycle_result),
    ]);
    f.add_bytes(&original("a.jpg"), b"new a", write_time());
    f.add_bytes(&original("b.jpg"), b"new b", write_time());

    let results = ctrl_z(&mut undo);

    assert!(results.iter().all(|result| !result.succeeded), "{results:?}");
    assert_eq!(f.disk.file_content(original("a.jpg")), Some(b"new a".to_vec()));
    assert_eq!(f.disk.file_content(original("b.jpg")), Some(b"new b".to_vec()));
    assert!(f.exists(&sorted("a.jpg")));
    assert_eq!(f.bin.restore_calls(), 0);
    assert_eq!(undo.pending_batch(), Some(2));
    assert!(
        undo.move_history().is_empty(),
        "a pair is on the history only while undone"
    );
}

#[test]
fn an_older_move_stays_in_the_history() {
    let f = Fixture::new();
    let mut undo = f.undo();
    let older = moved(&f, "older.jpg");
    undo.register(&older);
    let newer = moved(&f, "a.jpg");
    undo.register_batch(&[BatchUndoItem::Single(&newer)]);

    assert!(ctrl_z(&mut undo)[0].succeeded);

    assert_eq!(undo.move_history(), [(original("older.jpg"), sorted("older.jpg"))]);
    assert_eq!(undo.move_fingerprint_count(), 1);
    assert!(f.exists(&sorted("older.jpg")));
    assert!(undo.undo_move().succeeded);
    assert!(f.exists(&original("older.jpg")));
}

#[test]
fn a_photo_rated_into_its_jpeg_after_the_move_comes_back() {
    let f = Fixture::new();
    let mut undo = f.undo();
    let result = moved(&f, "a.jpg");
    undo.register_batch(&[BatchUndoItem::Single(&result)]);
    let stat = |length, last_write_utc| FileStat { length, last_write_utc };
    let later = plus_secs(write_time(), 60);
    f.add(&sorted("a.jpg"), 14, later);
    undo.rewrite_log()
        .note(&sorted("a.jpg"), stat(10, write_time()), stat(14, later));

    let results = ctrl_z(&mut undo);

    assert!(results[0].succeeded, "{results:?}");
    assert_eq!(f.size_of(&original("a.jpg")), 14);
}

#[test]
fn a_file_that_returns_with_the_wrong_size_is_reported_as_returned_unverified() {
    let f = Fixture::new();
    let mut undo = f.undo();
    let single = moved(&f, "a.jpg");
    let pair = moved_pair(&f, "c");
    undo.register_batch(&[BatchUndoItem::Single(&single), BatchUndoItem::Group(&pair)]);
    // Moves 1 and 2 bring the pair back, move 3 the single photo: the last file of each is rewritten on arrival.
    for (nth, name) in [(2, "c.cr2"), (3, "a.jpg")] {
        f.fs.after_move(
            nth,
            vec![Action::Add {
                path: original(name),
                size: 3,
                stamp: write_time(),
            }],
        );
    }

    let results = ctrl_z(&mut undo);

    assert!(results.iter().all(|result| !result.succeeded), "{results:?}");
    assert_eq!(results[0].returned_unverified, [original("c.cr2")]);
    assert_eq!(results[1].returned_unverified, [original("a.jpg")]);
}

#[test]
fn two_partly_failing_pairs_each_close_their_own_failed_line() {
    let f = Fixture::new();
    let mut undo = f.undo();
    let a = moved_pair(&f, "a");
    let b = moved_pair(&f, "b");
    undo.register_batch(&[BatchUndoItem::Group(&a), BatchUndoItem::Group(&b)]);
    f.fs.fail_move_of(&sorted("a.cr2"), "locked");
    f.fs.fail_move_of(&sorted("b.cr2"), "locked");

    let first = ctrl_z(&mut undo);

    assert!(first.iter().all(|result| !result.succeeded), "{first:?}");
    assert_eq!(undo.pending_batch(), Some(2));
    assert_eq!(read_failed_operations(&f.journal).len(), 2);

    f.fs.reset_step();
    let second = ctrl_z(&mut undo);

    assert!(second.iter().all(|result| result.succeeded), "{second:?}");
    for name in ["a.jpg", "a.cr2", "b.jpg", "b.cr2"] {
        assert!(f.exists(&original(name)), "{name}");
    }
    assert_no_open_journal_line(&f);
}

#[test]
fn a_panic_keeps_the_whole_batch() {
    let f = Fixture::new();
    let mut undo = f.undo();
    let older = moved(&f, "older.jpg");
    undo.register(&older);
    let results = [moved(&f, "a.jpg"), moved(&f, "b.jpg")];
    let items: Vec<BatchUndoItem<'_>> = results.iter().map(BatchUndoItem::Single).collect();
    undo.register_batch(&items);
    let identity = undo.last_undo_action_identity();
    f.fs.on_move(|_, _| panic!("simulated crash"));

    assert!(catch_unwind(AssertUnwindSafe(|| undo.undo_batch_next())).is_err());

    assert_eq!(undo.pending_batch(), Some(2));
    assert_eq!(undo.last_undo_action_identity(), identity);
    assert_eq!(undo.move_history(), [(original("older.jpg"), sorted("older.jpg"))]);
    assert!(!undo.is_busy());

    f.fs.reset_step();
    let after = ctrl_z(&mut undo);
    assert_eq!(sources(&after), [original("a.jpg"), original("b.jpg")]);
    assert!(after.iter().all(|result| result.succeeded), "{after:?}");
}

#[test]
fn a_busy_gate_rejects_and_keeps_the_order() {
    let f = Fixture::new();
    let gate = TestGate::new();
    let mut undo = f.undo().with_gate(gate.clone());
    let results = [recycled("a.jpg"), recycled("b.jpg")];
    let items: Vec<BatchUndoItem<'_>> = results.iter().map(BatchUndoItem::Single).collect();
    undo.register_batch(&items);
    let hold = gate.try_begin().expect("gate is free");

    let rejected = undo.undo_batch_next().expect("a batch is pending");

    assert!(rejected.rejected && !rejected.succeeded);
    assert_eq!(undo.pending_batch(), Some(2));
    assert_eq!(f.bin.restore_calls(), 0);
    hold.release();
    assert_eq!(undo.undo_batch_next().map(|r| r.source), Some(original("b.jpg")));
}

/// A batch of recycled files over a bin that offers sessions.
fn recycled_batch(f: &Fixture, names: &[&str]) -> (Arc<FakeRecycleBin>, UndoService) {
    let bin = Arc::new(FakeRecycleBin::new(Arc::clone(&f.disk)));
    bin.set_restore_sessions(true);
    let results: Vec<FileActionResult> = names
        .iter()
        .map(|name| {
            f.add(&original(name), SIZE, write_time());
            bin.send_to_recycle_bin(Path::new(&original(name))).expect("fake bin");
            recycled(name)
        })
        .collect();
    let items: Vec<BatchUndoItem<'_>> = results.iter().map(BatchUndoItem::Single).collect();
    let mut undo = UndoService::new(
        Arc::clone(&f.journal),
        f.fs.clone(),
        bin.clone(),
        Arc::new(EnglishUndoTexts),
    );
    undo.register_batch(&items);
    (bin, undo)
}

#[test]
fn one_restore_session_serves_a_batch_and_end_batch_undo_closes_it() {
    let f = Fixture::new();
    let (bin, mut undo) = recycled_batch(&f, &["a.jpg", "b.jpg", "c.jpg"]);

    assert!(undo.undo_batch_next().is_some_and(|result| result.succeeded));
    assert_eq!((bin.sessions_opened(), bin.sessions_open()), (1, 1));
    assert!(undo.undo_batch_next().is_some_and(|result| result.succeeded));
    assert_eq!((bin.sessions_opened(), bin.sessions_open()), (1, 1), "reused");
    undo.end_batch_undo();
    assert_eq!(bin.sessions_open(), 0);

    assert!(undo.undo_batch_next().is_some_and(|result| result.succeeded));
    assert_eq!(bin.sessions_opened(), 2);
    assert_eq!(bin.sessions_open(), 0, "the finished batch holds nothing");
}

#[test]
fn a_failed_restore_closes_the_session() {
    let f = Fixture::new();
    let (bin, mut undo) = recycled_batch(&f, &["a.jpg", "b.jpg"]);
    bin.set_restore_hook(Some(Arc::new(|_| Some(std::io::Error::other("shell failed")))));

    assert!(undo.undo_batch_next().is_some_and(|result| !result.succeeded));

    assert_eq!((bin.sessions_opened(), bin.sessions_open()), (1, 0));
    assert_eq!(undo.pending_batch(), Some(2));
}

#[test]
fn a_single_action_opens_no_restore_session() {
    let f = Fixture::new();
    let (bin, mut undo) = recycled_batch(&f, &["a.jpg", "b.jpg"]);
    f.add(&original("c.jpg"), SIZE, write_time());
    bin.send_to_recycle_bin(Path::new(&original("c.jpg")))
        .expect("fake bin");
    undo.register(&recycled("c.jpg"));

    assert!(undo.undo_last().succeeded);

    assert_eq!(bin.sessions_opened(), 0);
}

/// Counts the restores made outside a session; a session talks to the fake bin directly.
struct DirectCounter {
    bin: Arc<FakeRecycleBin>,
    direct: AtomicUsize,
}

impl DirectCounter {
    fn direct(&self) -> usize {
        self.direct.load(Ordering::SeqCst)
    }
}

impl RecycleBin for DirectCounter {
    fn send_to_recycle_bin(&self, path: &Path) -> io::Result<()> {
        self.bin.send_to_recycle_bin(path)
    }

    fn try_restore(&self, path: &Path, size: u64, last_write_utc: DateTimeUtc) -> io::Result<bool> {
        self.direct.fetch_add(1, Ordering::SeqCst);
        self.bin.try_restore(path, size, last_write_utc)
    }

    fn restore_session(&self) -> Option<Box<dyn RestoreSession>> {
        self.bin.restore_session()
    }
}

/// A finished group Delete of `names`, all in the returned bin. `carried`: its sidecars are restored leniently.
fn deleted_group(f: &Fixture, bin: &FakeRecycleBin, names: &[&str], carried: bool) -> CaptureGroupActionResult {
    let members: Vec<JournalGroupMember> = names
        .iter()
        .map(|name| {
            f.add(&original(name), SIZE, write_time());
            bin.send_to_recycle_bin(Path::new(&original(name))).expect("fake bin");
            member(&original(name), None, 10, write_time(), false)
        })
        .collect();
    let mut result = group_result(FileOperationType::Recycle, names[0], &members);
    result.companions = carried.then(Box::default);
    result
}

fn session_bin(f: &Fixture, sessions: bool) -> (Arc<DirectCounter>, UndoService) {
    let bin = Arc::new(FakeRecycleBin::new(Arc::clone(&f.disk)));
    bin.set_restore_sessions(sessions);
    let counter = Arc::new(DirectCounter {
        bin,
        direct: AtomicUsize::new(0),
    });
    let undo = UndoService::new(
        Arc::clone(&f.journal),
        f.fs.clone(),
        counter.clone(),
        Arc::new(EnglishUndoTexts),
    );
    (counter, undo)
}

/// The most sessions that were alive at any journal append.
fn sessions_at_appends(f: &Fixture, bin: &Arc<FakeRecycleBin>) -> Arc<AtomicUsize> {
    let most = Arc::new(AtomicUsize::new(0));
    let (seen, bin) = (Arc::clone(&most), Arc::clone(bin));
    f.fs.on_open_append(move |_| {
        seen.fetch_max(bin.sessions_open(), Ordering::SeqCst);
        None
    });
    most
}

fn fail_restore_of(bin: &FakeRecycleBin, name: &str) {
    let failing = original(name);
    bin.set_restore_hook(Some(Arc::new(move |path: &Path| {
        (path == Path::new(&failing)).then(|| io::Error::other("shell failed"))
    })));
}

#[test]
fn a_group_undo_of_several_files_shares_one_restore_session() {
    let f = Fixture::new();
    let (counter, mut undo) = session_bin(&f, true);
    let names = ["a.jpg", "a.cr2", "a.xmp"];
    undo.register_group(&deleted_group(&f, &counter.bin, &names, true));
    let open_at_appends = sessions_at_appends(&f, &counter.bin);

    let result = undo.undo_last();

    assert!(result.succeeded, "{result:?}");
    assert_eq!((counter.bin.sessions_opened(), counter.bin.sessions_open()), (1, 0));
    assert_eq!(counter.direct(), 0);
    assert_eq!(counter.bin.restore_calls().len(), 3);
    assert_eq!(open_at_appends.load(Ordering::SeqCst), 0);
    assert!(names.iter().all(|name| f.exists(&original(name))));
    assert_no_open_journal_line(&f);
}

#[test]
fn a_group_undo_of_a_pair_shares_one_restore_session() {
    let f = Fixture::new();
    let (counter, mut undo) = session_bin(&f, true);
    undo.register_group(&deleted_group(&f, &counter.bin, &["a.jpg", "a.cr2"], false));

    let result = undo.undo_last();

    assert!(result.succeeded, "{result:?}");
    assert_eq!((counter.bin.sessions_opened(), counter.bin.sessions_open()), (1, 0));
    assert_eq!(counter.direct(), 0);
    assert_eq!(counter.bin.restore_calls().len(), 2);
}

#[test]
fn a_group_undo_without_sessions_restores_file_by_file() {
    let f = Fixture::new();
    let (counter, mut undo) = session_bin(&f, false);
    undo.register_group(&deleted_group(&f, &counter.bin, &["a.jpg", "a.cr2"], false));

    assert!(undo.undo_last().succeeded);

    assert_eq!(counter.bin.sessions_opened(), 0);
    assert_eq!(counter.direct(), 2);
}

#[test]
fn a_group_with_one_file_left_to_restore_opens_no_session() {
    let f = Fixture::new();
    let (counter, mut undo) = session_bin(&f, true);
    undo.register_group(&deleted_group(&f, &counter.bin, &["a.jpg", "a.cr2"], false));
    // The first file was put back by hand.
    f.add(&original("a.jpg"), SIZE, write_time());

    let result = undo.undo_last();

    assert!(result.succeeded, "{result:?}");
    assert_eq!(counter.bin.sessions_opened(), 0);
    assert_eq!(counter.direct(), 1);
}

#[test]
fn a_sidecar_that_fails_drops_the_session_and_the_next_file_opens_another() {
    let f = Fixture::new();
    let (counter, mut undo) = session_bin(&f, true);
    let names = ["a.jpg", "a.xmp", "a.acr"];
    undo.register_group(&deleted_group(&f, &counter.bin, &names, true));
    fail_restore_of(&counter.bin, "a.xmp");

    let result = undo.undo_last();

    assert!(result.succeeded, "{result:?}");
    assert_eq!((counter.bin.sessions_opened(), counter.bin.sessions_open()), (2, 0));
    assert_eq!(counter.direct(), 0);
    assert!(f.exists(&original("a.jpg")) && f.exists(&original("a.acr")));
    assert!(!f.exists(&original("a.xmp")));
    assert_no_open_journal_line(&f);
}

#[test]
fn a_failed_group_undo_is_the_same_with_and_without_sessions() {
    let run = |sessions: bool| {
        let f = Fixture::new();
        let (counter, mut undo) = session_bin(&f, sessions);
        undo.register_group(&deleted_group(&f, &counter.bin, &["a.jpg", "a.cr2"], false));
        fail_restore_of(&counter.bin, "a.cr2");
        let open_at_appends = sessions_at_appends(&f, &counter.bin);

        let failed = undo.undo_last();

        assert!(!failed.succeeded, "{failed:?}");
        assert_eq!(counter.bin.sessions_open(), 0);
        assert_eq!(open_at_appends.load(Ordering::SeqCst), 0);
        assert!(undo.has_last_undo_action());
        let lines: Vec<_> = read_failed_operations(&f.journal)
            .into_iter()
            .map(|line| (line.source, line.group_members))
            .collect();
        let binned = counter.bin.binned_paths();

        counter.bin.set_restore_hook(None);
        let retried = undo.undo_last();
        assert!(retried.succeeded, "{retried:?}");
        assert_eq!(counter.bin.sessions_open(), 0);
        assert_no_open_journal_line(&f);
        (failed, lines, binned, retried)
    };

    assert_eq!(run(true), run(false));
}

#[test]
fn a_batch_of_groups_uses_only_its_own_session() {
    let f = Fixture::new();
    let (counter, mut undo) = session_bin(&f, true);
    let first = deleted_group(&f, &counter.bin, &["a.jpg", "a.cr2"], false);
    let second = deleted_group(&f, &counter.bin, &["b.jpg", "b.cr2"], false);
    undo.register_batch(&[BatchUndoItem::Group(&first), BatchUndoItem::Group(&second)]);

    assert!(undo.undo_batch_next().is_some_and(|result| result.succeeded));
    assert_eq!((counter.bin.sessions_opened(), counter.bin.sessions_open()), (1, 1));
    assert!(undo.undo_batch_next().is_some_and(|result| result.succeeded));

    assert_eq!((counter.bin.sessions_opened(), counter.bin.sessions_open()), (1, 0));
    assert_eq!(counter.direct(), 0);
}
