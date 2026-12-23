//! R4a result fields (`docs/LIGHTROOM-PLAN.md`, Rust-only): the journal outcome, the companions report, `rejected`,
//! `permanently_deleted` and `skipped_missing` that the action results carry, and the photo path `find_companions`
//! reports. Every journal fault is made by the in-memory disk; the Recycle Bin is a fake (never the real one).

use crate::common_file_actions;
use crate::undo_support;

use std::io;
use std::path::Path;
use std::sync::Arc;

use common_file_actions::{Fixture, fail_journal_append_nth, group, single};
use pr_core::file_actions::companions::find_companions;
use pr_core::file_actions::rename::RenameRequest;
use pr_core::file_actions::types::UndoResult;
use pr_core::file_actions::undo::UndoService;
use pr_core::model::{FileOperationType, JournalState};
use pr_core::sync::CancelToken;
use pr_test_support::FakeFileSystem;
use undo_support::{Fixture as UndoFixture, group_result, member, single_result, write_time};

use FileOperationType::{Copy, Move, Recycle};

const PHOTO: &str = r"C:\photos\IMG_0001.JPG";
const XMP: &str = r"C:\photos\IMG_0001.xmp";
const ACR: &str = r"C:\photos\IMG_0001.acr";
const RAW: &str = r"C:\photos\IMG_0001.CR3";
const FAULT: &str = "journal unavailable";

/// A fixture whose service carries sidecars, with the photo and its `.xmp` and `.acr` on disk.
fn carrying() -> Fixture {
    let mut fx = Fixture::new();
    fx.service = fx.service.with_carry_sidecars(Arc::new(|| true));
    fx.add_file(PHOTO, 40);
    fx.add_file(XMP, 5);
    fx.add_file(ACR, 6);
    fx
}

fn states(fx: &Fixture) -> Vec<JournalState> {
    fx.journal_entries().iter().map(|entry| entry.state).collect()
}

// Move and Copy with sidecars (run_with_companions)

#[test]
fn carried_move_and_copy_report_the_journal_and_the_companions() {
    for operation in [Move, Copy] {
        let fx = carrying();

        let result = fx.run(&single(PHOTO, operation, Some("sel")));

        assert!(result.succeeded, "{operation:?}: {:?}", result.error);
        assert!(result.journal_persisted, "{operation:?}");
        assert_eq!(result.journal_error, None, "{operation:?}");
        assert!(!result.rejected && !result.source_removed && !result.rollback_incomplete);
        assert_eq!(result.size, 40);
        let report = result.companions.expect("the report of a carried action");
        let mut sources: Vec<&str> = report.members.iter().map(|m| m.source.as_str()).collect();
        sources.sort_unstable();
        assert_eq!(sources, [PHOTO, ACR, XMP], "{operation:?}");
        assert_eq!(
            states(&fx),
            [JournalState::Prepared, JournalState::Committed],
            "{operation:?}"
        );
    }
}

#[test]
fn carried_move_and_copy_whose_committed_line_cannot_be_written_still_succeed_and_say_so() {
    for operation in [Move, Copy] {
        let fx = carrying();
        // Append 1 is the Prepared line, append 2 the Committed line.
        fail_journal_append_nth(&fx, 2, FAULT);

        let result = fx.run(&single(PHOTO, operation, Some("sel")));

        assert!(result.succeeded, "{operation:?}: {:?}", result.error);
        assert!(!result.journal_persisted, "{operation:?}");
        assert!(
            result.journal_error.as_deref().is_some_and(|e| e.contains(FAULT)),
            "{operation:?}: {:?}",
            result.journal_error
        );
        assert_eq!(result.companions.expect("report").members.len(), 3, "{operation:?}");
        assert!(fx.file_exists(r"C:\photos\sel\IMG_0001.xmp"), "{operation:?}");
        assert_eq!(states(&fx), [JournalState::Prepared], "{operation:?}");
    }
}

