//! Port of `tests/PhotoReview.Core.Tests/FileActions/FileActionDataSafetyMutationTests.cs` (C# #552, `ff7e03aa`).
//!
//! Mutation-testing gaps in the data-safety checks of the file actions: re-proving a file right before a retry mutates
//! it, group Move compensation, dismissing a rename that changed nothing, group Recovery verdicts and when a failed undo
//! is dropped. Fakes only; the real Recycle Bin is never touched.
//!
//! One Rust test per C# fact and per C# theory row, so a failing row is named.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pr_core::abstractions::{Clock, FileSystem, RecycleBin};
use pr_core::app_paths::AppPaths;
use pr_core::catalog::types::CaptureGroup;
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::journal_line::{JournalDateTime, JournalEntry, JournalGroupMember};
use pr_core::file_actions::recovery_check::{RecoveryFileCheck, RecoveryVerdict};
use pr_core::file_actions::recovery_retry::{
    EnglishRecoveryRetryTexts, RecoveryRetryResult, RecoveryRetryService, RecoveryRetryTexts,
};
use pr_core::file_actions::rename::RenameRequest;
use pr_core::file_actions::service::{EnglishFileActionTexts, FileActionService, FileActionTexts};
use pr_core::file_actions::types::{CaptureGroupActionRequest, FileActionRequest, FileActionResult, UndoResult};
use pr_core::file_actions::undo::{EnglishUndoTexts, MoveOverride, UndoService};
use pr_core::model::{FileOperationType, JournalState};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_test_support::{FakeClock, FakeFileSystem, FakeRecycleBin, HookFileSystem};

use FileOperationType::{Copy, Move, Recycle};

const JPEG: &str = r"C:\photos\a.jpg";
const RAW: &str = r"C:\photos\a.cr2";
const MOVED_JPEG: &str = r"C:\photos\selected\a.jpg";
const RENAMED: &str = r"C:\photos\x.jpg";
const CONTENT: &str = "jpeg";
const LONGER_CONTENT: &str = "jpeg, edited";
const CONTENT_LEN: i64 = CONTENT.len() as i64;

/// C# `Stamp`: `2026-12-01T08:00:00Z`.
fn stamp() -> DateTimeUtc {
    DateTimeUtc::parse_json("2026-12-01T08:00:00Z")
        .expect("valid literal")
        .0
}

fn a_minute_later() -> DateTimeUtc {
    stamp()
        .checked_add_ticks(60 * pr_core::time::TICKS_PER_SECOND)
        .expect("in range")
}

fn add(disk: &FakeFileSystem, path: &str, text: &str, last_write: DateTimeUtc) {
    disk.add_file_at(path, text.as_bytes(), last_write);
}

/// Replaces `JPEG`, differing from the journaled file in size only or in write time only.
fn replace_jpeg(disk: &FakeFileSystem, size_only: bool) {
    if size_only {
        add(disk, JPEG, LONGER_CONTENT, stamp());
    } else {
        add(disk, JPEG, CONTENT, a_minute_later());
    }
}

/// The C# test class: disk, hooks, fixed clock, journal and the recording bin.
struct World {
    disk: Arc<FakeFileSystem>,
    hooks: Arc<HookFileSystem>,
    clock: Arc<FakeClock>,
    journal: Arc<OperationJournal>,
    bin: Arc<FakeRecycleBin>,
    /// Every path `send_to_recycle_bin` was asked for (C# `RecordingBin.Recycled`).
    recycled: Arc<Mutex<Vec<PathBuf>>>,
}

impl World {
    fn new() -> Self {
        let clock = Arc::new(FakeClock::at(stamp()));
        let disk = Arc::new(FakeFileSystem::with_clock(clock.clone()));
        let hooks = Arc::new(HookFileSystem::new(disk.clone()));
        let paths = AppPaths::new(Path::new(r"C:\Users\test\AppData\Local"), None, false);
        let journal = Arc::new(OperationJournal::new(&paths, hooks.clone(), clock.clone()));
        let bin = Arc::new(FakeRecycleBin::new(disk.clone()));
        let recycled = Arc::new(Mutex::new(Vec::new()));
        let record = recycled.clone();
        bin.set_send_hook(Some(Arc::new(move |path: &Path| {
            record.lock().expect("lock").push(path.to_path_buf());
            None
        })));
        Self {
            disk,
            hooks,
            clock,
            journal,
            bin,
            recycled,
        }
    }

