//! Rust-only, no C# counterpart: people in the photos. Its state, events and hooks; `features` calls them.
//!
//! The face store is read and written on workers only, and nothing is written before the user consents. The names are
//! shown in the panel and as the title of a person's list, and go nowhere else.

use std::cell::RefCell;
use std::collections::HashMap;
use std::fmt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use pr_core::abstractions::{FileSystem, UiAction};
use pr_core::faces::store::{FaceSample, FaceState, FaceStore, PersonOverview};
use pr_core::sync::CancelToken;
use pr_core::text::eq_ignore_case;
use pr_imaging::pixels::PixelBuffer;

use super::batch::image_paths;
use super::features::FeatureEvent;
use super::list_view::{ListKind, ListOf, PhotoList};
use super::navigation::OpenPurpose;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use super::workspace::workspace_change;
use crate::coordinators::ai::{AiFeature, AiReservation, AiUnavailable};
use crate::coordinators::faces::{
    FaceEngine, FaceFollow, FacePictureError, FacePictures, FaceProgress, FaceReport, FaceScanDeps, FaceScanEnd,
    run_face_scan,
};
use crate::coordinators::metadata_index::PreloadGate;
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::FeatureKey;
use crate::localization::face_texts;
use crate::menus::model::MenuItemModel;
use crate::workspace::panels::PanelKind;

/// The consent text the user agreed to.
const CONSENT_VERSION: u32 = 1;
/// The longest side of the picture of a face in the panel.
const CROP_SIDE: usize = 160;
const LOAD_THREAD: &str = "people";
const WRITE_THREAD: &str = "people-write";
const SCAN_THREAD: &str = "faces-scan";
const CROP_THREAD: &str = "people-faces";

/// What the panel works with.
pub struct PeopleDeps {
    pub store: Arc<FaceStore>,
    pub pictures: Arc<dyn FacePictures>,
    pub file_system: Arc<dyn FileSystem>,
}

impl fmt::Debug for PeopleDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeopleDeps").finish_non_exhaustive()
    }
}

/// What the panel shows in the first place.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PeopleContent {
    Loading,
    Unreadable,
    Off,
    On,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PersonTile {
    pub id: u32,
    /// Empty for a person nobody has named.
    pub name: String,
    pub photos: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ScanView {
    pub done: usize,
    pub total: usize,
    pub stopping: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeopleView {
    pub content: PeopleContent,
    /// The named people first, then those with the most photos.
    pub tiles: Vec<PersonTile>,
    pub scan: Option<ScanView>,
    pub can_scan: bool,
    /// What the last scan has to say.
    pub note: Option<String>,
    /// The person whose actions are open, and whether "Merge into" waits for the other one.
    pub menu: Option<(u32, bool)>,
    /// The person whose list is on screen.
    pub listed: Option<u32>,
    pub can_reject: bool,
    /// Counts the reads of face pictures, so that a tile still without one is asked for again.
    pub round: u64,
}

/// A change of the store.
#[derive(Debug, Clone)]
pub enum Write {
    Enable,
    Disable,
    Wipe,
    Rename {
        id: u32,
        name: String,
    },
    Merge {
        into: u32,
        from: u32,
        name: String,
    },
    Delete {
        id: u32,
    },
    /// The faces of the person `id` in the files `paths` are not that person; `next` is the photo to show then.
    Reject {
        id: u32,
        paths: Vec<String>,
        next: Option<String>,
    },
}

/// Why a scan is over.
#[derive(Debug)]
pub enum ScanEnd {
    Missing { detector: bool, recogniser: bool },
    Report(FaceReport),
    Panicked,
}

struct Scan {
    id: u64,
    cancel: CancelToken,
    done: usize,
    total: usize,
}

#[derive(Default)]
pub(super) struct PeopleState {
    follow: Option<Arc<FaceFollow>>,
    /// Window closes that wait for the stored faces to follow.
    close_waiters: RefCell<Vec<UiAction>>,
    /// A close has applied the moves itself once; what still fails then does not keep the window open.
    close_applied: bool,
    deps: Option<Arc<PeopleDeps>>,
    engine: Option<Arc<dyn FaceEngine>>,
    panel_open: bool,
    /// The stored state and persons as last read; `Some(Err)` when they could not be read.
    data: Option<Result<(FaceState, Vec<PersonOverview>), ()>>,
    loading: bool,
    stale: bool,
    /// "Delete all" raises it: what was read before is dropped.
    generation: u64,
    listing: usize,
    /// The person list asked for last and not answered yet: its open request and person.
    asking: Option<(u64, u32)>,
    writing: usize,
    wiping: usize,
    scan: Option<Scan>,
    next_scan: u64,
    note: Option<String>,
    menu: Option<(u32, bool)>,
    /// By person: the face it was cut from and the picture, `None` when it could not be made. Only here.
    crops: HashMap<u32, (FaceSample, Option<Arc<PixelBuffer>>)>,
    crop_job: Option<CancelToken>,
    round: u64,
}

impl fmt::Debug for PeopleState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PeopleState").finish_non_exhaustive()
    }
}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum PeopleEvent {
    /// The file action a window close waited for is over.
    ActionOver,
    /// The job of a window close has applied the noted moves, or failed to.
    Followed,
    Loaded {
        generation: u64,
        result: Result<(FaceState, Vec<PersonOverview>), ()>,
    },
    /// The photos of a person, asked for while `requests` photos or folders had been opened.
    Listed {
        generation: u64,
        id: u32,
        requests: u64,
        folder_epoch: i64,
        initial: Option<String>,
        result: Result<Vec<String>, ()>,
    },
    Wrote {
        write: Write,
        ok: bool,
    },
    ScanStep {
        id: u64,
        progress: FaceProgress,
    },
    ScanDone {
        id: u64,
        end: ScanEnd,
    },
    Cropped {
        generation: u64,
        id: u32,
        sample: FaceSample,
        picture: Option<Arc<PixelBuffer>>,
    },
    CropsDone,
}

