//! R4a (mutation kills): what the file-action controller does with the review list after a rename and after undoing a rename.
//! Pins the placement of the selected photo, the status text, the step returned, the re-keying of the catalog, the journal
//! warning, the sidecar-name memory (`renamed_to`, capped at 512) and the partial undo. Fakes only: no real disk, no Recycle Bin.
use crate::file_action_fakes;

use std::path::Path;
use std::sync::{Arc, Mutex};

use file_action_fakes::{EnglishTexts, ManualPort, RecordingLog, RecordingPreload};
use pr_app::coordinators::file_actions::recycle::{
    FileActionController, FileActionCx, FileActionDeps, FileActionDone, FileActionStep,
};
use pr_app::coordinators::rename::FileRenameStatus;
use pr_app::coordinators::traits::{
    FileActionServiceExecutor, IFileActionExecutor, IFileActionSink, IPreloadController,
};
use pr_core::abstractions::{Clock, FileSystem, RecycleBin};
use pr_core::app_paths::AppPaths;
use pr_core::catalog::generation::GenerationClock;
use pr_core::catalog::natural_cmp::ManagedNaturalComparer;
use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::CatalogEntry;
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::file_actions::service::FileActionService;
use pr_core::file_actions::types::{CaptureGroupActionResult, FileActionResult};
use pr_core::file_actions::undo::{EnglishUndoTexts, FileActionGate, MoveOverride, UndoService};
use pr_core::model::{FileOperationType, RawPairMode};
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::shortcuts::ReviewAction;
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_test_support::{FakeClock, FakeFileSystem, FakeRecycleBin, TempRoot};

struct RenamePreload {
    inner: RecordingPreload,
    log: Arc<Mutex<Vec<String>>>,
}

impl std::ops::Deref for RenamePreload {
    type Target = RecordingPreload;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl IPreloadController for RenamePreload {
    fn preload_around(&self, center: i32) -> pr_imaging::preload::scheduler::RunHandle {
        self.log.lock().expect("ordered log").push(format!("Preload:{center}"));
        self.inner.preload_around(center)
    }
    fn try_consume_preloaded_key(&self, key: &pr_imaging::cache_key::ImageCacheKey) -> bool {
        self.inner.try_consume_preloaded_key(key)
    }
    fn cancel(&self) {
        self.log.lock().expect("ordered log").push("Cancel".into());
        self.inner.cancel();
    }
    fn remove_preloaded_keys_for_path(&self, path: &str) {
        self.inner.remove_preloaded_keys_for_path(path);
    }
    fn clear_preloaded_keys(&self) {
        self.inner.clear_preloaded_keys();
    }
}

#[derive(Default)]
struct Sink {
    keep: bool,
    maps: Vec<PathKeyMap>,
    presented: Vec<i32>,
    late: Vec<String>,
    status: Vec<String>,
    removed: Vec<Option<String>>,
    sessions: Vec<String>,
    nav: usize,
    effects: Vec<&'static str>,
    action_log: Arc<Mutex<Vec<String>>>,
    journal_notices: usize,
    failures: Vec<String>,
}

impl IFileActionSink for Sink {
    fn set_failure_status(&mut self, value: &str) {
        self.failures.push(value.to_owned());
        self.set_status_text(value);
    }

    fn show_late_failure_status(&mut self, value: &str) {
        self.show_late_action_status(value);
    }

    fn note_journal_not_saved(&mut self) {
        self.journal_notices += 1;
    }

