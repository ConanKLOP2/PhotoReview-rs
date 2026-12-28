//! Rust-only, no C# counterpart: places from GPS. Its state, events and hooks; `features` calls them.
//!
//! What was read lives here and goes with the folder. The photo on screen is read while the panel section is open and
//! the photo has settled, the whole folder only when asked for, or while "Only photos with a place" needs it. That
//! switch is applied by the stacks layer before the stacks (`passes_place_filter`); a photo not read yet passes.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};

use pr_core::catalog::types::CatalogEntry;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::metadata::gps::GeoPoint;
use pr_core::places::{self, GROUP_RADIUS_METRES, PlacePhoto};
use pr_core::sync::CancelToken;
use pr_core::text::ignore_case_key;

use super::batch::image_paths;
use super::features::FeatureEvent;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use super::workspace::workspace_change;
use crate::coordinators::locations::{
    CurrentPlace, PlaceDeps, PlaceRead, PlaceRow, PlaceTarget, PlacesSummary, PlacesView, read_places, renamed_path,
};
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::FeatureKey;
use crate::localization::place_texts;
use crate::menus::model::MenuItemModel;
use crate::workspace::panels::PanelKind;

/// Places shown; the others are only counted.
const MAX_ROWS: usize = 200;
const THREAD: &str = "places";
const OPEN_THREAD: &str = "places-map";

/// One read on a worker.
#[derive(Debug)]
struct Job {
    id: u64,
    epoch: i64,
    done: usize,
    total: usize,
    /// The list version at the start.
    listed: i32,
    cancel: CancelToken,
    /// Renames since the start, shared with the worker, which was given the old names.
    renames: Arc<Mutex<Vec<PathKeyMap>>>,
    /// The listed paths asked for.
    paths: Vec<String>,
}

/// Folder load, list version, state revision.
type SummaryKey = (i64, i32, u64);

#[derive(Debug, Default)]
pub(super) struct PlacesState {
    deps: Option<Arc<PlaceDeps>>,
    /// By `ignore_case_key` of the listed path.
    known: HashMap<String, PlaceRead>,
    /// The read of the folder, or of the photos the switch needs.
    bulk: Option<Job>,
    /// The read of the photo on screen.
    single: Option<Job>,
    panel_open: bool,
    /// "Only photos with a place".
    filter: bool,
    /// Stop was pressed: the switch does not start a read by itself.
    held: bool,
    /// Reset count, list version, revision and whether a view waited at the last look of the switch.
    checked: Option<(u64, i32, u64, bool)>,
    next_id: u64,
    revision: u64,
    cache: RefCell<Option<(SummaryKey, Arc<PlacesSummary>)>>,
}

impl PlacesState {
    fn touch(&mut self) {
        self.revision = self.revision.wrapping_add(1);
    }

    fn job_mut(&mut self, id: u64) -> Option<&mut Job> {
        self.bulk
            .iter_mut()
            .chain(self.single.iter_mut())
            .find(|job| job.id == id)
    }

    fn cancel_jobs(&mut self) {
        for job in self.bulk.take().into_iter().chain(self.single.take()) {
            job.cancel.cancel();
        }
    }
}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum PlacesEvent {
    Read {
        id: u64,
        batch: Vec<(String, PlaceRead)>,
    },
    Done {
        id: u64,
        /// `Err`: the worker panicked.
        result: Result<(), ()>,
    },
    Opened {
        failed: bool,
    },
}

impl MainViewModel {
    /// Connects the places. Once; nothing is read until the panel or the user asks.
    pub fn set_places(&mut self, deps: PlaceDeps) {
        self.features.places.deps = Some(Arc::new(deps));
    }

    /// Whether the place filter keeps `path`. A photo not read yet stays.
    pub(super) fn passes_place_filter(&self, path: &str) -> bool {
        let state = &self.features.places;
        !state.filter
            || state
                .known
                .get(&ignore_case_key(path))
                .is_none_or(|read| read.point.is_some())
    }