/// Nothing to yield to without a preload.
struct NoPreload;

impl PreloadGate for NoPreload {
    fn wait_idle(&self, _timeout: Duration) -> bool {
        true
    }
}

/// The square around the face `rect` of `picture`, with some room, scaled down to at most [`CROP_SIDE`] pixels.
fn face_crop(picture: &PixelBuffer, rect: [i32; 4]) -> Option<PixelBuffer> {
    let [x, y, width, height] = rect.map(i64::from);
    if width <= 0 || height <= 0 {
        return None;
    }
    let across = i64::from(picture.width());
    let down = i64::from(picture.height());
    let side = (width.max(height) * 5 / 4).min(across).min(down);
    if side <= 0 {
        return None;
    }
    let left = usize::try_from((x + width / 2 - side / 2).clamp(0, across - side)).ok()?;
    let top = usize::try_from((y + height / 2 - side / 2).clamp(0, down - side)).ok()?;
    let side = usize::try_from(side).ok()?;
    let out = side.min(CROP_SIDE);
    let out_pixels = i32::try_from(out).ok()?;
    let mut crop = PixelBuffer::allocate(out_pixels, out_pixels, picture.layout()).ok()?;
    // The source pixels of one destination pixel, along one side.
    let span = |at: usize| (at * side / out, ((at + 1) * side / out).max(at * side / out + 1));
    for to_y in 0..out {
        let (from_y, end_y) = span(to_y);
        let mut sums = vec![[0u64; 4]; out];
        for source_y in from_y..end_y {
            let row = picture.get_row(i32::try_from(top + source_y).ok()?).ok()?;
            for (to_x, sum) in sums.iter_mut().enumerate() {
                let (from_x, end_x) = span(to_x);
                for pixel in row.get((left + from_x) * 4..(left + end_x) * 4)?.chunks_exact(4) {
                    for (total, &value) in sum.iter_mut().zip(pixel) {
                        *total += u64::from(value);
                    }
                }
            }
        }
        let row = crop.get_row_mut(i32::try_from(to_y).ok()?).ok()?;
        for (to_x, (pixel, sum)) in row.chunks_exact_mut(4).zip(&sums).enumerate() {
            let (from_x, end_x) = span(to_x);
            let count = u64::try_from((end_x - from_x) * (end_y - from_y)).ok()?.max(1);
            for (byte, total) in pixel.iter_mut().zip(sum) {
                *byte = u8::try_from((total + count / 2) / count).unwrap_or(u8::MAX);
            }
        }
    }
    Some(crop)
}

/// The cut picture of `sample`; `Err` when the job was stopped.
fn cut(pictures: &dyn FacePictures, sample: &FaceSample, cancel: &CancelToken) -> Result<Option<Arc<PixelBuffer>>, ()> {
    let path = Path::new(&sample.folder)
        .join(&sample.name)
        .to_string_lossy()
        .into_owned();
    match pictures.load(&path, cancel) {
        Ok(picture) => Ok(face_crop(&picture, sample.rect).map(Arc::new)),
        Err(FacePictureError::Canceled) => Err(()),
        Err(FacePictureError::CloudOnly | FacePictureError::Unreadable) => Ok(None),
    }
}

/// Folder and file name.
fn split(path: &str) -> Option<(String, String)> {
    let path = Path::new(path);
    let folder = path.parent()?.to_string_lossy().into_owned();
    let name = path.file_name()?.to_string_lossy().into_owned();
    Some((folder, name))
}

/// Takes the faces of the person `id` in `paths` from that person.
fn reject_faces(store: &FaceStore, epoch: u64, id: u32, paths: &[String]) -> bool {
    let Ok(people) = store.people() else {
        return false;
    };
    let Some(person) = people.iter().find(|person| person.id == id) else {
        return false;
    };
    let is_theirs = |held: u32| held == person.id || person.also.contains(&held);
    for path in paths {
        let Some((folder, name)) = split(path) else {
            continue;
        };
        let Ok(records) = store.folder(&folder) else {
            return false;
        };
        for record in records.iter().filter(|record| eq_ignore_case(&record.name, &name)) {
            for face in record
                .faces
                .iter()
                .filter(|face| face.tag.person.is_some_and(is_theirs))
            {
                if store.reject(epoch, &folder, &record.name, face.rect).is_err() {
                    return false;
                }
            }
        }
    }
    true
}

