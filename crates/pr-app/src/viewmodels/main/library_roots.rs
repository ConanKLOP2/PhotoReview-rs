//! Rust-only, no C# counterpart: the library folders of the view model, their updates and the searches that look in
//! them. The store is `pr_core::library::index`; nothing here reads or writes it on the UI thread.
//!
//! - Nothing runs until a panel that needs the folders is on screen, and without `library.json` nothing is read then.
//! - Changes of `library.json` run one at a time, in order. A scan runs only on request; while one runs no folder is
//!   added, removed or moved.
//! - A window close stops the scan and waits until the index it holds and the changes asked for are written.
//! - A search result is shown as a list of photos (`list_view`), in the workspace layout only.
//! - A running search is canceled when another folder, view or search is asked for. Its result does not replace the
//!   view once the user went on: another photo or selection, a command for a photo, or Develop.
//! - The index follows what the app does to photos ([`LibraryFollow`]); a scan and a search write what it holds first.
//! - Which folders ask for an update is read from their indexes: once, and again after a change of them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pr_core::abstractions::{Clock, FileSystem, UiAction};
use pr_core::edit::store::EditStore;
use pr_core::library::collections::CollectionStore;
use pr_core::library::index::{LibraryFollow, LibraryRoot, LibraryStore, is_within};
use pr_core::library::json_store::StoreError;
use pr_core::library::searches::{SavedSearch, Scope, SearchStore};
use pr_core::library::stacks::StackStore;
use pr_core::library::view::SortSpec;
use pr_core::sync::CancelToken;
use pr_core::text::{eq_ignore_case, ignore_case_key};
use pr_core::time::DateTimeUtc;

use super::collections::CollectionOp;
use super::list_view::{FoundList, ListKind, ListOf, PhotoList};
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::library_query::{
    LibraryQueryError, LibraryQueryRequest, LibraryQueryResult, LibraryQueryRunner,
};
use crate::coordinators::library_scan::{
    FindOutcome, FindStores, LibraryScanWorker, LibraryScanner, RootState, ScanEvent, ScanOptions, ScanSummary,
    find_again, probe_root,
};
use crate::coordinators::metadata_index::{CheckedMetadataSource, PreloadGate};
use crate::coordinators::zoom_detail::{BackgroundRunner, catch_job};
use crate::input::shortcut_router::WorkspaceKeys;
use crate::localization::search_texts::{self, SearchText};
use crate::workspace::panels::PanelKind;

/// Photos read between two progress reports of a scan.
const PROGRESS_STEP: usize = 25;

/// What the library needs. Its files are read and written on workers only.
pub struct LibraryDeps {
    pub file_system: Arc<dyn FileSystem>,
    pub source: Arc<dyn CheckedMetadataSource>,
    pub gate: Arc<dyn PreloadGate>,
    pub store: Arc<LibraryStore>,
    pub edits: Arc<EditStore>,
    pub collections: Arc<CollectionStore>,
    pub searches: Arc<SearchStore>,
    pub clock: Arc<dyn Clock>,
    /// Runs the scans; production gives one below normal priority.
    pub scan_runner: Arc<dyn BackgroundRunner>,
}

impl fmt::Debug for LibraryDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LibraryDeps").finish_non_exhaustive()
    }
}

/// A click in the library folders panel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RootAction {
    Add(String),
    Update(String),
    Stop,
    Remove(String),
    /// Asks where the folder is now.
    FindAgain(String),
}

/// One folder of the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootRow {
    pub path: String,
    /// The day of the last update, `yyyy-mm-dd`.
    pub updated: Option<String>,
    /// `None` until it was asked.
    pub state: Option<RootState>,
    /// The index of it, or of a folder below it, may not list what is there now.
    pub needs_update: bool,
}

/// What the library folders panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RootsView {
    pub rows: Vec<RootRow>,
    /// The open folder, when it can be added.
    pub addable: Option<String>,
    /// Photos read and to read, while a scan runs. The second number grows as folders are listed.
    pub progress: Option<(usize, usize)>,
    /// `library.json` cannot be read.
    pub unreadable: bool,
    /// What the last scan did.
    pub last: Option<ScanSummary>,
}

/// What is known about the search result on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoundView {
    /// The oldest last update of the folders searched; `None` when one of them was never updated.
    pub updated: Option<String>,
    pub not_read: usize,
    pub missing: usize,
    pub offline: usize,
    /// Folders and indexes that could not be read, and so were not searched.
    pub unsearched: usize,
    /// Photos for which a condition has no answer; they are not listed.
    pub undecided: usize,
    /// Photos a text condition could not look at: their folder was indexed before the texts were.
    pub without_texts: usize,
    /// Folders of the filter that are no longer in the library, and so were not searched.
    pub left_out: Vec<String>,
}

