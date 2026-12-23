//! R4a mutation killers for the undo coordinator (`file_actions/undo.rs`): what `on_undone` shows for a rename undo
//! (status text and level), the step and status of a failed undo (`failed_status`), where `insert_restored_move` puts a
//! restored photo back, and what `remember_base_place` writes into the unfiltered order once a view was applied.
//!
//! The undo result is scripted (`Env::undo_with`), as in `file_action_undo.rs`; the rename undo uses a small copy of the harness
//! of `file_action_rename.rs` because only a controller that really renamed a photo treats the next undo as a rename undo.

use crate::file_action_fakes;

use std::sync::{Arc, Mutex};

use file_action_fakes::{
    EnglishTexts, Env, ManualPort, RecordingLog, RecordingPreload, Scripted, action, en, p, single_ok, text,
};
use pr_app::coordinators::file_actions::recycle::{
    FileActionController, FileActionCx, FileActionDeps, FileActionDone, FileActionEvent, FileActionStep, UndoOutcome,
};
use pr_app::coordinators::traits::{FileActionServiceExecutor, IFileActionExecutor, IFileActionSink};
use pr_core::abstractions::{FileSystem, RecycleBin};
use pr_core::app_paths::AppPaths;
use pr_core::catalog::generation::GenerationClock;
use pr_core::catalog::natural_cmp::ManagedNaturalComparer;
use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::CatalogEntry;
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::file_actions::service::FileActionService;
use pr_core::file_actions::types::UndoResult;
use pr_core::file_actions::undo::{EnglishUndoTexts, FileActionGate, UndoService};
use pr_core::model::{FileOperationType, RawPairMode};
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::shortcuts::ReviewAction;
use pr_l10n::template::LocArg;
use pr_test_support::{FakeClock, FakeFileSystem, FakeRecycleBin, TempRoot};

use FileOperationType::{Move, Recycle};

const FOLDER: &str = "photos";

// ---------------------------------------------------------------------------------------------------------------------
// Rename undo harness (a minimal copy of the one of `file_action_rename.rs`)
// ---------------------------------------------------------------------------------------------------------------------

#[derive(Default)]
struct Sink {
    maps: Vec<PathKeyMap>,
    presented: Vec<i32>,
    status: Vec<String>,
    failures: Vec<String>,
    nav: usize,
    /// `on_files_renamed` answers "the shown image is gone": the shell must present again (a parked rename tail).
    repaint: bool,
}

impl IFileActionSink for Sink {
    fn set_failure_status(&mut self, value: &str) {
        self.failures.push(value.to_owned());
        self.set_status_text(value);
    }
    fn show_late_failure_status(&mut self, value: &str) {
        self.failures.push(value.to_owned());
    }
    fn note_journal_not_saved(&mut self) {}
    fn set_status_text(&mut self, value: &str) {
        self.status.push(value.to_owned());
    }
    fn show_late_action_status(&mut self, _value: &str) {}
    fn on_catalog_changed(&mut self, _value: Option<&str>) {}
    fn present(&mut self, index: i32) {
        self.presented.push(index);
    }
    fn update_session_path(&mut self, _value: &str) {}
    fn notify_navigation_state_changed(&mut self) {
        self.nav += 1;
    }
    fn on_files_renamed(&mut self, paths: &PathKeyMap) -> bool {
        self.maps.push(paths.clone());
        !self.repaint // by default the shown image stays: no present, so the undo ends in the non-parked branch
    }
}

struct RenameEnv {
    root: TempRoot,
    fs: Arc<FakeFileSystem>,
    fake_clock: Arc<FakeClock>,
    catalog: ReviewCatalog,
    sink: Sink,
    worker: Arc<ManualPort>,
    controller: FileActionController,
}

