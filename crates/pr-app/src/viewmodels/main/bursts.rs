//! Rust-only, no C# counterpart (ADR-D-2026-12-27-bursts): finding the photos of the shown list that were taken in a
//! row, and selecting one run. Nothing is rated, moved or written.
//!
//! The runs hold the paths read at the start; what is shown of them is checked against the list of now, so a deleted or
//! moved photo leaves its run and one that comes back with Undo returns, unless a rename gave its name to another file
//! meanwhile. A filter hides photos without dropping them.

use std::cell::RefCell;
use std::collections::HashSet;
use std::sync::{Arc, Mutex, PoisonError};

use pr_core::file_actions::rename::PathKeyMap;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::untrusted::clean_text;
use pr_core::text::{eq_ignore_case, ignore_case_key};

use super::state::{ChangeSet, MainEvent, MainViewModel};
use super::workspace::workspace_change;
use crate::coordinators::bursts::{BurstDeps, BurstEvent, BurstPhoto, BurstRun, MIN_RUN, read_bursts};
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::burst_texts;

/// Runs shown; the others are only counted.
const MAX_ROWS: usize = 200;
/// File names in the hover text of a run.
const MAX_NAMES: usize = 20;
const MAX_NAME_CHARS: usize = 60;
const THREAD: &str = "bursts";

/// One run as the panel shows it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BurstRowView {
    /// Its number in the search.
    pub run: usize,
    /// Shots that are still there.
    pub photos: usize,
    /// When the first one was taken, in the display culture.
    pub time: String,
    /// The file names, cleaned and cut.
    pub names: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BurstsResultView {
    pub rows: Vec<BurstRowView>,
    /// Runs past the rows.
    pub more: usize,
    pub without_time: usize,
    pub unreadable: usize,
}

/// What the panel shows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BurstsView {
    pub folder_epoch: i64,
    /// The number of the search whose runs are shown.
    pub search: u64,
    /// Photos read and to read, while a search runs.
    pub running: Option<(usize, usize)>,
    pub result: Option<Arc<BurstsResultView>>,
    /// The last search ended with an error.
    pub failed: bool,
    pub can_find: bool,
    /// The view can hold a selection.
    pub selectable: bool,
}

struct Job {
    id: u64,
    epoch: i64,
    done: usize,
    total: usize,
    cancel: CancelToken,
    /// Renames since the start, shared with the worker, which was given the old names.
    renames: Arc<Mutex<Vec<PathKeyMap>>>,
}

struct Found {
    id: u64,
    runs: Vec<BurstRun>,
    without_time: usize,
    /// Their paths: only those still in the folder are counted.
    unreadable: Vec<String>,
}

/// Folder load, list version, state revision, language.
type ViewKey = (i64, i32, u64, u64);

/// The search of one window.
#[derive(Default)]
pub(super) struct BurstsState {
    deps: Option<Arc<BurstDeps>>,
    job: Option<Job>,
    found: Option<Found>,
    failed: bool,
    next_id: u64,
    revision: u64,
    /// The rows as last made: the panel is read at every refresh.
    cache: RefCell<Option<(ViewKey, Arc<BurstsResultView>)>>,
}

impl BurstsState {
    /// A cancelled search is not waited for: it only reads.
    pub(super) fn idle(&self) -> bool {
        self.job.is_none()
    }

    /// Cancels the search and drops what was found: another folder load, or the window closes.
    pub(super) fn reset(&mut self) {
        if let Some(job) = self.job.take() {
            job.cancel.cancel();
        }
        self.found = None;
        self.failed = false;
        self.touch();
    }

    fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

/// The paths of a search follow `renames`. One whose name a rename gave to another file is dropped: that file was
/// gone, and the name no longer means it.
fn retarget_found(runs: &mut [BurstRun], unreadable: &mut Vec<String>, renames: &PathKeyMap) {
    let taken: HashSet<String> = renames.iter().map(|(_, new)| ignore_case_key(new)).collect();
    let frames = runs.iter_mut().flat_map(|run| run.frames.iter_mut());
    for paths in frames.chain(std::iter::once(unreadable)) {
        // A source of a rename stays: swaps and case-only renames.
        paths.retain(|path| renames.contains_key(path) || !taken.contains(&ignore_case_key(path)));
        for path in paths.iter_mut() {
            if let Some(renamed) = renames.get(path) {
                path.clone_from(renamed);
            }
        }
    }
}

fn names_of(files: &[&String]) -> String {
    let mut names: Vec<String> = files
        .iter()
        .take(MAX_NAMES)
        .map(|path| clean_text(get_file_name(path), MAX_NAME_CHARS))
        .collect();
    if files.len() > MAX_NAMES {
        names.push("\u{2026}".to_owned());
    }
    names.join(", ")
}

impl MainViewModel {
    /// Connects the search. Once; nothing is read until it is asked for.
    pub fn set_bursts(&mut self, deps: BurstDeps) {
        self.bursts.deps = Some(Arc::new(deps));
    }

