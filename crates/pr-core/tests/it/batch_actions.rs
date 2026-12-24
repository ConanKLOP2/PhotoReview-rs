//! Tests for `pr_core::file_actions::batch` (Rust-only, multi-select plan S3). Nothing touches the real Recycle Bin.

use crate::common_file_actions;

use std::io;
use std::path::Path;
use std::sync::Arc;

use common_file_actions::{Fixture, fail_journal_append_nth, last_write_plus, pattern_bytes, single};
use pr_core::abstractions::FileSystem;
use pr_core::catalog::types::CaptureGroup;
use pr_core::file_actions::batch::{
    BatchExclusion, BatchItem, BatchOutcome, BatchPlan, BatchStop, BatchTarget, SIDECAR_ALLOWANCE_BYTES, stop_after,
};
use pr_core::file_actions::journal_line::{JournalDateTime, JournalEntry, JournalGroupMember};
use pr_core::file_actions::types::{
    CaptureGroupActionRequest, CaptureGroupActionResult, CaptureGroupMemberResult, FileActionResult,
};
use pr_core::model::FileOperationType;
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;

use FileOperationType::{Copy, Move, Recycle};

const ONE: &str = r"C:\photos\one.jpg";
const TWO: &str = r"C:\photos\two.jpg";
const JPEG: &str = r"C:\photos\pair.jpg";
const RAW: &str = r"C:\photos\pair.cr3";
const RAW_XMP: &str = r"C:\photos\pair.xmp";

fn photo(path: &str) -> BatchTarget {
    BatchTarget {
        source: path.to_owned(),
        group: None,
    }
}

fn pair() -> BatchTarget {
    BatchTarget {
        source: JPEG.to_owned(),
        group: Some(CaptureGroup::new(JPEG, RAW, None).expect("valid capture group")),
    }
}

fn carrying() -> Fixture {
    let mut fx = Fixture::new();
    fx.service = fx.service.with_carry_sidecars(Arc::new(|| true));
    fx
}

fn plan(fx: &Fixture, targets: Vec<BatchTarget>, operation: FileOperationType, destination: Option<&str>) -> BatchPlan {
    fx.service
        .plan_batch(targets, operation, destination.map(str::to_owned), &CancelToken::none())
}

fn run(fx: &Fixture, plan: &BatchPlan, item: &BatchItem) -> BatchOutcome {
    fx.service
        .execute_batch_item(plan.operation, plan.destination.as_deref(), item)
}

fn run_all(fx: &Fixture, plan: &BatchPlan) -> Vec<BatchOutcome> {
    plan.items.iter().map(|item| run(fx, plan, item)).collect()
}

fn succeeded(outcome: &BatchOutcome) -> bool {
    match outcome {
        BatchOutcome::Single(result) => result.succeeded,
        BatchOutcome::Group(result) => result.succeeded,
        BatchOutcome::Changed => false,
    }
}

fn refused_and_persisted(outcome: &BatchOutcome) -> (bool, bool) {
    match outcome {
        BatchOutcome::Single(result) => (result.journal_refused, result.journal_persisted),
        BatchOutcome::Group(result) => (result.journal_refused, result.journal_persisted),
        BatchOutcome::Changed => (false, true),
    }
}

#[test]
fn plan_batch_lists_the_files_and_leaves_out_missing_photos() {
    let fx = Fixture::new();
    fx.add_file(ONE, 10);
    fx.add_file(JPEG, 20);
    let targets = vec![photo(ONE), photo(TWO), pair()];

    let plan = plan(&fx, targets, Recycle, None);

    assert_eq!(plan.items.len(), 2);
    assert_eq!(
        plan.files, 2,
        "the missing partner of the pair is not a file of the batch"
    );
    assert_eq!(plan.excluded, [(TWO.to_owned(), BatchExclusion::Missing)]);
    assert!(!plan.sidecars_travel);
    assert_eq!(plan.bin_overflow, None);
    assert!(fx.journal_lines().is_empty(), "planning writes nothing");
}

#[test]
fn plan_batch_with_a_cancelled_token_is_empty() {
    let fx = Fixture::new();
    fx.add_file(ONE, 10);
    let stop = CancelToken::new();
    stop.cancel();

    let plan = fx
        .service
        .plan_batch(vec![photo(ONE), photo(TWO)], Recycle, None, &stop);

    assert!(plan.items.is_empty() && plan.excluded.is_empty());
}