    fn fs(&self) -> Arc<dyn FileSystem> {
        self.hooks.clone()
    }

    fn clock(&self) -> Arc<dyn Clock> {
        self.clock.clone()
    }

    fn bin(&self) -> Arc<dyn RecycleBin> {
        self.bin.clone()
    }

    fn exists(&self, path: &str) -> bool {
        self.disk.file_exists(Path::new(path))
    }

    fn service(&self) -> FileActionService {
        FileActionService::new(self.journal.clone(), self.fs(), self.clock(), self.bin())
    }

    fn failed_operations(&self) -> Vec<JournalEntry> {
        self.journal
            .read_pending_and_failed_operations()
            .expect("journal reads")
            .into_iter()
            .filter(|entry| entry.state == JournalState::Failed)
            .collect()
    }

    fn single_failed(&self) -> JournalEntry {
        let mut failed = self.failed_operations();
        assert_eq!(failed.len(), 1, "{failed:?}");
        failed.remove(0)
    }

    fn retry(&self, failed: &JournalEntry) -> RecoveryRetryResult {
        RecoveryRetryService::new(
            self.journal.clone(),
            self.fs(),
            self.clock(),
            Arc::new(EnglishRecoveryRetryTexts),
        )
        .with_recycle_bin(self.bin())
        .retry_move_or_copy(failed, false, &CancelToken::none())
        .expect("not cancelled")
    }

    /// C# `ReplaceJpegAfterPrepared`: replaces `JPEG` once, at the first journal append from now on.
    fn replace_jpeg_after_prepared(&self, size_only: bool) -> Arc<AtomicBool> {
        let done = Arc::new(AtomicBool::new(false));
        let flag = done.clone();
        let disk = self.disk.clone();
        self.hooks.set_open_append_hook(Some(Arc::new(move |_: &Path| {
            if !flag.swap(true, Ordering::SeqCst) {
                replace_jpeg(&disk, size_only);
            }
            None
        })));
        done
    }
}

fn entry(
    id: &str,
    op_type: FileOperationType,
    source: &str,
    destination: Option<&str>,
    group_members: Option<Vec<JournalGroupMember>>,
) -> JournalEntry {
    JournalEntry {
        id: id.to_owned(),
        op_type,
        state: JournalState::Failed,
        source: source.to_owned(),
        destination: destination.map(str::to_owned),
        size: CONTENT_LEN,
        last_write_utc: JournalDateTime::utc(stamp()),
        timestamp_utc: JournalDateTime::utc(stamp()),
        error: Some("x".to_owned()),
        error_code: None,
        permanent: None,
        undo: None,
        group_id: group_members.as_ref().map(|_| "capture".to_owned()),
        group_members,
    }
}

fn delete_member(source: &str) -> JournalGroupMember {
    JournalGroupMember {
        source: source.to_owned(),
        destination: None,
        size: CONTENT_LEN,
        last_write_utc: JournalDateTime::utc(stamp()),
        permanent: false,
    }
}

// ---- Recovery retry: the file is re-proved right before the mutation ----

fn retry_group_delete_member_replaced_after_prepared(size_only: bool) {
    let w = World::new();
    add(&w.disk, JPEG, CONTENT, stamp());
    w.journal
        .append(&entry(
            "group-delete",
            Recycle,
            JPEG,
            None,
            Some(vec![delete_member(JPEG)]),
        ))
        .expect("append");
    let failed = w.single_failed();
    let replaced = w.replace_jpeg_after_prepared(size_only);

    let result = w.retry(&failed);

    assert!(replaced.load(Ordering::SeqCst));
    assert!(!result.succeeded);
    assert!(w.recycled.lock().expect("lock").is_empty());
    assert!(w.exists(JPEG));
}

// C#: FileActionDataSafetyMutationTests.RetryAsync_GroupDeleteMemberReplacedAfterPrepared_IsNotRecycled (sizeOnly: true)
#[test]
fn retry_group_delete_member_replaced_after_prepared_is_not_recycled_size_only() {
    retry_group_delete_member_replaced_after_prepared(true);
}

// C#: FileActionDataSafetyMutationTests.RetryAsync_GroupDeleteMemberReplacedAfterPrepared_IsNotRecycled (sizeOnly: false)
#[test]
fn retry_group_delete_member_replaced_after_prepared_is_not_recycled_write_time_only() {
    retry_group_delete_member_replaced_after_prepared(false);
}

