//! Rust-only (workspace plan W12): `FolderListCoordinator` over a fake lister and a queued runner; one test lists real
//! folders in a `TempRoot`. `recv_timeout` is only a hang guard.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::folder_list::{
    FolderList, FolderListCoordinator, FolderListEvent, FolderLister, sibling_lister,
};
use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner, ThreadRunner};
use pr_core::text::dotnet_path::PathError;
use pr_test_support::TempRoot;

const GUARD: Duration = Duration::from_secs(20);

#[derive(Default)]
struct QueuedRunner {
    jobs: Mutex<VecDeque<BackgroundJob>>,
    started: AtomicUsize,
}

impl QueuedRunner {
    fn run_all(&self) {
        loop {
            let job = self.jobs.lock().unwrap().pop_front();
            let Some(job) = job else { return };
            job();
        }
    }

    fn started(&self) -> usize {
        self.started.load(Ordering::SeqCst)
    }
}

impl BackgroundRunner for QueuedRunner {
    fn run(&self, _name: &'static str, job: BackgroundJob) {
        self.started.fetch_add(1, Ordering::SeqCst);
        self.jobs.lock().unwrap().push_back(job);
    }
}

type Calls = Arc<Mutex<Vec<String>>>;
type Answer = Box<dyn Fn(&str) -> Result<Vec<String>, PathError> + Send + Sync>;

/// A lister that records what it was asked for.
fn recording(answer: Answer) -> (FolderLister, Calls) {
    let calls: Calls = Arc::default();
    let log = Arc::clone(&calls);
    let lister: FolderLister = Arc::new(move |folder: &str| {
        log.lock().unwrap().push(folder.to_owned());
        answer(folder)
    });
    (lister, calls)
}

fn abc() -> Answer {
    Box::new(|_: &str| Ok(vec![r"C:\pics\a".into(), r"C:\pics\b".into(), r"C:\pics\c".into()]))
}

struct Env {
    runner: Arc<QueuedRunner>,
    events: Arc<Mutex<Vec<FolderListEvent>>>,
    coordinator: FolderListCoordinator,
}

impl Env {
    fn new(lister: FolderLister) -> Self {
        let runner = Arc::new(QueuedRunner::default());
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let coordinator =
            FolderListCoordinator::new(lister, runner.clone(), move |event| sink.lock().unwrap().push(event));
        Self {
            runner,
            events,
            coordinator,
        }
    }

    /// Runs the queued jobs and hands every answer back; true when the list changed.
    fn finish(&mut self) -> bool {
        self.runner.run_all();
        let events = std::mem::take(&mut *self.events.lock().unwrap());
        let mut changed = false;
        for event in events {
            changed |= self.coordinator.complete(event);
        }
        changed
    }

    fn list(&self) -> &FolderList {
        self.coordinator.current().expect("a folder list")
    }
}

fn names(list: &FolderList) -> Vec<&str> {
    list.rows.iter().map(|row| row.name.as_str()).collect()
}

fn marked(list: &FolderList) -> Vec<&str> {
    list.rows
        .iter()
        .filter(|row| row.current)
        .map(|row| row.name.as_str())
        .collect()
}

#[test]
fn nothing_listed_until_asked() {
    let (lister, calls) = recording(abc());
    let mut env = Env::new(lister);
    assert!(!env.coordinator.want(None));
    assert!(!env.coordinator.want(Some("   ")));
    assert_eq!(env.runner.started(), 0);
    assert!(calls.lock().unwrap().is_empty());
}

#[test]
fn marks_the_current_folder_ignoring_case_and_trailing_separator() {
    let (lister, _) = recording(abc());
    let mut env = Env::new(lister);
    env.coordinator.want(Some("c:\\PICS\\B\\"));
    assert!(env.finish());
    assert_eq!(names(env.list()), ["a", "b", "c"]);
    assert_eq!(marked(env.list()), ["b"]);
    assert_eq!(env.list().folder, "c:\\PICS\\B\\");
}

#[test]
fn real_siblings_in_natural_order() {
    let root = TempRoot::new("folderlist");
    for name in ["Album 10", "Album 2", "Album 1"] {
        std::fs::create_dir(root.join(name)).unwrap();
        std::fs::write(root.join(name).join("photo.jpg"), b"x").unwrap();
    }
    std::fs::write(root.join("note.txt"), b"x").unwrap();
    let mut env = Env::new(sibling_lister());
    env.coordinator.want(Some(&root.join("Album 2").to_string_lossy()));
    assert!(env.finish());
    assert_eq!(names(env.list()), ["Album 1", "Album 2", "Album 10"]);
    assert_eq!(marked(env.list()), ["Album 2"]);
}

#[test]
fn drive_root_lists_itself() {
    let mut env = Env::new(sibling_lister());
    env.coordinator.want(Some("C:\\"));
    assert!(env.finish());
    assert_eq!(names(env.list()), ["C:\\"]);
    assert_eq!(marked(env.list()), ["C:\\"]);
}

