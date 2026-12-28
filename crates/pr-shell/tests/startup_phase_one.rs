//! Hidden-dispatcher failure paths, and when the first half asks Explorer for the folder order.
#![cfg(windows)]
#[path = "common/startup_fixture.rs"]
mod startup_fixture;
use pr_app::startup::{launch::ShellLaunch, options::EXPLORER_PREFETCH_TIMEOUT};
use pr_core::{
    abstractions::{ExplorerOrderProvider, NullLog, SystemClock},
    app_paths::AppPaths,
    catalog::explorer_types::{ExplorerGroupState, ExplorerOrderStatus, ExplorerQueryProgress, ExplorerViewSnapshot},
    io::physical::PhysicalFileSystem,
    model::{ImageSortMode, InstanceMode},
    settings::{
        app_settings::{AppSettings, EnglishSettingsTexts},
        store::SettingsStore,
    },
    sync::CancelToken,
    time::DateTimeUtc,
};
use pr_platform_win::{host::message_loop::MessageLoop, instance_scope::InstanceScope};
use pr_shell::startup::{
    error::StartupError,
    graph::{GraphBuilder, GraphOverrides, production_graph_builder_with},
    options::ShellStartupOptions,
    phase_one::PhaseOneOutcome,
};
use pr_test_support::{FakeFileSystem, FakeRecycleBin, TempRoot};
use startup_fixture::{StartupFixture, on_ui};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, mpsc},
    time::Duration,
};

/// Records the prefetch calls; phase one never asks for a snapshot.
#[derive(Default)]
struct RecordingExplorer {
    prefetched: Mutex<Vec<(PathBuf, Duration)>>,
}

impl RecordingExplorer {
    fn calls(&self) -> Vec<(PathBuf, Duration)> {
        self.prefetched.lock().unwrap().clone()
    }
}

impl ExplorerOrderProvider for RecordingExplorer {
    fn try_get_snapshot_progressive(
        &self,
        folder: &Path,
        _timeout: Duration,
        _progress: Option<&(dyn Fn(ExplorerQueryProgress) + Sync)>,
        _batch_size: usize,
        _cancel: &CancelToken,
    ) -> ExplorerViewSnapshot {
        ExplorerViewSnapshot {
            folder: folder.to_string_lossy().into_owned(),
            ordered_paths: Vec::new(),
            sort_columns: Vec::new(),
            group_state: ExplorerGroupState::Unknown,
            status: ExplorerOrderStatus::NoMatchingWindow,
            reason: None,
            captured_utc: DateTimeUtc::now(),
        }
    }

    fn prefetch(&self, folder: &Path, timeout: Duration) {
        self.prefetched.lock().unwrap().push((folder.to_path_buf(), timeout));
    }
}

/// The production graph with every file under `root`, a fake Recycle Bin and `explorer`.
fn graph_builder(root: &TempRoot, explorer: Arc<RecordingExplorer>) -> GraphBuilder {
    production_graph_builder_with(GraphOverrides {
        paths: Some(AppPaths::new(root.path(), None, false)),
        log: Some(Arc::new(NullLog)),
        recycle_bin: Some(Arc::new(FakeRecycleBin::new(Arc::new(FakeFileSystem::new())))),
        explorer_order: Some(explorer),
        ..GraphOverrides::default()
    })
}

/// Writes the `config.json` the graph of [`graph_builder`] loads.
fn save_sort_mode(root: &TempRoot, mode: ImageSortMode) {
    let store = SettingsStore::new(
        AppPaths::new(root.path(), None, false),
        Arc::new(PhysicalFileSystem),
        Arc::new(NullLog),
        Arc::new(SystemClock),
        Arc::new(EnglishSettingsTexts),
    );
    let mut settings = AppSettings::new(&EnglishSettingsTexts);
    settings.image_sort_mode = Some(mode);
    store.save(settings).unwrap();
}

fn instance_prefix() -> String {
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_nanos();
    format!("PhotoReviewRsTest{}x{stamp:032x}", std::process::id())
}

fn parse(args: &[String]) -> ShellLaunch {
    ShellLaunch::parse(args, &PhysicalFileSystem, &NullLog)
}

struct PhaseOneRun {
    /// The one outcome, with the number of prefetch calls made when it was reported.
    outcome: Result<PhaseOneOutcome, StartupError>,
    calls_at_done: usize,
}