fn retry_source_replaced_after_prepared(operation: FileOperationType, size_only: bool) {
    let w = World::new();
    add(&w.disk, JPEG, CONTENT, stamp());
    w.journal
        .append(&entry("single", operation, JPEG, Some(MOVED_JPEG), None))
        .expect("append");
    let failed = w.single_failed();
    let replaced = w.replace_jpeg_after_prepared(size_only);

    let result = w.retry(&failed);

    assert!(replaced.load(Ordering::SeqCst));
    assert!(!result.succeeded);
    assert_eq!(result.message, EnglishRecoveryRetryTexts.core_recovery_source_changed());
    assert!(w.exists(JPEG));
    assert!(!w.exists(MOVED_JPEG));
}

// C#: FileActionDataSafetyMutationTests.RetryAsync_SourceReplacedAfterPrepared_IsNeitherMovedNorCopied (Move, sizeOnly: true)
#[test]
fn retry_source_replaced_after_prepared_is_neither_moved_nor_copied_move_size_only() {
    retry_source_replaced_after_prepared(Move, true);
}

// C#: FileActionDataSafetyMutationTests.RetryAsync_SourceReplacedAfterPrepared_IsNeitherMovedNorCopied (Move, sizeOnly: false)
#[test]
fn retry_source_replaced_after_prepared_is_neither_moved_nor_copied_move_write_time_only() {
    retry_source_replaced_after_prepared(Move, false);
}

// C#: FileActionDataSafetyMutationTests.RetryAsync_SourceReplacedAfterPrepared_IsNeitherMovedNorCopied (Copy, sizeOnly: true)
#[test]
fn retry_source_replaced_after_prepared_is_neither_moved_nor_copied_copy_size_only() {
    retry_source_replaced_after_prepared(Copy, true);
}

// C#: FileActionDataSafetyMutationTests.RetryAsync_SourceReplacedAfterPrepared_IsNeitherMovedNorCopied (Copy, sizeOnly: false)
#[test]
fn retry_source_replaced_after_prepared_is_neither_moved_nor_copied_copy_write_time_only() {
    retry_source_replaced_after_prepared(Copy, false);
}

// ---- Group Move compensation: a moved member that cannot be put back is counted ----

fn execute_group_moved_member_cannot_be_put_back(new_file_at_source: bool) {
    const FAILURE: &str = "simulated second-member failure";
    let w = World::new();
    add(&w.disk, JPEG, CONTENT, stamp());
    add(&w.disk, RAW, "raw data", stamp());
    let disk = w.disk.clone();
    w.hooks.set_move_hook(Some(Arc::new(move |source: &Path, _: &Path| {
        if source != Path::new(RAW) {
            return None;
        }
        if new_file_at_source {
            add(&disk, JPEG, LONGER_CONTENT, stamp());
        } else {
            disk.delete(Path::new(MOVED_JPEG)).expect("delete");
        }
        Some(io::Error::other(FAILURE))
    })));
    let mut request = CaptureGroupActionRequest::new(CaptureGroup::new(JPEG, RAW, None).expect("group"), Move);
    request.destination = Some("selected".to_owned());

    let result = w.service().execute_group(&request, &CancelToken::none());

    assert!(!result.succeeded);
    assert_eq!(
        result.error,
        Some(EnglishFileActionTexts.core_group_action_rollback_failed(FAILURE, 1))
    );
    w.single_failed();
}

// C#: FileActionDataSafetyMutationTests.ExecuteGroupAsync_MovedMemberCannotBePutBack_IsReportedAsRollbackFailure
// (newFileAtSource: true, a new file took the source path: both present)
#[test]
fn execute_group_moved_member_cannot_be_put_back_is_reported_as_rollback_failure_new_file_at_source() {
    execute_group_moved_member_cannot_be_put_back(true);
}

// C#: FileActionDataSafetyMutationTests.ExecuteGroupAsync_MovedMemberCannotBePutBack_IsReportedAsRollbackFailure
// (newFileAtSource: false, the moved file vanished: neither present)
#[test]
fn execute_group_moved_member_cannot_be_put_back_is_reported_as_rollback_failure_moved_file_vanished() {
    execute_group_moved_member_cannot_be_put_back(false);
}

// ---- A failed rename is dismissed only when it provably changed nothing ----