    fn set_status_text(&mut self, value: &str) {
        self.effects.push("status");
        self.status.push(value.to_owned());
    }
    fn show_late_action_status(&mut self, value: &str) {
        self.late.push(value.to_owned());
    }
    fn on_catalog_changed(&mut self, value: Option<&str>) {
        self.removed.push(value.map(str::to_owned));
    }
    fn present(&mut self, index: i32) {
        self.effects.push("present");
        self.presented.push(index);
    }
    fn update_session_path(&mut self, value: &str) {
        self.sessions.push(value.to_owned());
    }
    fn notify_navigation_state_changed(&mut self) {
        self.effects.push("nav");
        self.nav += 1;
    }
    fn on_files_renamed(&mut self, paths: &PathKeyMap) -> bool {
        self.action_log
            .lock()
            .expect("ordered log")
            .push("OnFilesRenamed".into());
        self.effects.push("renamed");
        self.maps.push(paths.clone());
        self.keep
    }
}

type SingleTweak = Box<dyn Fn(&str) -> FileActionResult + Send>;
type GroupTweak = Box<dyn Fn() -> CaptureGroupActionResult + Send>;

/// Scripted replacement of the worker result of a rename (the real service is not run when a tweak is armed).
#[derive(Default)]
struct Tweaks {
    panic_rename: std::sync::atomic::AtomicBool,
    single: Mutex<Option<SingleTweak>>,
    group: Mutex<Option<GroupTweak>>,
}

struct TweakExec {
    inner: FileActionServiceExecutor,
    tweaks: Arc<Tweaks>,
}

impl IFileActionExecutor for TweakExec {
    fn is_busy(&self) -> bool {
        self.inner.is_busy()
    }
    fn lacks_recycle_bin(&self, path: &str) -> bool {
        self.inner.lacks_recycle_bin(path)
    }
    fn execute(
        &self,
        request: &pr_core::file_actions::types::FileActionRequest,
        cancel: &CancelToken,
    ) -> FileActionResult {
        self.inner.execute(request, cancel)
    }
    fn execute_group(
        &self,
        request: &pr_core::file_actions::types::CaptureGroupActionRequest,
        cancel: &CancelToken,
    ) -> CaptureGroupActionResult {
        self.inner.execute_group(request, cancel)
    }
    fn rename(&self, request: &pr_core::file_actions::rename::RenameRequest, cancel: &CancelToken) -> FileActionResult {
        if self.tweaks.panic_rename.load(std::sync::atomic::Ordering::SeqCst) {
            panic!("scripted rename executor panic");
        }
        if let Some(tweak) = self.tweaks.single.lock().expect("tweak").as_ref() {
            return tweak(&request.source);
        }
        self.inner.rename(request, cancel)
    }
    fn rename_group(
        &self,
        group: &pr_core::catalog::types::CaptureGroup,
        typed_stem: &str,
        cancel: &CancelToken,
    ) -> CaptureGroupActionResult {
        if let Some(tweak) = self.tweaks.group.lock().expect("tweak").as_ref() {
            return tweak();
        }
        self.inner.rename_group(group, typed_stem, cancel)
    }
}

struct RenameEnv {
    root: TempRoot,
    fs: Arc<FakeFileSystem>,
    catalog: ReviewCatalog,
    fake_clock: Arc<FakeClock>,
    clock: Arc<GenerationClock>,
    undo: Arc<Mutex<UndoService>>,
    tweaks: Arc<Tweaks>,
    sink: Sink,
    worker: Arc<ManualPort>,
    controller: FileActionController,
    undo_fail_at: Arc<std::sync::atomic::AtomicUsize>,
}

impl RenameEnv {
    fn new() -> Self {
        let root = TempRoot::new("file-action-rename");
        let app = AppPaths::new(&root.join("appdata"), None, false);
        let fake_clock = Arc::new(FakeClock::new());
        let fs = Arc::new(FakeFileSystem::with_clock(fake_clock.clone()));
        let fs_dyn: Arc<dyn FileSystem> = fs.clone();
        let clock = Arc::new(GenerationClock::default());
        let action_log = Arc::new(Mutex::new(Vec::new()));
        let preload = Arc::new(RenamePreload {
            inner: RecordingPreload::default(),
            log: action_log.clone(),
        });
        let move_observations = Arc::new(Mutex::new(Vec::new()));
        let move_override = |label: &'static str| -> MoveOverride {
            let observations = move_observations.clone();
            let move_clock = clock.clone();
            let move_preload = preload.clone();
            let move_fs = fs_dyn.clone();
            let log = action_log.clone();
            Arc::new(move |source, destination| {
                observations.lock().expect("move observations").push((
                    move_clock.current_navigation(),
                    move_clock.current_folder(),
                    move_preload.cancels.load(std::sync::atomic::Ordering::SeqCst),
                ));
                log.lock().expect("ordered log").push(label.into());
                move_fs.move_file(source, destination)
            })
        };
        let undo_moves = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let undo_fail_at = Arc::new(std::sync::atomic::AtomicUsize::new(usize::MAX));
        let journal = Arc::new(OperationJournal::new(&app, fs_dyn.clone(), fake_clock.clone()));
        let bin: Arc<dyn RecycleBin> = Arc::new(FakeRecycleBin::new(fs.clone()));
        let service = Arc::new(
            FileActionService::new(journal.clone(), fs_dyn.clone(), fake_clock.clone(), bin.clone())
                .with_move_override(move_override("IO")),
        );
        let undo = Arc::new(Mutex::new(
            UndoService::new(journal, fs_dyn.clone(), bin, Arc::new(EnglishUndoTexts))
                .with_move_override({
                    let inner = move_override("UndoIO");
                    let calls = undo_moves;
                    let fail_at = undo_fail_at.clone();
                    Arc::new(move |source: &Path, destination: &Path| {
                        let call = calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                        if call == fail_at.load(std::sync::atomic::Ordering::SeqCst) {
                            return Err(std::io::Error::other("scripted undo move failure"));
                        }
                        inner(source, destination)
                    })
                })
                .with_clock(fake_clock.clone())
                .with_gate(service.clone() as Arc<dyn FileActionGate>),
        ));
        fs.add_dir(root.join("Sorted"));
        let worker = ManualPort::new();
        let actions = vec![ReviewAction {
            name: "Move".into(),
            shortcut: "Enter".into(),
            operation: FileOperationType::Move,
            destination: root.join("Sorted").to_string_lossy().into_owned(),
            confirm: false,
        }];
        let settings = Arc::new(AppSettings {
            actions,
            ..AppSettings::default()
        });
        let settings_for_controller = settings;
        let tweaks = Arc::new(Tweaks::default());
        let executor: Arc<dyn pr_app::coordinators::traits::IFileActionExecutor + Send + Sync> = Arc::new(TweakExec {
            inner: FileActionServiceExecutor::new(service),
            tweaks: tweaks.clone(),
        });
        let controller = FileActionController::new(FileActionDeps {
            clock: clock.clone(),
            file_actions: Some(executor),
            undo_service: Some(undo.clone()),
            dialog_service: None,
            preload_controller: Some(preload.clone()),
            natural_comparer: Arc::new(ManagedNaturalComparer),
            get_settings: Box::new(move || settings_for_controller.clone()),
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
            fake_clock,
            clock,
            undo,
            tweaks,
            sink: Sink {
                keep: true,
                action_log,
                ..Sink::default()
            },
            worker,
            controller,
            undo_fail_at,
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

    fn exists(&self, name: &str) -> bool {
        self.fs.file_exists(Path::new(name))
    }

    fn rename(&mut self, source: &str, name: &str) -> FileActionStep {
        let mut cx = FileActionCx {
            catalog: &mut self.catalog,
            sink: &mut self.sink,
        };
        self.controller.rename(&mut cx, None, Some(source), name)
    }

    fn rename_done(&mut self, source: &str, name: &str) -> (FileRenameStatus, Option<String>) {
        let started = self.rename(source, name);
        let completed = if started == FileActionStep::Pending {
            self.deliver_worker()
        } else {
            started
        };
        done_rename(completed)
    }

    fn deliver_worker(&mut self) -> FileActionStep {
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

    fn undo(&mut self, folder: &str) -> FileActionStep {
        let start = {
            let mut cx = FileActionCx {
                catalog: &mut self.catalog,
                sink: &mut self.sink,
            };
            self.controller.undo_last(&mut cx, Some(folder))
        };
        assert_eq!(start, FileActionStep::Pending);
        self.deliver_worker()
    }
}

fn done_rename(step: FileActionStep) -> (FileRenameStatus, Option<String>) {
    match step {
        FileActionStep::Done(FileActionDone::Renamed(result)) => (result.status, result.new_path),
        other => panic!("expected completed rename, got {other:?}"),
    }
}

impl RenameEnv {
    fn finish_present(&mut self) -> FileActionStep {
        let mut cx = FileActionCx {
            catalog: &mut self.catalog,
            sink: &mut self.sink,
        };
        self.controller.on_present_finished(&mut cx, false)
    }

    /// Plain photos (real files on the fake disk), `current` selected.
    fn load(&mut self, names: &[&str], current: usize) -> Vec<String> {
        let paths: Vec<_> = names.iter().map(|name| self.make(name)).collect();
        let entries = paths
            .iter()
            .map(|p| CatalogEntry::new(p.clone()).expect("entry"))
            .collect();
        self.catalog.reset(entries, RawPairMode::PreferJpeg, None);
        self.catalog.set_current(i32::try_from(current).expect("small index"));
        paths
    }

    /// The next single rename does not run the service: the worker reports `build(source)` instead.
    fn script_single(&self, build: impl Fn(&str) -> FileActionResult + Send + 'static) {
        *self.tweaks.single.lock().expect("tweak") = Some(Box::new(build));
    }

    fn folder(&self) -> String {
        self.path("")
    }

    fn catalog_paths(&self) -> Vec<String> {
        self.catalog.paths().to_vec()
    }

    fn action_log(&self) -> Vec<String> {
        self.sink.action_log.lock().expect("ordered log").clone()
    }

    fn identity_registered(&self) -> bool {
        self.undo.lock().expect("undo").last_undo_action_identity().is_some()
    }
}

fn stamp() -> DateTimeUtc {
    DateTimeUtc::from_ticks(637_135_310_450_000_000).expect("stamp")
}

fn scripted(succeeded: bool, source: &str, destination: Option<String>) -> FileActionResult {
    FileActionResult::new(
        succeeded,
        FileOperationType::Move,
        source.to_owned(),
        destination,
        14,
        stamp(),
        (!succeeded).then(|| "scripted rename failure".to_owned()),
    )
}

fn load_capture_group(env: &mut RenameEnv, fillers: usize) -> (String, String, String) {
    let jpeg = env.make("shot.jpg");
    let raw = env.make("shot.cr2");
    let xmp = env.make("shot.xmp");
    let mut entries: Vec<CatalogEntry> = [&jpeg, &raw]
        .iter()
        .map(|p| CatalogEntry::new((*p).clone()).expect("entry"))
        .collect();
    for i in 0..fillers {
        entries.push(CatalogEntry::new(env.path(&format!("f{i:04}.jpg"))).expect("filler entry"));
    }
    env.catalog
        .reset(entries, RawPairMode::PreferJpeg, Some(std::slice::from_ref(&xmp)));
    let index = env.catalog.index_of(&jpeg);
    env.catalog.set_current(index);
    (jpeg, raw, xmp)
}

fn xmp_of_current(env: &RenameEnv) -> Option<String> {
    env.catalog
        .current()
        .and_then(|entry| entry.capture_group.as_ref())
        .and_then(|group| group.xmp_path().map(str::to_owned))
}

fn raw_of_current(env: &RenameEnv) -> Option<String> {
    env.catalog
        .current()
        .and_then(|entry| entry.capture_group.as_ref())
        .map(|group| group.raw_path().to_owned())
}

// ---------------------------------------------------------------------------------------------------------------------
// on_renamed: the folder is still the one that was shown
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn a_renamed_photo_is_re_keyed_in_place_keeps_the_selection_and_reports_renamed() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg", "c.jpg"], 1);
    let step = env.rename(&paths[1], "x");
    assert_eq!(step, FileActionStep::Pending);
    let step = env.deliver_worker();
    assert_eq!(done_rename(step), (FileRenameStatus::Renamed, Some(env.path("x.jpg"))));
    assert_eq!(
        env.catalog_paths(),
        [paths[0].clone(), env.path("x.jpg"), paths[2].clone()]
    );
    assert_eq!(env.catalog.current_index(), 1, "the renamed photo stays selected");
    assert!(env.exists(&env.path("x.jpg")) && !env.exists(&paths[1]));
    assert_eq!(env.sink.maps.len(), 1);
    assert_eq!(env.sink.maps[0].len(), 1);
    assert_eq!(env.sink.maps[0].get(&paths[1]), Some(&env.path("x.jpg")));
    assert_eq!(
        env.sink.status,
        ["Renamed b.jpg to x.jpg. Press Ctrl+Z to undo.".to_owned()]
    );
    assert!(env.sink.late.is_empty());
    assert!(env.sink.removed.is_empty(), "no entry was dropped");
    assert!(env.sink.sessions.is_empty());
    assert!(env.sink.presented.is_empty(), "the sink keeps the shown image");
    assert_eq!(env.sink.journal_notices, 0, "the journal line was written");
    assert_eq!(env.sink.effects, ["renamed", "status", "nav"]);
    assert!(env.identity_registered());
}

#[test]
fn a_rename_the_sink_cannot_keep_presents_the_selected_photo_and_finishes_after_the_present() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg", "c.jpg"], 2);
    env.sink.keep = false;
    assert_eq!(env.rename(&paths[2], "x"), FileActionStep::Pending);
    assert_eq!(
        env.deliver_worker(),
        FileActionStep::Pending,
        "parked until the present is done"
    );
    assert_eq!(env.sink.presented, [2]);
    assert_eq!(env.sink.effects, ["renamed", "present"]);
    assert!(env.sink.status.is_empty(), "the status waits for the present");
    assert_eq!(env.sink.nav, 0);
    let step = env.finish_present();
    assert_eq!(done_rename(step), (FileRenameStatus::Renamed, Some(env.path("x.jpg"))));
    assert_eq!(env.sink.effects, ["renamed", "present", "status", "nav"]);
    assert_eq!(
        env.sink.status,
        ["Renamed c.jpg to x.jpg. Press Ctrl+Z to undo.".to_owned()]
    );
    assert_eq!(env.catalog.current_index(), 2);
}

#[test]
fn a_rename_that_changes_nothing_leaves_the_list_alone_and_registers_no_undo() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg", "c.jpg"], 1);
    env.script_single(|source| {
        let mut result = scripted(true, source, Some(source.to_owned()));
        result.no_change = true;
        result
    });
    assert_eq!(env.rename(&paths[1], "x"), FileActionStep::Pending);
    let step = env.deliver_worker();
    assert_eq!(done_rename(step), (FileRenameStatus::NoChange, Some(paths[1].clone())));
    assert_eq!(
        env.catalog_paths(),
        paths,
        "an empty map must not conflict and drop the entry"
    );
    assert_eq!(env.catalog.current_index(), 1);
    assert!(env.sink.removed.is_empty());
    assert!(env.sink.sessions.is_empty());
    assert_eq!(env.sink.maps.len(), 1);
    assert!(env.sink.maps[0].is_empty());
    assert_eq!(env.sink.status, ["b.jpg already has that name.".to_owned()]);
    assert_eq!(env.sink.effects, ["renamed", "status", "nav"]);
    assert!(!env.identity_registered(), "nothing to undo");
}

#[test]
fn a_new_name_the_list_already_has_drops_the_old_entry_and_presents() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg", "c.jpg"], 1);
    let target = paths[2].clone();
    env.script_single(move |source| scripted(true, source, Some(target.clone())));
    assert_eq!(env.rename(&paths[1], "x"), FileActionStep::Pending);
    assert_eq!(env.deliver_worker(), FileActionStep::Pending);
    assert_eq!(env.catalog_paths(), [paths[0].clone(), paths[2].clone()]);
    assert_eq!(env.sink.removed, [Some(paths[1].clone())]);
    assert_eq!(
        env.sink.sessions,
        [paths[2].clone()],
        "the session follows the photo now selected"
    );
    assert_eq!(env.sink.presented, [1]);
    assert!(env.sink.maps[0].is_empty(), "a conflict re-keys nothing");
    assert!(!env.identity_registered(), "a conflict registers no undo");
    let step = env.finish_present();
    assert_eq!(done_rename(step), (FileRenameStatus::Renamed, Some(paths[2].clone())));
}

