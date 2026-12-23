//! Mutation killers for the R4c changes of `pr-app` (rename and duplicate cleanup carry sidecars):
//! * the late status of a rename that failed (only a rename that left files out of place is worth saying late);
//! * which sidecars the Recovery window names when a Delete retry holds every sidecar back.
//!
//! Fake file system, fake Recycle Bin, no real disk beyond a `TempRoot` path prefix.

use crate::file_action_fakes;

use std::path::Path;
use std::sync::{Arc, Mutex};

use file_action_fakes::{EnglishTexts, ManualPort, RecordingLog, entry, member, p};
use pr_app::coordinators::file_actions::recycle::{
    FileActionController, FileActionCx, FileActionDeps, FileActionDone, FileActionStep,
};
use pr_app::coordinators::rename::FileRenameStatus;
use pr_app::coordinators::traits::{FileActionServiceExecutor, IFileActionSink};
use pr_app::presenters::recovery_presentation::{RecoveryTexts, RecoveryTimeFormatter};
use pr_app::presenters::recovery_window::{RecoveryRowModel, RecoveryWindowPresenter};
use pr_core::abstractions::{Clock, FileSystem, RecycleBin};
use pr_core::app_paths::AppPaths;
use pr_core::catalog::generation::GenerationClock;
use pr_core::catalog::natural_cmp::ManagedNaturalComparer;
use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::CatalogEntry;
use pr_core::file_actions::companion_texts::{self, CompanionText};
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::journal_line::JournalGroupMember;
use pr_core::file_actions::recovery_check::{
    RecoveryCheckResult, RecoveryGroupMemberCheck, RecoveryPathCheck, RecoveryPathStatus, RecoveryVerdict,
};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::file_actions::service::FileActionService;
use pr_core::file_actions::undo::{EnglishUndoTexts, FileActionGate, UndoService};
use pr_core::model::{FileOperationType, JournalState, RawPairMode};
use pr_core::settings::app_settings::AppSettings;
use pr_core::time::DateTimeUtc;
use pr_l10n::localizer::built_in_english_localizer;
use pr_test_support::{FakeClock, FakeFileSystem, FakeRecycleBin, TempRoot};

// ---- a rename over the in-memory disk (trimmed copy of the harness of `file_action_rename`) --------------------------

#[derive(Default)]
struct Sink {
    late: Vec<String>,
    status: Vec<String>,
    failures: Vec<String>,
}

impl IFileActionSink for Sink {
    fn set_failure_status(&mut self, value: &str) {
        self.failures.push(value.to_owned());
        self.status.push(value.to_owned());
    }
    fn show_late_failure_status(&mut self, value: &str) {
        self.failures.push(value.to_owned());
        self.late.push(value.to_owned());
    }
    fn set_status_text(&mut self, value: &str) {
        self.status.push(value.to_owned());
    }
    fn show_late_action_status(&mut self, value: &str) {
        self.late.push(value.to_owned());
    }
    fn on_files_renamed(&mut self, _paths: &PathKeyMap) -> bool {
        true
    }
    fn note_journal_not_saved(&mut self) {}
    fn on_catalog_changed(&mut self, _value: Option<&str>) {}
    fn present(&mut self, _index: i32) {}
    fn update_session_path(&mut self, _value: &str) {}
    fn notify_navigation_state_changed(&mut self) {}
}

struct RenameEnv {
    root: TempRoot,
    fs: Arc<FakeFileSystem>,
    catalog: ReviewCatalog,
    clock: Arc<GenerationClock>,
    fake_clock: Arc<FakeClock>,
    sink: Sink,
    worker: Arc<ManualPort>,
    controller: FileActionController,
}