/// C# `FailRename`: renames `JPEG` to `x.jpg`; the move runs `during_rename` and then fails.
fn fail_rename(w: &World, during_rename: impl Fn() + Send + Sync + 'static) -> FileActionResult {
    add(&w.disk, JPEG, CONTENT, stamp());
    w.hooks.set_move_hook(Some(Arc::new(move |_: &Path, _: &Path| {
        during_rename();
        Some(io::Error::other("simulated rename failure"))
    })));
    let request = RenameRequest {
        source: JPEG.to_owned(),
        new_file_name: "x.jpg".to_owned(),
    };
    w.service().rename(&request, &CancelToken::none())
}

fn rename_fails_and_source_was_replaced(size_only: bool) {
    let w = World::new();
    let disk = w.disk.clone();

    let result = fail_rename(&w, move || replace_jpeg(&disk, size_only));

    assert!(!result.succeeded);
    w.single_failed();
}

// C#: FileActionDataSafetyMutationTests.RenameAsync_FailsAndSourceWasReplaced_StaysInRecovery (sizeOnly: true)
#[test]
fn rename_fails_and_source_was_replaced_stays_in_recovery_size_only() {
    rename_fails_and_source_was_replaced(true);
}

// C#: FileActionDataSafetyMutationTests.RenameAsync_FailsAndSourceWasReplaced_StaysInRecovery (sizeOnly: false)
#[test]
fn rename_fails_and_source_was_replaced_stays_in_recovery_write_time_only() {
    rename_fails_and_source_was_replaced(false);
}

// C#: FileActionDataSafetyMutationTests.RenameAsync_FailsAndTargetHoldsAFileWithTheSourceIdentity_StaysInRecovery
#[test]
fn rename_fails_and_target_holds_a_file_with_the_source_identity_stays_in_recovery() {
    let w = World::new();
    let disk = w.disk.clone();

    let result = fail_rename(&w, move || add(&disk, RENAMED, CONTENT, stamp()));

    assert!(!result.succeeded);
    w.single_failed();
}

fn rename_fails_and_an_unrelated_file_took_the_target(size_only: bool) {
    let w = World::new();
    let disk = w.disk.clone();

    let result = fail_rename(&w, move || {
        if size_only {
            add(&disk, RENAMED, LONGER_CONTENT, stamp());
        } else {
            add(&disk, RENAMED, CONTENT, a_minute_later());
        }
    });

    assert!(!result.succeeded);
    assert_eq!(w.failed_operations(), Vec::new());
    assert!(w.exists(JPEG));
}

// C#: FileActionDataSafetyMutationTests.RenameAsync_FailsAndAnUnrelatedFileTookTheTarget_IsDismissed (sizeOnly: true)
#[test]
fn rename_fails_and_an_unrelated_file_took_the_target_is_dismissed_size_only() {
    rename_fails_and_an_unrelated_file_took_the_target(true);
}

// C#: FileActionDataSafetyMutationTests.RenameAsync_FailsAndAnUnrelatedFileTookTheTarget_IsDismissed (sizeOnly: false)
#[test]
fn rename_fails_and_an_unrelated_file_took_the_target_is_dismissed_write_time_only() {
    rename_fails_and_an_unrelated_file_took_the_target(false);
}

// C#: FileActionDataSafetyMutationTests.RenameAsync_FailsAndTheSourceCannotBeInspected_StaysInRecoveryWithoutThrowing
#[test]
fn rename_fails_and_the_source_cannot_be_inspected_stays_in_recovery_without_throwing() {
    let w = World::new();
    let hooks = Arc::downgrade(&w.hooks);

    let result = fail_rename(&w, move || {
        let hooks = hooks.upgrade().expect("hooks alive");
        hooks.set_stat_hook(Some(Arc::new(|path: &Path| {
            (path == Path::new(JPEG)).then(|| io::Error::other("unreadable"))
        })));
    });

    assert!(!result.succeeded);
    w.single_failed();
}

// ---- Group Recovery verdicts ----

// C#: FileActionDataSafetyMutationTests.Check_DeleteGroupWithAnUnreadableMemberAndAPresentOne_IsNotRetryable
#[test]
fn check_delete_group_with_an_unreadable_member_and_a_present_one_is_not_retryable() {
    let w = World::new();
    add(&w.disk, JPEG, CONTENT, stamp());
    add(&w.disk, RAW, CONTENT, stamp());
    w.hooks.set_stat_hook(Some(Arc::new(|path: &Path| {
        (path == Path::new(JPEG)).then(|| io::Error::new(io::ErrorKind::PermissionDenied, "denied"))
    })));
    let group = entry(
        "group",
        Recycle,
        JPEG,
        None,
        Some(vec![delete_member(JPEG), delete_member(RAW)]),
    );

    let result = RecoveryFileCheck::new(w.fs()).check(&group);

    assert_eq!(result.verdict, RecoveryVerdict::NotRecycled);
}