impl RenameEnv {
    fn new() -> Self {
        let root = TempRoot::new("file-action-r4a-undo-state");
        let app = AppPaths::new(&root.join("appdata"), None, false);
        let fake_clock = Arc::new(FakeClock::new());
        let fs = Arc::new(FakeFileSystem::with_clock(fake_clock.clone()));
        let fs_dyn: Arc<dyn FileSystem> = fs.clone();
        let clock = Arc::new(GenerationClock::default());
        let journal = Arc::new(OperationJournal::new(&app, fs_dyn.clone(), fake_clock.clone()));
        let bin: Arc<dyn RecycleBin> = Arc::new(FakeRecycleBin::new(fs.clone()));
        let service = Arc::new(FileActionService::new(
            journal.clone(),
            fs_dyn.clone(),
            fake_clock.clone(),
            bin.clone(),
        ));
        let undo = Arc::new(Mutex::new(
            UndoService::new(journal, fs_dyn.clone(), bin, Arc::new(EnglishUndoTexts))
                .with_clock(fake_clock.clone())
                .with_gate(service.clone() as Arc<dyn FileActionGate>),
        ));
        let worker = ManualPort::new();
        let settings = Arc::new(AppSettings {
            actions: vec![ReviewAction {
                name: "Move".into(),
                shortcut: "Enter".into(),
                operation: Move,
                destination: root.join("Sorted").to_string_lossy().into_owned(),
                confirm: false,
            }],
            ..AppSettings::default()
        });
        let executor: Arc<dyn IFileActionExecutor + Send + Sync> = Arc::new(FileActionServiceExecutor::new(service));
        let controller = FileActionController::new(FileActionDeps {
            clock,
            file_actions: Some(executor),
            undo_service: Some(undo),
            dialog_service: None,
            preload_controller: Some(Arc::new(RecordingPreload::default())),
            natural_comparer: Arc::new(ManagedNaturalComparer),
            get_settings: Box::new(move || settings.clone()),
            file_system: Some(fs.clone()),
            remember_folder: None,
            worker: worker.clone(),
            texts: Arc::new(EnglishTexts::new()),
            log: Arc::new(RecordingLog::default()),
        });
        Self {
            root,
            fs,
            fake_clock,
            catalog: ReviewCatalog::new(),
            sink: Sink::default(),
            worker,
            controller,
        }
    }

    fn path(&self, name: &str) -> String {
        self.root.join(name).to_string_lossy().into_owned()
    }

    fn folder(&self) -> String {
        self.root.path().to_string_lossy().into_owned()
    }

    /// Three photos `a.jpg`, `b.jpg`, `c.jpg` on the fake disk; `b.jpg` is renamed to `x.jpg` (the catalog follows).
    fn renamed_b(&mut self) -> Vec<String> {
        use pr_core::abstractions::Clock;
        let paths: Vec<String> = ["a.jpg", "b.jpg", "c.jpg"].iter().map(|n| self.path(n)).collect();
        for path in &paths {
            self.fs.add_file_at(path, b"r4a", self.fake_clock.utc_now());
        }
        let entries = paths
            .iter()
            .map(|path| CatalogEntry::new(path.clone()).expect("valid temp path"))
            .collect();
        self.catalog.reset(entries, RawPairMode::PreferJpeg, None);
        self.catalog.set_current(1);
        let started = {
            let mut cx = FileActionCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            self.controller.rename(&mut cx, None, Some(&paths[1]), "x")
        };
        assert_eq!(started, FileActionStep::Pending);
        for event in self.worker.run_all() {
            let mut cx = FileActionCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            let step = self.controller.handle_event(&mut cx, event);
            assert!(
                matches!(step, FileActionStep::Done(FileActionDone::Renamed(_))),
                "{step:?}"
            );
        }
        assert_eq!(self.catalog.paths().get(1), Some(&self.path("x.jpg")));
        self.sink = Sink::default();
        paths
    }

    fn present_finished(&mut self) -> FileActionStep {
        let mut cx = FileActionCx {
            catalog: &mut self.catalog,
            sink: &mut self.sink,
        };
        self.controller.on_present_finished(&mut cx, false)
    }