impl RenameEnv {
    fn new(carrying: bool) -> Self {
        let root = TempRoot::new("file-action-r4c-mutants");
        let app = AppPaths::new(&root.join("appdata"), None, false);
        let fake_clock = Arc::new(FakeClock::new());
        let fs = Arc::new(FakeFileSystem::with_clock(fake_clock.clone()));
        let fs_dyn: Arc<dyn FileSystem> = fs.clone();
        let clock = Arc::new(GenerationClock::default());
        let journal = Arc::new(OperationJournal::new(&app, fs_dyn.clone(), fake_clock.clone()));
        let bin: Arc<dyn RecycleBin> = Arc::new(FakeRecycleBin::new(fs.clone()));
        let service = Arc::new(
            FileActionService::new(journal.clone(), fs_dyn.clone(), fake_clock.clone(), bin.clone())
                .with_carry_sidecars(Arc::new(move || carrying)),
        );
        let undo = Arc::new(Mutex::new(
            UndoService::new(journal, fs_dyn, bin, Arc::new(EnglishUndoTexts))
                .with_clock(fake_clock.clone())
                .with_gate(service.clone() as Arc<dyn FileActionGate>),
        ));
        let worker = ManualPort::new();
        let settings = Arc::new(AppSettings::default());
        let executor: Arc<dyn pr_app::coordinators::traits::IFileActionExecutor + Send + Sync> =
            Arc::new(FileActionServiceExecutor::new(service));
        let controller = FileActionController::new(FileActionDeps {
            clock: clock.clone(),
            file_actions: Some(executor),
            undo_service: Some(undo),
            dialog_service: None,
            preload_controller: None,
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
            catalog: ReviewCatalog::new(),
            clock,
            fake_clock,
            sink: Sink::default(),
            worker,
            controller,
        }
    }

    fn path(&self, name: &str) -> String {
        self.root.join(name).to_string_lossy().into_owned()
    }

    fn make(&self, name: &str) -> String {
        let path = self.path(name);
        self.fs.add_file_at(&path, b"rename fixture", self.fake_clock.utc_now());
        path
    }

    fn exists(&self, path: &str) -> bool {
        self.fs.file_exists(Path::new(path))
    }

    fn load(&mut self, names: &[&str]) -> Vec<String> {
        let paths: Vec<_> = names.iter().map(|name| self.make(name)).collect();
        let entries = paths
            .iter()
            .enumerate()
            .map(|(index, path)| {
                let ordinal = i64::try_from(index + 1).expect("small fixture");
                let stamp =
                    DateTimeUtc::from_ticks(637_135_310_450_000_000 + ordinal * 864_000_000_000).expect("stamp");
                CatalogEntry::new(path.clone()).expect("valid temp path").with_metadata(
                    1111 * ordinal,
                    stamp,
                    Some(10),
                    Some(20),
                )
            })
            .collect();
        self.catalog.reset(entries, RawPairMode::PreferJpeg, None);
        self.catalog.set_current(0);
        paths
    }

    /// Starts the rename, optionally switches the folder before the worker answers, and delivers the answer.
    fn rename(&mut self, source: &str, name: &str, switch_folder: bool) -> FileActionStep {
        let started = {
            let mut cx = FileActionCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            self.controller.rename(&mut cx, None, Some(source), name)
        };
        assert_eq!(started, FileActionStep::Pending);
        if switch_folder {
            self.fake_clock_folder_switch();
        }
        let mut result = FileActionStep::Pending;
        for event in self.worker.run_all() {
            let mut cx = FileActionCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            result = self.controller.handle_event(&mut cx, event);
        }
        result
    }

    fn fake_clock_folder_switch(&self) {
        self.clock.next_folder();
    }
}

fn renamed_status(step: FileActionStep) -> FileRenameStatus {
    match step {
        FileActionStep::Done(FileActionDone::Renamed(result)) => result.status,
        other => panic!("expected completed rename, got {other:?}"),
    }
}

/// A rename the service refused cleanly (nothing moved, nothing left out of place) says nothing late: the status line
/// belongs to the folder the user left, and there is no half-way state to warn about.
#[test]
fn rename_refused_cleanly_after_a_folder_change_stays_silent() {
    let mut env = RenameEnv::new(true);
    let paths = env.load(&["a.cr2", "b.jpg"]);
    env.make("a.xmp");
    // A different sidecar already holds the new name: the whole rename is refused before anything moves.
    env.fs
        .add_file_at(env.path("x.xmp"), b"someone else's", env.fake_clock.utc_now());

    let step = env.rename(&paths[0], "x", true);

    assert_eq!(renamed_status(step), FileRenameStatus::Failed);
    assert!(env.sink.late.is_empty(), "{:?}", env.sink.late);
    assert!(env.sink.failures.is_empty(), "{:?}", env.sink.failures);
    assert!(env.exists(&paths[0]) && env.exists(&env.path("a.xmp")));
}

/// The same refusal with the user still in the folder is a normal failure status (not a late one).
#[test]
fn rename_refused_cleanly_in_the_same_folder_is_a_plain_failure() {
    let mut env = RenameEnv::new(true);
    let paths = env.load(&["a.cr2", "b.jpg"]);
    env.make("a.xmp");
    env.fs
        .add_file_at(env.path("x.xmp"), b"someone else's", env.fake_clock.utc_now());

    let step = env.rename(&paths[0], "x", false);

    assert_eq!(renamed_status(step), FileRenameStatus::Failed);
    assert!(env.sink.late.is_empty(), "{:?}", env.sink.late);
    assert_eq!(env.sink.failures.len(), 1, "{:?}", env.sink.failures);
}

// ---- the Recovery window's list of held sidecars ------------------------------------------------------------------

struct FakeTime;

impl RecoveryTimeFormatter for FakeTime {
    fn format_local_general(&self, _: DateTimeUtc) -> String {
        "then".to_owned()
    }
}

/// One member check: its journal member, the status of its source and the verdict the check gave it.
fn checked(
    entry_line: &pr_core::file_actions::journal_line::JournalEntry,
    name: &str,
    status: RecoveryPathStatus,
    verdict: RecoveryVerdict,
) -> RecoveryGroupMemberCheck {
    let journaled: JournalGroupMember = member(&p(name), None, false, false).member;
    let source = RecoveryPathCheck::new(p(name), status, None, None, true);
    RecoveryGroupMemberCheck {
        member: journaled,
        check: RecoveryCheckResult {
            entry: entry_line.clone(),
            source,
            destination: None,
            verdict,
            group_members: None,
            sidecars_held: false,
        },
    }
}

/// Only the sidecars that are still in their folder and were not recycled are named as held: not one that is gone, not
/// one whose content changed, not one another verdict took, and not a photo.
#[test]
fn recovery_names_only_the_sidecars_that_are_still_there_and_were_not_recycled() {
    use RecoveryPathStatus::{Changed, Exists, Missing};
    use RecoveryVerdict::{AlreadyDone, NotRecycled, RecycleUnverifiable};

    let mut line = *entry(FileOperationType::Recycle, None);
    line.state = JournalState::Failed;
    line.source = p("a.cr2");
    let members = vec![
        checked(&line, "a.cr2", Missing, RecycleUnverifiable),
        checked(&line, "a.xmp", Exists, NotRecycled),
        // A sidecar that is already gone.
        checked(&line, "a.acr", Missing, RecycleUnverifiable),
        // A sidecar that is there but another verdict took.
        checked(&line, "b.xmp", Exists, AlreadyDone),
        // A sidecar that is not the one journaled.
        checked(&line, "c.xmp", Changed, NotRecycled),
        // Not a sidecar at all.
        checked(&line, "b.cr2", Exists, NotRecycled),
    ];
    line.group_members = Some(members.iter().map(|item| item.member.clone()).collect());
    let result = RecoveryCheckResult {
        entry: line.clone(),
        source: members[0].check.source.clone(),
        destination: None,
        verdict: NotRecycled,
        group_members: Some(members),
        sidecars_held: true,
    };

    let loc = built_in_english_localizer();
    let texts = RecoveryTexts {
        loc: &loc,
        time: &FakeTime,
        group_separator: ",",
    };
    let mut row = RecoveryRowModel::new(line);
    row.set_result(Some(result));
    let details = RecoveryWindowPresenter::details(&row, &texts);

    let code = loc.code();
    assert_eq!(
        details.explain_text,
        companion_texts::text_for(code, CompanionText::SidecarsHeld("a.xmp"))
    );
    assert_eq!(
        details.action_text,
        companion_texts::text_for(code, CompanionText::SidecarsHeldAction("a.xmp"))
    );
}