#[test]
fn the_journal_warning_is_raised_only_for_a_succeeded_rename_without_its_journal_line() {
    // succeeded and not persisted: one warning
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg"], 0);
    env.script_single(|source| {
        let mut result = scripted(true, source, Some(format!("{source}.moved")));
        result.journal_persisted = false;
        result.journal_error = Some("disk full".into());
        result
    });
    env.rename(&paths[0], "x");
    assert!(matches!(env.deliver_worker(), FileActionStep::Done(_)));
    assert_eq!(env.sink.journal_notices, 1);

    // failed and not persisted: no warning
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg"], 0);
    env.script_single(|source| {
        let mut result = scripted(false, source, None);
        result.journal_persisted = false;
        result.journal_error = Some("disk full".into());
        result
    });
    env.rename(&paths[0], "x");
    assert!(matches!(env.deliver_worker(), FileActionStep::Done(_)));
    assert_eq!(env.sink.journal_notices, 0);

    // succeeded and persisted: no warning
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg"], 0);
    env.script_single(|source| scripted(true, source, Some(format!("{source}.moved"))));
    env.rename(&paths[0], "x");
    assert!(matches!(env.deliver_worker(), FileActionStep::Done(_)));
    assert_eq!(env.sink.journal_notices, 0);
}

// ---------------------------------------------------------------------------------------------------------------------
// on_renamed: the folder changed while the worker renamed
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn after_a_folder_switch_a_renamed_photo_is_reported_late_and_stays_undoable() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg", "c.jpg"], 1);
    assert_eq!(env.rename(&paths[1], "x"), FileActionStep::Pending);
    env.clock.next_folder();
    let step = env.deliver_worker();
    assert_eq!(done_rename(step), (FileRenameStatus::Renamed, Some(env.path("x.jpg"))));
    assert_eq!(env.catalog_paths(), paths, "the new folder's list is not touched");
    assert!(env.sink.maps.is_empty());
    assert!(env.sink.status.is_empty());
    assert_eq!(
        env.sink.late,
        ["Renamed b.jpg to x.jpg. Press Ctrl+Z to undo.".to_owned()]
    );
    assert_eq!(env.sink.nav, 1);
    assert!(env.identity_registered());
}