fn run_write(store: &FaceStore, epoch: u64, write: &Write) -> bool {
    match write {
        Write::Enable => store.enable(CONSENT_VERSION).is_ok_and(|enabled| enabled.is_some()),
        Write::Disable => store.disable().is_ok(),
        Write::Wipe => store.delete_all().is_ok_and(|left| left.is_empty()),
        Write::Rename { id, name } => store.rename_person(epoch, *id, name).is_ok_and(|done| done),
        Write::Merge { into, from, .. } => store.merge_people(epoch, *into, *from).is_ok_and(|done| done),
        Write::Delete { id } => store.delete_person(epoch, *id).is_ok_and(|done| done),
        Write::Reject { id, paths, .. } => reject_faces(store, epoch, *id, paths),
    }
}

fn scan_job(
    deps: &FaceScanDeps,
    reservation: AiReservation,
    photos: &[String],
    progress: &dyn Fn(FaceProgress),
) -> ScanEnd {
    let absent = |feature| {
        reservation.engine().availability(feature, reservation.cancel_token()) == Err(AiUnavailable::NotInstalled)
    };
    let (detector, recogniser) = (absent(AiFeature::FaceDetect), absent(AiFeature::FaceEmbed));
    if detector || recogniser {
        return ScanEnd::Missing { detector, recogniser };
    }
    ScanEnd::Report(run_face_scan(deps, reservation, photos, progress))
}

/// What the panel says after a scan; `None` when the store was turned off meanwhile.
fn scan_note(code: &str, end: &ScanEnd) -> Option<String> {
    let report = match end {
        ScanEnd::Missing { detector, recogniser } => {
            let mut models = Vec::new();
            if *detector {
                models.push(face_texts::detector(code));
            }
            if *recogniser {
                models.push(face_texts::recogniser(code));
            }
            return Some(face_texts::missing_models(code, &models));
        }
        ScanEnd::Panicked => return Some(face_texts::scan_failed(code)),
        ScanEnd::Report(report) => report,
    };
    match &report.end {
        FaceScanEnd::Done | FaceScanEnd::Canceled => {
            let summary = report.summary;
            let mut text = face_texts::scanned(code, summary.scanned + summary.current, summary.faces);
            if summary.failed + summary.cloud_only > 0 {
                text.push(' ');
                text.push_str(&face_texts::skipped(code, summary.failed, summary.cloud_only));
            }
            Some(text)
        }
        FaceScanEnd::Disabled => None,
        FaceScanEnd::Unavailable(_) => Some(face_texts::unavailable(code)),
        FaceScanEnd::Failed(_) => Some(face_texts::scan_failed(code)),
        FaceScanEnd::Storage(_) => Some(face_texts::save_failed(code)),
    }
}

impl MainViewModel {
    /// Connect the face store: its records follow moves, renames and their undo. Once, before the first key.
    pub fn set_face_follow(&mut self, follow: Arc<FaceFollow>) {
        self.file_action_controller
            .set_face_follow(Arc::clone(&follow), Arc::clone(&self.runner));
        self.features.people.follow = Some(follow);
    }

    /// Noted moves are not applied yet and a window close has to wait for them.
    pub(super) fn faces_outstanding(&self) -> bool {
        let people = &self.features.people;
        !people.close_applied && people.follow.as_ref().is_some_and(|follow| follow.is_outstanding())
    }

    /// Keeps a window-close waiter until the stored faces have followed; `Err` gives it back when there is nothing to
    /// wait for. Under a held gate the action may still note moves, so the question is asked again once it is free.
    pub(super) fn hold_for_faces(&self, waiter: UiAction) -> Result<(), UiAction> {
        let Some(follow) = self.features.people.follow.clone() else {
            return Err(waiter);
        };
        let held = self.file_action_gate.is_held();
        if !held && !self.faces_outstanding() {
            return Err(waiter);
        }
        self.features.people.close_waiters.borrow_mut().push(waiter);
        let inbox = self.inbox.clone();
        let done = |event| MainEvent::Feature(FeatureEvent::People(event));
        if held {
            self.file_action_gate
                .when_released(Box::new(move || inbox.send(done(PeopleEvent::ActionOver))));
        } else {
            // The job of the file action is not waited for by anything: this one applies what that one has not.
            let log = Arc::clone(&self.log);
            self.runner.run(
                "face-follow",
                Box::new(move || {
                    catch_job(
                        || {
                            if let Err(error) = follow.apply() {
                                log.error(&format!("Faces did not follow a moved file: {error}"), None);
                            }
                        },
                        |text| log.error(&format!("Faces did not follow a moved file: {text}"), None),
                    );
                    inbox.send(done(PeopleEvent::Followed));
                }),
            );
        }
        Ok(())
    }

    /// Connects the panel. Once; nothing is read until the panel is on screen.
    pub fn set_people(&mut self, deps: PeopleDeps) {
        self.features.people.deps = Some(Arc::new(deps));
    }

    /// The face models of a scan. Without them there is no scan.
    pub fn set_face_engine(&mut self, engine: Arc<dyn FaceEngine>) {
        self.features.people.engine = Some(engine);
    }

    pub(super) fn people_idle(&self) -> bool {
        let state = &self.features.people;
        state.scan.is_none() && !state.loading && state.listing == 0 && state.writing == 0 && state.crop_job.is_none()
    }

    /// A change of the face data is being written; a window close waits for it.
    pub(super) fn people_writes_pending(&self) -> bool {
        self.features.people.writing > 0
    }

    /// A job runs that no other heavy job may run beside; a window close waits for it.
    pub(super) fn people_heavy(&self) -> bool {
        self.features.people.scan.is_some() || self.features.people.wiping > 0
    }