#[test]
fn carried_move_that_fails_and_cannot_write_its_closing_line_reports_both() {
    let fx = carrying();
    fx.hooks.set_move_hook(Some(Arc::new(|source: &Path, _: &Path| {
        source
            .to_string_lossy()
            .eq_ignore_ascii_case(ACR)
            .then(|| io::Error::other("sidecar locked"))
    })));
    // The Prepared line is written (append 1); the line that closes the failed action (append 2) is not.
    fail_journal_append_nth(&fx, 2, FAULT);

    let result = fx.run(&single(PHOTO, Move, Some("sel")));

    assert!(!result.succeeded);
    assert!(!result.journal_persisted);
    assert!(
        result.journal_error.as_deref().is_some_and(|e| e.contains(FAULT)),
        "{:?}",
        result.journal_error
    );
    assert!(result.error.as_deref().is_some_and(|e| e.contains("sidecar locked")));
    assert!(result.companions.is_none());
    assert!(!result.source_removed && !result.rollback_incomplete);
    assert!(fx.file_exists(PHOTO) && fx.file_exists(XMP) && fx.file_exists(ACR));
}

#[test]
fn carried_move_that_fails_with_a_working_journal_reports_it_persisted() {
    let fx = carrying();
    fx.hooks.set_move_hook(Some(Arc::new(|source: &Path, _: &Path| {
        source
            .to_string_lossy()
            .eq_ignore_ascii_case(ACR)
            .then(|| io::Error::other("sidecar locked"))
    })));

    let result = fx.run(&single(PHOTO, Move, Some("sel")));

    assert!(!result.succeeded);
    assert!(result.journal_persisted);
    assert_eq!(result.journal_error, None);
    assert!(fx.file_exists(PHOTO));
    assert_eq!(states(&fx), [JournalState::Prepared, JournalState::Dismissed]);
}

// Capture-group actions (run_group)

fn add_triple(fx: &Fixture) {
    fx.add_file(PHOTO, 40);
    fx.add_file(RAW, 60);
    fx.add_file(XMP, 5);
}

#[test]
fn group_move_whose_committed_line_cannot_be_written_reports_the_journal_error() {
    let fx = Fixture::new();
    add_triple(&fx);
    fail_journal_append_nth(&fx, 2, FAULT);

    let result = fx.run_group(&group(PHOTO, RAW, Some(XMP), Move, Some("sel")));

    assert!(result.succeeded, "{:?}", result.error);
    assert!(!result.journal_persisted);
    assert!(
        result.journal_error.as_deref().is_some_and(|e| e.contains(FAULT)),
        "{:?}",
        result.journal_error
    );
    assert!(!result.permanently_deleted);
    assert_eq!(result.skipped_missing, None);
}

#[test]
fn group_move_with_a_working_journal_reports_it_persisted() {
    let fx = Fixture::new();
    add_triple(&fx);

    let result = fx.run_group(&group(PHOTO, RAW, Some(XMP), Move, Some("sel")));

    assert!(result.succeeded);
    assert!(result.journal_persisted);
    assert_eq!(result.journal_error, None);
    assert!(result.companions.is_none(), "no carrying, no report");
}

#[test]
fn group_recycle_on_a_folder_without_a_bin_reports_the_permanent_deletion() {
    let fx = Fixture::new();
    add_triple(&fx);
    fx.bin.set_no_bin_roots(&[XMP]);
    let mut request = group(PHOTO, RAW, Some(XMP), Recycle, None);
    request.allow_permanent_delete = true;

    let result = fx.run_group(&request);

    assert!(result.succeeded, "{:?}", result.error);
    assert!(result.permanently_deleted);
    assert!(result.journal_persisted);
    assert_eq!(result.skipped_missing, None);
}

#[test]
fn group_recycle_with_a_bin_everywhere_reports_no_permanent_deletion() {
    let fx = Fixture::new();
    add_triple(&fx);

    let result = fx.run_group(&group(PHOTO, RAW, Some(XMP), Recycle, None));

    assert!(result.succeeded, "{:?}", result.error);
    assert!(!result.permanently_deleted);
}

