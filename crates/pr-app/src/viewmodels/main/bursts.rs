//! Rust-only, no C# counterpart (ADR-D-2026-12-27-bursts): finding the photos of the shown list that were taken in a
//! row, selecting one run and stacking them all. No photo is rated, moved or written.
//!
//! The runs hold the paths read at the start; what is shown of them is checked against the list of now, so a deleted or
//! moved photo leaves its run and one that comes back with Undo returns, unless a rename gave its name to another file
//! meanwhile. A filter hides photos without dropping them.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use pr_core::catalog::types::is_video_path;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::untrusted::clean_text;
use pr_core::text::{eq_ignore_case, ignore_case_key};

use super::batch::image_paths;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use super::workspace::workspace_change;
use crate::coordinators::bursts::{
    BurstDeps, BurstEvent, BurstPhoto, BurstRun, DEFAULT_GAP_SECONDS, GAP_SECONDS, MIN_RUN, group, read_bursts,
    stack_parts,
};
use crate::coordinators::metadata_index::PreloadGate;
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
    /// The runs can be made stacks here.
    pub can_stack: bool,
    /// The longest pause within a run, one of [`GAP_SECONDS`].
    pub gap: u32,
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
    /// What was read, to group again with another gap.
    photos: Vec<BurstPhoto>,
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
    /// The chosen gap; kept from folder to folder until the window closes.
    gap: Option<u32>,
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

    /// What background reads yield to; `None` without a preload.
    pub(super) fn preload_gate(&self) -> Option<Arc<dyn PreloadGate>> {
        self.deps.as_ref().map(|deps| Arc::clone(&deps.gate))
    }

    fn gap(&self) -> u32 {
        self.gap.unwrap_or(DEFAULT_GAP_SECONDS)
    }

    fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }
}

/// The paths follow `renames`. One whose name a rename gave to another file is dropped (`taken`: the new names): that
/// file was gone, and the name no longer means it.
fn retarget_paths(paths: &mut Vec<String>, renames: &PathKeyMap, taken: &HashSet<String>) {
    // A source of a rename stays: swaps and case-only renames.
    paths.retain(|path| renames.contains_key(path) || !taken.contains(&ignore_case_key(path)));
    for path in paths.iter_mut() {
        if let Some(renamed) = renames.get(path) {
            path.clone_from(renamed);
        }
    }
}