/// A change of the library files, or a read of the folders.
#[derive(Debug, Clone)]
enum RootJob {
    Load,
    Add(String),
    Remove(String),
    Stamp(String, DateTimeUtc),
    Find { old: String, new: String },
}

/// What a worker of the library reports.
#[derive(Debug)]
pub enum LibraryEvent {
    /// The running job is over. `roots` is `library.json` as it is now, when it could be read.
    Done {
        result: Result<Option<FindOutcome>, String>,
        roots: Option<Vec<LibraryRoot>>,
    },
    Probed(Vec<(String, RootState)>),
    /// The roots whose indexes ask for an update.
    Stale(Vec<String>),
    Scan(ScanEvent),
    /// A search ended.
    Found {
        sequence: u64,
        /// The write mark of the metadata index when the search started.
        since: u64,
        result: Box<Result<LibraryQueryResult, LibraryQueryError>>,
    },
}

struct Connected {
    file_system: Arc<dyn FileSystem>,
    store: Arc<LibraryStore>,
    collections: Arc<CollectionStore>,
    searches: Arc<SearchStore>,
    clock: Arc<dyn Clock>,
    worker: LibraryScanWorker,
    query: Arc<LibraryQueryRunner>,
}

/// The search that runs.
struct Querying {
    name: String,
    sequence: u64,
    /// Its place among the open requests. Any load that starts cancels it.
    number: u64,
    folders: Option<Vec<String>>,
    /// The order of the filter, for the list.
    sort: Option<SortSpec>,
    /// The photo a rating key acted on, and the selection, when the search was asked for.
    photo: Option<String>,
    selection: u64,
    /// A command for a photo ran since.
    touched: bool,
}

/// The library of one window.
#[derive(Default)]
pub(super) struct LibraryRootsState {
    connected: Option<Connected>,
    /// Set apart from `connected`: it may be connected before or after the library.
    stacks: Option<Arc<StackStore>>,
    roots: Vec<LibraryRoot>,
    states: HashMap<String, RootState>,
    unreadable: bool,
    queue: VecDeque<RootJob>,
    running: Option<RootJob>,
    /// The folder load the list was asked for.
    asked: Option<i64>,
    probes: usize,
    /// By key, the roots that ask for an update.
    stale: HashSet<String>,
    /// The indexes were read for it, or are being read.
    checked: bool,
    checking: bool,
    /// They changed while they were read.
    check_again: bool,
    /// The root a scan runs on, and its counts so far.
    scanning: Option<(String, ScanSummary)>,
    last: Option<ScanSummary>,
    querying: Option<Querying>,
    query_cancel: CancelToken,
    sequence: u64,
    /// Window-close waiters kept until the writes are done.
    idle_waiters: RefCell<Vec<UiAction>>,
}

impl LibraryRootsState {
    pub(super) fn idle(&self) -> bool {
        self.running.is_none()
            && self.queue.is_empty()
            && self.probes == 0
            && !self.checking
            && self.scanning.is_none()
            && self.querying.is_none()
    }

    fn writing(&self) -> bool {
        self.scanning.is_some()
            || self
                .running
                .iter()
                .chain(&self.queue)
                .any(|job| !matches!(job, RootJob::Load))
    }

    pub(super) fn set_stacks(&mut self, stacks: Arc<StackStore>) {
        self.stacks = Some(stacks);
    }

    pub(super) fn set_follow(&mut self, follow: Arc<LibraryFollow>) {
        if let Some(connected) = self.connected.as_mut() {
            connected.worker.set_follow(follow);
        }
    }

    fn stop_scan(&self) {
        if let Some(connected) = &self.connected {
            connected.worker.stop();
        }
    }
}

fn run_job(
    file_system: &dyn FileSystem,
    store: &LibraryStore,
    collections: &CollectionStore,
    stacks: Option<&StackStore>,
    searches: &SearchStore,
    job: &RootJob,
) -> Result<Option<FindOutcome>, StoreError> {
    match job {
        RootJob::Load => Ok(None),
        RootJob::Add(folder) => store.add_root(folder).map(|_| None),
        RootJob::Remove(folder) => store.remove_root_and_index(folder).map(|_| None),
        RootJob::Stamp(folder, at) => store.set_updated(folder, *at).map(|()| None),
        RootJob::Find { old, new } => {
            let stores = FindStores {
                file_system,
                library: store,
                collections,
                stacks,
                searches,
            };
            find_again(stores, old, new).map(Some)
        }
    }
}

