//! What the controller does with the sidecar report of a Move/Copy/Delete and with an Undo that restored a photo and its
//! sidecars, and what the Recovery window says about their journal line (`docs/LIGHTROOM-PLAN.md` R4a/R4b, Rust-only: no
//! C# test to port). Fake executor, no disk, no Recycle Bin.

use crate::file_action_fakes;

use std::path::Path;
use std::sync::Arc;

use file_action_fakes::{
    Env, FixedPicker, Scripted, action, arg, en, entry, group_failed, group_ok, member, p, single_fail, single_ok, text,
};
use pr_app::coordinators::file_actions::recycle::{FileActionDone, FileActionStep};
use pr_app::presenters::recovery_presentation::{RecoveryTexts, RecoveryTimeFormatter};
use pr_app::presenters::recovery_window::{RecoveryRowModel, RecoveryWindowOptions, RecoveryWindowPresenter};
use pr_core::file_actions::journal_line::{JournalDateTime, JournalEntry};
use pr_core::file_actions::recovery_check::RecoveryFileCheck;
use pr_core::file_actions::types::{CompanionReport, FileActionResult, UndoResult};
use pr_core::model::FileOperationType::{self, Copy, Move, Recycle};
use pr_core::model::JournalState;
use pr_core::settings::app_settings::AppSettings;
use pr_core::time::DateTimeUtc;
use pr_l10n::catalog::LanguageCatalog;
use pr_l10n::localizer::{Localizer, built_in_english, built_in_english_localizer};
use pr_test_support::{FakeFileSystem, FakeRecycleBin, TempRoot};

const DONE_TRUE: FileActionStep = FileActionStep::Done(FileActionDone::Finished { succeeded: true });
const LEFT: &str = "Sidecar left in place (shared with another photo or ambiguous): a.xmp, b.acr.";
const THERE: &str = "The destination already has an identical sidecar, so this one stays: c.xmp.";

fn env(names: &[&str]) -> Env {
    let mut env = Env::new(AppSettings::default());
    env.load(names);
    env.set_actions(
        AppSettings::default(),
        vec![
            action("MoveToSub", Move, "Sorted", false),
            action("CopyIt", Copy, "Copies", false),
        ],
    );
    env
}

fn report(left: &[&str], there: &[&str]) -> Box<CompanionReport> {
    Box::new(CompanionReport {
        members: Vec::new(),
        left_behind: left.iter().map(|name| p(name)).collect(),
        already_there: there.iter().map(|name| p(name)).collect(),
        ..CompanionReport::default()
    })
}

fn with_report(op: FileOperationType, source: &str, report: Box<CompanionReport>) -> FileActionResult {
    let destination = format!("Sorted/{source}");
    let mut result = single_ok(op, &p(source), Some(&destination));
    result.companions = Some(report);
    result
}

/// Runs the Move action on `a.jpg` with a scripted result and lets the presenter finish.
fn run_move(env: &mut Env, result: FileActionResult) {
    env.exec.script(Scripted::Single(result));
    env.run_action(0, None, Some(&p("a.jpg")));
    assert_eq!(
        env.run_worker(),
        FileActionStep::Pending,
        "the note waits for the presenter"
    );
    assert_eq!(env.present_finished(false), DONE_TRUE);
}

#[test]
fn move_that_left_sidecars_says_so_after_the_presenter() {
    let mut env = env(&["a.jpg", "z.jpg"]);
    run_move(&mut env, with_report(Move, "a.jpg", report(&["a.xmp", "b.acr"], &[])));

    assert_eq!(env.sink.statuses, vec![LEFT.to_owned()]);
    assert!(env.sink.failures.is_empty(), "a note is information, not a failure");
}

#[test]
fn move_names_both_kinds_of_note_and_the_unsaved_journal() {
    let mut env = env(&["a.jpg", "z.jpg"]);
    let mut result = with_report(Move, "a.jpg", report(&["a.xmp", "b.acr"], &["c.xmp"]));
    result.journal_persisted = false;
    run_move(&mut env, result);

    let expected = format!("{LEFT} {THERE} {}", text("status.actionJournalNotSaved"));
    assert_eq!(env.sink.statuses, vec![expected]);
    assert_eq!(env.sink.failures, env.sink.statuses);
}