    /// Cancels the heavy job because the window closes; `people_heavy` stays true until it has cleaned up. A wipe is
    /// not stopped.
    pub(super) fn people_stop_job(&self) {
        if let Some(scan) = &self.features.people.scan {
            scan.cancel.cancel();
        }
    }

    pub(super) fn people_menu(&self) -> Vec<MenuItemModel> {
        Vec::new()
    }

    pub(super) fn people_action(&mut self, _id: &str) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn people_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn people_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    fn people_changed(&mut self) -> ChangeSet {
        let mut result = if self.workspace_layout_on() {
            self.note_panel_data(PanelKind::People)
        } else {
            workspace_change()
        };
        result.features = true;
        result
    }

    fn people_send(&self) -> impl Fn(PeopleEvent) + Send + use<> {
        let inbox = self.inbox.clone();
        move |event| inbox.send(MainEvent::Feature(FeatureEvent::People(event)))
    }

    /// The panel says whether its section is open. The store is read again each time it opens.
    pub(crate) fn want_people(&mut self, visible: bool) -> ChangeSet {
        let state = &mut self.features.people;
        state.stale |= visible && !state.panel_open;
        state.panel_open = visible;
        self.people_load();
        ChangeSet::default()
    }

    /// Reads the store when the panel is open and what it has is old. Not beside a write, which it might not see.
    fn people_load(&mut self) {
        let state = &self.features.people;
        if !state.panel_open || state.loading || state.writing > 0 || self.is_closed {
            return;
        }
        if state.data.is_some() && !state.stale {
            return;
        }
        let Some(deps) = state.deps.clone() else {
            return;
        };
        let (follow, generation) = (state.follow.clone(), state.generation);
        self.features.people.loading = true;
        self.features.people.stale = false;
        let send = self.people_send();
        self.runner.run(
            LOAD_THREAD,
            Box::new(move || {
                let result = catch_job(
                    || {
                        // So that the pictures are cut from where the photos are now; a failure is tried again later.
                        if let Some(follow) = follow {
                            let _ = follow.apply();
                        }
                        deps.store.overview().map_err(drop)
                    },
                    |_| Err(()),
                );
                send(PeopleEvent::Loaded { generation, result });
            }),
        );
    }

    /// What the panel shows; `None` without the face store.
    pub fn people_view(&self) -> Option<PeopleView> {
        let state = &self.features.people;
        state.deps.as_ref()?;
        let mut tiles = Vec::new();
        let content = match &state.data {
            None => PeopleContent::Loading,
            Some(Err(())) => PeopleContent::Unreadable,
            Some(Ok((face_state, _))) if !face_state.enabled => PeopleContent::Off,
            Some(Ok((_, people))) => {
                tiles = people
                    .iter()
                    .filter(|person| person.photos > 0 || !person.name.is_empty())
                    .map(|person| PersonTile {
                        id: person.id,
                        name: person.name.clone(),
                        photos: person.photos,
                    })
                    .collect();
                tiles.sort_by(|a, b| (a.name.is_empty(), b.photos, a.id).cmp(&(b.name.is_empty(), a.photos, b.id)));
                PeopleContent::On
            }
        };
        let listed = self.shown_person();
        Some(PeopleView {
            content,
            tiles,
            scan: state.scan.as_ref().map(|scan| ScanView {
                done: scan.done,
                total: scan.total,
                stopping: scan.cancel.is_canceled(),
            }),
            can_scan: state.engine.is_some() && !self.is_closed && self.pending_open.is_none() && self.has_images(),
            note: state.note.clone(),
            menu: state.menu,
            listed,
            can_reject: listed.is_some() && state.writing == 0 && self.catalog.current().is_some(),
            round: state.round,
        })
    }

    fn person_overview(&self, id: u32) -> Option<&PersonOverview> {
        match &self.features.people.data {
            Some(Ok((_, people))) => people.iter().find(|person| person.id == id),
            _ => None,
        }
    }

    /// A list answered before the store is read again takes its title from here.
    fn keep_person_name(&mut self, id: u32, name: &str) {
        if let Some(Ok((_, people))) = &mut self.features.people.data
            && let Some(person) = people.iter_mut().find(|person| person.id == id)
        {
            name.clone_into(&mut person.name);
        }
    }

    /// The name of the person `id`, or "Unnamed".
    fn person_title(&self, id: u32) -> String {
        match self.person_overview(id) {
            Some(person) if !person.name.is_empty() => person.name.clone(),
            _ => face_texts::unnamed(&self.language()),
        }
    }

    /// The picture of the face of the person `id`, once it was cut.
    pub fn face_picture(&self, id: u32) -> Option<Arc<PixelBuffer>> {
        let (sample, picture) = self.features.people.crops.get(&id)?;
        let current = self.person_overview(id)?.sample.as_ref() == Some(sample);
        picture.clone().filter(|_| current)
    }