/// The roots below which a folder that is there has an index asking for an update. Reads the head of every index, and
/// all of one that asks: a damaged index of a folder without photos is never written again, so it would ask for good.
fn stale_roots(file_system: &dyn FileSystem, store: &LibraryStore, roots: Vec<String>) -> Vec<String> {
    let folders: Vec<String> = store
        .shard_files()
        .unwrap_or_default()
        .iter()
        .filter_map(|file| {
            let head = store.read_shard_head(file).ok().flatten()?;
            // A folder that is gone, hidden or too deep is in no update, so it would ask for good.
            let asks = head.needs_update()
                && file_system.directory_exists(Path::new(&head.folder))
                && store.scan_reaches(&roots, &head.folder)
                && matches!(store.read_shard_file(file), Ok(Some(_)));
            asks.then_some(head.folder)
        })
        .collect();
    roots
        .into_iter()
        .filter(|root| folders.iter().any(|folder| is_within(folder, root)))
        .collect()
}

impl MainViewModel {
    /// Connect the library. Once, before the first key. Nothing is read until a panel asks.
    pub fn set_library(&mut self, deps: LibraryDeps) {
        let scanner = Arc::new(LibraryScanner::new(
            Arc::clone(&deps.file_system),
            Arc::clone(&deps.source),
            Arc::clone(&deps.gate),
            Arc::clone(&deps.store),
            Arc::clone(&deps.clock),
            Arc::clone(&self.log),
        ));
        let query = Arc::new(LibraryQueryRunner::new(
            Arc::clone(&deps.file_system),
            deps.source,
            deps.gate,
            Arc::clone(&deps.store),
            deps.edits,
            Arc::clone(&deps.collections),
            Arc::clone(&self.log),
        ));
        let follow = Arc::new(LibraryFollow::new(Arc::clone(&deps.store)));
        self.roots.connected = Some(Connected {
            worker: LibraryScanWorker::new(scanner, deps.scan_runner),
            file_system: deps.file_system,
            store: deps.store,
            collections: deps.collections,
            searches: deps.searches,
            clock: deps.clock,
            query,
        });
        // Over the same store. Without `library.json` it reads and creates nothing.
        self.set_library_follow(follow);
    }

    pub(super) fn library_connected(&self) -> bool {
        self.roots.connected.is_some()
    }

    /// Whether `folder` is a folder of the library or lies below one.
    pub(super) fn in_library(&self, folder: &str) -> bool {
        self.roots.roots.iter().any(|root| is_within(folder, &root.path))
    }

    /// A panel that needs the folders is on screen: reads them once for every folder load.
    pub(crate) fn want_library_roots(&mut self) {
        if self.roots.asked == Some(self.folder_load_epoch) {
            return;
        }
        let Some(connected) = &self.roots.connected else {
            return;
        };
        let stored = connected.store.has_roots_file();
        self.roots.asked = Some(self.folder_load_epoch);
        if stored {
            self.queue_root_job(RootJob::Load);
        }
    }

    /// What the library folders panel shows; `None` without a library.
    pub fn library_roots_view(&self) -> Option<RootsView> {
        self.roots.connected.as_ref()?;
        let rows = self
            .roots
            .roots
            .iter()
            .map(|root| RootRow {
                path: root.path.clone(),
                updated: root.updated.map(|at| self.local_day(at)),
                state: self.roots.states.get(&ignore_case_key(&root.path)).copied(),
                needs_update: self.roots.stale.contains(&ignore_case_key(&root.path)),
            })
            .collect();
        let addable = self
            .current_session
            .as_ref()
            .map(|session| session.folder.clone())
            .filter(|folder| {
                !self
                    .roots
                    .roots
                    .iter()
                    .any(|root| is_within(folder, &root.path) && is_within(&root.path, folder))
            });
        Some(RootsView {
            rows,
            addable,
            progress: self
                .roots
                .scanning
                .as_ref()
                .map(|(_, summary)| (summary.read.saturating_add(summary.failed), summary.to_read)),
            unreadable: self.roots.unreadable,
            last: self.roots.last,
        })
    }

    fn local_day(&self, at: DateTimeUtc) -> String {
        let (year, month, day) = self.format.to_local_time(at).date();
        format!("{year:04}-{month:02}-{day:02}")
    }