#[test]
fn after_a_folder_switch_a_rename_that_changed_nothing_is_no_change_without_status_or_undo() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg"], 0);
    env.script_single(|source| {
        let mut result = scripted(true, source, Some(source.to_owned()));
        result.no_change = true;
        result
    });
    assert_eq!(env.rename(&paths[0], "x"), FileActionStep::Pending);
    env.clock.next_folder();
    let step = env.deliver_worker();
    assert_eq!(done_rename(step), (FileRenameStatus::NoChange, None));
    assert!(env.sink.late.is_empty());
    assert!(env.sink.status.is_empty());
    assert_eq!(env.sink.nav, 1);
    assert!(!env.identity_registered());
}

#[test]
fn after_a_folder_switch_a_failed_rename_is_failed_without_status_or_undo_even_when_the_source_left() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg"], 0);
    env.script_single(|source| {
        let mut result = scripted(false, source, Some(format!("{source}.moved")));
        result.source_removed = true;
        result
    });
    assert_eq!(env.rename(&paths[0], "x"), FileActionStep::Pending);
    env.clock.next_folder();
    let step = env.deliver_worker();
    assert_eq!(done_rename(step), (FileRenameStatus::Failed, None));
    assert!(env.sink.late.is_empty());
    assert!(env.sink.status.is_empty());
    assert_eq!(env.sink.nav, 1);
    assert!(!env.identity_registered());
}

