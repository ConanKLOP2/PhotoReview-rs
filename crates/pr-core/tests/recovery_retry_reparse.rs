//! SECURITY-REVIEW-2026-12-03 `files-4`: a Recovery retry repeats the SEC-01 reparse-point containment check for a
//! destination inside the photo folder (new: neither C# `RecoveryRetryService` nor the first Rust port did). Fakes only.

use std::path::Path;
use std::sync::Arc;

use pr_core::abstractions::FileSystem;
use pr_core::app_paths::AppPaths;
use pr_core::file_actions::errors::{self, DESTINATION_OUTSIDE_SOURCE};
use pr_core::file_actions::journal::{EnglishJournalTexts, JournalTexts, OperationJournal, OperationJournalOptions};
use pr_core::file_actions::journal_line::{JournalDateTime, JournalEntry, JournalGroupMember};
use pr_core::file_actions::recovery_retry::{EnglishRecoveryRetryTexts, RecoveryRetryResult, RecoveryRetryService};
use pr_core::model::{FileOperationType, JournalState};
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_test_support::{FakeClock, FakeFileSystem, HookFileSystem};

const SOURCE: &str = r"C:\photos\a.jpg";
const PARTNER: &str = r"C:\photos\a.cr2";
const SUB: &str = r"C:\photos\sub";
const DEST: &str = r"C:\photos\sub\a.jpg";
const PARTNER_DEST: &str = r"C:\photos\sub\a.cr2";
const CONTENT: &[u8] = b"photo";

struct World {
    disk: Arc<FakeFileSystem>,
    fs: Arc<HookFileSystem>,
    journal: Arc<OperationJournal>,
    clock: Arc<FakeClock>,
}

fn stamp() -> DateTimeUtc {
    DateTimeUtc::parse_json("2026-09-18T12:00:00Z").unwrap().0
}

fn world() -> World {
    let clock = Arc::new(FakeClock::at(stamp()));
    let disk = Arc::new(FakeFileSystem::with_clock(clock.clone()));
    disk.add_file_at(SOURCE, CONTENT, stamp());
    disk.add_file_at(PARTNER, CONTENT, stamp());
    let fs = Arc::new(HookFileSystem::new(disk.clone()));
    let paths = AppPaths {
        journal_file: r"C:\data\operations.jsonl".into(),
        ..AppPaths::new(Path::new(r"C:\data"), None, false)
    };
    let journal = Arc::new(OperationJournal::with_options(
        &paths,
        fs.clone(),
        clock.clone(),
        OperationJournalOptions::default(),
    ));
    World {
        disk,
        fs,
        journal,
        clock,
    }
}

fn failed(op_type: FileOperationType, source: &str, destination: &str) -> JournalEntry {
    JournalEntry {
        id: "op".to_owned(),
        op_type,
        state: JournalState::Failed,
        source: source.to_owned(),
        destination: Some(destination.to_owned()),
        size: CONTENT.len() as i64,
        last_write_utc: JournalDateTime::utc(stamp()),
        timestamp_utc: JournalDateTime::utc(stamp()),
        error: Some("Previous error".to_owned()),
        error_code: None,
        permanent: None,
        undo: None,
        group_id: None,
        group_members: None,
    }
}

fn failed_group(op_type: FileOperationType) -> JournalEntry {
    let member = |source: &str, destination: &str| JournalGroupMember {
        source: source.to_owned(),
        destination: Some(destination.to_owned()),
        size: CONTENT.len() as i64,
        last_write_utc: JournalDateTime::utc(stamp()),
        permanent: false,
    };
    JournalEntry {
        group_id: Some("g".to_owned()),
        group_members: Some(vec![member(SOURCE, DEST), member(PARTNER, PARTNER_DEST)]),
        ..failed(op_type, SOURCE, DEST)
    }
}

fn retry(world: &World, entry: &JournalEntry) -> RecoveryRetryResult {
    world.journal.append(entry).expect("seed append");
    RecoveryRetryService::new(
        world.journal.clone(),
        world.fs.clone(),
        world.clock.clone(),
        Arc::new(EnglishRecoveryRetryTexts),
    )
    .retry_move_or_copy(entry, false, &CancelToken::none())
    .expect("not cancelled")
}

fn outside_source_text() -> String {
    errors::text(DESTINATION_OUTSIDE_SOURCE, &|key| EnglishJournalTexts.localized(key)).expect("known code")
}

fn assert_refused(world: &World, result: &RecoveryRetryResult) {
    assert!(!result.succeeded, "{result:?}");
    assert_eq!(result.message, outside_source_text());
    assert_eq!(
        result.entry.as_ref().and_then(|entry| entry.error_code.as_deref()),
        Some(DESTINATION_OUTSIDE_SOURCE)
    );
    for kept in [SOURCE, PARTNER] {
        assert!(world.disk.file_exists(Path::new(kept)), "{kept} stays");
    }
    for refused in [DEST, PARTNER_DEST] {
        assert!(!world.disk.file_exists(Path::new(refused)), "{refused} is not created");
    }
}

#[test]
fn retry_single_into_a_subfolder_swapped_for_a_junction_is_refused() {
    for op_type in [FileOperationType::Move, FileOperationType::Copy] {
        let world = world();
        world.fs.add_reparse_point(SUB, r"D:\elsewhere");

        let result = retry(&world, &failed(op_type, SOURCE, DEST));

        assert_refused(&world, &result);
    }
}

#[test]
fn retry_group_into_a_subfolder_swapped_for_a_junction_is_refused() {
    for op_type in [FileOperationType::Move, FileOperationType::Copy] {
        let world = world();
        world.fs.add_reparse_point(SUB, r"D:\elsewhere");

        let result = retry(&world, &failed_group(op_type));

        assert_refused(&world, &result);
    }
}

#[test]
fn retry_into_an_ordinary_subfolder_still_succeeds() {
    let world = world();

    let result = retry(&world, &failed(FileOperationType::Move, SOURCE, DEST));

    assert!(result.succeeded, "{result:?}");
    assert!(world.disk.file_exists(Path::new(DEST)));
}

#[test]
fn retry_into_a_junction_that_stays_inside_the_photo_folder_still_succeeds() {
    let world = world();
    world.fs.add_reparse_point(SUB, r"C:\photos\real");

    let result = retry(&world, &failed(FileOperationType::Copy, SOURCE, DEST));

    assert!(result.succeeded, "{result:?}");
}

#[test]
fn retry_to_an_absolute_folder_outside_the_photo_folder_is_not_checked() {
    let world = world();
    let destination = r"D:\Backup\a.jpg";
    world.fs.add_reparse_point(r"D:\Backup", r"E:\somewhere");

    let result = retry(&world, &failed(FileOperationType::Move, SOURCE, destination));

    assert!(result.succeeded, "{result:?}");
}