    /// A click in the library folders panel.
    pub fn apply_root_action(&mut self, action: &RootAction) -> ChangeSet {
        if self.is_closed || self.roots.connected.is_none() {
            return ChangeSet::default();
        }
        let scanning = self.roots.scanning.is_some();
        match action {
            RootAction::Stop => self.roots.stop_scan(),
            RootAction::Add(folder) if !scanning => self.queue_root_job(RootJob::Add(folder.clone())),
            RootAction::Update(folder) if !scanning => self.update_root(folder),
            RootAction::Remove(folder) if !scanning => {
                let (title, question) = self.with_ctx(|ctx| {
                    let code = ctx.texts.code();
                    (
                        search_texts::text(code, SearchText::RemoveRootTitle),
                        search_texts::text(code, SearchText::RemoveRootQuestion { folder }),
                    )
                });
                if self.dialog_service.show_confirmation(&title, &question) {
                    self.queue_root_job(RootJob::Remove(folder.clone()));
                }
            }
            RootAction::FindAgain(old) if !scanning => {
                if let Some(new) = self.pick_library_folder() {
                    self.queue_root_job(RootJob::Find { old: old.clone(), new });
                }
            }
            RootAction::Add(_) | RootAction::Update(_) | RootAction::Remove(_) | RootAction::FindAgain(_) => {}
        }
        self.note_roots()
    }

    /// The folder the user picks; `None` when the box was cancelled or the name cannot be stored.
    pub(super) fn pick_library_folder(&self) -> Option<String> {
        let picked = self.dialog_service.pick_folder(None)?;
        match pr_core::file_actions::errors::path_to_journal_string(&picked) {
            Ok(folder) if !folder.trim().is_empty() => Some(folder),
            _ => {
                self.log
                    .error("The picked folder has a name that cannot be stored", None);
                None
            }
        }
    }

    fn scan_options(&self) -> ScanOptions {
        let settings = self.settings.current();
        ScanOptions {
            raw_enabled: settings.raw_support_enabled,
            webp_heic_enabled: settings.webp_heic_support_enabled,
            jpeg_xmp: self.jpeg_xmp,
        }
    }

    fn update_root(&mut self, folder: &str) {
        let options = self.scan_options();
        let inbox = self.inbox.clone();
        let Some(connected) = self.roots.connected.as_mut() else {
            return;
        };
        // The counts of the last report that was passed on.
        let sent_folders = AtomicUsize::new(0);
        let sent_done = AtomicUsize::new(0);
        let started = connected.worker.start(vec![folder.to_owned()], options, move |event| {
            if let ScanEvent::Progress(summary) = event {
                let done = summary.read.saturating_add(summary.failed);
                if summary.folders == sent_folders.load(Ordering::Relaxed)
                    && done < sent_done.load(Ordering::Relaxed).saturating_add(PROGRESS_STEP)
                {
                    return;
                }
                sent_folders.store(summary.folders, Ordering::Relaxed);
                sent_done.store(done, Ordering::Relaxed);
            }
            inbox.send(MainEvent::Library(LibraryEvent::Scan(event)));
        });
        if started {
            self.roots.scanning = Some((folder.to_owned(), ScanSummary::default()));
            self.roots.last = None;
        }
    }

    fn queue_root_job(&mut self, job: RootJob) {
        self.roots.queue.push_back(job);
        self.start_root_job();
    }

    fn start_root_job(&mut self) {
        if self.roots.running.is_some() {
            return;
        }
        let Some(connected) = &self.roots.connected else {
            return;
        };
        let file_system = Arc::clone(&connected.file_system);
        let store = Arc::clone(&connected.store);
        let collections = Arc::clone(&connected.collections);
        let searches = Arc::clone(&connected.searches);
        let stacks = self.roots.stacks.clone();
        let Some(job) = self.roots.queue.pop_front() else {
            return;
        };
        self.roots.running = Some(job.clone());
        let inbox = self.inbox.clone();
        self.runner.run(
            "library",
            Box::new(move || {
                let (result, roots) = catch_job(
                    || {
                        let result = run_job(
                            file_system.as_ref(),
                            &store,
                            &collections,
                            stacks.as_deref(),
                            &searches,
                            &job,
                        )
                        .map_err(|error| error.to_string());
                        (result, store.root_entries().ok())
                    },
                    |message| (Err(message), None),
                );
                inbox.send(MainEvent::Library(LibraryEvent::Done { result, roots }));
            }),
        );
    }

    /// Asks every root whether it is there, on a worker of its own: a share that is gone answers late.
    fn probe_roots(&mut self) {
        let Some(connected) = &self.roots.connected else {
            return;
        };
        if self.roots.roots.is_empty() {
            return;
        }
        let file_system = Arc::clone(&connected.file_system);
        let folders: Vec<String> = self.roots.roots.iter().map(|root| root.path.clone()).collect();
        self.roots.probes += 1;
        let inbox = self.inbox.clone();
        self.runner.run(
            "library-probe",
            Box::new(move || {
                let states = catch_job(
                    || -> Vec<(String, RootState)> {
                        folders
                            .into_iter()
                            .map(|folder| {
                                let state = probe_root(file_system.as_ref(), &folder);
                                (folder, state)
                            })
                            .collect()
                    },
                    |_| Vec::new(),
                );
                inbox.send(MainEvent::Library(LibraryEvent::Probed(states)));
            }),
        );
    }