#[test]
fn move_that_took_every_sidecar_writes_no_note() {
    let mut env = env(&["a.jpg", "z.jpg"]);
    env.exec
        .script(Scripted::Single(with_report(Move, "a.jpg", report(&[], &[]))));
    env.run_action(0, None, Some(&p("a.jpg")));

    assert_eq!(env.run_worker(), DONE_TRUE);
    assert!(env.sink.statuses.is_empty(), "{:?}", env.sink.statuses);
}

#[test]
fn copy_appends_the_note_to_its_status() {
    let mut env = env(&["a.jpg", "z.jpg"]);
    env.exec
        .script(Scripted::Single(with_report(Copy, "a.jpg", report(&[], &["c.xmp"]))));
    env.run_action(1, None, Some(&p("a.jpg")));

    assert_eq!(env.run_worker(), DONE_TRUE);
    let copied = en("status.copiedTo", &[arg("fileName", "a.jpg")]);
    assert_eq!(env.sink.statuses, vec![format!("{copied} {THERE}")]);
}

#[test]
fn move_of_the_last_photo_appends_the_note_to_all_processed() {
    let mut env = env(&["a.jpg"]);
    env.exec.script(Scripted::Single(with_report(
        Move,
        "a.jpg",
        report(&["a.xmp", "b.acr"], &[]),
    )));
    env.run_action(0, None, Some(&p("a.jpg")));

    assert_eq!(env.run_worker(), DONE_TRUE);
    let expected = format!("{} {LEFT}", text("status.allImagesProcessed"));
    assert_eq!(env.sink.last_status(), Some(expected.as_str()));
}

#[test]
fn move_to_folder_keeps_the_note_in_its_final_status() {
    let mut env = env(&["a.jpg", "z.jpg"]);
    let root = TempRoot::new("sidecar-move-to");
    let folder = root.path().to_string_lossy().into_owned();
    env.exec.script(Scripted::Single(with_report(
        Move,
        "a.jpg",
        report(&["a.xmp", "b.acr"], &[]),
    )));
    let mut picker = FixedPicker::new(Some(&folder));
    let source = p("a.jpg");
    let step = env.move_to_folder(Some(&mut picker), Move, true, &|| (None, Some(source.clone())));
    assert_eq!(step, Ok(FileActionStep::Pending));
    assert_eq!(env.run_worker(), FileActionStep::Pending);
    assert_eq!(env.present_finished(false), DONE_TRUE);

    let moved = en(
        "status.movedToFolder",
        &[arg("fileName", "a.jpg"), arg("folder", &folder)],
    );
    assert_eq!(env.sink.last_status(), Some(format!("{moved} {LEFT}").as_str()));
}

#[test]
fn group_move_with_a_missing_partner_appends_the_note() {
    let mut env = Env::new(AppSettings::default());
    env.load_pair_between_two_photos(false);
    env.set_actions(AppSettings::default(), vec![action("MoveToSub", Move, "Sorted", false)]);
    let mut result = group_ok(
        Move,
        vec![member(&p("pair.jpg"), Some("Sorted/pair.jpg"), true, false)],
        Some("Sorted/pair.jpg"),
    );
    result.skipped_missing = Some(vec![p("pair.cr2")]);
    result.companions = Some(report(&["a.xmp", "b.acr"], &[]));
    env.exec.script(Scripted::Group(result));
    env.run_action(0, None, Some(&p("pair.jpg")));
    assert_eq!(env.run_worker(), FileActionStep::Pending);
    assert_eq!(env.present_finished(false), DONE_TRUE);

    let missing = en(
        "status.groupPartnerMissing",
        &[arg("fileName", "pair.jpg"), arg("missing", "pair.cr2")],
    );
    assert_eq!(env.sink.last_status(), Some(format!("{missing} {LEFT}").as_str()));
}