    /// Starts the undo of the rename and delivers `scripted` instead of the result of the real undo.
    fn undo_delivering(&mut self, scripted: UndoResult) -> FileActionStep {
        let folder = self.folder();
        let started = {
            let mut cx = FileActionCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            self.controller.undo_last(&mut cx, Some(&folder))
        };
        assert_eq!(started, FileActionStep::Pending);
        let ticket = match self.worker.run_all().into_iter().next() {
            Some(FileActionEvent::Undone { ticket, .. }) => ticket,
            other => panic!("expected one Undone event, got {other:?}"),
        };
        let mut cx = FileActionCx {
            catalog: &mut self.catalog,
            sink: &mut self.sink,
        };
        self.controller.handle_event(
            &mut cx,
            FileActionEvent::Undone {
                ticket,
                outcome: UndoOutcome::Result(scripted),
            },
        )
    }
}

fn rename_undone_text(file_name: &str) -> String {
    en("status.renameUndone", &[LocArg::new("fileName", file_name.to_owned())])
}

fn undone_with(step: FileActionStep) -> UndoResult {
    match step {
        FileActionStep::Done(FileActionDone::Undone(Some(result))) => result,
        other => panic!("expected a finished undo, got {other:?}"),
    }
}

fn scripted(ok: bool, source: &str, destination: Option<&str>, error: Option<&str>) -> UndoResult {
    UndoResult::new(
        ok,
        Some(Move),
        source,
        destination.map(str::to_owned),
        error.map(str::to_owned),
    )
}

#[test]
fn rename_undo_without_restored_paths_rekeys_back_by_destination_and_source() {
    let mut env = RenameEnv::new();
    let paths = env.renamed_b();
    let x = env.path("x.jpg");

    let step = env.undo_delivering(scripted(true, &paths[1], Some(&x), None));

    assert_eq!(undone_with(step).source, paths[1]);
    assert_eq!(env.catalog.paths().to_vec(), paths);
    assert_eq!(env.sink.maps.len(), 1);
    assert_eq!(env.sink.maps[0].len(), 1);
    assert_eq!(env.sink.maps[0].get(&x), Some(&paths[1]));
    assert_eq!(env.sink.status, vec![rename_undone_text("b.jpg")]);
    assert!(env.sink.failures.is_empty());
    assert!(env.sink.presented.is_empty());
    assert_eq!(env.sink.nav, 1);
}

#[test]
fn rename_undo_with_an_empty_destination_rekeys_nothing() {
    let mut env = RenameEnv::new();
    let paths = env.renamed_b();
    let x = env.path("x.jpg");

    let step = env.undo_delivering(scripted(true, &paths[1], Some(""), None));

    assert_eq!(undone_with(step).source, paths[1]);
    assert_eq!(env.sink.maps.len(), 1);
    assert!(
        env.sink.maps[0].is_empty(),
        "no name pair is invented from an empty destination"
    );
    assert_eq!(env.catalog.paths().get(1), Some(&x));
    assert_eq!(env.sink.status, vec![rename_undone_text("b.jpg")]);
}

#[test]
fn rename_undo_with_a_note_shows_the_note_as_a_failure_status() {
    let mut env = RenameEnv::new();
    let paths = env.renamed_b();
    let x = env.path("x.jpg");

    env.undo_delivering(scripted(true, &paths[1], Some(&x), Some("partly restored")));

    assert_eq!(env.sink.status, vec!["partly restored".to_owned()]);
    assert_eq!(env.sink.failures, vec!["partly restored".to_owned()]);
    assert_eq!(env.catalog.paths().to_vec(), paths);
}

#[test]
fn rename_undo_with_an_empty_note_shows_the_plain_undone_text() {
    let mut env = RenameEnv::new();
    let paths = env.renamed_b();
    let x = env.path("x.jpg");

    env.undo_delivering(scripted(true, &paths[1], Some(&x), Some("")));

    assert_eq!(env.sink.status, vec![rename_undone_text("b.jpg")]);
    assert!(env.sink.failures.is_empty());
}