    /// Reads which roots ask for an update, on a worker of its own.
    fn check_roots(&mut self) {
        let Some(connected) = &self.roots.connected else {
            return;
        };
        if self.roots.checking {
            self.roots.check_again = true;
            return;
        }
        self.roots.checked = true;
        if self.roots.roots.is_empty() {
            self.roots.stale.clear();
            return;
        }
        let file_system = Arc::clone(&connected.file_system);
        let store = Arc::clone(&connected.store);
        let roots: Vec<String> = self.roots.roots.iter().map(|root| root.path.clone()).collect();
        self.roots.checking = true;
        let inbox = self.inbox.clone();
        self.runner.run(
            "library-stale",
            Box::new(move || {
                let stale = catch_job(|| stale_roots(file_system.as_ref(), &store, roots), |_| Vec::new());
                inbox.send(MainEvent::Library(LibraryEvent::Stale(stale)));
            }),
        );
    }

    /// The index followed the app: what was read about the folders may be old. Nothing before a panel asked.
    pub(super) fn check_followed_roots(&mut self) {
        if self.roots.checked && !self.is_closed && !self.close_deferred.get() {
            self.check_roots();
        }
    }

    fn note_roots(&mut self) -> ChangeSet {
        let mut result = self.note_panel_data(PanelKind::LibraryRoots);
        result.workspace &= self.workspace_layout_on();
        result
    }

    pub(super) fn handle_library_event(&mut self, event: LibraryEvent) -> ChangeSet {
        match event {
            LibraryEvent::Done { result, roots } => self.on_root_job_done(result, roots),
            LibraryEvent::Probed(states) => {
                self.roots.probes = self.roots.probes.saturating_sub(1);
                self.roots.states = states
                    .into_iter()
                    .map(|(folder, state)| (ignore_case_key(&folder), state))
                    .collect();
                self.note_roots()
            }
            LibraryEvent::Stale(stale) => {
                self.roots.checking = false;
                self.roots.stale = stale.iter().map(|root| ignore_case_key(root)).collect();
                if std::mem::take(&mut self.roots.check_again) {
                    self.check_roots();
                }
                self.note_roots()
            }
            LibraryEvent::Scan(ScanEvent::Progress(summary)) => {
                if let Some((_, counts)) = self.roots.scanning.as_mut() {
                    *counts = summary;
                }
                self.note_roots()
            }
            LibraryEvent::Scan(ScanEvent::Finished(summary)) => self.on_scan_finished(summary),
            LibraryEvent::Found {
                sequence,
                since,
                result,
            } => self.on_found(sequence, since, *result),
        }
    }

    fn on_scan_finished(&mut self, summary: ScanSummary) -> ChangeSet {
        let Some((root, _)) = self.roots.scanning.take() else {
            return ChangeSet::default();
        };
        self.roots.last = Some(summary);
        // The date says "all of it was looked at then": a search shows it for what it did not find.
        let complete = !summary.canceled
            && !summary.aborted
            && !summary.folder_limit_reached
            && summary.folders > 0
            && summary.unreadable_folders == 0
            && summary.unsaved_folders == 0;
        if complete && let Some(connected) = &self.roots.connected {
            let at = connected.clock.utc_now();
            self.queue_root_job(RootJob::Stamp(root, at));
        }
        self.check_followed_roots();
        let result = self.note_roots();
        self.release_library_waiters();
        result
    }