// ---------------------------------------------------------------------------------------------------------------------
// register_rename: the memory of renamed names is capped at 512 entries
// ---------------------------------------------------------------------------------------------------------------------

/// Renames a capture group (3 names remembered), then `extra` scripted renames that remember one name each but register no
/// undo (a Copy result), so the capture group stays the undoable action. Then undoes the group and returns the sink's last map.
fn undo_group_after_remembering(extra: usize) -> (PathKeyMap, RenameEnv, [String; 3]) {
    let mut env = RenameEnv::new();
    let (jpeg, raw, xmp) = load_capture_group(&mut env, extra);
    assert_eq!(env.rename_done(&jpeg, "pic").0, FileRenameStatus::Renamed);
    env.script_single(|source| {
        FileActionResult::new(
            true,
            FileOperationType::Copy,
            source.to_owned(),
            Some(format!("{source}.copy")),
            14,
            stamp(),
            None,
        )
    });
    for i in 0..extra {
        let filler = env.path(&format!("f{i:04}.jpg"));
        assert_eq!(env.rename(&filler, "other"), FileActionStep::Pending, "rename {i}");
        env.clock.next_folder();
        let step = env.deliver_worker();
        assert_eq!(
            done_rename(step),
            (FileRenameStatus::Renamed, Some(format!("{filler}.copy")))
        );
    }
    let folder = env.folder();
    let step = env.undo(&folder);
    assert!(
        matches!(step, FileActionStep::Done(FileActionDone::Undone(Some(ref r))) if r.succeeded),
        "{step:?}"
    );
    let map = env.sink.maps.last().cloned().expect("undo map");
    (map, env, [jpeg, raw, xmp])
}

#[test]
fn the_remembered_names_survive_up_to_exactly_512_entries() {
    // 3 (the group) + 509 = 512: not above the cap, nothing is forgotten.
    let (map, env, [jpeg, raw, xmp]) = undo_group_after_remembering(509);
    assert_eq!(map.len(), 3, "{map:?}");
    assert_eq!(map.get(&env.path("pic.jpg")), Some(&jpeg));
    assert_eq!(map.get(&env.path("pic.cr2")), Some(&raw));
    assert_eq!(map.get(&env.path("pic.xmp")), Some(&xmp));
    assert_eq!(env.catalog.current().map(|e| e.path().to_owned()), Some(jpeg));
}

#[test]
fn the_remembered_names_are_forgotten_when_the_cap_of_512_is_exceeded() {
    // 3 + 510 = 513 > 512: the memory is cleared before the new name is stored, so the group's names are gone.
    let (map, env, [_jpeg, _raw, _xmp]) = undo_group_after_remembering(510);
    assert!(map.is_empty(), "{map:?}");
    assert_eq!(
        env.catalog.current().map(|e| e.path().to_owned()),
        Some(env.path("pic.jpg")),
        "nothing was re-keyed"
    );
}