#[test]
fn move_finished_after_a_folder_change_adds_the_note_to_the_late_status() {
    let mut env = env(&["a.jpg", "z.jpg"]);
    env.exec.script(Scripted::Single(with_report(
        Move,
        "a.jpg",
        report(&["a.xmp", "b.acr"], &[]),
    )));
    env.run_action(0, None, Some(&p("a.jpg")));
    env.clock.next_folder();
    env.run_worker();

    let late = en(
        "status.lateMoveUndoable",
        &[arg("fileName", "a.jpg"), arg("folder", "Sorted")],
    );
    assert_eq!(env.sink.late_statuses, vec![format!("{late} {LEFT}")]);
}

#[test]
fn undo_of_a_photo_with_sidecars_restores_one_plain_entry() {
    let mut env = env(&["a.jpg", "b.cr2", "z.jpg"]);
    // A view was applied: restores also keep the unfiltered order, which must not collect the sidecar.
    let all = env.catalog_paths();
    env.catalog.apply_view(&all);
    env.exec
        .script(Scripted::Single(with_report(Move, "b.cr2", report(&[], &[]))));
    env.run_action(0, None, Some(&p("b.cr2")));
    env.run_worker();
    env.present_finished(false);
    assert_eq!(env.catalog_paths(), [p("a.jpg"), p("z.jpg")]);

    let mut undone = UndoResult::new(true, Some(Move), p("b.cr2"), Some("Sorted/b.cr2".to_owned()), None);
    undone.restored_paths = Some(vec![p("b.cr2"), p("b.xmp")]);
    // The default settings have RAW support off: the lone photo must come back as it was listed.
    env.undo_with(undone, Some("photos"));

    assert_eq!(env.catalog_paths(), [p("a.jpg"), p("b.cr2"), p("z.jpg")]);
    assert!(
        env.catalog.base_paths().iter().all(|path| !path.ends_with(".xmp")),
        "{:?}",
        env.catalog.base_paths()
    );
}

// A failed Move/Copy that left files out of place

/// A failure whose rollback was incomplete; `source_removed`: the photo is no longer in the source folder.
fn stuck(op: FileOperationType, source_removed: bool) -> FileActionResult {
    let mut result = single_fail(
        op,
        &p("a.jpg"),
        "a.xmp is locked. Now in the destination folder: a.xmp.",
    );
    result.rollback_incomplete = true;
    result.source_removed = source_removed;
    result
}

fn failed_text(action_name: &str) -> String {
    en(
        "status.actionFailed",
        &[
            arg("actionName", action_name),
            arg("message", "a.xmp is locked. Now in the destination folder: a.xmp."),
        ],
    )
}

#[test]
fn late_failure_that_left_files_out_of_place_is_reported() {
    for (index, op, name, source_removed) in [
        (0, Move, "MoveToSub", false),
        (0, Move, "MoveToSub", true),
        (1, Copy, "CopyIt", false),
    ] {
        let mut env = env(&["a.jpg", "z.jpg"]);
        env.exec.script(Scripted::Single(stuck(op, source_removed)));
        env.run_action(index, None, Some(&p("a.jpg")));
        env.clock.next_folder();
        env.run_worker();

        assert_eq!(
            env.sink.late_statuses,
            vec![failed_text(name)],
            "{name} {source_removed}"
        );
        assert_eq!(env.sink.failures, env.sink.late_statuses);
    }
}

#[test]
fn late_failure_that_was_rolled_back_stays_silent() {
    let mut env = env(&["a.jpg", "z.jpg"]);
    env.exec
        .script(Scripted::Single(single_fail(Move, &p("a.jpg"), "refused")));
    env.run_action(0, None, Some(&p("a.jpg")));
    env.clock.next_folder();
    env.run_worker();

    assert!(env.sink.late_statuses.is_empty(), "{:?}", env.sink.late_statuses);
    assert!(env.sink.failures.is_empty());
}