#[test]
fn group_with_a_vanished_partner_reports_it_as_skipped_missing() {
    let fx = Fixture::new();
    fx.add_file(PHOTO, 40);
    fx.add_file(RAW, 60);

    let result = fx.run_group(&group(PHOTO, RAW, Some(XMP), Move, Some("sel")));

    assert!(result.succeeded, "{:?}", result.error);
    assert_eq!(result.skipped_missing, Some(vec![XMP.to_owned()]));
}

#[test]
fn carrying_group_move_reports_the_companions_it_took() {
    let mut fx = Fixture::new();
    fx.service = fx.service.with_carry_sidecars(Arc::new(|| true));
    add_triple(&fx);
    fx.add_file(ACR, 6);

    let result = fx.run_group(&group(PHOTO, RAW, Some(XMP), Move, Some("sel")));

    assert!(result.succeeded, "{:?}", result.error);
    assert!(result.companions.is_some());
    assert!(fx.file_exists(r"C:\photos\sel\IMG_0001.acr"));
}

// Rename while another action runs (execute_rename)

#[test]
fn rename_while_the_gate_is_held_is_rejected() {
    let fx = Fixture::new();
    fx.add_file(PHOTO, 40);
    let _held = fx.service.try_begin().expect("the gate is free");

    let result = fx.service.rename(
        &RenameRequest {
            source: PHOTO.to_owned(),
            new_file_name: "IMG_0002.JPG".to_owned(),
        },
        &CancelToken::none(),
    );

    assert!(result.rejected);
    assert!(!result.succeeded);
    assert_eq!(result.destination_path, None);
    assert_eq!(result.size, 0);
    assert!(result.error.as_deref().is_some_and(|e| !e.is_empty()));
    assert!(fx.file_exists(PHOTO));
    assert!(!fx.file_exists(r"C:\photos\IMG_0002.JPG"));
    assert!(fx.journal_entries().is_empty());
}

// find_companions

#[test]
fn find_companions_reports_the_photo_path_it_was_given() {
    let fs = FakeFileSystem::new();
    fs.add_dir(r"C:\shots");
    fs.add_file(r"C:\shots\IMG_1.CR2", b"raw");
    fs.add_file(r"C:\shots\IMG_1.xmp", b"x");

    let found = find_companions(&fs, r"C:\shots\IMG_1.CR2").expect("listable");

    assert_eq!(found.photo, r"C:\shots\IMG_1.CR2");
    assert_eq!(found.companions.len(), 1);
}

// Undo (journal_error of the four kinds)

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

const SOURCE: &str = r"C:\photos\a.jpg";
const MOVED: &str = r"C:\photos\Sorted\a.jpg";
const RAW_SRC: &str = r"C:\photos\a.cr2";
const MOVED_RAW: &str = r"C:\photos\Sorted\a.cr2";

fn registered(kind: Kind) -> (UndoFixture, UndoService) {
    let f = UndoFixture::new();
    let mut undo = f.undo();
    let stamp = write_time();
    match kind {
        Kind::SingleMove => {
            f.add_bytes(MOVED, b"jpeg", stamp);
            undo.register(&single_result(true, Move, SOURCE, Some(MOVED), 4, stamp));
        }
        Kind::SingleRecycle => {
            undo.register(&single_result(true, Recycle, SOURCE, None, 4, stamp));
        }
        Kind::GroupMove => {
            f.add_bytes(MOVED, b"jpeg", stamp);
            f.add_bytes(MOVED_RAW, b"raw data", stamp);
            let members = [
                member(SOURCE, Some(MOVED), 4, stamp, false),
                member(RAW_SRC, Some(MOVED_RAW), 8, stamp, false),
            ];
            undo.register_group(&group_result(Move, "g", &members));
        }
        Kind::GroupRecycle => {
            let members = [
                member(SOURCE, None, 4, stamp, false),
                member(RAW_SRC, None, 8, stamp, false),
            ];
            undo.register_group(&group_result(Recycle, "g", &members));
        }
    }
    (f, undo)
}

fn assert_undone(f: &UndoFixture, kind: Kind, result: &UndoResult) {
    assert!(result.succeeded, "{kind:?}: {:?}", result.error_message);
    assert!(
        f.fs.disk().peek_stat(Path::new(SOURCE)).is_some(),
        "{kind:?}: the photo is back"
    );
    if matches!(kind, Kind::GroupMove) {
        assert_eq!(
            result.restored_paths,
            Some(vec![SOURCE.to_owned(), RAW_SRC.to_owned()]),
            "{kind:?}"
        );
    }
}