#[test]
fn failed_rename_undo_shows_its_error_as_a_failure() {
    let mut env = RenameEnv::new();
    let paths = env.renamed_b();
    let x = env.path("x.jpg");

    let step = env.undo_delivering(scripted(false, &paths[1], None, Some("cannot move back")));

    assert!(!undone_with(step).succeeded);
    assert_eq!(env.sink.status, vec!["cannot move back".to_owned()]);
    assert_eq!(env.sink.failures, vec!["cannot move back".to_owned()]);
    assert_eq!(env.catalog.paths().get(1), Some(&x), "a failed undo re-keys nothing");
}

#[test]
fn failed_rename_undo_without_a_message_says_there_is_nothing_to_undo() {
    let mut env = RenameEnv::new();
    env.renamed_b();

    let step = env.undo_delivering(UndoResult::new(false, None, "", None, None));

    assert!(!undone_with(step).succeeded);
    assert_eq!(env.sink.status, vec![text("status.nothingToUndo")]);
    assert!(
        env.sink.failures.is_empty(),
        "nothing to undo is information, not a failure"
    );
    assert_eq!(env.sink.maps.len(), 1, "a failed rename undo still tells the shell");
    assert!(env.sink.maps[0].is_empty());
    assert_eq!(env.sink.nav, 1);
}

#[test]
fn failed_rename_undo_never_rekeys_even_when_it_names_a_destination() {
    let mut env = RenameEnv::new();
    let paths = env.renamed_b();
    let x = env.path("x.jpg");

    env.undo_delivering(scripted(false, &paths[1], Some(&x), Some("cannot move back")));

    assert_eq!(env.sink.maps.len(), 1);
    assert!(env.sink.maps[0].is_empty(), "{:?}", env.sink.maps[0]);
    assert_eq!(env.catalog.paths().get(1), Some(&x));
}

#[test]
fn successful_rename_undo_restoring_outside_the_folder_takes_the_generic_path() {
    let mut env = RenameEnv::new();
    let paths = env.renamed_b();
    let x = env.path("x.jpg");
    let elsewhere = env.path("other/b.jpg");

    let step = env.undo_delivering(scripted(true, &elsewhere, Some(&x), None));

    assert_eq!(undone_with(step).source, elsewhere);
    assert!(env.sink.maps.is_empty(), "no rename is applied to this folder");
    assert!(env.sink.status.is_empty(), "{:?}", env.sink.status);
    assert_eq!(env.sink.nav, 1);
    assert_eq!(env.catalog.paths().get(1), Some(&x));
    assert_eq!(env.catalog.paths().len(), paths.len());
}

// A shell that must present again parks the end of the rename undo until the present is finished.

fn parked_rename_undo(ok: bool, error: Option<&str>) -> RenameEnv {
    let mut env = RenameEnv::new();
    env.renamed_b();
    let scripted = scripted(ok, &env.path("b.jpg"), Some(&env.path("x.jpg")), error);
    env.sink.repaint = true;
    let step = env.undo_delivering(scripted);
    assert_eq!(step, FileActionStep::Pending);
    assert_eq!(env.sink.presented, vec![1]);
    assert!(env.sink.status.is_empty(), "the status waits for the present");
    let step = env.present_finished();
    assert!(
        matches!(step, FileActionStep::Done(FileActionDone::Undone(Some(_)))),
        "{step:?}"
    );
    env
}

#[test]
fn parked_rename_undo_shows_the_undone_text_after_the_present() {
    let env = parked_rename_undo(true, None);

    assert_eq!(env.sink.status, vec![rename_undone_text("b.jpg")]);
    assert!(env.sink.failures.is_empty());
}

#[test]
fn parked_rename_undo_with_a_note_shows_the_note_as_a_failure() {
    let env = parked_rename_undo(true, Some("partly restored"));

    assert_eq!(env.sink.status, vec!["partly restored".to_owned()]);
    assert_eq!(env.sink.failures, vec!["partly restored".to_owned()]);
}

#[test]
fn parked_rename_undo_with_an_empty_note_shows_the_undone_text() {
    let env = parked_rename_undo(true, Some(""));

    assert_eq!(env.sink.status, vec![rename_undone_text("b.jpg")]);
    assert!(env.sink.failures.is_empty());
}