// ---------------------------------------------------------------------------------------------------------------------
// apply_rename_undo / finish_rename_tail
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn undoing_a_rename_re_keys_back_and_keeps_the_selected_photo_and_the_status() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg", "c.jpg"], 1);
    assert_eq!(env.rename_done(&paths[1], "x").0, FileRenameStatus::Renamed);
    let folder = env.folder();
    let nav = env.sink.nav;
    env.sink.status.clear();
    let step = env.undo(&folder);
    assert!(
        matches!(step, FileActionStep::Done(FileActionDone::Undone(Some(ref r))) if r.succeeded),
        "{step:?}"
    );
    assert_eq!(env.catalog_paths(), paths);
    assert_eq!(env.catalog.current_index(), 1);
    assert!(env.exists(&paths[1]) && !env.exists(&env.path("x.jpg")));
    assert_eq!(env.sink.maps.last().map(PathKeyMap::len), Some(1));
    assert_eq!(
        env.sink.maps.last().and_then(|m| m.get(&env.path("x.jpg"))),
        Some(&paths[1])
    );
    assert!(env.sink.presented.is_empty());
    assert_eq!(env.sink.status, ["Rename undone: the file is b.jpg again.".to_owned()]);
    assert_eq!(env.sink.nav, nav + 1);
}

#[test]
fn undoing_a_rename_when_the_sink_cannot_keep_the_image_notifies_once_after_the_present() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg", "c.jpg"], 1);
    assert_eq!(env.rename_done(&paths[1], "x").0, FileRenameStatus::Renamed);
    env.sink.keep = false;
    env.sink.effects.clear();
    let folder = env.folder();
    assert_eq!(env.undo(&folder), FileActionStep::Pending);
    assert_eq!(env.sink.presented, [1]);
    assert_eq!(env.sink.effects, ["renamed", "present"]);
    let nav = env.sink.nav;
    let step = env.finish_present();
    assert!(
        matches!(step, FileActionStep::Done(FileActionDone::Undone(Some(ref r))) if r.succeeded),
        "{step:?}"
    );
    assert_eq!(
        env.sink.nav,
        nav + 1,
        "the navigation state is announced when the folder is still current"
    );
    assert_eq!(env.sink.effects, ["renamed", "present", "status", "nav"]);
}

#[test]
fn a_stale_undo_present_returns_the_undo_without_a_notification() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg"], 0);
    assert_eq!(env.rename_done(&paths[0], "x").0, FileRenameStatus::Renamed);
    env.sink.keep = false;
    let folder = env.folder();
    assert_eq!(env.undo(&folder), FileActionStep::Pending);
    env.clock.next_folder();
    let nav = env.sink.nav;
    let status = env.sink.status.len();
    let step = env.finish_present();
    assert!(
        matches!(step, FileActionStep::Done(FileActionDone::Undone(Some(_)))),
        "{step:?}"
    );
    assert_eq!(env.sink.nav, nav);
    assert_eq!(env.sink.status.len(), status);
}

#[test]
fn a_partial_undo_forgets_only_the_names_it_restored_so_the_retry_can_re_key_the_rest() {
    let mut env = RenameEnv::new();
    let (jpeg, raw, xmp) = load_capture_group(&mut env, 0);
    assert_eq!(env.rename_done(&jpeg, "pic").0, FileRenameStatus::Renamed);
    let folder = env.folder();

    // The second member move (the raw) fails after the jpeg is back.
    env.undo_fail_at.store(1, std::sync::atomic::Ordering::SeqCst);
    let first = env.undo(&folder);
    let FileActionStep::Done(FileActionDone::Undone(Some(first))) = first else {
        panic!("expected a finished undo, got {first:?}");
    };
    assert!(!first.succeeded, "{first:?}");
    assert_eq!(
        env.sink.maps.last().map(PathKeyMap::len),
        Some(1),
        "only the jpeg was restored"
    );
    assert!(env.exists(&jpeg) && !env.exists(&raw) && !env.exists(&xmp));
    assert_eq!(
        env.catalog_paths(),
        vec![jpeg.clone()],
        "the restored photo is re-keyed"
    );
    assert_eq!(
        raw_of_current(&env),
        Some(env.path("pic.cr2")),
        "the raw is still renamed"
    );
    assert_eq!(xmp_of_current(&env), Some(env.path("pic.xmp")));

    env.undo_fail_at.store(usize::MAX, std::sync::atomic::Ordering::SeqCst);
    let second = env.undo(&folder);
    let FileActionStep::Done(FileActionDone::Undone(Some(second))) = second else {
        panic!("expected a finished undo, got {second:?}");
    };
    assert!(second.succeeded, "{second:?}");
    assert!(env.exists(&jpeg) && env.exists(&raw) && env.exists(&xmp));
    // The retry still remembers the names of the raw and the sidecar (the jpeg's was forgotten by the first undo).
    let map = env.sink.maps.last().expect("retry map");
    assert_eq!(map.len(), 2, "{map:?}");
    assert_eq!(map.get(&env.path("pic.cr2")), Some(&raw));
    assert_eq!(map.get(&env.path("pic.xmp")), Some(&xmp));
    assert_eq!(raw_of_current(&env), Some(raw));
    assert_eq!(xmp_of_current(&env), Some(xmp));
    assert_eq!(env.catalog_paths(), [jpeg]);
}

// ---------------------------------------------------------------------------------------------------------------------
// on_renamed: the worker panicked
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn a_panicking_rename_in_the_current_folder_preloads_the_selected_photo_and_reports_failed() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg", "c.jpg"], 2);
    env.tweaks.panic_rename.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(env.rename(&paths[2], "x"), FileActionStep::Pending);
    env.sink.action_log.lock().expect("ordered log").clear();
    let step = env.deliver_worker();
    assert_eq!(done_rename(step), (FileRenameStatus::Failed, None));
    assert_eq!(env.catalog_paths(), paths);
    assert_eq!(env.sink.maps.len(), 1);
    assert!(env.sink.maps[0].is_empty());
    assert_eq!(
        env.action_log(),
        ["OnFilesRenamed", "Preload:2"],
        "the kept image is preloaded around the selection"
    );
    assert!(env.sink.presented.is_empty());
    assert_eq!(env.sink.status.len(), 1);
    assert!(env.sink.status[0].contains("c.jpg"), "{:?}", env.sink.status);
    assert_eq!(env.sink.nav, 1);
}