#[test]
fn unreadable_parent_lists_only_the_current_folder() {
    let (lister, _) = recording(Box::new(|_: &str| Ok(Vec::new())));
    let mut env = Env::new(lister);
    env.coordinator.want(Some(r"C:\locked\mine"));
    assert!(env.finish());
    assert_eq!(names(env.list()), ["mine"]);
    assert_eq!(marked(env.list()), ["mine"]);
}

#[test]
fn bad_path_gives_no_list_and_no_retry() {
    let (lister, calls) = recording(Box::new(|_: &str| Err(PathError::Argument)));
    let mut env = Env::new(lister);
    assert!(!env.coordinator.is_listing());
    env.coordinator.want(Some(r"C:\bad"));
    assert!(env.coordinator.is_listing(), "asked and not answered");
    assert!(!env.finish());
    assert!(!env.coordinator.is_listing(), "a failure is an answer");
    assert!(env.coordinator.current().is_none());
    env.coordinator.want(Some(r"C:\bad"));
    env.finish();
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[test]
fn five_hundred_siblings_one_listing() {
    let (lister, calls) = recording(Box::new(|_: &str| {
        Ok((0..500).map(|i| format!(r"C:\many\folder {i}")).collect())
    }));
    let mut env = Env::new(lister);
    env.coordinator.want(Some(r"C:\many\folder 321"));
    env.finish();
    assert_eq!(env.list().rows.len(), 500);
    assert_eq!(marked(env.list()), ["folder 321"]);
    assert_eq!(calls.lock().unwrap().len(), 1);
}

#[test]
fn folder_change_before_the_job_runs_lists_only_the_new_one() {
    let (lister, calls) = recording(abc());
    let mut env = Env::new(lister);
    env.coordinator.want(Some(r"C:\pics\a"));
    env.coordinator.want(Some(r"C:\pics\c"));
    env.finish();
    assert_eq!(env.runner.started(), 1);
    assert_eq!(*calls.lock().unwrap(), [r"C:\pics\c"]);
    assert_eq!(marked(env.list()), ["c"]);
}

#[test]
fn folder_change_during_listing_drops_the_old_answer() {
    let (started_tx, started_rx) = channel();
    let (release_tx, release_rx) = channel::<()>();
    let release_rx = Mutex::new(release_rx);
    let (lister, calls) = recording(Box::new(move |folder: &str| {
        if folder.ends_with('a') {
            started_tx.send(()).unwrap();
            release_rx.lock().unwrap().recv_timeout(GUARD).unwrap();
        }
        abc()(folder)
    }));
    let (event_tx, event_rx) = channel();
    let mut coordinator = FolderListCoordinator::new(lister, Arc::new(ThreadRunner), move |event| {
        event_tx.send(event).unwrap();
    });
    coordinator.want(Some(r"C:\pics\a"));
    started_rx.recv_timeout(GUARD).unwrap();
    coordinator.want(Some(r"C:\pics\b"));
    assert_eq!(calls.lock().unwrap().len(), 1, "one listing at a time");
    release_tx.send(()).unwrap();
    let old = event_rx.recv_timeout(GUARD).unwrap();
    assert!(!coordinator.complete(old));
    assert!(coordinator.current().is_none());
    let new = event_rx.recv_timeout(GUARD).unwrap();
    assert!(coordinator.complete(new));
    assert_eq!(marked(coordinator.current().unwrap()), ["b"]);
}

#[test]
fn hiding_the_section_drops_the_list() {
    let (lister, calls) = recording(abc());
    let mut env = Env::new(lister);
    env.coordinator.want(Some(r"C:\pics\a"));
    env.finish();
    assert!(env.coordinator.want(None));
    assert!(env.coordinator.current().is_none());
    env.coordinator.want(Some(r"C:\pics\a"));
    assert!(env.finish());
    assert_eq!(calls.lock().unwrap().len(), 2);
}

#[test]
fn same_folder_is_not_listed_twice() {
    let (lister, calls) = recording(abc());
    let mut env = Env::new(lister);
    env.coordinator.want(Some(r"C:\pics\a"));
    env.finish();
    assert!(!env.coordinator.want(Some(r"c:\PICS\A")));
    env.finish();
    assert_eq!(calls.lock().unwrap().len(), 1);
    assert!(
        env.coordinator.want(Some(r"C:\pics\b")),
        "a new folder drops the old list at once"
    );
    assert!(env.coordinator.current().is_none());
}

#[test]
fn panicking_lister_releases_the_job() {
    let (lister, _) = recording(Box::new(|folder: &str| {
        assert!(!folder.ends_with('a'), "planned panic");
        abc()(folder)
    }));
    let mut env = Env::new(lister);
    env.coordinator.want(Some(r"C:\pics\a"));
    assert!(!env.finish());
    env.coordinator.want(Some(r"C:\pics\b"));
    assert!(env.finish());
    assert_eq!(env.runner.started(), 2);
}