#[test]
fn parked_failed_rename_undo_shows_its_error_as_a_failure() {
    let env = parked_rename_undo(false, Some("cannot move back"));

    assert_eq!(env.sink.status, vec!["cannot move back".to_owned()]);
    assert_eq!(env.sink.failures, vec!["cannot move back".to_owned()]);
}

#[test]
fn parked_failed_rename_undo_without_a_message_says_nothing_to_undo() {
    let env = parked_rename_undo(false, None);

    assert_eq!(env.sink.status, vec![text("status.nothingToUndo")]);
}

// ---------------------------------------------------------------------------------------------------------------------
// failed_status
// ---------------------------------------------------------------------------------------------------------------------

fn result(
    ok: bool,
    op: FileOperationType,
    source: &str,
    restored: Option<Vec<String>>,
    error: Option<&str>,
) -> UndoResult {
    let mut r = UndoResult::new(ok, Some(op), source, None, error.map(str::to_string));
    r.restored_paths = restored;
    r
}

fn move_env_with(settings: AppSettings, names: &[&str]) -> Env {
    let mut env = Env::new(settings.clone());
    env.load(names);
    env.set_actions(
        settings,
        vec![
            action("MoveToSub", Move, "Sorted", false),
            action("DeleteIt", Recycle, "", false),
        ],
    );
    env
}

fn move_env(names: &[&str]) -> Env {
    move_env_with(AppSettings::default(), names)
}

/// Moves `name` away (the executor succeeds) so its review position is remembered.
fn do_move(env: &mut Env, name: &str) {
    env.exec
        .script(Scripted::Single(single_ok(Move, &p(name), Some("photos/Sorted/x.jpg"))));
    env.run_action(0, None, Some(&p(name)));
    env.run_worker();
    env.present_finished(false);
}

fn undo_and_finish(env: &mut Env, undo: UndoResult) -> FileActionStep {
    let step = env.undo_with(undo, Some(FOLDER));
    if step == FileActionStep::Pending {
        env.present_finished(false)
    } else {
        step
    }
}

#[test]
fn failed_undo_ends_with_its_result_and_shows_the_error_as_a_failure() {
    let mut env = move_env(&["a.jpg", "b.jpg"]);
    let failed = result(false, Move, &p("b.jpg"), None, Some("destination vanished"));

    let step = env.undo_with(failed.clone(), Some(FOLDER));

    assert_eq!(step, FileActionStep::Done(FileActionDone::Undone(Some(failed))));
    assert_eq!(env.sink.statuses, vec!["destination vanished".to_owned()]);
    assert_eq!(env.sink.failures, vec!["destination vanished".to_owned()]);
    assert_eq!(env.catalog_paths(), vec![p("a.jpg"), p("b.jpg")]);
}

#[test]
fn failed_undo_without_a_message_says_nothing_to_undo_and_is_no_failure() {
    let mut env = move_env(&["a.jpg"]);
    let nothing = UndoResult::new(false, None, "", None, None);

    let step = env.undo_with(nothing.clone(), Some(FOLDER));

    assert_eq!(step, FileActionStep::Done(FileActionDone::Undone(Some(nothing))));
    assert_eq!(env.sink.statuses, vec![text("status.nothingToUndo")]);
    assert!(env.sink.failures.is_empty());
}

#[test]
fn failed_undo_of_a_folder_that_was_left_keeps_the_new_folders_status_line() {
    let mut env = move_env(&["a.jpg"]);
    let failed = result(false, Move, &p("a.jpg"), None, Some("destination vanished"));
    let ticket = env.undo_begin(Some(FOLDER));
    env.clock.next_folder(); // another folder was opened while the undo ran

    let step = env.undo_deliver(ticket, failed.clone());

    assert_eq!(step, FileActionStep::Done(FileActionDone::Undone(Some(failed))));
    assert!(env.sink.statuses.is_empty(), "{:?}", env.sink.statuses);
    assert!(env.sink.failures.is_empty());
}