    fn on_root_job_done(
        &mut self,
        outcome: Result<Option<FindOutcome>, String>,
        roots: Option<Vec<LibraryRoot>>,
    ) -> ChangeSet {
        let Some(job) = self.roots.running.take() else {
            return ChangeSet::default();
        };
        if let Some(roots) = roots {
            self.roots.roots = roots;
            self.roots.unreadable = false;
        } else if matches!(job, RootJob::Load) {
            self.roots.roots.clear();
            self.roots.unreadable = true;
        }
        if !matches!(job, RootJob::Stamp(..)) {
            self.probe_roots();
        }
        // Not at every folder load: that would read every index again.
        match job {
            RootJob::Add(_) | RootJob::Remove(_) | RootJob::Find { .. } => {
                if let Some(follow) = self.library_follow() {
                    follow.forget_outside();
                }
                self.check_roots();
            }
            RootJob::Load if !self.roots.checked => self.check_roots(),
            RootJob::Load | RootJob::Stamp(..) => {}
        }
        let mut result = self.note_roots();
        // What can be saved for which folders follows the roots.
        result.merge(self.note_searches());
        match outcome {
            Ok(Some(found)) => {
                let sentence = match found {
                    FindOutcome::Moved => SearchText::FindDone,
                    FindOutcome::StillThere => SearchText::FindStillThere,
                    FindOutcome::NotAFolder => SearchText::FindNotAFolder,
                    FindOutcome::Overlaps => SearchText::FindOverlaps,
                    FindOutcome::NothingToCompare => SearchText::FindNothing,
                    FindOutcome::Refused { found, sampled } => SearchText::FindRefused { found, sampled },
                };
                let text = self.with_ctx(|ctx| search_texts::text(ctx.texts.code(), sentence));
                if found == FindOutcome::Moved {
                    self.queue_collection_op(CollectionOp::Load);
                    self.reload_saved_searches();
                    result.merge(self.set_status_text(&text));
                } else {
                    result.merge(self.set_failure_status(&text));
                }
            }
            Ok(None) => {}
            Err(detail) => {
                let text = self.with_ctx(|ctx| {
                    search_texts::text(ctx.texts.code(), SearchText::LibraryNotChanged { detail: &detail })
                });
                self.log.error(&text, None);
                if !matches!(job, RootJob::Load) {
                    if self.close_deferred.get() {
                        self.close_failures.push(text.clone());
                    }
                    result.merge(self.set_failure_status(&text));
                }
            }
        }
        self.start_root_job();
        // Before anything can release a waiter: a waiting close must not run under the dialog.
        self.show_close_failures();
        self.release_library_waiters();
        result
    }

    /// The saved filter `from`, whose search still runs, is called `to` now.
    pub(super) fn rename_running_search(&mut self, from: &str, to: &str) {
        if let Some(querying) = self.roots.querying.as_mut()
            && eq_ignore_case(&querying.name, from)
        {
            to.clone_into(&mut querying.name);
        }
    }

    /// A search for the saved filter `name` runs and its result has not arrived.
    pub(super) fn search_is_running(&self, name: &str) -> bool {
        self.roots
            .querying
            .as_ref()
            .is_some_and(|querying| eq_ignore_case(&querying.name, name))
    }

    /// The result of a search that still runs is not wanted any more, and the status line no longer says it runs.
    pub(super) fn cancel_library_search(&mut self) -> ChangeSet {
        self.roots.query_cancel.cancel();
        if self.roots.querying.take().is_none() {
            return ChangeSet::default();
        }
        let searching = self.with_ctx(|ctx| search_texts::text(ctx.texts.code(), SearchText::Searching));
        if self.event_status.text == searching {
            self.set_status_text("")
        } else {
            ChangeSet::default()
        }
    }

    /// A command for a photo: the result of a running search must not replace the photos it is meant for.
    pub(super) fn touch_library_search(&mut self) {
        if let Some(querying) = self.roots.querying.as_mut() {
            querying.touched = true;
        }
    }

    /// The user went on since `querying` was asked for.
    fn went_on_since(&self, querying: &Querying) -> bool {
        querying.touched
            || self.action_source() != querying.photo
            || self.selection.revision != querying.selection
            || matches!(
                self.workspace_keys(),
                WorkspaceKeys::Develop
                    | WorkspaceKeys::Crop
                    | WorkspaceKeys::Mask
                    | WorkspaceKeys::Pick
                    | WorkspaceKeys::Upright
            )
    }

    /// The saved filter `name` is gone: its running search is not wanted.
    pub(super) fn cancel_search_named(&mut self, name: &str) -> ChangeSet {
        if self.search_is_running(name) {
            self.cancel_library_search()
        } else {
            ChangeSet::default()
        }
    }

