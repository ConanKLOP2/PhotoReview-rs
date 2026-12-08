//! RP-JOURNAL-NOTICE-01 (P-72 option C / P-84 option A, C# PRs #537 and #538): a file action that SUCCEEDED but whose journal line could
//! not be written (`journal_persisted == false`) writes one error log line (with `journal_error`) and shows
//! `status.actionJournalNotSaved` without blocking, for a single-file and a capture-group result alike. The notice is appended to
//! the statuses the success already writes (partner missing, all images processed, copied to), shown after the presenter when
//! nothing else wrote a status, and goes through the late-status channel (instead of the "press Ctrl+Z" hint) when the user
//! already left the folder. Port of C# `FileActionControllerJournalNoticeTests`. Fake executor and log, no disk, no Recycle Bin.

mod file_action_fakes;

use file_action_fakes::{
    Env, FixedPicker, Scripted, action, arg, en, group_ok, member, p, single_fail, single_ok, text,
};
use pr_app::coordinators::file_actions::recycle::{FileActionDone, FileActionStep};
use pr_core::model::FileOperationType::{self, Copy, Move};
use pr_core::settings::app_settings::AppSettings;
use pr_test_support::TempRoot;

const DONE_TRUE: FileActionStep = FileActionStep::Done(FileActionDone::Finished { succeeded: true });
const DONE_FALSE: FileActionStep = FileActionStep::Done(FileActionDone::Finished { succeeded: false });
const JOURNAL_ERROR: &str = "simulated journal failure (disk full)";
const NOTICE_KEY: &str = "status.actionJournalNotSaved";