#[test]
fn move_that_cannot_put_the_photo_back_shows_the_real_error_and_not_a_size_mismatch() {
    let mut env = env(&["a.jpg", "z.jpg"]);
    env.exec.script(Scripted::Single(stuck(Move, true)));
    env.run_action(0, None, Some(&p("a.jpg")));
    assert_eq!(env.run_worker(), FileActionStep::Pending);
    let done = env.present_finished(false);

    assert_eq!(
        done,
        FileActionStep::Done(FileActionDone::Finished { succeeded: false })
    );
    assert_eq!(env.sink.failures, vec![failed_text("MoveToSub")]);
    assert_eq!(env.catalog_paths(), [p("z.jpg")], "the photo is not where it was");
    assert_eq!(env.sink.sessions, vec![p("z.jpg")]);
    let logged = env.log.errors.lock().unwrap().clone();
    assert!(logged.iter().any(|line| line.contains("a.xmp is locked")), "{logged:?}");
}

#[test]
fn late_group_failure_that_left_files_out_of_place_is_reported() {
    for (index, op, name) in [(0, Move, "MoveToSub"), (1, Copy, "CopyIt")] {
        for incomplete in [true, false] {
            let mut env = Env::new(AppSettings::default());
            env.load_pair_between_two_photos(false);
            env.set_actions(
                AppSettings::default(),
                vec![
                    action("MoveToSub", Move, "Sorted", false),
                    action("CopyIt", Copy, "Copies", false),
                ],
            );
            let mut result = group_failed(
                op,
                vec![member(&p("pair.jpg"), Some("Sorted/pair.jpg"), false, false)],
                "a.xmp is locked. Now in the destination folder: a.xmp.",
            );
            result.rollback_incomplete = incomplete;
            env.exec.script(Scripted::Group(result));
            env.run_action(index, None, Some(&p("pair.jpg")));
            env.clock.next_folder();
            env.run_worker();

            if incomplete {
                assert_eq!(env.sink.late_statuses, vec![failed_text(name)], "{name}");
                assert_eq!(env.sink.failures, env.sink.late_statuses);
            } else {
                assert!(env.sink.late_statuses.is_empty(), "{:?}", env.sink.late_statuses);
                assert!(env.sink.failures.is_empty());
            }
        }
    }
}

// Delete (R4b): the sidecars that did not go to the Recycle Bin

const KEPT: &str = "Sidecar left in place (it could not be moved to the Recycle Bin): a.xmp.";
const UNSURE: &str = "Sidecar is gone but may not be in the Recycle Bin: a.acr.";

fn kept_report() -> Box<CompanionReport> {
    Box::new(CompanionReport {
        not_recycled: vec![p("a.xmp")],
        recycle_unconfirmed: vec![p("a.acr")],
        ..CompanionReport::default()
    })
}

fn deleted(permanently: bool) -> FileActionResult {
    let mut result = single_ok(Recycle, &p("a.jpg"), None);
    result.companions = Some(kept_report());
    result.permanently_deleted = permanently;
    result
}

#[test]
fn delete_that_kept_sidecars_says_so_after_the_presenter() {
    let mut env = env(&["a.jpg", "z.jpg"]);
    env.exec.script(Scripted::Single(deleted(false)));
    env.recycle(None, Some(&p("a.jpg")));
    assert_eq!(env.run_worker(), FileActionStep::Pending);
    assert_eq!(env.present_finished(false), DONE_TRUE);

    assert_eq!(env.sink.statuses, vec![format!("{KEPT} {UNSURE}")]);
    assert!(env.sink.failures.is_empty());
}

#[test]
fn delete_finished_after_a_folder_change_adds_the_note_to_the_late_status() {
    for (permanently, key) in [
        (false, "status.lateRecycleUndoable"),
        (true, "status.lateDeletedPermanently"),
    ] {
        let mut env = env(&["a.jpg", "z.jpg"]);
        env.exec.script(Scripted::Single(deleted(permanently)));
        env.recycle(None, Some(&p("a.jpg")));
        env.clock.next_folder();
        env.run_worker();

        let late = en(key, &[arg("fileName", "a.jpg")]);
        assert_eq!(env.sink.late_statuses, vec![format!("{late} {KEPT} {UNSURE}")]);
    }
}