    /// Runs `search` over the library; its result replaces the view when it arrives, unless the user went on. A search
    /// that still runs is canceled.
    pub(super) fn run_library_search(&mut self, search: &SavedSearch) -> ChangeSet {
        let folders = match &search.scope {
            Scope::View => return ChangeSet::default(),
            Scope::Folders(folders) => Some(folders.clone()),
            Scope::Library => None,
        };
        // Classic has no list.
        if !self.workspace_layout_on() {
            return ChangeSet::default();
        }
        let request = LibraryQueryRequest {
            query: search.query.clone(),
            folders: folders.clone(),
            options: self.scan_options(),
            pair_mode: self.settings.current().raw_pair_mode,
            today: self.today(),
        };
        let since = self.library.write_mark();
        let Some(connected) = &self.roots.connected else {
            return ChangeSet::default();
        };
        let query = Arc::clone(&connected.query);
        // Written first, so that a rating just given or a photo just moved is found.
        let follow = self.library_follow().cloned();
        let mut changes = self.cancel_library_search();
        self.roots.query_cancel = CancelToken::new();
        let cancel = self.roots.query_cancel.clone();
        self.roots.sequence = self.roots.sequence.wrapping_add(1);
        let sequence = self.roots.sequence;
        self.open_requests += 1;
        self.roots.querying = Some(Querying {
            name: search.name.clone(),
            sequence,
            number: self.open_requests,
            folders,
            sort: search.sort,
            photo: self.action_source(),
            selection: self.selection.revision,
            touched: false,
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            "library-query",
            Box::new(move || {
                let result = catch_job(
                    || {
                        if let Some(follow) = &follow {
                            follow.flush();
                        }
                        query.run(&request, &cancel)
                    },
                    |message| Err(LibraryQueryError::Index(io::Error::other(message))),
                );
                inbox.send(MainEvent::Library(LibraryEvent::Found {
                    sequence,
                    since,
                    result: Box::new(result),
                }));
            }),
        );
        let searching = self.with_ctx(|ctx| search_texts::text(ctx.texts.code(), SearchText::Searching));
        changes.merge(self.set_status_text(&searching));
        changes
    }

    /// The library folders a search of `folders` looks at.
    fn searched_roots<'a>(&'a self, folders: Option<&'a [String]>) -> impl Iterator<Item = &'a LibraryRoot> {
        self.roots.roots.iter().filter(move |root| {
            folders.is_none_or(|folders| {
                folders
                    .iter()
                    .any(|folder| is_within(folder, &root.path) || is_within(&root.path, folder))
            })
        })
    }

    /// The folders of the library are in memory: what they lack can be said.
    fn roots_known(&self) -> bool {
        self.roots.asked.is_some()
            && !self.roots.unreadable
            && !self
                .roots
                .running
                .iter()
                .chain(&self.roots.queue)
                .any(|job| matches!(job, RootJob::Load))
    }

    /// The oldest last update of the folders a search of `folders` looks at.
    fn searched_since(&self, folders: Option<&[String]>) -> Option<DateTimeUtc> {
        self.searched_roots(folders)
            .map(|root| root.updated.map(|at| at.ticks()))
            .min()
            .flatten()
            .and_then(DateTimeUtc::from_ticks)
    }

    fn on_found(
        &mut self,
        sequence: u64,
        since: u64,
        result: Result<LibraryQueryResult, LibraryQueryError>,
    ) -> ChangeSet {
        let Some(querying) = self.roots.querying.take_if(|querying| querying.sequence == sequence) else {
            return ChangeSet::default();
        };
        if self.is_closed {
            return ChangeSet::default();
        }
        let found = match result {
            Ok(found) => found,
            Err(LibraryQueryError::Canceled) => return ChangeSet::default(),
            Err(LibraryQueryError::TooManyResults) => return self.tell_search(SearchText::Narrow),
            Err(
                LibraryQueryError::Roots(error)
                | LibraryQueryError::Edits(error)
                | LibraryQueryError::Collections(error),
            ) => return self.tell_search_failed(&error.to_string()),
            Err(LibraryQueryError::Index(error)) => return self.tell_search_failed(&error.to_string()),
        };
        let unsearched = found.unreadable_folders.saturating_add(found.unreadable_indexes);
        let left_out: Vec<String> = match &querying.folders {
            Some(folders) if self.roots_known() => folders
                .iter()
                .filter(|folder| !self.in_library(folder))
                .cloned()
                .collect(),
            _ => Vec::new(),
        };
        if found.photos.is_empty() {
            return self.tell_none_found(&found, querying.folders.as_deref(), &left_out);
        }
        if self.went_on_since(&querying) {
            let done = self.with_ctx(|ctx| search_texts::text(ctx.texts.code(), SearchText::SearchDone));
            return self.set_status_beside_failure(&done);
        }
        let view = FoundView {
            updated: self
                .searched_since(querying.folders.as_deref())
                .map(|at| self.local_day(at)),
            not_read: found.not_read,
            missing: found.missing,
            offline: found.offline,
            unsearched,
            undecided: found.undecided,
            without_texts: found.without_texts,
            left_out,
        };
        let paths: Arc<[String]> = found
            .photos
            .iter()
            .flat_map(|photo| photo.files().map(|file| file.path.clone()))
            .collect();
        // Run again: the photo on screen stays.
        let current = self
            .list
            .shown
            .as_ref()
            .filter(|shown| shown.is(ListOf::Search, &querying.name))
            .and_then(|_| self.catalog.current())
            .map(|entry| entry.path().to_owned());
        let list = PhotoList {
            name: querying.name,
            paths,
            kind: ListKind::Search(FoundList {
                view,
                sort: querying.sort,
            }),
        };
        let epoch = self.folder_load_epoch;
        let changes = self.load_requested_list(list, current.as_deref(), querying.number);
        if self.folder_load_epoch == epoch {
            return changes;
        }
        // The values of the result are those of the files now: a filter or sort of the list reads none of them again.
        self.library.fill(
            since,
            found.names.clone(),
            found
                .photos
                .iter()
                .flat_map(|photo| photo.files().map(|file| (file.path.as_str(), &file.meta))),
        );
        changes
    }

    /// The status line of a search without a hit: it also says what was not looked at.
    fn tell_none_found(
        &mut self,
        found: &LibraryQueryResult,
        folders: Option<&[String]>,
        left_out: &[String],
    ) -> ChangeSet {
        let known = self.roots_known();
        if known && self.roots.roots.is_empty() {
            return self.tell_search(SearchText::NoRoots);
        }
        let never_updated = known && self.searched_roots(folders).any(|root| root.updated.is_none());
        let unsearched = found.unreadable_folders.saturating_add(found.unreadable_indexes);
        let status = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            let mut status = search_texts::text(
                code,
                SearchText::NoneFound {
                    not_read: found.not_read,
                    missing: found.missing,
                    offline: found.offline,
                },
            );
            let counted = [
                (unsearched, SearchText::Unsearched { count: unsearched }),
                (found.undecided, SearchText::Undecided { count: found.undecided }),
                (
                    found.without_texts,
                    SearchText::WithoutTexts {
                        count: found.without_texts,
                    },
                ),
            ];
            let notes = counted
                .into_iter()
                .filter_map(|(count, note)| (count > 0).then_some(note))
                .chain(left_out.iter().map(|folder| SearchText::NotInLibrary { folder }))
                .chain(never_updated.then_some(SearchText::NotAllUpdated));
            for note in notes {
                status.push(' ');
                status.push_str(&search_texts::text(code, note));
                status.push('.');
            }
            status
        });
        self.set_failure_status(&status)
    }

    /// `status`, about a result of which nothing can be shown, followed by what its search did not look at.
    pub(super) fn with_found_notes(&self, mut status: String, view: &FoundView) -> String {
        let never_updated = self.roots_known() && view.updated.is_none();
        self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            let counted = [
                (view.not_read, SearchText::NotRead { count: view.not_read }),
                (view.missing, SearchText::Missing { count: view.missing }),
                (view.offline, SearchText::Offline { count: view.offline }),
                (view.unsearched, SearchText::Unsearched { count: view.unsearched }),
                (view.undecided, SearchText::Undecided { count: view.undecided }),
                (
                    view.without_texts,
                    SearchText::WithoutTexts {
                        count: view.without_texts,
                    },
                ),
            ];
            let notes: Vec<SearchText<'_>> = counted
                .into_iter()
                .filter_map(|(count, note)| (count > 0).then_some(note))
                .chain(view.left_out.iter().map(|folder| SearchText::NotInLibrary { folder }))
                .chain(never_updated.then_some(SearchText::NotAllUpdated))
                .collect();
            // The status of a list does not end its sentence itself.
            if !notes.is_empty() {
                status.push('.');
            }
            for note in notes {
                status.push(' ');
                status.push_str(&search_texts::text(code, note));
                status.push('.');
            }
            status
        })
    }

    fn tell_search_failed(&mut self, detail: &str) -> ChangeSet {
        self.log.error(&format!("A library search did not run: {detail}"), None);
        self.tell_search(SearchText::NotRun { detail })
    }

    /// The window closes: no search is wanted any more, and the scan stops.
    pub(super) fn close_library(&mut self) {
        self.cancel_library_search();
        self.roots.stop_scan();
    }

    /// A scan runs or a change of the library is not written yet.
    pub(super) fn library_outstanding(&self) -> bool {
        self.roots.writing()
    }

    pub(super) fn stop_library_scan(&self) {
        self.roots.stop_scan();
    }

    /// Stops the scan and keeps a window-close waiter until the writes are done.
    pub(super) fn hold_for_library(&self, waiter: UiAction) {
        self.roots.stop_scan();
        self.roots.idle_waiters.borrow_mut().push(waiter);
    }

    fn release_library_waiters(&mut self) {
        if self.library_outstanding() {
            return;
        }
        let waiters = std::mem::take(&mut *self.roots.idle_waiters.borrow_mut());
        for waiter in waiters {
            self.when_file_action_idle(waiter);
        }
    }
}
