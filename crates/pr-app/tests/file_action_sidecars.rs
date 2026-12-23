//! What the controller does with the sidecar report of a Move/Copy and with an Undo that restored a photo and its sidecars
//! (`docs/LIGHTROOM-PLAN.md` R4a, Rust-only: no C# test to port). Fake executor, no disk, no Recycle Bin.

mod file_action_fakes;

use file_action_fakes::{
    Env, FixedPicker, Scripted, action, arg, en, group_failed, group_ok, member, p, single_fail, single_ok, text,
};
use pr_app::coordinators::file_actions::recycle::{FileActionDone, FileActionStep};
use pr_core::file_actions::types::{CompanionReport, FileActionResult, UndoResult};
use pr_core::model::FileOperationType::{self, Copy, Move};
use pr_core::settings::app_settings::AppSettings;
use pr_test_support::TempRoot;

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