#[test]
fn plan_batch_pair_with_one_file_on_a_drive_without_a_bin_is_left_out() {
    let fx = Fixture::new();
    fx.add_file(ONE, 10);
    fx.add_file(JPEG, 20);
    fx.add_file(RAW, 30);
    fx.bin.set_no_bin_roots(&[RAW]);

    let plan = plan(&fx, vec![pair(), photo(ONE)], Recycle, None);

    assert_eq!(plan.excluded, [(JPEG.to_owned(), BatchExclusion::NoRecycleBin)]);
    assert_eq!(plan.items.len(), 1);
}

#[test]
fn plan_batch_taken_name_is_left_out_and_never_overwritten() {
    let fx = Fixture::new();
    fx.add_file(ONE, 10);
    fx.add_file(JPEG, 20);
    fx.add_file(RAW, 30);
    fx.add_file(r"C:\photos\sel\pair.cr3", 5);

    let plan = plan(&fx, vec![photo(ONE), pair()], Move, Some("sel"));
    assert_eq!(plan.excluded, [(JPEG.to_owned(), BatchExclusion::NameTaken)]);

    // The name of the other photo is taken only after planning.
    fx.add_file(r"C:\photos\sel\one.jpg", 3);
    let outcomes = run_all(&fx, &plan);

    assert!(matches!(&outcomes[..], [BatchOutcome::Single(result)] if !result.succeeded));
    assert!(fx.file_exists(ONE));
    assert_eq!(fx.content(r"C:\photos\sel\one.jpg"), Some(pattern_bytes(3)));
    assert_eq!(stop_after(&outcomes[0]), None, "the other photos still run");
}

#[test]
fn plan_batch_identical_sidecar_at_the_destination_keeps_the_photo_and_a_different_one_does_not() {
    const AT_DESTINATION: &str = r"C:\photos\sel\pair.xmp";
    for identical in [true, false] {
        let fx = carrying();
        for path in [JPEG, RAW, RAW_XMP] {
            fx.add_file(path, 10);
        }
        // Same length either way: only the bytes tell them apart.
        let existing = if identical { pattern_bytes(10) } else { vec![b'z'; 10] };
        fx.add_file_bytes(AT_DESTINATION, &existing, last_write_plus(0));
        let group = CaptureGroup::new(JPEG, RAW, Some(RAW_XMP.to_owned())).expect("valid capture group");
        let target = BatchTarget {
            source: JPEG.to_owned(),
            group: Some(group),
        };

        let plan = plan(&fx, vec![target], Move, Some("sel"));

        if identical {
            assert!(plan.excluded.is_empty(), "{:?}", plan.excluded);
            assert!(succeeded(&run(&fx, &plan, &plan.items[0])));
            assert!(!fx.file_exists(JPEG) && !fx.file_exists(RAW));
        } else {
            assert_eq!(plan.excluded, [(JPEG.to_owned(), BatchExclusion::NameTaken)]);
            assert!(plan.items.is_empty());
        }
        assert_eq!(fx.content(AT_DESTINATION), Some(existing));
    }
}

#[test]
fn plan_batch_same_name_twice_keeps_only_the_first() {
    let fx = Fixture::new();
    fx.add_file(r"C:\a\x.jpg", 10);
    fx.add_file(r"C:\b\X.JPG", 10);
    let targets = vec![photo(r"C:\a\x.jpg"), photo(r"C:\b\X.JPG")];

    let plan = plan(&fx, targets, Copy, Some(r"D:\out"));

    assert_eq!(plan.items.len(), 1);
    assert_eq!(
        plan.excluded,
        [(r"C:\b\X.JPG".to_owned(), BatchExclusion::SameNameInBatch)]
    );
}