// ---------------------------------------------------------------------------------------------------------------------
// insert_restored_move: which restored paths reach the catalog
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn undo_with_several_unrelated_restored_photos_restores_all_of_them() {
    let mut env = move_env(&["a.jpg", "b.jpg", "c.jpg"]);
    do_move(&mut env, "b.jpg");
    assert_eq!(env.catalog_paths(), vec![p("a.jpg"), p("c.jpg")]);

    let restored = vec![p("b.jpg"), p("x.jpg")];
    undo_and_finish(&mut env, result(true, Move, &p("b.jpg"), Some(restored), None));

    let paths = env.catalog_paths();
    assert_eq!(paths.len(), 4, "{paths:?}");
    for name in ["a.jpg", "b.jpg", "c.jpg", "x.jpg"] {
        assert!(paths.contains(&p(name)), "{name} missing from {paths:?}");
    }
    assert_eq!(paths[0], p("a.jpg"));
}

#[test]
fn undo_of_a_lone_photo_with_only_its_sidecars_restores_the_photo_itself() {
    // RAW support off: a `.cr2` is no restorable member, so only the plain restore of the source puts it back.
    let settings = AppSettings {
        raw_support_enabled: false,
        ..AppSettings::default()
    };
    let mut env = move_env_with(settings, &["a.jpg", "b.cr2", "z.jpg"]);
    do_move(&mut env, "b.cr2");
    assert_eq!(env.catalog_paths(), vec![p("a.jpg"), p("z.jpg")]);

    undo_and_finish(
        &mut env,
        result(true, Move, &p("b.cr2"), Some(vec![p("b.cr2"), p("b.xmp")]), None),
    );

    assert_eq!(env.catalog_paths(), vec![p("a.jpg"), p("b.cr2"), p("z.jpg")]);
}

#[test]
fn undo_whose_restored_paths_hold_only_a_sidecar_restores_what_the_list_names() {
    // The list names no image: the member restore finds nothing to put back and the source is NOT restored plain.
    let mut env = move_env(&["a.jpg", "b.jpg", "c.jpg"]);
    do_move(&mut env, "b.jpg");

    undo_and_finish(&mut env, result(true, Move, &p("b.jpg"), Some(vec![p("b.xmp")]), None));

    assert_eq!(env.catalog_paths(), vec![p("a.jpg"), p("c.jpg")]);
}

// ---------------------------------------------------------------------------------------------------------------------
// remember_base_place
// ---------------------------------------------------------------------------------------------------------------------

fn base(env: &Env) -> Vec<String> {
    env.catalog.base_paths().to_vec()
}

fn apply_all_visible(env: &mut Env) {
    let all = env.catalog_paths();
    env.catalog.apply_view(&all);
    assert!(env.catalog.tracks_base_order());
}

#[test]
fn restored_first_photo_goes_to_the_front_of_the_base_order() {
    // The first photo of the review order is "z": the natural name order would put it last.
    let mut env = move_env(&["z.jpg", "a.jpg", "b.jpg"]);
    do_move(&mut env, "z.jpg");
    apply_all_visible(&mut env);
    assert_eq!(base(&env), vec![p("a.jpg"), p("b.jpg")]);

    undo_and_finish(&mut env, result(true, Move, &p("z.jpg"), None, None));

    assert_eq!(base(&env), vec![p("z.jpg"), p("a.jpg"), p("b.jpg")]);
    assert_eq!(env.catalog_paths(), vec![p("z.jpg"), p("a.jpg"), p("b.jpg")]);
}

#[test]
fn restored_photo_follows_its_remembered_predecessor_in_the_base_order() {
    // Review order is not name order: after "a" comes "d" (name order would put it behind "b").
    let mut env = move_env(&["c.jpg", "a.jpg", "d.jpg", "b.jpg"]);
    do_move(&mut env, "d.jpg");
    apply_all_visible(&mut env);

    undo_and_finish(&mut env, result(true, Move, &p("d.jpg"), None, None));

    assert_eq!(base(&env), vec![p("c.jpg"), p("a.jpg"), p("d.jpg"), p("b.jpg")]);
    assert_eq!(
        env.catalog_paths(),
        vec![p("c.jpg"), p("a.jpg"), p("d.jpg"), p("b.jpg")]
    );
}