fn retarget_found(
    runs: &mut [BurstRun],
    photos: &mut Vec<BurstPhoto>,
    unreadable: &mut Vec<String>,
    renames: &PathKeyMap,
) {
    let taken: HashSet<String> = renames.iter().map(|(_, new)| ignore_case_key(new)).collect();
    let frames = runs.iter_mut().flat_map(|run| run.frames.iter_mut());
    for paths in frames.chain(std::iter::once(unreadable)) {
        retarget_paths(paths, renames, &taken);
    }
    photos.retain_mut(|photo| {
        let mut files = vec![std::mem::take(&mut photo.path)];
        files.append(&mut photo.others);
        retarget_paths(&mut files, renames, &taken);
        if files.is_empty() {
            return false;
        }
        photo.path = files.remove(0);
        photo.others = files;
        true
    });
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
            can_stack: self.stacks_usable(),
            gap: self.bursts.gap(),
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

    /// "Find bursts": reads the photos of the shown list, and those a collapsed stack folds away, on a worker. Photos a
    /// filter hides are not read.
    pub fn find_bursts(&mut self) -> ChangeSet {
        // While another folder is on its way the list is still the old one.
        if self.is_closed || self.bursts.job.is_some() || self.pending_open.is_some() {
            return ChangeSet::default();
        }
        let Some(deps) = self.bursts.deps.clone() else {
            return ChangeSet::default();
        };
        let folded: HashSet<String> = self
            .catalog
            .stack_groups()
            .iter()
            .filter(|stack| stack.collapsed)
            .flat_map(|stack| stack.others.iter().map(|path| ignore_case_key(path)))
            .collect();
        let photos: Vec<BurstPhoto> = self
            .catalog
            .shared_snapshot()
            .iter()
            .chain(
                self.catalog
                    .hidden_entries()
                    .iter()
                    .filter(|entry| folded.contains(&ignore_case_key(entry.path()))),
            )
            // A video is no shot of a burst.
            .filter(|entry| !is_video_path(entry.path()))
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
                        let mut photos = found.photos;
                        for renames in job.renames.lock().unwrap_or_else(PoisonError::into_inner).iter() {
                            retarget_found(&mut runs, &mut photos, &mut unreadable, renames);
                        }
                        if self.bursts.gap() != DEFAULT_GAP_SECONDS {
                            runs = group(&photos, self.bursts.gap()).runs;
                        }
                        self.bursts.found = Some(Found {
                            id,
                            runs,
                            photos,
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
            retarget_found(&mut found.runs, &mut found.photos, &mut found.unreadable, renames);
        }
        self.bursts.touch();
    }

    /// Another gap: what was read is grouped again, no file is opened. The new runs are another search, so a click on
    /// an old row does nothing.
    pub fn set_burst_gap(&mut self, seconds: u32) -> ChangeSet {
        if seconds == self.bursts.gap() || !GAP_SECONDS.contains(&seconds) {
            return ChangeSet::default();
        }
        self.bursts.gap = Some(seconds);
        if let Some(found) = &mut self.bursts.found {
            self.bursts.next_id = self.bursts.next_id.wrapping_add(1);
            found.id = self.bursts.next_id;
            found.runs = group(&found.photos, seconds).runs;
        }
        self.bursts.touch();
        self.bursts_changed()
    }

    /// "Stack the bursts": every run, cut by folder, becomes a collapsed stack. Photos in a stack already stay there.
    pub fn stack_bursts(&mut self, folder_epoch: i64, search: u64) -> ChangeSet {
        // A queued store job would leave the list of stacks behind.
        if folder_epoch != self.folder_load_epoch || !self.stacks_usable() || !self.stacks_idle() {
            return ChangeSet::default();
        }
        let Some(found) = self.bursts.found.as_ref().filter(|found| found.id == search) else {
            return ChangeSet::default();
        };
        let held = self.stacks_member_keys();
        // Image path key -> entry path of a listed photo that is in no stack.
        let mut free: HashMap<String, &str> = HashMap::new();
        for entry in self.catalog.base_entry_refs() {
            let paths = image_paths(entry);
            if paths.iter().any(|path| held.contains(&ignore_case_key(path))) {
                continue;
            }
            for path in &paths {
                free.entry(ignore_case_key(path)).or_insert(entry.path());
            }
        }
        let groups = stack_parts(&found.runs, &|file| {
            free.get(&ignore_case_key(file)).map(|entry| (*entry).to_owned())
        });
        if groups.is_empty() {
            let text = burst_texts::nothing_to_stack(&self.language());
            return self.set_status_text(&text);
        }
        self.stacks_group_many(groups);
        ChangeSet::default()
    }

    /// A click on a run: selects its files that the list shows now, the first one on screen. A collapsed stack that
    /// folds one of them away is opened first. Nothing happens where a selection cannot be made.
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
        // Folded away photo -> the listed one of its stack.
        let folded: HashMap<String, &str> = self
            .catalog
            .stack_groups()
            .iter()
            .filter(|stack| stack.collapsed)
            .flat_map(|stack| {
                let top = stack.shown.as_str();
                stack.others.iter().map(move |other| (ignore_case_key(other), top))
            })
            .collect();
        let mut paths = Vec::new();
        let mut closed = Vec::new();
        for path in burst.frames.iter().flatten() {
            let key = ignore_case_key(path);
            if let Some(top) = folded.get(&key) {
                closed.push((*top).to_owned());
            } else if !shown.contains(&key) {
                continue;
            }
            paths.push(path.clone());
        }
        if paths.len() < MIN_RUN {
            let text = burst_texts::hidden_by_filter(&self.language());
            return self.set_status_text(&text);
        }
        if closed.is_empty() {
            return self.select_listed(&paths);
        }
        self.stacks_open_and_select(&closed, paths);
        ChangeSet::default()
    }
}