#[test]
fn undo_reports_the_error_of_its_unwritable_committed_line_for_every_kind() {
    for kind in KINDS {
        let (f, mut undo) = registered(kind);
        f.fs.fail_appends_from(2, FAULT);

        let result = undo.undo_last();

        assert_undone(&f, kind, &result);
        assert!(
            result.journal_error.as_deref().is_some_and(|e| e.contains(FAULT)),
            "{kind:?}: {:?}",
            result.journal_error
        );
    }
}

#[test]
fn undo_with_a_working_journal_reports_no_journal_error_for_every_kind() {
    for kind in KINDS {
        let (f, mut undo) = registered(kind);

        let result = undo.undo_last();

        assert_undone(&f, kind, &result);
        assert_eq!(result.journal_error, None, "{kind:?}");
    }
}

#[test]
fn find_companions_refuses_a_photo_path_without_a_folder() {
    let fs = FakeFileSystem::new();
    fs.add_file("IMG_1.CR2", b"raw");
    fs.add_file("IMG_1.xmp", b"x");

    let error = find_companions(&fs, "IMG_1.CR2").expect_err("no folder, no listing");

    assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
}

#[test]
fn move_whose_sidecars_are_already_at_the_destination_still_reports_them() {
    let fx = carrying();
    fx.add_file(r"C:\photos\sel\IMG_0001.xmp", 5);
    fx.add_file(r"C:\photos\sel\IMG_0001.acr", 6);

    let result = fx.run(&single(PHOTO, Move, Some("sel")));

    assert!(result.succeeded, "{:?}", result.error);
    assert!(result.journal_persisted);
    assert_eq!(result.journal_error, None);
    let report = result.companions.expect("the report names the sidecars already there");
    let mut already: Vec<&str> = report.already_there.iter().map(String::as_str).collect();
    already.sort_unstable();
    assert_eq!(already, [ACR, XMP]);
    assert!(fx.file_exists(r"C:\photos\sel\IMG_0001.JPG"));
    assert!(!fx.file_exists(PHOTO));
}

#[test]
fn carried_move_that_cannot_put_the_photo_back_reports_the_source_removed() {
    let fx = carrying();
    fx.hooks.set_move_hook(Some(Arc::new(|source: &Path, _: &Path| {
        let name = source.to_string_lossy();
        // The acr cannot follow, and the photo cannot come back from the destination folder.
        (name.eq_ignore_ascii_case(ACR) || name.eq_ignore_ascii_case(r"C:\photos\sel\IMG_0001.JPG"))
            .then(|| io::Error::other("locked"))
    })));

    let result = fx.run(&single(PHOTO, Move, Some("sel")));

    assert!(!result.succeeded);
    assert!(result.source_removed);
    assert!(result.rollback_incomplete);
    assert!(!fx.file_exists(PHOTO));
    assert!(fx.file_exists(r"C:\photos\sel\IMG_0001.JPG"));
}

#[test]
fn carried_copy_that_cannot_remove_its_copy_reports_an_incomplete_rollback_without_a_removed_source() {
    let fx = carrying();
    fx.hooks.set_copy_hook(Some(Arc::new(|source: &Path, _: &Path| {
        source
            .to_string_lossy()
            .eq_ignore_ascii_case(ACR)
            .then(|| io::Error::other("sidecar refused"))
    })));
    fx.hooks.set_delete_hook(Some(Arc::new(|path: &Path| {
        path.to_string_lossy()
            .eq_ignore_ascii_case(r"C:\photos\sel\IMG_0001.JPG")
            .then(|| io::Error::other("locked"))
    })));

    let result = fx.run(&single(PHOTO, Copy, Some("sel")));

    assert!(!result.succeeded);
    assert!(result.rollback_incomplete);
    assert!(!result.source_removed, "a copy never removes its source");
    assert!(fx.file_exists(PHOTO));
}