    /// "Only photos with a place" is on.
    pub(super) fn places_filter_on(&self) -> bool {
        self.features.places.filter
    }

    pub(super) fn places_idle(&self) -> bool {
        self.features.places.bulk.is_none() && self.features.places.single.is_none()
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn places_heavy(&self) -> bool {
        false
    }

    /// Cancels the heavy job because the window closes; `places_heavy` stays true until it has cleaned up.
    pub(super) fn places_stop_job(&self) {}

    pub(super) fn places_menu(&self) -> Vec<MenuItemModel> {
        Vec::new()
    }

    pub(super) fn places_action(&mut self, _id: &str) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn places_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn places_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    /// The panel says whether its section is open.
    pub(crate) fn want_places(&mut self, visible: bool) -> ChangeSet {
        let state = &mut self.features.places;
        state.panel_open = visible;
        if !visible {
            if let Some(job) = state.single.take() {
                job.cancel.cancel();
            }
            return ChangeSet::default();
        }
        self.places_read_current()
    }

    /// What the panel shows; `None` without the places.
    pub fn places_view(&self) -> Option<PlacesView> {
        let state = &self.features.places;
        state.deps.as_ref()?;
        let current = match self.catalog.current() {
            None => CurrentPlace::NoPhoto,
            Some(entry) => match state.known.get(&ignore_case_key(entry.path())) {
                None => CurrentPlace::Reading,
                Some(PlaceRead {
                    point: Some(point),
                    city,
                    country,
                    ..
                }) => CurrentPlace::Found {
                    point: *point,
                    city: city.clone(),
                    country: country.clone(),
                },
                Some(read) if read.unreadable => CurrentPlace::Unreadable,
                Some(_) => CurrentPlace::Absent,
            },
        };
        Some(PlacesView {
            folder_epoch: self.folder_load_epoch,
            current,
            running: state.bulk.as_ref().map(|job| (job.done, job.total)),
            can_read: !self.is_closed && state.bulk.is_none() && self.pending_open.is_none() && self.has_images(),
            summary: self.places_summary(),
            only_with_place: state.filter,
        })
    }

    fn places_summary(&self) -> Arc<PlacesSummary> {
        let state = &self.features.places;
        let key = (
            self.folder_load_epoch,
            self.catalog.structural_version(),
            state.revision,
        );
        if let Some((made_for, summary)) = state.cache.borrow().as_ref()
            && *made_for == key
        {
            return Arc::clone(summary);
        }
        let mut summary = PlacesSummary::default();
        let mut paths = Vec::new();
        let mut photos = Vec::new();
        for entry in self.catalog.base_entry_refs() {
            let Some(read) = state.known.get(&ignore_case_key(entry.path())) else {
                continue;
            };
            match read.point {
                Some(point) => {
                    summary.with += 1;
                    paths.push(entry.path().to_owned());
                    photos.push(PlacePhoto {
                        point,
                        city: read.city.clone(),
                        country: read.country.clone(),
                    });
                }
                None if read.unreadable => summary.unreadable += 1,
                None => summary.without += 1,
            }
        }
        let groups = places::group(&photos, GROUP_RADIUS_METRES);
        summary.more = groups.len().saturating_sub(MAX_ROWS);
        summary.rows = groups
            .into_iter()
            .take(MAX_ROWS)
            .map(|group| PlaceRow {
                name: group.name,
                members: group.members.iter().filter_map(|&at| paths.get(at).cloned()).collect(),
            })
            .collect();
        let summary = Arc::new(summary);
        *state.cache.borrow_mut() = Some((key, Arc::clone(&summary)));
        summary
    }

    fn places_changed(&mut self) -> ChangeSet {
        self.features.places.touch();
        let mut result = if self.workspace_layout_on() {
            self.note_panel_data(PanelKind::Places)
        } else {
            workspace_change()
        };
        result.features = true;
        result
    }

    /// Reads the photo on screen, once, while the section is open and the photo is there.
    fn places_read_current(&mut self) -> ChangeSet {
        let state = &self.features.places;
        if !state.panel_open
            || state.single.is_some()
            || state.deps.is_none()
            || self.is_closed
            || self.pending_open.is_some()
            || !self.workspace_layout_on()
            || self.presenter.is_current_photo_loading()
        {
            return ChangeSet::default();
        }
        let Some(entry) = self.catalog.current() else {
            return ChangeSet::default();
        };
        if state.known.contains_key(&ignore_case_key(entry.path())) {
            return ChangeSet::default();
        }
        // The current path is set before the decode: it alone does not say the photo is on screen.
        let settled = self.presenter.multi_view_visible()
            || self.presenter.status_is_error()
            || self
                .presenter
                .current_presented_path()
                .is_some_and(|path| self.catalog.index_of(path) == self.catalog.current_index());
        if !settled {
            return ChangeSet::default();
        }
        let target = target_of(entry);
        self.features.places.single = self.places_start(vec![target]);
        self.places_changed()
    }

    /// Starts a worker that reads `targets`.
    fn places_start(&mut self, targets: Vec<PlaceTarget>) -> Option<Job> {
        let deps = self.features.places.deps.clone()?;
        let gate = self.bursts.preload_gate();
        self.features.places.next_id = self.features.places.next_id.wrapping_add(1);
        let id = self.features.places.next_id;
        let cancel = CancelToken::new();
        let renames = Arc::new(Mutex::new(Vec::new()));
        let job = Job {
            id,
            epoch: self.folder_load_epoch,
            done: 0,
            total: targets.len(),
            listed: self.catalog.structural_version(),
            cancel: cancel.clone(),
            renames: Arc::clone(&renames),
            paths: targets.iter().map(|target| target.path.clone()).collect(),
        };
        let inbox = self.inbox.clone();
        let runner = Arc::clone(&deps.runner);
        runner.run(
            THREAD,
            Box::new(move || {
                let send = |event| inbox.send(MainEvent::Feature(FeatureEvent::Places(event)));
                let result = catch_job(
                    || {
                        // Cancelled or not, the job ends the same way: a cancelled one is no longer held.
                        let _ = read_places(
                            deps.reader.as_ref(),
                            deps.file_system.as_ref(),
                            gate.as_deref(),
                            &targets,
                            &renames,
                            &cancel,
                            &mut |batch| send(PlacesEvent::Read { id, batch }),
                        );
                        Ok(())
                    },
                    |_| Err(()),
                );
                send(PlacesEvent::Done { id, result });
            }),
        );
        Some(job)
    }

    /// "Read places": reads every photo of the folder, the hidden ones too.
    pub fn read_all_places(&mut self) -> ChangeSet {
        if self.is_closed || self.features.places.bulk.is_some() || self.pending_open.is_some() {
            return ChangeSet::default();
        }
        let targets: Vec<PlaceTarget> = self.catalog.base_entry_refs().into_iter().map(target_of).collect();
        if targets.is_empty() {
            return ChangeSet::default();
        }
        self.features.places.held = false;
        self.features.places.bulk = self.places_start(targets);
        self.places_changed()
    }

    /// "Stop": what was read stays.
    pub fn stop_places(&mut self) -> ChangeSet {
        let Some(job) = self.features.places.bulk.take() else {
            return ChangeSet::default();
        };
        job.cancel.cancel();
        self.features.places.held = true;
        self.places_changed()
    }

    /// The switch "Only photos with a place".
    pub fn set_place_filter(&mut self, on: bool) -> ChangeSet {
        if self.is_closed || self.pending_open.is_some() || on == self.features.places.filter {
            return ChangeSet::default();
        }
        if on && (self.features.places.deps.is_none() || !self.has_images()) {
            return ChangeSet::default();
        }
        let state = &mut self.features.places;
        state.filter = on;
        state.held = false;
        state.checked = None;
        self.features.stacks.rearrange();
        let mut result = self.places_changed();
        result.merge(self.places_apply_filter());
        if !on {
            result.merge(self.sync_stacks());
        }
        result
    }

    /// While the switch is on: reads the photos not read yet, turns the switch off when no photo of the list has a
    /// place, and arranges the list.
    fn places_apply_filter(&mut self) -> ChangeSet {
        let mut result = ChangeSet::default();
        if !self.features.places.filter || self.is_closed || self.pending_open.is_some() || !self.workspace_layout_on()
        {
            return result;
        }
        let seen = (
            self.catalog.reset_count(),
            self.catalog.structural_version(),
            self.features.places.revision,
            self.is_library_view_pending(),
        );
        if self.features.places.checked != Some(seen) {
            self.features.places.checked = Some(seen);
            let unknown: Vec<PlaceTarget> = self
                .catalog
                .base_entry_refs()
                .into_iter()
                .filter(|entry| !self.features.places.known.contains_key(&ignore_case_key(entry.path())))
                .map(target_of)
                .collect();
            let state = &self.features.places;
            if !unknown.is_empty() && state.bulk.is_none() && !state.held {
                self.features.places.bulk = self.places_start(unknown);
                result.merge(self.places_changed());
            } else if !self.is_library_view_pending() && !self.places_any_match() {
                // A waiting view decides first which photos the other filters show.
                self.features.places.filter = false;
                self.features.stacks.rearrange();
                let text = place_texts::none_match(&self.language());
                result.merge(self.set_status_text(&text));
                result.merge(self.places_changed());
            }
        }
        result.merge(self.sync_stacks());
        result
    }

    /// A photo the other filters show has a place, or is not read yet.
    fn places_any_match(&self) -> bool {
        match &self.features.stacks.filtered {
            Some(shown) if self.filter_applied() => shown.iter().any(|path| self.passes_place_filter(path)),
            _ => self
                .catalog
                .base_entry_refs()
                .into_iter()
                .any(|entry| self.passes_place_filter(entry.path())),
        }
    }

    pub(super) fn places_event(&mut self, event: PlacesEvent) -> ChangeSet {
        match event {
            PlacesEvent::Read { id, batch } => {
                let epoch = self.folder_load_epoch;
                let listed = self.catalog.structural_version();
                let state = &mut self.features.places;
                let Some(job) = state.job_mut(id).filter(|job| job.epoch == epoch) else {
                    return ChangeSet::default();
                };
                job.done += batch.len();
                let read: Vec<(String, PlaceRead)> = batch
                    .into_iter()
                    // A file that went while the list changed (deleted, maybe undone by now) is asked again. With the
                    // list unchanged it is kept as unreadable, or it would be asked for ever.
                    .filter(|(_, read)| !read.gone || listed == job.listed)
                    .map(|(path, read)| {
                        let now = renamed_path(&path, &job.renames);
                        (ignore_case_key(&now), read)
                    })
                    .collect();
                state.known.extend(read);
                if state.filter {
                    self.features.stacks.rearrange();
                }
                self.places_changed()
            }
            PlacesEvent::Done { id, result } => {
                let state = &mut self.features.places;
                let (job, bulk) = if let Some(job) = state.bulk.take_if(|job| job.id == id) {
                    (job, true)
                } else if let Some(job) = state.single.take_if(|job| job.id == id) {
                    (job, false)
                } else {
                    return ChangeSet::default();
                };
                let mut changes = ChangeSet::default();
                if result.is_err() {
                    self.log.error("Reading the places failed", None);
                    // Not asked again by itself, or a failing read would repeat for ever.
                    if bulk {
                        self.features.places.held = true;
                    } else {
                        for path in &job.paths {
                            let failed = PlaceRead {
                                unreadable: true,
                                ..PlaceRead::default()
                            };
                            let path = renamed_path(path, &job.renames);
                            self.features.places.known.insert(ignore_case_key(&path), failed);
                        }
                    }
                    let text = place_texts::read_failed(&self.language());
                    changes = self.set_failure_status(&text);
                }
                changes.merge(self.places_changed());
                changes
            }
            PlacesEvent::Opened { failed } => {
                if !failed {
                    return ChangeSet::default();
                }
                self.log.warn("The map could not be opened");
                let text = place_texts::open_failed(&self.language());
                self.set_failure_status(&text)
            }
        }
    }

    /// What was read follows a rename.
    pub(super) fn retarget_places(&mut self, renames: &PathKeyMap) {
        if renames.is_empty() {
            return;
        }
        let state = &mut self.features.places;
        for job in state.bulk.iter().chain(state.single.iter()) {
            job.renames
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(renames.clone());
        }
        let moved: Vec<(String, PlaceRead)> = renames
            .iter()
            .filter_map(|(old, new)| {
                let read = state.known.remove(&ignore_case_key(old))?;
                Some((ignore_case_key(new), read))
            })
            .collect();
        // A name given to another file no longer means what was read of it.
        let taken: HashSet<String> = renames.iter().map(|(_, new)| ignore_case_key(new)).collect();
        state.known.retain(|path, _| !taken.contains(path));
        state.known.extend(moved);
        state.touch();
    }

    /// "Copy coordinates".
    pub fn copy_place(&mut self, point: GeoPoint) -> ChangeSet {
        let language = self.language();
        if self.clipboard.try_set_text(&places::coordinates_text(point)) {
            self.set_status_text(&place_texts::copied(&language))
        } else {
            self.set_failure_status(&place_texts::copy_failed(&language))
        }
    }

    /// "Open in OpenStreetMap": the only thing that sends a position anywhere.
    pub fn open_place_map(&mut self, point: GeoPoint) -> ChangeSet {
        if self.is_closed {
            return ChangeSet::default();
        }
        let (Some(deps), Some(url)) = (self.features.places.deps.clone(), places::map_url(point)) else {
            return ChangeSet::default();
        };
        let inbox = self.inbox.clone();
        self.runner.run(
            OPEN_THREAD,
            Box::new(move || {
                let failed = catch_job(|| deps.opener.open(&url).is_err(), |_| true);
                let event = PlacesEvent::Opened { failed };
                inbox.send(MainEvent::Feature(FeatureEvent::Places(event)));
            }),
        );
        ChangeSet::default()
    }

    /// A click on a place: selects its photos that the list shows, the first one on screen. A collapsed stack that
    /// folds one of them away is opened first.
    pub fn select_place(&mut self, folder_epoch: i64, members: &[String]) -> ChangeSet {
        if folder_epoch != self.folder_load_epoch || !self.can_select() || self.is_library_view_pending() {
            return ChangeSet::default();
        }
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
        for path in members {
            let key = ignore_case_key(path);
            if let Some(top) = folded.get(&key) {
                closed.push((*top).to_owned());
            } else if !shown.contains(&key) {
                continue;
            }
            paths.push(path.clone());
        }
        if paths.is_empty() {
            let text = place_texts::hidden_by_filter(&self.language());
            return self.set_status_text(&text);
        }
        if closed.is_empty() {
            return self.select_listed(&paths);
        }
        self.stacks_open_and_select(&closed, paths);
        ChangeSet::default()
    }

    pub(super) fn places_pumped(&mut self) -> ChangeSet {
        let mut result = self.places_read_current();
        result.merge(self.places_apply_filter());
        result
    }

    pub(super) fn places_source_left(&mut self) {
        let state = &mut self.features.places;
        state.cancel_jobs();
        state.known.clear();
        state.filter = false;
        state.held = false;
        state.checked = None;
        state.touch();
    }

    pub(super) fn places_close(&mut self) {
        self.features.places.cancel_jobs();
    }

    /// Esc: true when this call stopped something.
    pub(super) fn places_cancel(&mut self) -> bool {
        false
    }
}

fn target_of(entry: &CatalogEntry) -> PlaceTarget {
    let mut files = image_paths(entry);
    let path = entry.path().to_owned();
    // The listed file first.
    files.sort_by_key(|file| *file != path);
    PlaceTarget { path, files }
}