#[test]
fn restored_photo_whose_predecessor_left_the_base_order_goes_by_natural_name() {
    let mut env = move_env(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    do_move(&mut env, "c.jpg"); // predecessor b
    do_move(&mut env, "b.jpg"); // predecessor a: b is gone too
    apply_all_visible(&mut env);
    assert_eq!(base(&env), vec![p("a.jpg"), p("d.jpg")]);

    undo_and_finish(&mut env, result(true, Move, &p("c.jpg"), None, None));

    assert_eq!(base(&env), vec![p("a.jpg"), p("c.jpg"), p("d.jpg")]);
    assert_eq!(env.catalog_paths(), vec![p("a.jpg"), p("c.jpg"), p("d.jpg")]);
}

#[test]
fn restored_photo_without_a_remembered_position_goes_by_natural_name() {
    let mut env = move_env(&["a.jpg", "c.jpg"]);
    apply_all_visible(&mut env);

    undo_and_finish(&mut env, result(true, Move, &p("bb.jpg"), None, None));

    assert_eq!(base(&env), vec![p("a.jpg"), p("bb.jpg"), p("c.jpg")]);
    assert_eq!(env.catalog_paths(), vec![p("a.jpg"), p("bb.jpg"), p("c.jpg")]);
}

#[test]
fn restored_photo_whose_predecessor_is_hidden_joins_the_base_order_behind_it() {
    let mut env = move_env(&["a.jpg", "b.jpg", "c.jpg", "d.jpg"]);
    do_move(&mut env, "c.jpg"); // predecessor b
    env.catalog.apply_view(&[p("a.jpg"), p("d.jpg")]); // b is hidden, c is in no order yet
    assert_eq!(base(&env), vec![p("a.jpg"), p("b.jpg"), p("d.jpg")]);

    // The empty list counts as "no list": the source itself is remembered.
    undo_and_finish(&mut env, result(true, Move, &p("c.jpg"), Some(Vec::new()), None));

    assert_eq!(base(&env), vec![p("a.jpg"), p("b.jpg"), p("c.jpg"), p("d.jpg")]);
    assert_eq!(env.catalog_paths(), vec![p("a.jpg"), p("c.jpg"), p("d.jpg")]);
}

#[test]
fn restored_capture_returns_to_its_place_in_the_base_order() {
    let mut env = Env::new(AppSettings::default());
    env.load_pair_between_two_photos(false); // zbefore, pair (jpg + cr2), aafter
    env.set_actions(
        AppSettings::default(),
        vec![
            action("MoveToSub", Move, "Sorted", false),
            action("DeleteIt", Recycle, "", false),
        ],
    );
    env.exec.script(Scripted::Group(file_action_fakes::group_ok(
        Move,
        vec![
            file_action_fakes::member(&p("pair.jpg"), Some("photos/Sorted/pair.jpg"), true, false),
            file_action_fakes::member(&p("pair.cr2"), Some("photos/Sorted/pair.cr2"), true, false),
        ],
        Some("photos/Sorted/pair.jpg"),
    )));
    env.run_action(0, None, Some(&p("pair.jpg")));
    env.run_worker();
    env.present_finished(false);
    apply_all_visible(&mut env);
    assert_eq!(base(&env), vec![p("zbefore.jpg"), p("aafter.jpg")]);

    undo_and_finish(
        &mut env,
        result(
            true,
            Move,
            &p("pair.jpg"),
            Some(vec![p("pair.jpg"), p("pair.cr2")]),
            None,
        ),
    );

    // The base order lists every member path of the capture, together, at the place the capture had.
    assert_eq!(
        base(&env),
        vec![p("zbefore.jpg"), p("pair.jpg"), p("pair.cr2"), p("aafter.jpg")]
    );
    assert_eq!(
        env.catalog_paths(),
        vec![p("zbefore.jpg"), p("pair.jpg"), p("aafter.jpg")]
    );
}