    /// The tiles of `ids` are on screen without a picture: cuts those not tried yet, one job at a time.
    pub fn want_face_crops(&mut self, ids: &[u32]) {
        let state = &self.features.people;
        if self.is_closed || state.crop_job.is_some() || state.wiping > 0 {
            return;
        }
        let Some(deps) = state.deps.clone() else {
            return;
        };
        let wanted: Vec<(u32, FaceSample)> = ids
            .iter()
            .filter_map(|&id| {
                let sample = self.person_overview(id)?.sample.clone()?;
                let tried = state.crops.get(&id).is_some_and(|(held, _)| *held == sample);
                (!tried).then_some((id, sample))
            })
            .collect();
        if wanted.is_empty() {
            return;
        }
        let generation = state.generation;
        let cancel = CancelToken::new();
        self.features.people.crop_job = Some(cancel.clone());
        let send = self.people_send();
        self.runner.run(
            CROP_THREAD,
            Box::new(move || {
                for (id, sample) in wanted {
                    if cancel.is_canceled() {
                        break;
                    }
                    let cut = catch_job(|| cut(deps.pictures.as_ref(), &sample, &cancel), |_| Ok(None));
                    let Ok(picture) = cut else {
                        break;
                    };
                    send(PeopleEvent::Cropped {
                        generation,
                        id,
                        sample,
                        picture,
                    });
                }
                send(PeopleEvent::CropsDone);
            }),
        );
    }

    fn people_write(&mut self, write: Write) -> ChangeSet {
        let state = &mut self.features.people;
        let Some(deps) = state.deps.clone() else {
            return ChangeSet::default();
        };
        let epoch = match &state.data {
            Some(Ok((face_state, _))) => face_state.epoch,
            _ => 0,
        };
        let follow = state.follow.clone();
        state.writing += 1;
        if matches!(write, Write::Wipe) {
            state.wiping += 1;
        }
        let send = self.people_send();
        self.runner.run(
            WRITE_THREAD,
            Box::new(move || {
                let ok = catch_job(
                    || {
                        if let (Write::Reject { .. }, Some(follow)) = (&write, &follow) {
                            let _ = follow.apply();
                        }
                        run_write(&deps.store, epoch, &write)
                    },
                    |_| false,
                );
                send(PeopleEvent::Wrote { write, ok });
            }),
        );
        self.people_changed()
    }

    /// "Turn on...": asks first; "No" writes nothing.
    pub fn turn_people_on(&mut self) -> ChangeSet {
        if self.is_closed || self.features.people.writing > 0 {
            return ChangeSet::default();
        }
        let code = self.language();
        let title = face_texts::consent_title(&code);
        if !self
            .dialog_service
            .show_confirmation(&title, &face_texts::consent_question(&code))
        {
            return ChangeSet::default();
        }
        self.people_write(Write::Enable)
    }

    /// "Turn off...": the data stays unless the answer to the question is Yes.
    pub fn turn_people_off(&mut self) -> ChangeSet {
        if self.is_closed || self.features.people.writing > 0 {
            return ChangeSet::default();
        }
        let code = self.language();
        let title = face_texts::turn_off_title(&code);
        if self
            .dialog_service
            .show_confirmation(&title, &face_texts::turn_off_question(&code))
        {
            return self.wipe_faces();
        }
        self.people_stop_job();
        self.people_write(Write::Disable)
    }

    /// "Delete all face data...".
    pub fn delete_all_faces(&mut self) -> ChangeSet {
        if self.is_closed || self.features.people.wiping > 0 {
            return ChangeSet::default();
        }
        let code = self.language();
        let title = face_texts::delete_all_title(&code);
        if !self
            .dialog_service
            .show_confirmation(&title, &face_texts::delete_all_question(&code))
        {
            return ChangeSet::default();
        }
        self.wipe_faces()
    }

    fn wipe_faces(&mut self) -> ChangeSet {
        self.people_stop_job();
        let state = &mut self.features.people;
        if let Some(cancel) = &state.crop_job {
            cancel.cancel();
        }
        state.generation = state.generation.wrapping_add(1);
        state.crops.clear();
        state.loading = false;
        state.menu = None;
        state.note = None;
        // Names go from the screen at once, also when the list cannot be left.
        let mut result = ChangeSet::default();
        for id in [self.shown_person(), self.asked_person()].into_iter().flatten() {
            result.merge(self.follow_list_rename(ListOf::Person(id), "", ""));
        }
        result.merge(self.people_write(Write::Wipe));
        self.features.people.data = None;
        if self.asked_person().is_some() {
            result.merge(self.leave_list_view());
        }
        result
    }

    /// "Find faces" in the open folder or list.
    pub fn find_faces(&mut self) -> ChangeSet {
        let state = &self.features.people;
        if self.is_closed || state.scan.is_some() || self.pending_open.is_some() || !self.has_images() {
            return ChangeSet::default();
        }
        if !matches!(&state.data, Some(Ok((face_state, _))) if face_state.enabled) {
            return ChangeSet::default();
        }
        let (Some(deps), Some(engine)) = (state.deps.clone(), state.engine.clone()) else {
            return ChangeSet::default();
        };
        let Some(reservation) = self.reserve_ai(AiFeature::FaceDetect) else {
            let text = face_texts::busy(&self.language());
            return self.set_status_text(&text);
        };
        let photos: Vec<String> = self
            .catalog
            .base_entry_refs()
            .into_iter()
            .flat_map(image_paths)
            .collect();
        let gate = self.bursts.preload_gate().unwrap_or_else(|| Arc::new(NoPreload));
        let cancel = reservation.cancel_token().clone();
        self.features.people.next_scan = self.features.people.next_scan.wrapping_add(1);
        let id = self.features.people.next_scan;
        self.features.people.note = None;
        self.features.people.scan = Some(Scan {
            id,
            cancel,
            done: 0,
            total: 0,
        });
        let send = self.people_send();
        self.runner.run(
            SCAN_THREAD,
            Box::new(move || {
                let scan = FaceScanDeps {
                    engine,
                    pictures: Arc::clone(&deps.pictures),
                    store: Arc::clone(&deps.store),
                    file_system: Arc::clone(&deps.file_system),
                    gate,
                };
                let end = catch_job(
                    || {
                        scan_job(&scan, reservation, &photos, &|progress| {
                            send(PeopleEvent::ScanStep { id, progress });
                        })
                    },
                    |_| ScanEnd::Panicked,
                );
                send(PeopleEvent::ScanDone { id, end });
            }),
        );
        self.people_changed()
    }