    /// What the panel shows; `None` without a source of photo details.
    pub fn bursts_view(&self) -> Option<BurstsView> {
        self.bursts.deps.as_ref()?;
        let result = self.bursts.found.as_ref().map(|found| {
            let key = (
                self.folder_load_epoch,
                self.catalog.structural_version(),
                self.bursts.revision,
                self.workspace.language_rev,
            );
            let held = self
                .bursts
                .cache
                .borrow()
                .as_ref()
                .filter(|(made_for, _)| *made_for == key)
                .map(|(_, view)| Arc::clone(view));
            held.unwrap_or_else(|| {
                let view = Arc::new(self.burst_rows(found));
                *self.bursts.cache.borrow_mut() = Some((key, Arc::clone(&view)));
                view
            })
        });
        Some(BurstsView {
            folder_epoch: self.folder_load_epoch,
            search: self.bursts.found.as_ref().map_or(0, |found| found.id),
            running: self.bursts.job.as_ref().map(|job| (job.done, job.total)),
            result,
            failed: self.bursts.failed,
            can_find: !self.is_closed && self.bursts.job.is_none() && self.pending_open.is_none() && self.has_images(),
            selectable: self.selection_view(),
        })
    }

    fn burst_rows(&self, found: &Found) -> BurstsResultView {
        // Also the photos a filter hides: they are still in the folder.
        let mut there: HashSet<String> = self.catalog.paths().iter().map(|path| ignore_case_key(path)).collect();
        there.extend(
            self.catalog
                .hidden_entries()
                .iter()
                .map(|entry| ignore_case_key(entry.path())),
        );
        let mut rows = Vec::new();
        let mut more = 0;
        for (run, burst) in found.runs.iter().enumerate() {
            let mut photos = 0;
            let mut files = Vec::new();
            for frame in &burst.frames {
                let before = files.len();
                files.extend(frame.iter().filter(|path| there.contains(&ignore_case_key(path))));
                photos += usize::from(files.len() > before);
            }
            if photos < MIN_RUN {
                continue;
            }
            if rows.len() == MAX_ROWS {
                more += 1;
                continue;
            }
            let time = self.with_ctx(|ctx| {
                ctx.dates
                    .general(burst.start)
                    .unwrap_or_else(|| ctx.dates.invariant_general(burst.start))
            });
            rows.push(BurstRowView {
                run,
                photos,
                time,
                names: names_of(&files),
            });
        }
        BurstsResultView {
            rows,
            more,
            without_time: found.without_time,
            unreadable: found
                .unreadable
                .iter()
                .filter(|path| there.contains(&ignore_case_key(path)))
                .count(),
        }
    }

    /// "Find bursts": reads the photos of the shown list on a worker.
    pub fn find_bursts(&mut self) -> ChangeSet {
        // While another folder is on its way the list is still the old one.
        if self.is_closed || self.bursts.job.is_some() || self.pending_open.is_some() {
            return ChangeSet::default();
        }
        let Some(deps) = self.bursts.deps.clone() else {
            return ChangeSet::default();
        };
        let photos: Vec<BurstPhoto> = self
            .catalog
            .shared_snapshot()
            .iter()
            .map(|entry| BurstPhoto {
                path: entry.path().to_owned(),
                others: entry.capture_group.as_ref().map_or_else(Vec::new, |pair| {
                    pair.image_paths()
                        .iter()
                        .filter(|path| !eq_ignore_case(path, entry.path()))
                        .cloned()
                        .collect()
                }),
                ..BurstPhoto::default()
            })
            .collect();
        if photos.is_empty() {
            return ChangeSet::default();
        }
        self.bursts.next_id = self.bursts.next_id.wrapping_add(1);
        let id = self.bursts.next_id;
        let cancel = CancelToken::new();
        let renames = Arc::new(Mutex::new(Vec::new()));
        self.bursts.job = Some(Job {
            id,
            epoch: self.folder_load_epoch,
            done: 0,
            total: photos.len(),
            cancel: cancel.clone(),
            renames: Arc::clone(&renames),
        });
        self.bursts.found = None;
        self.bursts.failed = false;
        self.bursts.touch();
        let inbox = self.inbox.clone();
        let runner = Arc::clone(&deps.runner);
        runner.run(
            THREAD,
            Box::new(move || {
                let result = catch_job(
                    || {
                        Ok(read_bursts(
                            deps.source.as_ref(),
                            deps.gate.as_ref(),
                            photos,
                            &renames,
                            &cancel,
                            &mut |done| inbox.send(MainEvent::Bursts(BurstEvent::Progress { id, done })),
                        ))
                    },
                    |_| Err(()),
                );
                inbox.send(MainEvent::Bursts(BurstEvent::Done { id, result }));
            }),
        );
        self.bursts_changed()
    }