/// Runs the first half to its end; the message loop delivers the worker results.
fn run_phase_one(rig: &StartupFixture, explorer: &Arc<RecordingExplorer>) -> PhaseOneRun {
    let reported = Rc::new(RefCell::new(Vec::new()));
    let sink = reported.clone();
    let recorder = explorer.clone();
    rig.state.start_phase_one(Box::new(move |outcome| {
        sink.borrow_mut().push(PhaseOneRun {
            outcome,
            calls_at_done: recorder.calls().len(),
        });
        MessageLoop::quit(0);
    }));
    rig.message_loop.run().unwrap();
    let mut reported = reported.borrow_mut();
    assert_eq!(reported.len(), 1, "exactly one outcome");
    reported.remove(0)
}

fn options(prefix: String, builder: GraphBuilder) -> ShellStartupOptions {
    ShellStartupOptions {
        instance_name_prefix: prefix,
        install_process_hooks: false,
        graph_builder: Some(builder),
        load_second_screen: false,
        ..ShellStartupOptions::default()
    }
}

#[test]
#[ignore = "native: needs desktop"]
fn phase_one_primary_prefetches_the_launch_folder_once_before_proceed() {
    // New: the first instance still hands phase two a prefetched Explorer answer.
    on_ui(|| {
        let root = TempRoot::new("phase-one-primary");
        save_sort_mode(&root, ImageSortMode::Name);
        let explorer = Arc::new(RecordingExplorer::default());
        let args = vec![root.path().to_string_lossy().into_owned()];
        let launch = parse(&args);
        let folder = PathBuf::from(launch.launch_folder.clone().unwrap());
        let builder = graph_builder(&root, explorer.clone());
        let rig = StartupFixture::with_launch(options(instance_prefix(), builder), args, launch);
        let run = run_phase_one(&rig, &explorer);
        assert!(matches!(run.outcome, Ok(PhaseOneOutcome::Proceed)));
        assert_eq!(run.calls_at_done, 1);
        assert_eq!(explorer.calls(), [(folder, EXPLORER_PREFETCH_TIMEOUT)]);
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn phase_one_with_the_default_sort_does_not_prefetch() {
    // New (differs from C#): the folder load never reads Explorer's order in this mode.
    on_ui(|| {
        let root = TempRoot::new("phase-one-default-sort");
        save_sort_mode(&root, ImageSortMode::Default);
        let explorer = Arc::new(RecordingExplorer::default());
        let args = vec![root.path().to_string_lossy().into_owned()];
        let launch = parse(&args);
        assert!(launch.launch_folder.is_some());
        let builder = graph_builder(&root, explorer.clone());
        let rig = StartupFixture::with_launch(options(instance_prefix(), builder), args, launch);
        let run = run_phase_one(&rig, &explorer);
        assert!(matches!(run.outcome, Ok(PhaseOneOutcome::Proceed)));
        assert!(explorer.calls().is_empty());
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn phase_one_refused_second_instance_forwards_without_prefetching() {
    // New: a launch that only forwards its file never queries Explorer.
    on_ui(|| {
        let root = TempRoot::new("phase-one-second");
        save_sort_mode(&root, ImageSortMode::Name);
        let prefix = instance_prefix();
        let (received_tx, received) = mpsc::channel();
        let owner = InstanceScope::with_options(
            InstanceMode::SingleWindow,
            move |paths| {
                let _ = received_tx.send(paths.to_vec());
            },
            None,
            &prefix,
            None,
            true,
        )
        .unwrap();
        assert!(owner.try_acquire(None).unwrap());
        let explorer = Arc::new(RecordingExplorer::default());
        let args = vec![root.path().to_string_lossy().into_owned()];
        let launch = parse(&args);
        let forwarded = launch.existing_paths().to_vec();
        let builder = graph_builder(&root, explorer.clone());
        let rig = StartupFixture::with_launch(options(prefix, builder), args, launch);
        let run = run_phase_one(&rig, &explorer);
        assert!(matches!(run.outcome, Ok(PhaseOneOutcome::SecondInstanceExit)));
        assert!(explorer.calls().is_empty());
        assert_eq!(received.recv_timeout(Duration::from_secs(10)).unwrap(), forwarded);
        drop(rig);
        owner.dispose();
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn phase_one_without_a_launch_folder_does_not_prefetch() {
    // New: nothing to ask Explorer about.
    on_ui(|| {
        let root = TempRoot::new("phase-one-no-folder");
        save_sort_mode(&root, ImageSortMode::Name);
        let explorer = Arc::new(RecordingExplorer::default());
        let builder = graph_builder(&root, explorer.clone());
        let rig = StartupFixture::with_launch(options(instance_prefix(), builder), Vec::new(), parse(&[]));
        let run = run_phase_one(&rig, &explorer);
        assert!(matches!(run.outcome, Ok(PhaseOneOutcome::Proceed)));
        assert!(explorer.calls().is_empty());
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn phase_one_smoke_prefetches_once() {
    // New: smoke takes no lock and keeps the prefetch.
    on_ui(|| {
        let root = TempRoot::new("phase-one-smoke");
        save_sort_mode(&root, ImageSortMode::Name);
        let explorer = Arc::new(RecordingExplorer::default());
        let args = vec!["--smoke".to_owned(), root.path().to_string_lossy().into_owned()];
        let launch = parse(&args);
        let builder = graph_builder(&root, explorer.clone());
        let rig = StartupFixture::with_launch(options(instance_prefix(), builder), args, launch);
        let run = run_phase_one(&rig, &explorer);
        assert!(matches!(run.outcome, Ok(PhaseOneOutcome::Proceed)));
        assert_eq!(run.calls_at_done, 1);
        assert_eq!(explorer.calls().len(), 1);
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn phase_one_settings_failure_does_not_prefetch() {
    // New: a start-up that cannot go on never queries Explorer.
    on_ui(|| {
        let root = TempRoot::new("phase-one-settings-failure");
        save_sort_mode(&root, ImageSortMode::Name);
        let explorer = Arc::new(RecordingExplorer::default());
        let inner = graph_builder(&root, explorer.clone());
        let builder: GraphBuilder = Box::new(move |inputs| {
            let graph = inner(inputs)?;
            graph
                .settings_store
                .subscribe_changed(Box::new(|_| Err(std::io::Error::other("settings failed"))));
            Ok(graph)
        });
        let args = vec![root.path().to_string_lossy().into_owned()];
        let launch = parse(&args);
        let rig = StartupFixture::with_launch(options(instance_prefix(), builder), args, launch);
        let run = run_phase_one(&rig, &explorer);
        assert!(matches!(run.outcome, Err(StartupError::Settings(_))));
        assert!(explorer.calls().is_empty());
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn phase_one_failure_in_the_graph_builder_calls_done_once_with_err() {
    // New: ShellStartup.RunStartupGuardedAsync failure before any worker is started.
    on_ui(|| {
        let options = ShellStartupOptions {
            install_process_hooks: false,
            graph_builder: Some(Box::new(|_| Err(std::io::Error::other("graph failed").into()))),
            ..ShellStartupOptions::default()
        };
        let rig = StartupFixture::new(options);
        let calls = Rc::new(RefCell::new(Vec::new()));
        let sink = calls.clone();
        rig.state
            .start_phase_one(Box::new(move |result| sink.borrow_mut().push(result)));
        assert_eq!(calls.borrow().len(), 1, "synchronous failure, exactly once");
        assert!(matches!(&calls.borrow()[0], Err(StartupError::Graph(m)) if m == "graph failed"));
        assert!(!rig.root.join("operations.jsonl").exists());
    });
}

#[test]
#[ignore = "native: needs desktop"]
fn phase_one_a_panicking_graph_builder_is_reported_once_without_leaking_state() {
    // New: guarded startup must not unwind out of the dispatcher.
    on_ui(|| {
        let options = ShellStartupOptions {
            graph_builder: Some(Box::new(|_| panic!("graph panicked"))),
            install_process_hooks: false,
            ..ShellStartupOptions::default()
        };
        let rig = StartupFixture::new(options);
        let state = Rc::downgrade(&rig.state);
        let calls = Rc::new(RefCell::new(Vec::new()));
        let sink = calls.clone();
        rig.state
            .start_phase_one(Box::new(move |result| sink.borrow_mut().push(result)));
        assert_eq!(calls.borrow().len(), 1);
        assert!(matches!(&calls.borrow()[0], Err(StartupError::Panicked(m)) if m == "graph panicked"));
        drop(rig);
        assert!(state.upgrade().is_none());
    });
}