    /// "Stop": the batches already stored stay.
    pub fn stop_face_scan(&mut self) -> ChangeSet {
        if self.features.people.scan.is_none() {
            return ChangeSet::default();
        }
        self.people_stop_job();
        self.people_changed()
    }

    /// Opens or closes the actions of a person.
    pub fn open_person_menu(&mut self, menu: Option<(u32, bool)>) -> ChangeSet {
        self.features.people.menu = menu;
        self.people_changed()
    }

    pub fn rename_person(&mut self, id: u32) -> ChangeSet {
        let Some(initial) = self.person_overview(id).map(|person| person.name.clone()) else {
            return ChangeSet::default();
        };
        if self.is_closed || self.features.people.writing > 0 {
            return ChangeSet::default();
        }
        let code = self.language();
        let title = face_texts::panel(&code);
        let typed = self
            .dialog_service
            .prompt_text(&title, &face_texts::name_label(&code), &initial);
        let Some(typed) = typed else {
            return ChangeSet::default();
        };
        self.features.people.menu = None;
        self.people_write(Write::Rename {
            id,
            name: typed.trim().to_owned(),
        })
    }

    /// "Merge into...": `from` becomes part of `into`.
    pub fn merge_people(&mut self, into: u32, from: u32) -> ChangeSet {
        let (Some(kept), Some(gone)) = (self.person_overview(into), self.person_overview(from)) else {
            return ChangeSet::default();
        };
        if into == from || self.is_closed || self.features.people.writing > 0 {
            return ChangeSet::default();
        }
        // What the store keeps: the name of `into`, if it has one.
        let name = if kept.name.is_empty() {
            gone.name.clone()
        } else {
            kept.name.clone()
        };
        let code = self.language();
        let question = face_texts::merge_question(&code, &self.person_title(from), &self.person_title(into));
        if !self
            .dialog_service
            .show_confirmation(&face_texts::merge_title(&code), &question)
        {
            return ChangeSet::default();
        }
        self.features.people.menu = None;
        self.people_write(Write::Merge { into, from, name })
    }

    pub fn delete_person(&mut self, id: u32) -> ChangeSet {
        if self.person_overview(id).is_none() || self.is_closed || self.features.people.writing > 0 {
            return ChangeSet::default();
        }
        let code = self.language();
        let question = face_texts::delete_person_question(&code, &self.person_title(id));
        if !self
            .dialog_service
            .show_confirmation(&face_texts::delete_person_title(&code), &question)
        {
            return ChangeSet::default();
        }
        self.features.people.menu = None;
        // A list still being looked up must not open with the name.
        self.features.people.asking.take_if(|(_, asked)| *asked == id);
        let mut result = self.follow_list_rename(ListOf::Person(id), "", "");
        result.merge(self.people_write(Write::Delete { id }));
        if self.asked_person() == Some(id) {
            result.merge(self.leave_list_view());
        }
        result
    }

    /// "Not this person", for the photo on screen in the list of a person.
    pub fn reject_current_face(&mut self, id: u32) -> ChangeSet {
        if self.is_closed || self.features.people.writing > 0 || self.shown_person() != Some(id) {
            return ChangeSet::default();
        }
        let Some(paths) = self.catalog.current().map(image_paths) else {
            return ChangeSet::default();
        };
        let shown = self.catalog.paths();
        let at = usize::try_from(self.catalog.current_index()).ok();
        let next = at
            .and_then(|at| {
                shown
                    .get(at + 1)
                    .or_else(|| at.checked_sub(1).and_then(|before| shown.get(before)))
            })
            .cloned();
        self.people_write(Write::Reject { id, paths, next })
    }

    /// Shows the photos of the person `id` from all their folders. Workspace layout only.
    pub fn show_person(&mut self, id: u32) -> ChangeSet {
        self.show_person_at(id, None)
    }