    pub fn stop_bursts(&mut self) -> ChangeSet {
        let Some(job) = self.bursts.job.take() else {
            return ChangeSet::default();
        };
        job.cancel.cancel();
        self.bursts.touch();
        self.bursts_changed()
    }

    fn bursts_changed(&self) -> ChangeSet {
        if self.workspace_layout_on() {
            workspace_change()
        } else {
            ChangeSet::default()
        }
    }

    pub(super) fn handle_bursts_event(&mut self, event: BurstEvent) -> ChangeSet {
        match event {
            BurstEvent::Progress { id, done } => {
                let Some(job) = self.bursts.job.as_mut().filter(|job| job.id == id) else {
                    return ChangeSet::default();
                };
                job.done = done;
                self.bursts_changed()
            }
            BurstEvent::Done { id, result } => {
                let Some(job) = self.bursts.job.take_if(|job| job.id == id) else {
                    return ChangeSet::default();
                };
                if job.epoch != self.folder_load_epoch {
                    return ChangeSet::default();
                }
                self.bursts.touch();
                let mut changes = ChangeSet::default();
                match result {
                    Ok(Some(found)) => {
                        let mut runs = found.grouped.runs;
                        let mut unreadable = found.unreadable;
                        for renames in job.renames.lock().unwrap_or_else(PoisonError::into_inner).iter() {
                            retarget_found(&mut runs, &mut unreadable, renames);
                        }
                        self.bursts.found = Some(Found {
                            id,
                            runs,
                            without_time: found.grouped.without_time,
                            unreadable,
                        });
                    }
                    Ok(None) => {}
                    Err(()) => {
                        self.log.error("The search for bursts failed", None);
                        self.bursts.failed = true;
                        let text = burst_texts::failed(&self.language());
                        changes = self.set_failure_status(&text);
                    }
                }
                changes.merge(self.bursts_changed());
                changes
            }
        }
    }

    /// The runs follow a rename.
    pub(super) fn retarget_bursts(&mut self, renames: &PathKeyMap) {
        if renames.is_empty() {
            return;
        }
        if let Some(job) = &mut self.bursts.job {
            job.renames
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(renames.clone());
        }
        if let Some(found) = &mut self.bursts.found {
            retarget_found(&mut found.runs, &mut found.unreadable, renames);
        }
        self.bursts.touch();
    }

    /// A click on a run: selects its files that the list shows now, the first one on screen. Nothing happens where a
    /// selection cannot be made.
    pub fn select_burst(&mut self, folder_epoch: i64, search: u64, run: usize) -> ChangeSet {
        if folder_epoch != self.folder_load_epoch || !self.can_select() || self.is_library_view_pending() {
            return ChangeSet::default();
        }
        let Some(burst) = self
            .bursts
            .found
            .as_ref()
            .filter(|found| found.id == search)
            .and_then(|found| found.runs.get(run))
        else {
            return ChangeSet::default();
        };
        let shown: HashSet<String> = self.catalog.paths().iter().map(|path| ignore_case_key(path)).collect();
        let paths: Vec<String> = burst
            .frames
            .iter()
            .flatten()
            .filter(|path| shown.contains(&ignore_case_key(path)))
            .cloned()
            .collect();
        if paths.len() < MIN_RUN {
            let text = burst_texts::hidden_by_filter(&self.language());
            return self.set_status_text(&text);
        }
        self.select_listed(&paths)
    }
}