// ---- A failed permanent delete never claims the file is gone ----

// C#: FileActionDataSafetyMutationTests.ExecuteAsync_PermanentDeleteFails_DoesNotReportPermanentlyDeleted
#[test]
fn execute_permanent_delete_fails_does_not_report_permanently_deleted() {
    let w = World::new();
    add(&w.disk, JPEG, CONTENT, stamp());
    w.bin.set_can_recycle(false);
    let attempts = Arc::new(Mutex::new(Vec::new()));
    let record = attempts.clone();
    w.bin.set_delete_permanently_hook(Some(Arc::new(move |path: &Path| {
        record.lock().expect("lock").push(path.to_path_buf());
        Some(io::Error::other("simulated delete failure"))
    })));
    let mut request = FileActionRequest::new(JPEG, Recycle);
    request.allow_permanent_delete = true;

    let result = w.service().execute(&request, &CancelToken::none());

    assert_eq!(*attempts.lock().expect("lock"), vec![PathBuf::from(JPEG)]);
    assert!(!result.succeeded);
    assert!(!result.permanently_deleted);
    assert!(w.exists(JPEG));
}

// ---- A failed undo is dropped only when the file is provably back at its source ----

/// C# `FailUndo`: undoes a registered Move of `JPEG`; the move override runs `moving` and returns its outcome.
fn fail_undo(
    w: &World,
    moving: impl Fn(&FakeFileSystem) -> io::Result<()> + Send + Sync + 'static,
) -> (UndoService, UndoResult) {
    add(&w.disk, MOVED_JPEG, CONTENT, stamp());
    let disk = w.disk.clone();
    let over: MoveOverride = Arc::new(move |_: &Path, _: &Path| moving(&disk));
    let mut undo = UndoService::new(w.journal.clone(), w.fs(), w.bin(), Arc::new(EnglishUndoTexts))
        .with_move_override(over)
        .with_clock(w.clock());
    undo.register(&FileActionResult::new(
        true,
        Move,
        JPEG,
        Some(MOVED_JPEG.to_owned()),
        CONTENT_LEN,
        stamp(),
        None,
    ));
    let result = undo.undo_last();
    (undo, result)
}

// C#: FileActionDataSafetyMutationTests.UndoLastAsync_MoveThrowsAfterReturningTheFile_StaysRetryable
#[test]
fn undo_last_move_throws_after_returning_the_file_stays_retryable() {
    let w = World::new();

    let (undo, result) = fail_undo(&w, |disk| {
        disk.move_file(Path::new(MOVED_JPEG), Path::new(JPEG))?;
        Err(io::Error::other("reported failure after the rename"))
    });

    assert!(w.exists(JPEG));
    assert!(!result.succeeded);
    assert!(undo.has_last_undo_action());
}

// C#: FileActionDataSafetyMutationTests.UndoLastAsync_VerificationFailsWithTheFileStillAtTheDestination_StaysRetryable
#[test]
fn undo_last_verification_fails_with_the_file_still_at_the_destination_stays_retryable() {
    let w = World::new();

    // A move that left its source behind.
    let (undo, result) = fail_undo(&w, |disk| disk.copy_file(Path::new(MOVED_JPEG), Path::new(JPEG)));

    assert!(w.exists(JPEG) && w.exists(MOVED_JPEG));
    assert!(!result.succeeded);
    assert!(undo.has_last_undo_action());
}

// C#: FileActionDataSafetyMutationTests.UndoLastAsync_VerificationFailsWithTheFileAtNeitherPath_StaysRetryable
#[test]
fn undo_last_verification_fails_with_the_file_at_neither_path_stays_retryable() {
    let w = World::new();

    let (undo, result) = fail_undo(&w, |disk| disk.delete(Path::new(MOVED_JPEG)));

    assert!(!w.exists(JPEG) && !w.exists(MOVED_JPEG));
    assert!(!result.succeeded);
    assert!(undo.has_last_undo_action());
}