    pub(super) fn show_person_at(&mut self, id: u32, initial: Option<String>) -> ChangeSet {
        if self.is_closed || !self.workspace_layout_on() {
            return ChangeSet::default();
        }
        let state = &self.features.people;
        let Some(deps) = state.deps.clone() else {
            return ChangeSet::default();
        };
        let (follow, generation) = (state.follow.clone(), state.generation);
        // An open request of its own, so that of two persons asked for the later one is shown.
        self.open_requests += 1;
        let (requests, folder_epoch) = (self.open_requests, self.folder_load_epoch);
        self.features.people.asking = Some((requests, id));
        self.features.people.listing += 1;
        let send = self.people_send();
        self.runner.run(
            LOAD_THREAD,
            Box::new(move || {
                let result = catch_job(
                    || {
                        if let Some(follow) = follow {
                            let _ = follow.apply();
                        }
                        let photos = deps.store.photos_of(id).map_err(drop)?;
                        Ok(photos
                            .into_iter()
                            .map(|(folder, name)| Path::new(&folder).join(name).to_string_lossy().into_owned())
                            .collect())
                    },
                    |_| Err(()),
                );
                send(PeopleEvent::Listed {
                    generation,
                    id,
                    requests,
                    folder_epoch,
                    initial,
                    result,
                });
            }),
        );
        ChangeSet::default()
    }

    /// Reads the list of the person `id` again after a write, unless another person or a folder was asked for since.
    fn reload_person_list(&mut self, id: u32, initial: Option<String>) -> ChangeSet {
        let other_person = self
            .features
            .people
            .asking
            .is_some_and(|(requests, asked)| requests == self.open_requests && asked != id);
        let folder_coming = self.pending_ownerships > 0
            || self
                .pending_open
                .as_ref()
                .is_some_and(|open| open.purpose != OpenPurpose::List);
        if other_person || folder_coming {
            return ChangeSet::default();
        }
        self.show_person_at(id, initial)
    }

    fn people_wrote(&mut self, write: Write, ok: bool) -> ChangeSet {
        let state = &mut self.features.people;
        state.writing = state.writing.saturating_sub(1);
        state.stale = true;
        if matches!(write, Write::Wipe) {
            state.wiping = state.wiping.saturating_sub(1);
        }
        let mut result = ChangeSet::default();
        if !ok {
            let code = self.language();
            let text = if matches!(write, Write::Wipe) {
                self.log.error("Face data could not be deleted", None);
                face_texts::delete_failed(&code)
            } else {
                self.log.error("Face data could not be saved", None);
                face_texts::save_failed(&code)
            };
            if self.close_deferred.get() {
                self.close_failures.push(text.clone());
            }
            result.merge(self.set_failure_status(&text));
        } else {
            match write {
                Write::Rename { id, name } => {
                    self.keep_person_name(id, &name);
                    result.merge(self.follow_list_rename(ListOf::Person(id), "", &name));
                }
                Write::Merge { into, from, name } => {
                    self.keep_person_name(into, &name);
                    result.merge(self.merge_person_list(from, into, &name));
                    // The photos of both persons are in the list now.
                    let open = self.open_requests;
                    let coming = self
                        .features
                        .people
                        .asking
                        .take_if(|(requests, asked)| *requests == open && (*asked == from || *asked == into));
                    if coming.is_some() || self.asked_person() == Some(into) {
                        let current = self.catalog.current().map(|entry| entry.path().to_owned());
                        result.merge(self.reload_person_list(into, current));
                    }
                }
                Write::Reject { id, next, .. } if self.asked_person() == Some(id) => {
                    result.merge(self.reload_person_list(id, next));
                }
                _ => {}
            }
        }
        self.show_close_failures();
        self.people_load();
        result.merge(self.people_changed());
        result
    }

    pub(super) fn people_event(&mut self, event: PeopleEvent) -> ChangeSet {
        match event {
            PeopleEvent::ActionOver | PeopleEvent::Followed => {
                if matches!(event, PeopleEvent::Followed) {
                    self.features.people.close_applied = true;
                }
                for waiter in std::mem::take(self.features.people.close_waiters.get_mut()) {
                    self.when_file_action_idle(waiter);
                }
                ChangeSet::default()
            }
            PeopleEvent::Loaded { generation, result } => {
                let state = &mut self.features.people;
                if generation != state.generation {
                    return ChangeSet::default();
                }
                state.loading = false;
                if let Ok((_, people)) = &result {
                    state.crops.retain(|id, _| people.iter().any(|person| person.id == *id));
                    let gone = state
                        .menu
                        .is_some_and(|(id, _)| !people.iter().any(|person| person.id == id));
                    if gone {
                        state.menu = None;
                    }
                }
                state.data = Some(result);
                self.people_changed()
            }
            PeopleEvent::Listed {
                generation,
                id,
                requests,
                folder_epoch,
                initial,
                result,
            } => {
                self.features.people.listing = self.features.people.listing.saturating_sub(1);
                let latest = self
                    .features
                    .people
                    .asking
                    .take_if(|asked| *asked == (requests, id))
                    .is_some();
                // Something else was opened meanwhile, or the person was deleted.
                if !latest
                    || generation != self.features.people.generation
                    || requests != self.open_requests
                    || folder_epoch != self.folder_load_epoch
                    || self.is_closed
                    || !self.workspace_layout_on()
                {
                    return ChangeSet::default();
                }
                let Ok(paths) = result else {
                    let text = face_texts::unreadable(&self.language());
                    return self.set_failure_status(&text);
                };
                if paths.is_empty() && self.asked_person() == Some(id) {
                    return self.leave_list_view();
                }
                let name = self
                    .person_overview(id)
                    .map_or_else(String::new, |person| person.name.clone());
                let list = PhotoList {
                    name,
                    paths: paths.into(),
                    kind: ListKind::Person { id },
                };
                self.load_requested_list(list, initial.as_deref(), requests)
            }
            PeopleEvent::Wrote { write, ok } => self.people_wrote(write, ok),
            PeopleEvent::ScanStep { id, progress } => {
                let Some(scan) = self.features.people.scan.as_mut().filter(|scan| scan.id == id) else {
                    return ChangeSet::default();
                };
                scan.done = progress.done;
                scan.total = progress.total;
                self.people_changed()
            }
            PeopleEvent::ScanDone { id, end } => {
                if self.features.people.scan.as_ref().is_none_or(|scan| scan.id != id) {
                    return ChangeSet::default();
                }
                let note = scan_note(&self.language(), &end);
                let state = &mut self.features.people;
                state.scan = None;
                state.note = note;
                state.stale = true;
                self.people_load();
                self.people_changed()
            }
            PeopleEvent::Cropped {
                generation,
                id,
                sample,
                picture,
            } => {
                if generation != self.features.people.generation {
                    return ChangeSet::default();
                }
                self.features.people.crops.insert(id, (sample, picture));
                self.people_changed()
            }
            PeopleEvent::CropsDone => {
                self.features.people.crop_job = None;
                self.features.people.round = self.features.people.round.wrapping_add(1);
                self.people_changed()
            }
        }
    }