fn two_files_env(names: &[&str]) -> Env {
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

fn pair_env() -> Env {
    let mut env = Env::new(AppSettings::default());
    env.load_pair_between_two_photos(false);
    env.set_actions(AppSettings::default(), vec![action("MoveToSub", Move, "Sorted", false)]);
    env
}

fn unsaved_single(op: FileOperationType, source: &str, destination: &str) -> Scripted {
    let mut result = single_ok(op, source, Some(destination));
    result.journal_persisted = false;
    result.journal_error = Some(JOURNAL_ERROR.to_string());
    Scripted::Single(result)
}

fn group_result(journal_persisted: bool, skipped_missing: Option<Vec<String>>) -> Scripted {
    let mut result = group_ok(
        Move,
        vec![member(&p("pair.jpg"), Some("Sorted/pair.jpg"), true, false)],
        Some("Sorted/pair.jpg"),
    );
    result.journal_persisted = journal_persisted;
    result.journal_error = (!journal_persisted).then(|| JOURNAL_ERROR.to_string());
    result.skipped_missing = skipped_missing;
    Scripted::Group(result)
}

fn logged_errors(env: &Env) -> Vec<String> {
    env.log.errors.lock().unwrap().clone()
}

// C#: FileActionControllerJournalNoticeTests.SingleMove_SucceededButJournalNotPersisted_ShowsNoticeAndLogsOneErrorLine
#[test]
fn single_move_succeeded_but_journal_not_persisted_shows_notice_and_logs_one_error_line() {
    let mut env = two_files_env(&["a.jpg", "z.jpg"]);
    env.exec.script(unsaved_single(Move, &p("a.jpg"), "Sorted/a.jpg"));

    env.run_action(0, None, Some(&p("a.jpg")));
    assert_eq!(env.run_worker(), FileActionStep::Pending); // after the presenter
    assert_eq!(env.present_finished(false), DONE_TRUE);

    assert_eq!(env.sink.statuses, vec![text(NOTICE_KEY)]);
    let errors = logged_errors(&env);
    assert_eq!(
        errors.iter().filter(|m| m.contains(JOURNAL_ERROR)).count(),
        1,
        "{errors:?}"
    );
    // Rust-only (UI finding 74): the level of the status.
    assert_eq!(env.sink.failures.last().map(String::as_str), env.sink.last_status());
}

// C#: FileActionControllerJournalNoticeTests.SingleMove_SucceededAndJournalPersisted_ShowsNoNoticeAndLogsNothing
#[test]
fn single_move_succeeded_and_journal_persisted_shows_no_notice_and_logs_nothing() {
    let mut env = two_files_env(&["a.jpg", "z.jpg"]);
    env.exec
        .script(Scripted::Single(single_ok(Move, &p("a.jpg"), Some("Sorted/a.jpg"))));

    env.run_action(0, None, Some(&p("a.jpg")));
    env.run_worker();
    env.present_finished(false);

    assert!(!env.sink.statuses.contains(&text(NOTICE_KEY)));
    assert!(env.sink.late_statuses.is_empty());
    assert!(
        logged_errors(&env)
            .iter()
            .all(|m| !m.to_lowercase().contains("journal"))
    );
    // Rust-only (UI finding 74): the level of the status.
    assert!(env.sink.failures.is_empty(), "{:?}", env.sink.failures);
}

// C#: FileActionControllerJournalNoticeTests.SingleMove_JournalNotPersistedAfterFolderSwitch_AnnouncedThroughTheLateChannel
#[test]
fn single_move_journal_not_persisted_after_folder_switch_announced_through_the_late_channel() {
    let mut env = two_files_env(&["a.jpg", "z.jpg"]);
    env.exec.script(unsaved_single(Move, &p("a.jpg"), "Sorted/a.jpg"));

    env.run_action(0, None, Some(&p("a.jpg")));
    env.clock.next_folder();
    assert_eq!(env.run_worker(), DONE_FALSE);

    // The notice REPLACES the "press Ctrl+Z" hint (status.lateMoveUndoable); the result is still registered for Undo (C# #538).
    assert_eq!(env.sink.late_statuses, vec![text(NOTICE_KEY)]);
    assert!(env.sink.statuses.is_empty());
    assert!(logged_errors(&env).iter().any(|m| m.contains(JOURNAL_ERROR)));
    // Rust-only (UI finding 74): the level of the status.
    assert_eq!(env.sink.failures, env.sink.late_statuses);
}

// C#: FileActionControllerJournalNoticeTests.GroupMove_JournalPersistedFlag_DecidesWhetherTheNoticeAndLogLineAppear (false)
#[test]
fn group_move_journal_not_persisted_shows_notice_and_logs_the_error() {
    let mut env = pair_env();
    env.exec.script(group_result(false, None));

    env.run_action(0, None, Some(&p("pair.jpg")));
    env.run_worker();
    env.present_finished(false);

    assert_eq!(env.sink.statuses, vec![text(NOTICE_KEY)]);
    assert!(logged_errors(&env).iter().any(|m| m.contains(JOURNAL_ERROR)));
    // Rust-only (UI finding 74): the level of the status.
    assert_eq!(env.sink.failures.last().map(String::as_str), env.sink.last_status());
}

// C#: FileActionControllerJournalNoticeTests.GroupMove_JournalPersistedFlag_DecidesWhetherTheNoticeAndLogLineAppear (true)
#[test]
fn group_move_journal_persisted_shows_no_notice_and_logs_no_error() {
    let mut env = pair_env();
    env.exec.script(group_result(true, None));

    env.run_action(0, None, Some(&p("pair.jpg")));
    env.run_worker();
    env.present_finished(false);

    assert!(!env.sink.statuses.contains(&text(NOTICE_KEY)));
    assert!(logged_errors(&env).iter().all(|m| !m.contains(JOURNAL_ERROR)));
}

// Extra twins of the C# append branches (FileActionController.cs lines 407 to 430 at b6847767); the C# suite has no test for them.
#[test]
fn copy_journal_not_persisted_appends_the_notice_to_copied_to() {
    let mut env = two_files_env(&["a.jpg", "z.jpg"]);
    env.exec.script(unsaved_single(Copy, &p("a.jpg"), "Copies/a.jpg"));

    env.run_action(1, None, Some(&p("a.jpg")));
    env.run_worker();
    env.present_finished(false);

    let copied = en("status.copiedTo", &[arg("fileName", "a.jpg")]);
    assert_eq!(
        env.sink.last_status(),
        Some(format!("{copied} {}", text(NOTICE_KEY)).as_str())
    );
    // Rust-only (UI finding 74): the level of the status.
    assert_eq!(env.sink.failures.last().map(String::as_str), env.sink.last_status());
}

#[test]
fn group_move_partner_missing_appends_the_notice_to_the_partner_missing_status() {
    let mut env = pair_env();
    env.exec.script(group_result(false, Some(vec![p("pair.cr2")])));

    env.run_action(0, None, Some(&p("pair.jpg")));
    env.run_worker();
    assert_eq!(env.present_finished(false), DONE_TRUE);

    let missing = en(
        "status.groupPartnerMissing",
        &[arg("fileName", "pair.jpg"), arg("missing", "pair.cr2")],
    );
    assert_eq!(
        env.sink.last_status(),
        Some(format!("{missing} {}", text(NOTICE_KEY)).as_str())
    );
    // Rust-only (UI finding 74): the level of the status.
    assert_eq!(env.sink.failures.last().map(String::as_str), env.sink.last_status());
}

#[test]
fn move_that_empties_the_catalog_appends_the_notice_to_all_images_processed() {
    let mut env = two_files_env(&["a.jpg"]);
    env.exec.script(unsaved_single(Move, &p("a.jpg"), "Sorted/a.jpg"));

    env.run_action(0, None, Some(&p("a.jpg")));
    env.run_worker();
    env.present_finished(false);

    let all = text("status.allImagesProcessed");
    assert_eq!(
        env.sink.last_status(),
        Some(format!("{all} {}", text(NOTICE_KEY)).as_str())
    );
    // Rust-only (UI finding 74): the level of the status.
    assert_eq!(env.sink.failures.last().map(String::as_str), env.sink.last_status());
}

#[test]
fn group_move_journal_not_persisted_after_folder_switch_announced_through_the_late_channel() {
    let mut env = pair_env();
    env.exec.script(group_result(false, None));

    env.run_action(0, None, Some(&p("pair.jpg")));
    env.clock.next_folder();
    assert_eq!(env.run_worker(), DONE_FALSE);

    assert_eq!(env.sink.late_statuses, vec![text(NOTICE_KEY)]);
    assert!(env.sink.statuses.is_empty());
    // Rust-only (UI finding 74): the level of the status.
    assert_eq!(env.sink.failures, env.sink.late_statuses);
}

// C#: FileActionControllerJournalNoticeTests.SingleMove_JournalNotPersistedAfterFolderSwitch_IsStillRegisteredForUndoAndTheNoticeIsShown
// (C# PR #538: the late single path registers the result for Undo, then shows the notice)
#[test]
fn single_move_journal_not_persisted_after_folder_switch_is_still_registered_for_undo_and_the_notice_is_shown() {
    let mut env = two_files_env(&["a.jpg", "z.jpg"]);
    env.exec.script(unsaved_single(Move, &p("a.jpg"), "Sorted/a.jpg"));

    env.run_action(0, None, Some(&p("a.jpg")));
    env.clock.next_folder();
    env.run_worker();

    let registered = env
        .undo
        .as_ref()
        .is_some_and(|u| u.lock().unwrap().has_last_undo_action());
    assert!(registered, "the late single result must be registered for Undo");
    assert_eq!(env.sink.late_statuses, vec![text(NOTICE_KEY)]);
    assert!(env.sink.statuses.is_empty());
    // Rust-only (UI finding 74): the level of the status.
    assert_eq!(env.sink.failures, env.sink.late_statuses);
}

// ---- UI finding 101 (Rust only, P-493): the warning is also latched, so no later status, folder switch or tail can lose it. --------

/// Move-to / Copy-to of `names[0]` into a real temp folder, with the scripted result of the fake executor.
fn move_copy_to(operation: FileOperationType, names: &[&str], scripted: impl FnOnce(&str) -> Scripted) -> Env {
    let root = TempRoot::new("journal-notice-move-copy");
    let photos = root.join("photos");
    let target = root.join("Target");
    std::fs::create_dir_all(&photos).expect("photos folder");
    std::fs::create_dir_all(&target).expect("target folder");
    let paths: Vec<String> = names
        .iter()
        .map(|name| photos.join(name).to_string_lossy().into_owned())
        .collect();
    let mut env = Env::new(AppSettings::default());
    env.load_paths(&paths);
    env.exec.script(scripted(&paths[0]));
    let mut picker = FixedPicker::new(Some(&target.to_string_lossy()));
    let current = paths[0].clone();
    let get_source = move || (None, Some(current.clone()));
    env.move_to_folder(Some(&mut picker), operation, true, &get_source)
        .expect("Move or Copy");
    if env.run_worker() == FileActionStep::Pending {
        env.present_finished(false);
    }
    assert_eq!(env.exec.recorded().len(), 1, "the action ran");
    env
}

#[test]
fn move_to_and_copy_to_latch_the_warning_once_also_with_a_missing_partner() {
    for operation in [Move, Copy] {
        let env = move_copy_to(operation, &["a.jpg", "z.jpg"], |source| {
            unsaved_single(operation, source, "Target/a.jpg")
        });
        assert_eq!(env.sink.journal_notices, 1, "{operation:?}");

        let env = move_copy_to(operation, &["pair.jpg", "pair.cr2", "z.jpg"], |_| {
            group_result(false, Some(vec![p("pair.cr2")]))
        });
        assert_eq!(env.sink.journal_notices, 1, "{operation:?} with a missing partner");
    }
}

#[test]
fn the_warning_is_latched_when_the_folder_changes_during_the_io_or_while_the_present_is_parked() {
    let mut env = two_files_env(&["a.jpg", "z.jpg"]);
    env.exec.script(unsaved_single(Move, &p("a.jpg"), "Sorted/a.jpg"));
    env.run_action(0, None, Some(&p("a.jpg")));
    env.clock.next_folder();
    env.run_worker();
    assert_eq!(env.sink.journal_notices, 1, "folder switched during the I/O");

    let mut env = two_files_env(&["a.jpg", "z.jpg"]);
    env.exec.script(unsaved_single(Move, &p("a.jpg"), "Sorted/a.jpg"));
    env.run_action(0, None, Some(&p("a.jpg")));
    assert_eq!(env.run_worker(), FileActionStep::Pending);
    env.clock.next_folder();
    env.present_finished(false);
    assert!(env.sink.statuses.is_empty(), "the parked status is dropped");
    assert_eq!(env.sink.journal_notices, 1, "folder switched while the present ran");
}

#[test]
fn the_warning_is_latched_when_the_bookkeeping_after_the_success_panics() {
    let mut env = two_files_env(&["a.jpg", "z.jpg"]);
    env.exec.script(unsaved_single(Move, &p("a.jpg"), "Sorted/a.jpg"));
    env.sink.panic_on_session = true;

    env.run_action(0, None, Some(&p("a.jpg")));
    env.run_worker();
    env.present_finished(false);

    assert_eq!(env.sink.journal_notices, 1);
}

#[test]
fn a_saved_or_a_failed_action_latches_nothing() {
    let mut env = two_files_env(&["a.jpg", "z.jpg"]);
    env.exec
        .script(Scripted::Single(single_ok(Move, &p("a.jpg"), Some("Sorted/a.jpg"))));
    env.run_action(0, None, Some(&p("a.jpg")));
    env.run_worker();
    env.present_finished(false);
    assert_eq!(env.sink.journal_notices, 0);

    let mut env = two_files_env(&["a.jpg", "z.jpg"]);
    let mut failed = single_fail(Move, &p("a.jpg"), "no");
    failed.journal_persisted = false;
    env.exec.script(Scripted::Single(failed));
    env.run_action(0, None, Some(&p("a.jpg")));
    env.run_worker();
    env.present_finished(false);
    assert_eq!(env.sink.journal_notices, 0);
}