#[test]
fn a_panicking_rename_the_sink_cannot_keep_presents_the_selection_and_parks_the_failure() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg", "c.jpg"], 1);
    env.sink.keep = false;
    env.tweaks.panic_rename.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(env.rename(&paths[1], "x"), FileActionStep::Pending);
    env.sink.action_log.lock().expect("ordered log").clear();
    assert_eq!(env.deliver_worker(), FileActionStep::Pending);
    assert_eq!(env.sink.presented, [1]);
    assert!(env.sink.status.is_empty(), "the status waits for the present");
    assert_eq!(env.sink.nav, 0);
    assert_eq!(env.action_log(), ["OnFilesRenamed"], "no preload while presenting");
    let step = env.finish_present();
    assert_eq!(done_rename(step), (FileRenameStatus::Failed, None));
    assert_eq!(env.sink.status.len(), 1);
    assert!(env.sink.status[0].contains("b.jpg"), "{:?}", env.sink.status);
    assert_eq!(env.sink.nav, 1);
}

#[test]
fn a_panicking_rename_after_a_folder_switch_touches_neither_the_sink_list_nor_the_preload() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg", "c.jpg"], 1);
    env.sink.keep = false;
    env.tweaks.panic_rename.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(env.rename(&paths[1], "x"), FileActionStep::Pending);
    env.sink.action_log.lock().expect("ordered log").clear();
    env.clock.next_folder();
    let step = env.deliver_worker();
    assert_eq!(done_rename(step), (FileRenameStatus::Failed, None));
    assert!(env.sink.maps.is_empty());
    assert!(env.sink.presented.is_empty());
    assert!(env.sink.status.is_empty());
    assert!(env.action_log().is_empty(), "{:?}", env.action_log());
    assert_eq!(env.sink.nav, 1);
}

// ---------------------------------------------------------------------------------------------------------------------
// on_renamed: the journal warning of a capture-group rename
// ---------------------------------------------------------------------------------------------------------------------

fn journal_notices_after_group_rename(succeeded: bool, persisted: bool) -> usize {
    let mut env = RenameEnv::new();
    let (jpeg, _raw, _xmp) = load_capture_group(&mut env, 0);
    *env.tweaks.group.lock().expect("tweak") = Some(Box::new(move || {
        let mut result = CaptureGroupActionResult::new(
            succeeded,
            false,
            FileOperationType::Move,
            "group",
            None,
            Vec::new(),
            None,
        );
        result.journal_persisted = persisted;
        result.journal_error = (!persisted).then(|| "disk full".to_owned());
        result
    }));
    assert_eq!(env.rename(&jpeg, "pic"), FileActionStep::Pending);
    assert!(matches!(env.deliver_worker(), FileActionStep::Done(_)));
    env.sink.journal_notices
}

#[test]
fn the_journal_warning_of_a_group_rename_is_raised_only_for_a_succeeded_one_without_its_journal_line() {
    assert_eq!(journal_notices_after_group_rename(true, false), 1);
    assert_eq!(journal_notices_after_group_rename(false, false), 0);
    assert_eq!(journal_notices_after_group_rename(true, true), 0);
    assert_eq!(journal_notices_after_group_rename(false, true), 0);
}

#[test]
fn a_panicking_rename_with_an_empty_list_neither_presents_nor_preloads() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg"], 0);
    let path = paths[0].clone();
    env.sink.keep = false;
    env.tweaks.panic_rename.store(true, std::sync::atomic::Ordering::SeqCst);
    assert_eq!(env.rename(&path, "x"), FileActionStep::Pending);
    // The list is emptied while the worker runs (same folder generation).
    env.catalog.reset(Vec::new(), RawPairMode::PreferJpeg, None);
    env.sink.action_log.lock().expect("ordered log").clear();
    let step = env.deliver_worker();
    assert_eq!(done_rename(step), (FileRenameStatus::Failed, None));
    assert!(env.sink.presented.is_empty());
    assert_eq!(
        env.action_log(),
        ["OnFilesRenamed"],
        "no preload around a missing selection"
    );
    assert_eq!(env.sink.status.len(), 1);
    assert_eq!(env.sink.nav, 1);
}

// ---------------------------------------------------------------------------------------------------------------------
// on_renamed: failure flag, no-change of a group, emptied list; apply_rename_undo outside the folder and with an empty list
// ---------------------------------------------------------------------------------------------------------------------