    pub(super) fn people_pumped(&mut self) -> ChangeSet {
        self.people_load();
        ChangeSet::default()
    }

    pub(super) fn people_source_left(&mut self) {
        self.features.people.menu = None;
    }

    pub(super) fn people_close(&mut self) {
        self.people_stop_job();
        if let Some(cancel) = &self.features.people.crop_job {
            cancel.cancel();
        }
    }

    /// Esc: true when this call stopped something.
    pub(super) fn people_cancel(&mut self) -> bool {
        let running = self
            .features
            .people
            .scan
            .as_ref()
            .is_some_and(|scan| !scan.cancel.is_canceled());
        if running {
            self.people_stop_job();
        }
        running
    }
}

#[cfg(test)]
mod tests {
    use pr_imaging::pixels::PixelLayout;

    use super::*;

    /// Each pixel holds its column in blue and its row in green.
    fn picture(width: i32, height: i32) -> PixelBuffer {
        let mut picture = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("picture");
        for y in 0..height {
            let row = picture.get_row_mut(y).expect("row");
            for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
                pixel.copy_from_slice(&[x as u8, y as u8, 7, 255]);
            }
        }
        picture
    }

    fn at(crop: &PixelBuffer, x: usize, y: i32) -> [u8; 4] {
        let row = crop.get_row(y).expect("row");
        row[x * 4..x * 4 + 4].try_into().expect("pixel")
    }

    #[test]
    fn a_face_is_cut_with_room_around_it_and_stays_inside_the_picture() {
        let picture = picture(200, 100);
        // 40 pixels and a quarter more, from 40 - 5 and 20 - 5.
        let crop = face_crop(&picture, [40, 20, 40, 40]).expect("crop");
        assert_eq!((crop.width(), crop.height()), (50, 50));
        assert_eq!(at(&crop, 0, 0), [35, 15, 7, 255]);
        assert_eq!(at(&crop, 49, 49), [84, 64, 7, 255]);
        // At a corner the square moves in.
        let corner = face_crop(&picture, [190, 90, 40, 40]).expect("crop");
        assert_eq!(at(&corner, 0, 0), [150, 50, 7, 255]);
        assert!(face_crop(&picture, [0, 0, 0, 40]).is_none());
        assert!(face_crop(&picture, [0, 0, -1, -1]).is_none());
    }

    #[test]
    fn a_large_face_is_scaled_down_by_averaging() {
        let picture = picture(250, 250);
        // The side is the whole picture side, 250, shown in 160 pixels.
        let crop = face_crop(&picture, [0, 0, 250, 250]).expect("crop");
        assert_eq!((crop.width(), crop.height()), (160, 160));
        assert_eq!(at(&crop, 0, 0), [0, 0, 7, 255]);
        // Source columns 248 and 249.
        assert_eq!(at(&crop, 159, 0), [249, 0, 7, 255]);
    }

    // Rust-only. The rectangle comes from a stored file: any four numbers may be in it.
    #[test]
    fn an_extreme_stored_face_rectangle_is_cut_inside_the_picture() {
        let picture = picture(200, 100);
        let values = [i32::MIN, -1, 0, 1, 199, i32::MAX];
        for x in values {
            for y in values {
                for width in values {
                    for height in values {
                        let rect = [x, y, width, height];
                        match face_crop(&picture, rect) {
                            Some(crop) => {
                                assert!(width > 0 && height > 0, "{rect:?}");
                                assert_eq!(crop.width(), crop.height(), "{rect:?}");
                                assert!((1..=100).contains(&crop.width()), "{rect:?}");
                            }
                            None => assert!(width <= 0 || height <= 0, "{rect:?}"),
                        }
                    }
                }
            }
        }
        // Far outside on both sides, the square stops at the nearest edge.
        let first = face_crop(&picture, [i32::MIN, i32::MIN, 40, 40]).expect("crop");
        assert_eq!(at(&first, 0, 0), [0, 0, 7, 255]);
        let last = face_crop(&picture, [i32::MAX, i32::MAX, 40, 40]).expect("crop");
        assert_eq!(at(&last, 49, 49), [199, 99, 7, 255]);
    }
}