#[test]
fn group_finished_after_a_folder_change_adds_the_note_to_the_late_status() {
    for (op, destination, key) in [
        (Recycle, None, "status.lateRecycleUndoable"),
        (Move, Some("Sorted/pair.jpg"), "status.lateMoveUndoable"),
    ] {
        let mut env = Env::new(AppSettings::default());
        env.load_pair_between_two_photos(false);
        env.set_actions(AppSettings::default(), vec![action("Go", op, "Sorted", false)]);
        let mut result = group_ok(op, vec![member(&p("pair.jpg"), destination, true, false)], destination);
        result.companions = Some(kept_report());
        env.exec.script(Scripted::Group(result));
        env.run_action(0, None, Some(&p("pair.jpg")));
        env.clock.next_folder();
        env.run_worker();

        let late = match destination {
            Some(_) => en(key, &[arg("fileName", "pair.jpg"), arg("folder", "Sorted")]),
            None => en(key, &[arg("fileName", "pair.jpg")]),
        };
        assert_eq!(env.sink.late_statuses, vec![format!("{late} {KEPT} {UNSURE}")]);
    }
}

// The Recovery window reads a one-photo manifest line

struct FakeTime;

impl RecoveryTimeFormatter for FakeTime {
    fn format_local_general(&self, _: DateTimeUtc) -> String {
        "then".to_owned()
    }
}

fn manifest_line(op: FileOperationType, undo: Option<bool>, names: &[&str]) -> JournalEntry {
    let members = names
        .iter()
        .map(|name| member(&p(name), None, false, false).member)
        .collect();
    let mut line = *entry(op, None);
    line.state = JournalState::Failed;
    line.source = p(names[0]);
    line.undo = undo;
    line.group_members = Some(members);
    line
}

/// The heading and the Retry question of a window opened while the sidecar switch is `carrying`.
fn heading_and_question(line: JournalEntry, carrying: bool) -> (Option<String>, String) {
    let loc = built_in_english_localizer();
    let texts = RecoveryTexts {
        loc: &loc,
        time: &FakeTime,
        group_separator: ",",
    };
    let checker =
        RecoveryFileCheck::new(Arc::new(FakeFileSystem::new())).with_carry_sidecars(Arc::new(move || carrying));
    let result = checker.check(&line);
    let window = RecoveryWindowPresenter::new(
        vec![line],
        RecoveryWindowOptions {
            retry: None,
            dismiss: None,
            checker: Arc::new(checker),
            allow_permanent_delete: None,
            current_time_text: Arc::new(String::new),
        },
    );
    let mut row: RecoveryRowModel = window.rows()[0].clone();
    row.set_result(Some(result));
    let details = RecoveryWindowPresenter::details(&row, &texts);
    (details.group_heading, window.retry_confirm_text(0, &texts))
}

#[test]
fn recovery_does_not_call_one_photo_and_its_sidecars_a_capture_group() {
    let (heading, question) = heading_and_question(manifest_line(Recycle, None, &["a.cr2", "a.xmp", "a.acr"]), true);
    assert_eq!(heading.as_deref(), Some("Photo and sidecar files (3):"));
    assert_eq!(
        question,
        "Retry Move to Recycle Bin for the photo and its sidecar files (3 files)? Completed files will be skipped."
    );

    let (_, restore) = heading_and_question(manifest_line(Recycle, Some(true), &["a.cr2", "a.xmp"]), true);
    assert_eq!(
        restore,
        "Restore the photo and its sidecar files from the Recycle Bin (up to 2)? Files that are already back will be skipped."
    );
}