#[test]
fn plan_batch_bin_overflow_is_the_sum_of_all_photos() {
    let fx = Fixture::new();
    fx.add_file(ONE, 60);
    fx.add_file(TWO, 60);
    fx.bin.set_capacity(r"C:\", 100);

    assert_eq!(plan(&fx, vec![photo(ONE)], Recycle, None).bin_overflow, None);
    let both = plan(&fx, vec![photo(ONE), photo(TWO)], Recycle, None);
    assert_eq!(both.bin_overflow.as_deref(), Some(ONE));
}

#[test]
fn plan_batch_bin_overflow_keeps_room_for_travelling_sidecars() {
    let fx = carrying();
    fx.add_file(ONE, 60);
    fx.bin.set_capacity(r"C:\", SIDECAR_ALLOWANCE_BYTES);

    let plan = plan(&fx, vec![photo(ONE)], Recycle, None);

    assert!(plan.sidecars_travel);
    assert_eq!(plan.bin_overflow.as_deref(), Some(ONE));
}

#[test]
fn plan_batch_bin_room_for_sidecars_is_one_mebibyte_per_photo() {
    const NEEDED: u64 = 60 + 1_048_576;
    for (capacity, overflow) in [(NEEDED, None), (NEEDED - 1, Some(ONE))] {
        let fx = carrying();
        fx.add_file(ONE, 60);
        fx.bin.set_capacity(r"C:\", capacity);

        let plan = plan(&fx, vec![photo(ONE)], Recycle, None);

        assert_eq!(plan.bin_overflow.as_deref(), overflow, "{capacity}");
    }
}

#[test]
fn plan_batch_bin_room_is_the_real_size_of_large_sidecars() {
    const SIDECAR: usize = 2 * 1_048_576;
    const NEEDED: u64 = 60 + 2 * 1_048_576;
    for (capacity, overflow) in [(NEEDED, None), (NEEDED - 1, Some(ONE))] {
        let fx = carrying();
        fx.add_file(ONE, 60);
        fx.add_file(r"C:\photos\one.acr", SIDECAR);
        // Beside no selected photo: it stays, and takes no room.
        fx.add_file(r"C:\photos\other.acr", SIDECAR);
        fx.bin.set_capacity(r"C:\", capacity);

        let plan = plan(&fx, vec![photo(ONE)], Recycle, None);

        assert_eq!(plan.bin_overflow.as_deref(), overflow, "{capacity}");
    }
}

#[test]
fn plan_batch_bin_room_counts_a_sidecar_two_photos_share_once() {
    const RAW_ONE: &str = r"C:\photos\one.cr3";
    // The sidecar once for the first photo, and the allowance for the second.
    const NEEDED: u64 = 60 + 60 + 2 * 1_048_576 + 1_048_576;
    let fx = carrying();
    fx.add_file(ONE, 60);
    fx.add_file(RAW_ONE, 60);
    fx.add_file(r"C:\photos\one.xmp", 2 * 1_048_576);
    fx.bin.set_capacity(r"C:\", NEEDED);

    let plan = plan(&fx, vec![photo(ONE), photo(RAW_ONE)], Recycle, None);

    assert_eq!(plan.bin_overflow, None);
}

#[test]
fn plan_batch_only_a_delete_that_carries_sidecars_ignores_an_unreadable_sidecar() {
    let cases = [
        (true, Recycle, RAW_XMP, true),
        (false, Recycle, RAW_XMP, false),
        (true, Recycle, RAW, false),
        (true, Move, RAW_XMP, false),
    ];
    for (carries, operation, unreadable, runs) in cases {
        let fx = if carries { carrying() } else { Fixture::new() };
        for path in [JPEG, RAW, RAW_XMP] {
            fx.add_file(path, 10);
        }
        fx.hooks.set_stat_hook(Some(Arc::new(move |path: &Path| {
            (path == Path::new(unreadable)).then(|| io::Error::other("access denied"))
        })));
        let group = CaptureGroup::new(JPEG, RAW, Some(RAW_XMP.to_owned())).expect("valid capture group");
        let target = BatchTarget {
            source: JPEG.to_owned(),
            group: Some(group),
        };

        let plan = plan(&fx, vec![target], operation, Some("sel"));

        let case = (carries, operation, unreadable);
        if runs {
            assert!(plan.excluded.is_empty(), "{case:?}: {:?}", plan.excluded);
            assert_eq!(plan.files, 2, "{case:?}");
        } else {
            assert_eq!(plan.excluded, [(JPEG.to_owned(), BatchExclusion::Missing)], "{case:?}");
            assert!(plan.items.is_empty(), "{case:?}");
        }
    }
}

#[test]
fn execute_batch_item_pair_with_a_partner_still_missing_runs() {
    let fx = Fixture::new();
    fx.add_file(JPEG, 20);
    let plan = plan(&fx, vec![pair()], Recycle, None);

    let outcome = run(&fx, &plan, &plan.items[0]);

    assert!(succeeded(&outcome), "{outcome:?}");
    assert!(!fx.file_exists(JPEG));
}

#[test]
fn execute_batch_item_sidecar_that_appeared_after_planning_stops_the_photo() {
    let fx = carrying();
    fx.add_file(JPEG, 20);
    fx.add_file(RAW, 30);
    let group = CaptureGroup::new(JPEG, RAW, Some(RAW_XMP.to_owned())).expect("valid capture group");
    let target = BatchTarget {
        source: JPEG.to_owned(),
        group: Some(group),
    };
    let plan = plan(&fx, vec![target], Recycle, None);
    fx.add_file(RAW_XMP, 5);

    let outcome = run(&fx, &plan, &plan.items[0]);

    assert_eq!(outcome, BatchOutcome::Changed);
    assert!(fx.file_exists(JPEG) && fx.file_exists(RAW) && fx.file_exists(RAW_XMP));
}

#[test]
fn execute_batch_item_file_changed_after_planning_is_not_touched() {
    let fx = Fixture::new();
    fx.add_file(ONE, 10);
    fx.add_file(JPEG, 20);
    let plan = plan(&fx, vec![photo(ONE), pair()], Recycle, None);
    fx.add_file_bytes(ONE, &pattern_bytes(10), last_write_plus(1));
    fx.add_file(RAW, 30);

    let outcomes = run_all(&fx, &plan);

    assert_eq!(outcomes, [BatchOutcome::Changed, BatchOutcome::Changed]);
    assert!(fx.file_exists(ONE) && fx.file_exists(JPEG) && fx.file_exists(RAW));
    assert!(fx.journal_lines().is_empty());
}

#[test]
fn execute_batch_item_refused_prepared_line_touches_no_file() {
    let cases: [(Fixture, &[&str], BatchTarget); 3] = [
        (Fixture::new(), &[ONE], photo(ONE)),
        (carrying(), &[RAW, RAW_XMP], photo(RAW)),
        (Fixture::new(), &[JPEG, RAW], pair()),
    ];
    for (fx, files, target) in cases {
        for path in files {
            fx.add_file(path, 10);
        }
        let plan = plan(&fx, vec![target], Recycle, None);
        fail_journal_append_nth(&fx, 1, "disk full");

        let outcome = run(&fx, &plan, &plan.items[0]);

        assert_eq!(refused_and_persisted(&outcome), (true, true), "{files:?}");
        assert_eq!(stop_after(&outcome), Some(BatchStop::JournalRefused), "{files:?}");
        assert!(files.iter().all(|path| fx.file_exists(path)), "{files:?}");
        assert!(fx.bin.recycled().is_empty(), "{files:?}");
    }
}

#[test]
fn execute_batch_item_lost_committed_line_stops() {
    let fx = Fixture::new();
    fx.add_file(ONE, 10);
    let plan = plan(&fx, vec![photo(ONE)], Recycle, None);
    fail_journal_append_nth(&fx, 2, "disk full");

    let outcome = run(&fx, &plan, &plan.items[0]);

    assert_eq!(refused_and_persisted(&outcome), (false, false));
    assert_eq!(stop_after(&outcome), Some(BatchStop::JournalLineLost));
}

#[test]
fn execute_batch_item_failed_delete_that_lost_the_file_stops() {
    let fx = Fixture::new();
    fx.add_file(ONE, 10);
    let plan = plan(&fx, vec![photo(ONE)], Recycle, None);
    let disk = fx.disk.clone();
    fx.bin.set_send_hook(Some(Arc::new(move |path: &Path| {
        disk.delete(path)
            .err()
            .or_else(|| Some(io::Error::other("shell failed")))
    })));

    let outcome = run(&fx, &plan, &plan.items[0]);

    assert_eq!(stop_after(&outcome), Some(BatchStop::SourceGone));
}

#[test]
fn execute_batch_item_busy_gate_runs_nothing() {
    let fx = Fixture::new();
    fx.add_file(ONE, 10);
    let plan = plan(&fx, vec![photo(ONE)], Recycle, None);
    let gate = fx.service.try_begin();
    assert!(gate.is_some());

    let outcome = run(&fx, &plan, &plan.items[0]);

    assert_eq!(stop_after(&outcome), Some(BatchStop::Busy));
    assert!(fx.file_exists(ONE));
    assert!(fx.journal_lines().is_empty());
}

#[test]
fn execute_batch_item_never_deletes_permanently() {
    let fx = Fixture::new();
    fx.add_file(ONE, 10);
    fx.add_file(JPEG, 20);
    fx.add_file(RAW, 30);
    let plan = plan(&fx, vec![photo(ONE), pair()], Recycle, None);
    // The bin goes away between the plan and the run.
    fx.bin.set_no_bin_roots(&[r"C:\"]);

    let outcomes = run_all(&fx, &plan);

    assert_eq!(outcomes.len(), 2);
    assert!(fx.bin.permanently_deleted().is_empty());
    assert!(fx.file_exists(ONE) && fx.file_exists(JPEG) && fx.file_exists(RAW));
}

/// The journal without the ids, which are new on every run.
fn lines_without_ids(fx: &Fixture) -> Vec<JournalEntry> {
    let mut entries = fx.journal_entries();
    for entry in &mut entries {
        entry.id.clear();
        entry.group_id = entry.group_id.as_ref().map(|_| String::new());
    }
    entries
}

#[test]
fn execute_batch_item_writes_the_same_journal_lines_as_single_actions() {
    for (operation, destination) in [(Recycle, None), (Move, Some("sel")), (Copy, Some("sel"))] {
        let (batch, plain) = (Fixture::new(), Fixture::new());
        for fx in [&batch, &plain] {
            fx.add_file(ONE, 10);
            fx.add_file(JPEG, 20);
            fx.add_file(RAW, 30);
        }

        let plan = plan(&batch, vec![photo(ONE), pair()], operation, destination);
        run_all(&batch, &plan);
        plain.run(&single(ONE, operation, destination));
        let group = CaptureGroup::new(JPEG, RAW, None).expect("valid capture group");
        let mut request = CaptureGroupActionRequest::new(group, operation);
        request.destination = destination.map(str::to_owned);
        plain.run_group(&request);

        assert_eq!(lines_without_ids(&batch).len(), 4, "{operation:?}");
        assert_eq!(lines_without_ids(&batch), lines_without_ids(&plain), "{operation:?}");
    }
}

#[test]
fn stop_after_successful_photos_lets_the_batch_go_on() {
    for (operation, destination) in [(Recycle, None), (Move, Some("sel"))] {
        let fx = Fixture::new();
        fx.add_file(ONE, 10);
        fx.add_file(JPEG, 20);
        fx.add_file(RAW, 30);
        let plan = plan(&fx, vec![photo(ONE), pair()], operation, destination);

        let outcomes = run_all(&fx, &plan);

        assert_eq!(outcomes.len(), 2, "{operation:?}");
        for outcome in &outcomes {
            assert!(succeeded(outcome), "{operation:?}: {outcome:?}");
            assert_eq!(stop_after(outcome), None, "{operation:?}");
        }
    }
}

fn failed_single() -> FileActionResult {
    FileActionResult::new(false, Move, ONE, None, 0, DateTimeUtc::MIN, None)
}

fn failed_group(operation: FileOperationType, source_exists: bool, destination_exists: bool) -> BatchOutcome {
    let member = JournalGroupMember {
        source: JPEG.to_owned(),
        destination: None,
        size: 1,
        last_write_utc: JournalDateTime::utc(DateTimeUtc::MIN),
        permanent: false,
    };
    let state = CaptureGroupMemberResult {
        source_exists,
        destination_exists,
        ..CaptureGroupMemberResult::new(member, !source_exists, false)
    };
    BatchOutcome::Group(CaptureGroupActionResult::new(
        false,
        false,
        operation,
        "g",
        None,
        vec![state],
        None,
    ))
}

#[test]
fn stop_after_names_the_reason_or_lets_the_batch_go_on() {
    let single = |change: fn(&mut FileActionResult)| {
        let mut result = failed_single();
        change(&mut result);
        stop_after(&BatchOutcome::Single(result))
    };
    assert_eq!(single(|_| {}), None);
    assert_eq!(single(|r| r.rejected = true), Some(BatchStop::Busy));
    assert_eq!(single(|r| r.journal_refused = true), Some(BatchStop::JournalRefused));
    assert_eq!(
        single(|r| r.journal_persisted = false),
        Some(BatchStop::JournalLineLost)
    );
    assert_eq!(single(|r| r.source_removed = true), Some(BatchStop::SourceGone));
    assert_eq!(
        single(|r| r.rollback_incomplete = true),
        Some(BatchStop::RollbackIncomplete)
    );

    assert_eq!(stop_after(&BatchOutcome::Changed), None);
    assert_eq!(stop_after(&failed_group(Move, true, false)), None);
    assert_eq!(
        stop_after(&failed_group(Move, false, true)),
        Some(BatchStop::SourceGone)
    );
    assert_eq!(
        stop_after(&failed_group(Recycle, false, false)),
        Some(BatchStop::SourceGone)
    );
    // A member that could not be inspected after a failed Delete may well be gone.
    let mut unknown = failed_group(Recycle, false, false);
    if let BatchOutcome::Group(result) = &mut unknown {
        result.members[0].state_known = false;
    }
    assert_eq!(stop_after(&unknown), Some(BatchStop::SourceGone));
    assert_eq!(
        stop_after(&failed_group(Copy, true, true)),
        Some(BatchStop::RollbackIncomplete)
    );
}