#[test]
fn only_a_failed_rename_is_shown_as_a_failure() {
    // failed: failure status
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg"], 0);
    env.script_single(|source| scripted(false, source, None));
    env.rename(&paths[0], "x");
    let step = env.deliver_worker();
    assert_eq!(done_rename(step), (FileRenameStatus::Failed, None));
    assert_eq!(env.sink.status.len(), 1);
    assert_eq!(env.sink.failures, env.sink.status);
    assert!(env.sink.status[0].contains("a.jpg"), "{:?}", env.sink.status);

    // succeeded: information
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg"], 0);
    env.rename(&paths[0], "x");
    env.deliver_worker();
    assert_eq!(env.sink.status.len(), 1);
    assert!(env.sink.failures.is_empty(), "{:?}", env.sink.failures);

    // nothing changed: information
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg"], 0);
    env.script_single(|source| {
        let mut result = scripted(true, source, Some(source.to_owned()));
        result.no_change = true;
        result
    });
    env.rename(&paths[0], "x");
    env.deliver_worker();
    assert_eq!(env.sink.status, ["a.jpg already has that name.".to_owned()]);
    assert!(env.sink.failures.is_empty(), "{:?}", env.sink.failures);
}

#[test]
fn a_failed_rename_parked_behind_a_present_is_still_shown_as_a_failure() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg", "b.jpg"], 0);
    env.sink.keep = false;
    env.script_single(|source| scripted(false, source, None));
    env.rename(&paths[0], "x");
    assert_eq!(env.deliver_worker(), FileActionStep::Pending);
    assert!(env.sink.failures.is_empty());
    let step = env.finish_present();
    assert_eq!(done_rename(step), (FileRenameStatus::Failed, None));
    assert_eq!(env.sink.failures.len(), 1);
    assert_eq!(env.sink.failures, env.sink.status);
}

#[test]
fn a_succeeded_group_rename_that_moved_nothing_is_no_change() {
    let mut env = RenameEnv::new();
    let (jpeg, _raw, _xmp) = load_capture_group(&mut env, 0);
    *env.tweaks.group.lock().expect("tweak") = Some(Box::new(|| {
        CaptureGroupActionResult::new(true, false, FileOperationType::Move, "group", None, Vec::new(), None)
    }));
    assert_eq!(env.rename(&jpeg, "pic"), FileActionStep::Pending);
    let step = env.deliver_worker();
    assert_eq!(done_rename(step), (FileRenameStatus::NoChange, Some(jpeg.clone())));
    assert_eq!(env.sink.status, ["shot.jpg already has that name.".to_owned()]);
    assert_eq!(env.catalog_paths(), [jpeg]);
    assert!(env.sink.failures.is_empty());
}

#[test]
fn a_rename_finishing_on_an_emptied_list_neither_presents_nor_preloads() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg"], 0);
    env.sink.keep = false;
    assert_eq!(env.rename(&paths[0], "x"), FileActionStep::Pending);
    env.catalog.reset(Vec::new(), RawPairMode::PreferJpeg, None);
    env.sink.action_log.lock().expect("ordered log").clear();
    let step = env.deliver_worker();
    assert_eq!(done_rename(step), (FileRenameStatus::Renamed, Some(env.path("x.jpg"))));
    assert!(env.sink.presented.is_empty());
    assert_eq!(
        env.action_log(),
        ["IO", "OnFilesRenamed"],
        "no preload after the rename"
    );
    assert_eq!(env.sink.nav, 1);
}

#[test]
fn undoing_a_rename_on_an_emptied_list_neither_presents_nor_preloads() {
    let mut env = RenameEnv::new();
    let paths = env.load(&["a.jpg"], 0);
    assert_eq!(env.rename_done(&paths[0], "x").0, FileRenameStatus::Renamed);
    env.catalog.reset(Vec::new(), RawPairMode::PreferJpeg, None);
    env.sink.keep = false;
    env.sink.action_log.lock().expect("ordered log").clear();
    let folder = env.folder();
    let step = env.undo(&folder);
    assert!(
        matches!(step, FileActionStep::Done(FileActionDone::Undone(Some(ref r))) if r.succeeded),
        "{step:?}"
    );
    assert!(env.sink.presented.is_empty());
    assert!(
        !env.action_log().iter().any(|line| line.starts_with("Preload")),
        "{:?}",
        env.action_log()
    );
}

#[test]
fn a_partial_undo_seen_from_another_folder_re_keys_nothing_and_forgets_nothing() {
    let mut env = RenameEnv::new();
    let (jpeg, raw, xmp) = load_capture_group(&mut env, 0);
    assert_eq!(env.rename_done(&jpeg, "pic").0, FileRenameStatus::Renamed);
    env.undo_fail_at.store(1, std::sync::atomic::Ordering::SeqCst);
    let elsewhere = env.path("Elsewhere");
    let first = env.undo(&elsewhere);
    let FileActionStep::Done(FileActionDone::Undone(Some(first))) = first else {
        panic!("expected a finished undo, got {first:?}");
    };
    assert!(!first.succeeded, "{first:?}");
    assert!(env.exists(&jpeg), "the jpeg is back on disk");
    assert_eq!(
        env.sink.maps.last().map(PathKeyMap::len),
        Some(1),
        "the sink hears about the restored photo"
    );
    assert_eq!(
        env.catalog_paths(),
        vec![env.path("pic.jpg")],
        "this listing is not re-keyed from another folder"
    );

    // The remembered names are all still there: the retry from the right folder restores everything it can.
    env.undo_fail_at.store(usize::MAX, std::sync::atomic::Ordering::SeqCst);
    let folder = env.folder();
    let second = env.undo(&folder);
    assert!(
        matches!(second, FileActionStep::Done(FileActionDone::Undone(Some(_)))),
        "{second:?}"
    );
    assert!(env.exists(&jpeg) && env.exists(&raw) && env.exists(&xmp));
    assert_eq!(env.catalog_paths(), vec![jpeg.clone()]);
    assert_eq!(raw_of_current(&env), Some(raw));
}