#[test]
fn recovery_keeps_the_capture_group_words_for_other_manifests() {
    for (names, carrying) in [
        (&["a.jpg", "a.cr2", "a.xmp"][..], true),
        (&["a.jpg", "a.cr2"], true),
        (&["a.cr2"], true),
        (&["a.xmp", "a.acr"], true),
        // With the switch off a RAW+JPEG capture that lost its JPEG looks like this: the C# words stay.
        (&["a.cr2", "a.xmp"], false),
        (&["a.cr2", "a.xmp", "a.acr"], false),
    ] {
        for undo in [None, Some(true)] {
            let (heading, question) = heading_and_question(manifest_line(Recycle, undo, names), carrying);
            let count = names.len().to_string();
            assert_eq!(
                heading,
                Some(en("recovery.group.members", &[arg("count", &count)])),
                "{names:?}"
            );
            assert!(!question.contains("sidecar"), "{names:?}: {question}");
        }
    }
}

/// The shipped Vietnamese over the built-in English.
fn vietnamese_localizer() -> Localizer {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/languages/vi.json");
    let text = std::fs::read_to_string(&path).expect("assets/languages/vi.json");
    let mut warnings = Vec::new();
    let vi = LanguageCatalog::try_parse(&text, &path.to_string_lossy(), &mut warnings).expect("valid vi.json");
    Localizer::create(built_in_english(), &[vi], &[])
}

/// R4c: Retry is hidden because only the sidecars are left and their photo is not in the Recycle Bin: the window says
/// that, not that the source still exists.
#[test]
fn recovery_explains_why_lone_sidecars_are_not_offered_for_retry() {
    let stamp = DateTimeUtc::from_ticks(639_264_384_000_000_000).expect("ticks");
    let fs = Arc::new(FakeFileSystem::new());
    fs.add_file_at(p("a.xmp"), b"four", stamp);
    fs.add_file_at(p("a.acr"), b"four", stamp);
    let mut line = manifest_line(Recycle, None, &["a.cr2", "a.xmp", "a.acr"]);
    for item in line.group_members.as_mut().expect("members") {
        item.size = 4;
        item.last_write_utc = JournalDateTime::utc(stamp);
    }
    for (loc, explain, action) in [
        (
            built_in_english_localizer(),
            "Only sidecar files are left to delete. Their photo is no longer in its folder and is not confirmed to be \
             in the Recycle Bin, so they stay where they are: a.xmp, a.acr.",
            "Look for the photo (also in the Recycle Bin), then dismiss; delete a.xmp, a.acr yourself if not needed",
        ),
        (
            Arc::new(vietnamese_localizer()),
            "Chỉ còn các tệp đi kèm chưa xoá. Ảnh của chúng không còn trong thư mục và không xác nhận được là đang \
             ở Thùng rác nên chúng được giữ nguyên: a.xmp, a.acr.",
            "Tìm lại ảnh (kể cả trong Thùng rác) rồi xoá mục này khỏi danh sách; nếu không cần thì tự xoá a.xmp, a.acr",
        ),
    ] {
        let texts = RecoveryTexts {
            loc: &loc,
            time: &FakeTime,
            group_separator: ",",
        };
        for carrying in [true, false] {
            let checker = RecoveryFileCheck::new(fs.clone())
                .with_recycle_bin(Arc::new(FakeRecycleBin::new(fs.clone())))
                .with_carry_sidecars(Arc::new(move || carrying));
            let mut row = RecoveryRowModel::new(line.clone());
            row.set_result(Some(checker.check(&line)));

            let details = RecoveryWindowPresenter::details(&row, &texts);

            assert_eq!(details.explain_text, explain, "{carrying}");
            assert_eq!(details.action_text, action, "{carrying}");
        }
    }

    // A photo that is still there is an ordinary entry again, with the C# words for what it cannot do.
    fs.add_file_at(p("a.cr2"), b"changed since", stamp);
    let checker = RecoveryFileCheck::new(fs.clone()).with_recycle_bin(Arc::new(FakeRecycleBin::new(fs.clone())));
    let mut row = RecoveryRowModel::new(line.clone());
    row.set_result(Some(checker.check(&line)));
    let loc = built_in_english_localizer();
    let texts = RecoveryTexts {
        loc: &loc,
        time: &FakeTime,
        group_separator: ",",
    };
    let details = RecoveryWindowPresenter::details(&row, &texts);
    assert_eq!(details.explain_text, loc.format("recovery.explain.notRecycled", &[]));
}
