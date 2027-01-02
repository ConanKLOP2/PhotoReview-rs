//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the copied edit, its lens correction alone or a preset
//! on the selected photos, and its Undo.
//!
//! Tone, colour, curve and a carried perspective correction change, or only the lens correction; the crop, the turns
//! and the straighten angle of each photo stay. A batch never queues:
//! with anything else under way it is refused. It asks once, then one job reads the identity of every photo and writes
//! `edits.json` once, holding the file-action turn, so a window close waits for it. Esc stops before the write. The Undo
//! puts back the recipe from before, only where the photo still has the recipe that was written.
//!
//! Auto for the selected photos goes the same way, after the job has measured them one after another: the preview of
//! each (of a RAW developed from sensor data: its sensor data, reduced). Esc or a window close stops between two photos.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use pr_core::abstractions::SourceReadPriority;
use pr_core::catalog::types::is_raw_path;
use pr_core::edit::preset::{CopiedGeometry, PresetValues};
use pr_core::edit::recipe::{EditRecipe, LensRecipe};
use pr_core::edit::store::{EditBatch, EditFailure, EditTarget, EditUpdate};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::{eq_ignore_case, ignore_case_key};
use pr_imaging::decode_types::{DecodeBox, DecodeRequest};
use pr_imaging::develop::auto::{AutoTone, SAMPLE_LONG_SIDE, auto_tone};
use pr_imaging::develop::auto_upright::{AutoUprightError, AutoUprightMode, auto_upright};
use pr_imaging::develop::raw_base::{make_base, make_profiled_base};
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::raw_linear::{Denoise, HighlightMode, fill_camera_match, load_camera_profile};
use pr_imaging::service::PreviewImageService;

use super::edit::{with_auto_tone, with_grain_seed};
use super::notify_move::SinkAction;
use super::selection::pictures_only;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::develop::{EditLook, EditSource};
use crate::coordinators::file_action_gate::GateTurn;
use crate::coordinators::raw_sensor::RawSensorBackend;
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::{batch_edit_texts, batch_texts, cull_action_texts, develop_texts, video_texts};
use crate::menus::edit::EditAction;

const WORKER: &str = "PhotoReviewRs.BatchEdit";

/// Most pixels of the base made from sensor data to be measured: twice the side that is looked at.
const SENSOR_PIXELS: i64 = 4 * (SAMPLE_LONG_SIDE as i64) * (SAMPLE_LONG_SIDE as i64);

#[derive(Debug, Default)]
pub(super) struct BatchEditState {
    run: Option<EditRun>,
    /// The last paste, preset or Auto, for one Ctrl+Z.
    undo: Option<PastedUndo>,
    /// Measures a RAW that is developed from its sensor data.
    pub(super) sensor: Option<RawSensorBackend>,
}

/// One paste or preset that Ctrl+Z can take back.
#[derive(Debug)]
struct PastedUndo {
    /// The ticket of its key: it orders this Undo against those of files and ratings.
    stamp: u64,
    updates: Vec<EditUpdate>,
    /// Its Undo already failed to write once.
    retried: bool,
}

#[derive(Debug)]
struct EditRun {
    ticket: u64,
    /// The folder load it was started in.
    epoch: i64,
    cancel: CancelToken,
    kind: RunKind,
}

#[derive(Debug)]
enum RunKind {
    /// (listed path, file whose edit changes) of every selected photo; `database` when the lens database is switched on
    /// for them; `auto` when they are measured first.
    Apply {
        photos: Vec<(String, String)>,
        database: bool,
        auto: bool,
        /// Level only: how many photos it left alone, counted by the job.
        level: Option<Arc<AtomicUsize>>,
        /// Selected videos, which nothing is pasted to.
        videos: usize,
    },
    Undo(PastedUndo),
}

/// What the job of a batch edit reports.
#[derive(Debug)]
pub struct BatchEditEvent {
    ticket: u64,
    step: BatchStep,
}

#[derive(Debug)]
enum BatchStep {
    /// Auto begins on the photo after this many.
    Measuring(usize),
    /// `None`: stopped before the write. `Err`: nothing was written.
    Ended(Result<Option<EditBatch>, String>),
}

/// `recipe` with the copied lens correction. A pasted database switch switches the lens profile of the file off.
pub(super) fn with_lens(recipe: &EditRecipe, lens: LensRecipe) -> EditRecipe {
    let mut next = EditRecipe { lens, ..recipe.clone() };
    if lens.database > 0 {
        next.raw.profile = 0;
    }
    next
}

/// What a batch gives to each photo.
#[derive(Debug, Clone)]
enum Change {
    Preset(PresetValues),
    Paste(PresetValues),
    Lens(LensRecipe),
    Geometry(CopiedGeometry),
    /// The measured values of each file; empty until the job has measured them.
    Auto(HashMap<String, AutoTone>),
    /// The measured straighten angle of each file, likewise.
    Level(HashMap<String, i32>),
}

/// Whether Level may set the angle of `recipe`: a crop, angle or perspective set before is not written over.
fn can_level(recipe: &EditRecipe) -> bool {
    recipe.crop.is_none() && recipe.geometry.straighten == 0 && recipe.geometry.perspective == Default::default()
}

impl Change {
    fn apply_to(&self, photo: &str, recipe: &EditRecipe) -> EditRecipe {
        match self {
            Self::Preset(values) | Self::Paste(values) => values.apply_to(recipe),
            Self::Lens(lens) => with_lens(recipe, *lens),
            Self::Geometry(geometry) => geometry.apply_to(recipe),
            Self::Auto(tones) => tones
                .get(photo)
                .map_or_else(|| recipe.clone(), |&tone| with_auto_tone(recipe.clone(), tone)),
            Self::Level(angles) => {
                let mut next = recipe.clone();
                if let Some(&angle) = angles.get(photo).filter(|_| can_level(recipe)) {
                    next.geometry.straighten = angle;
                }
                next
            }
        }
    }

    fn title(&self, code: &str) -> String {
        match self {
            Self::Preset(_) => batch_edit_texts::preset_title(code),
            Self::Paste(_) => batch_edit_texts::paste_title(code),
            Self::Lens(_) => batch_edit_texts::paste_lens_title(code),
            Self::Geometry(_) => develop_texts::paste_geometry(code),
            Self::Auto(_) => batch_edit_texts::auto_title(code),
            Self::Level(_) => cull_action_texts::level_selected(code),
        }
    }

    fn question(&self, code: &str, photos: usize) -> String {
        match self {
            Self::Preset(values) => batch_edit_texts::confirm_preset(code, photos, values.perspective.is_some()),
            Self::Paste(values) => batch_edit_texts::confirm_paste(code, photos, values.perspective.is_some()),
            Self::Lens(_) => batch_edit_texts::confirm_paste_lens(code, photos),
            Self::Geometry(_) => develop_texts::confirm_paste_geometry(code, photos),
            Self::Auto(_) => batch_edit_texts::confirm_auto(code, photos),
            Self::Level(_) => cull_action_texts::confirm_level(code, photos),
        }
    }
}

/// Gives the change to the edits of `photos`; `None` when stopped before the write.
fn write_change(
    source: &dyn EditSource,
    photos: &[String],
    change: Change,
    cancel: &CancelToken,
) -> Result<Option<EditBatch>, String> {
    let mut targets = Vec::new();
    let mut unread = Vec::new();
    for photo in photos {
        if cancel.is_canceled() {
            return Ok(None);
        }
        match source.identity(photo) {
            Ok(identity) => targets.push(EditTarget {
                path: photo.clone(),
                identity,
            }),
            Err(_) => unread.push((photo.clone(), EditFailure::Unreadable)),
        }
    }
    if cancel.is_canceled() {
        return Ok(None);
    }
    let mut batch = source
        .update_many(&targets, &|target, before| {
            let after = change.apply_to(&target.path, before);
            Some(match change {
                // Each photo gets its own grain.
                Change::Preset(_) | Change::Paste(_) => with_grain_seed(after, target.identity.fingerprint),
                Change::Lens(_) | Change::Geometry(_) | Change::Auto(_) | Change::Level(_) => after,
            })
        })
        .map_err(|error| error.to_string())?;
    batch.failed.extend(unread);
    Ok(Some(batch))
}

/// What `of` finds in the picture at `photo` with the sensor values of `look`; `None` when it cannot be read.
fn measure<T>(
    previews: &PreviewImageService,
    sensor: Option<&RawSensorBackend>,
    photo: &str,
    look: &EditLook,
    cancel: &CancelToken,
    of: impl FnOnce(&PixelBuffer) -> Option<T>,
) -> Option<T> {
    if look.raw.is_on() && is_raw_path(photo) {
        let backend = sensor.filter(|backend| backend.unavailable.is_none())?;
        let request = DecodeRequest::with_box(photo, DecodeBox::UNBOUNDED).with_priority(SourceReadPriority::Preload);
        // The picture of the view and the export, or no values at all.
        let noise = Denoise::visible(look.noise);
        let base = if let Some(key) = look.raw.camera_profile {
            if noise.is_some() {
                return None;
            }
            let profile = load_camera_profile(backend.denoised.as_deref(), key).ok()?;
            let (image, camera) = backend
                .decoder
                .decode_camera(&request, HighlightMode::Blend, cancel)
                .ok()?;
            let mut raw = look.raw;
            fill_camera_match(&*backend.decoder, &request, &image, &mut raw);
            make_profiled_base(&image, &camera, &raw, &profile, SENSOR_PIXELS).ok()?
        } else {
            let mut image = backend
                .decoder
                .decode_linear(&request, HighlightMode::Blend, cancel)
                .ok()?;
            let mut raw = look.raw;
            fill_camera_match(&*backend.decoder, &request, &image, &mut raw);
            if let Some(noise) = noise {
                backend
                    .denoised
                    .as_ref()?
                    .mix(noise, &mut image, HighlightMode::Blend, cancel)
                    .ok()?;
            }
            make_base(&image, &raw, SENSOR_PIXELS).ok()?
        };
        of(&base)
    } else {
        let preview = previews.get_preview_path(photo).wait().ok()?;
        of(preview.platform_image().as_pixels()?)
    }
}

/// Measures `photos` one after another, telling `progress` how many are done, then writes their values once; `None`
/// when stopped before the write.
fn write_auto(
    source: &dyn EditSource,
    previews: &PreviewImageService,
    sensor: Option<&RawSensorBackend>,
    photos: &[String],
    cancel: &CancelToken,
    progress: &dyn Fn(usize),
) -> Result<Option<EditBatch>, String> {
    let mut tones = HashMap::new();
    let mut measured = Vec::new();
    let mut unread = Vec::new();
    for (done, photo) in photos.iter().enumerate() {
        if cancel.is_canceled() {
            return Ok(None);
        }
        progress(done);
        let tone = source.open(photo).ok().and_then(|handle| {
            let look = EditLook::of(&handle.recipe);
            let of = |pixels: &PixelBuffer| auto_tone(pixels, &look, cancel).ok();
            measure(previews, sensor, photo, &look, cancel, of)
        });
        match tone {
            Some(tone) => {
                tones.insert(photo.clone(), tone);
                measured.push(photo.clone());
            }
            None => unread.push((photo.clone(), EditFailure::Unreadable)),
        }
    }
    let written = write_change(source, &measured, Change::Auto(tones), cancel)?;
    Ok(written.map(|mut batch| {
        batch.failed.extend(unread);
        batch
    }))
}

/// [`write_auto`] for the straighten angle alone. A photo that has a crop, angle or perspective, or no clear horizon,
/// is left alone and counted in `left`; one that cannot be read is reported.
fn write_level(
    source: &dyn EditSource,
    previews: &PreviewImageService,
    sensor: Option<&RawSensorBackend>,
    photos: &[String],
    cancel: &CancelToken,
    progress: &dyn Fn(usize),
    left: &AtomicUsize,
) -> Result<Option<EditBatch>, String> {
    let mut angles = HashMap::new();
    let mut measured = Vec::new();
    let mut unread = Vec::new();
    for (done, photo) in photos.iter().enumerate() {
        if cancel.is_canceled() {
            return Ok(None);
        }
        progress(done);
        let Ok(handle) = source.open(photo) else {
            unread.push((photo.clone(), EditFailure::Unreadable));
            continue;
        };
        if !can_level(&handle.recipe) {
            left.fetch_add(1, Ordering::SeqCst);
            continue;
        }
        let look = EditLook::of(&handle.recipe);
        let found = measure(previews, sensor, photo, &look, cancel, |pixels| {
            Some(auto_upright(pixels, &look, AutoUprightMode::Level, cancel))
        });
        match found {
            Some(Ok(upright)) => {
                angles.insert(photo.clone(), upright.straighten);
                measured.push(photo.clone());
            }
            Some(Err(AutoUprightError::Straight)) => {}
            Some(Err(AutoUprightError::Weak)) => {
                left.fetch_add(1, Ordering::SeqCst);
            }
            Some(Err(AutoUprightError::Canceled)) => return Ok(None),
            Some(Err(AutoUprightError::Unreadable)) | None => {
                unread.push((photo.clone(), EditFailure::Unreadable));
            }
        }
    }
    let written = write_change(source, &measured, Change::Level(angles), cancel)?;
    Ok(written.map(|mut batch| {
        batch.failed.extend(unread);
        batch
    }))
}

/// `updates` without their local adjustments: an Undo compares and writes the values only, and must not keep the
/// pictures of every written photo.
fn values_only(mut updates: Vec<EditUpdate>) -> Vec<EditUpdate> {
    for update in &mut updates {
        update.before.locals = None;
        update.after.locals = None;
    }
    updates
}

/// Puts back what `updates` replaced, where it is still there.
fn write_back(
    source: &dyn EditSource,
    updates: &[EditUpdate],
    cancel: &CancelToken,
) -> Result<Option<EditBatch>, String> {
    if cancel.is_canceled() {
        return Ok(None);
    }
    let written: HashMap<&str, &EditUpdate> = updates
        .iter()
        .map(|update| (update.target.path.as_str(), update))
        .collect();
    let targets: Vec<EditTarget> = updates.iter().map(|update| update.target.clone()).collect();
    // A camera match measured after the write is no edit of the user: it does not stop the Undo, and it stays.
    let measured = |mut recipe: EditRecipe, now: &EditRecipe| {
        if recipe.raw.needs_camera_match() {
            recipe.raw.base_exposure = now.raw.base_exposure;
        }
        recipe
    };
    source
        .update_many(&targets, &|photo, now| {
            written
                .get(photo.path.as_str())
                // The store compares its values only: it never holds the masks.
                .filter(|update| measured(update.after.without_locals(), now) == *now)
                .map(|update| measured(update.before.clone(), now))
        })
        .map(Some)
        .map_err(|error| error.to_string())
}

impl MainViewModel {
    pub(super) fn batch_edit_running(&self) -> bool {
        self.batch_edit.run.is_some()
    }

    /// Esc: stops the job before its write. False when none runs.
    pub(super) fn cancel_edit_batch(&self) -> bool {
        let Some(run) = self.batch_edit.run.as_ref() else {
            return false;
        };
        run.cancel.cancel();
        true
    }

    /// What a window close stops: an Auto, which may measure for minutes and has written nothing yet.
    pub(super) fn cancel_auto_batch(&self) {
        if matches!(
            &self.batch_edit.run,
            Some(EditRun {
                kind: RunKind::Apply { auto: true, .. },
                ..
            })
        ) {
            self.cancel_edit_batch();
        }
    }

    /// D17: a later single edit ends the Undo of a paste.
    pub(super) fn forget_pasted_undo(&mut self) {
        self.batch_edit.undo = None;
    }

    /// The Undo of a paste follows renamed files. A running job needs nothing: a rename is refused while it runs.
    pub(super) fn retarget_pasted_undo(&mut self, renames: &PathKeyMap) {
        let Some(undo) = self.batch_edit.undo.as_mut() else {
            return;
        };
        for update in &mut undo.updates {
            if let Some(renamed) = renames.get(&update.target.path) {
                update.target.path.clone_from(renamed);
            }
        }
    }

    fn edit_text(&self, text: impl FnOnce(&str) -> String) -> String {
        self.with_ctx(|ctx| text(ctx.texts.code()))
    }

    fn edit_batch_refused(&self) -> bool {
        // An AI answer is a change of one photo, which is refused while many are written.
        self.batch_refused_now() || self.is_ai_running()
    }

    /// Paste, its lens part, a preset or Auto with photos selected.
    pub(super) fn edit_selection(&mut self, action: &EditAction) -> ChangeSet {
        if self.is_closed {
            return ChangeSet::default();
        }
        let Some(source) = self.edit.source.clone() else {
            return ChangeSet::default();
        };
        let change = match action {
            EditAction::ApplyPreset(values) => Some(Change::Preset(values.clone())),
            EditAction::Paste => self.copied_values().map(Change::Paste),
            EditAction::PasteLens => self.copied_lens().map(Change::Lens),
            EditAction::PasteGeometry => self.copied_geometry().map(Change::Geometry),
            EditAction::Auto => Some(Change::Auto(HashMap::new())),
            EditAction::Toggle
            | EditAction::BeforeAfter
            | EditAction::Turn(_)
            | EditAction::Copy
            | EditAction::SavePreset
            | EditAction::UpdatePreset(_)
            | EditAction::RenamePreset(_)
            | EditAction::DeletePreset(_)
            | EditAction::Merge(_)
            | EditAction::ToggleSettingsXmp
            | EditAction::SaveSettingsXmp
            | EditAction::RemoveSettingsXmp => {
                return ChangeSet::default();
            }
        };
        let Some(change) = change else {
            let text = self.edit_text(batch_edit_texts::nothing_copied);
            return self.set_status_text(&text);
        };
        self.change_selection(source, change)
    }

    /// The selected photos get the straighten angle their own lines ask for.
    pub(super) fn level_selection(&mut self) -> ChangeSet {
        let Some(source) = self.edit.source.clone().filter(|_| !self.is_closed) else {
            return ChangeSet::default();
        };
        self.change_selection(source, Change::Level(HashMap::new()))
    }

    fn change_selection(&mut self, source: Arc<dyn EditSource>, change: Change) -> ChangeSet {
        // A change of this window goes to the store first.
        self.flush_edit();
        if self.edit_batch_refused() {
            return self.show_operation_busy();
        }
        let selected = self.selected_photos();
        if selected.is_empty() {
            return ChangeSet::default();
        }
        let (pictures, videos) = pictures_only(selected.clone());
        if pictures.is_empty() {
            return self.show_videos_skipped(videos);
        }
        let (epoch, list) = (self.folder_load_epoch, self.catalog.structural_version());
        let current = self.catalog.current().map(|entry| entry.path().to_owned());
        // Of the current capture, the member on screen.
        let shown = self.presented_path_of_current_entry();
        let photos: Vec<(String, String)> = pictures
            .iter()
            .map(|entry| {
                let is_current = current.as_deref().is_some_and(|path| eq_ignore_case(path, entry));
                let file = shown.clone().filter(|_| is_current).unwrap_or_else(|| entry.clone());
                (entry.clone(), file)
            })
            .collect();
        let count = photos.len();
        let title = self.edit_text(|code| change.title(code));
        let question = self.edit_text(|code| change.question(code, count));
        let folder_before = self.clock.current_folder();
        if !self.dialog_service.show_confirmation(&title, &question) {
            return self.set_status_text("");
        }
        // The dialog ran a nested loop.
        if self.is_closed
            || self.clock.current_folder() != folder_before
            || !self.batch_set_unchanged(epoch, list, &selected)
            || self.edit_batch_refused()
        {
            let text = self.edit_text(batch_edit_texts::list_changed);
            return self.set_failure_status(&text);
        }
        let mut turn: Option<GateTurn> = None;
        let gate = self.file_action_gate.clone();
        if !gate.run_exclusive(|held| turn = Some(held)) {
            return self.show_operation_busy();
        }
        self.active_gate_turn = turn;
        let files: Vec<String> = photos.iter().map(|(_, file)| file.clone()).collect();
        let database = matches!(&change, Change::Lens(lens) if lens.database > 0);
        let level = matches!(&change, Change::Level(_)).then(|| Arc::new(AtomicUsize::new(0)));
        // Both measure each photo first: a window close may stop them.
        let auto = level.is_some() || matches!(&change, Change::Auto(_));
        let kind = RunKind::Apply {
            photos,
            database,
            auto,
            level: level.clone(),
            videos,
        };
        if !auto {
            return self.start_edit_job(kind, move |cancel, _| {
                write_change(source.as_ref(), &files, change, cancel)
            });
        }
        let previews = Arc::clone(&self.preview_service);
        let sensor = self.batch_edit.sensor.clone();
        if let Some(left) = level {
            return self.start_edit_job(kind, move |cancel, progress| {
                let sensor = sensor.as_ref();
                write_level(source.as_ref(), &previews, sensor, &files, cancel, progress, &left)
            });
        }
        self.start_edit_job(kind, move |cancel, progress| {
            write_auto(source.as_ref(), &previews, sensor.as_ref(), &files, cancel, progress)
        })
    }

    /// Starts `work` on a worker, with the turn in `active_gate_turn` and the ticket of the key.
    fn start_edit_job(
        &mut self,
        kind: RunKind,
        work: impl FnOnce(&CancelToken, &dyn Fn(usize)) -> Result<Option<EditBatch>, String> + Send + 'static,
    ) -> ChangeSet {
        let ticket = self.next_ticket;
        self.next_ticket += 1;
        let files: Vec<String> = match &kind {
            RunKind::Apply { photos, .. } => photos.iter().map(|(_, file)| file.clone()).collect(),
            RunKind::Undo(undo) => undo.updates.iter().map(|update| update.target.path.clone()).collect(),
        };
        // The edit steps of these photos did not lead to what they are about to get.
        for file in &files {
            self.edit_written_elsewhere(file);
        }
        let auto = matches!(&kind, RunKind::Apply { auto: true, .. });
        let level = matches!(&kind, RunKind::Apply { level: Some(_), .. });
        let cancel = CancelToken::new();
        self.batch_edit.run = Some(EditRun {
            ticket,
            epoch: self.folder_load_epoch,
            cancel: cancel.clone(),
            kind,
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let send = |step| inbox.send(MainEvent::BatchEdit(BatchEditEvent { ticket, step }));
                let progress = |done| send(BatchStep::Measuring(done));
                let outcome = catch_job(|| work(&cancel, &progress), Err);
                send(BatchStep::Ended(outcome));
            }),
        );
        let text = self.edit_text(|code| {
            if level {
                cull_action_texts::measuring_level(code, 1, files.len())
            } else if auto {
                batch_edit_texts::measuring(code, 1, files.len())
            } else {
                batch_edit_texts::writing(code, files.len())
            }
        });
        self.set_status_text(&text)
    }

    /// The ticket of the paste that Ctrl+Z may take back (`newest_undo` compares it with the other kinds).
    pub(super) fn pasted_undo_stamp(&self) -> Option<u64> {
        self.batch_edit.undo.as_ref().map(|undo| undo.stamp)
    }

    /// Ctrl+Z with a paste as the newest Undo and its turn in `active_gate_turn`: one question, then one write.
    pub(super) fn begin_edit_undo(&mut self) -> ChangeSet {
        self.flush_edit();
        // An export or a blend reads each look as its photo starts: an Undo under it would mix the two.
        let idle = !self.edit_outstanding() && !self.other_heavy_job();
        let Some(source) = self.edit.source.clone().filter(|_| idle) else {
            self.release_active_turn();
            return self.show_operation_busy();
        };
        let photos = self.batch_edit.undo.as_ref().map_or(0, |undo| undo.updates.len());
        let title = self.edit_text(batch_edit_texts::undo_title);
        let question = self.edit_text(|code| batch_edit_texts::confirm_undo(code, photos));
        if self.is_closed || !self.dialog_service.show_confirmation(&title, &question) {
            self.release_active_turn();
            return ChangeSet::default();
        }
        let Some(undo) = self.batch_edit.undo.take() else {
            self.release_active_turn();
            return ChangeSet::default();
        };
        let updates = undo.updates.clone();
        self.start_edit_job(RunKind::Undo(undo), move |cancel, _| {
            write_back(source.as_ref(), &updates, cancel)
        })
    }

    /// The line of an Auto that measures; not over another folder or a stopped job.
    fn show_measuring(&mut self, ticket: u64, done: usize) -> ChangeSet {
        let (total, level) = match &self.batch_edit.run {
            Some(EditRun {
                ticket: running,
                epoch,
                cancel,
                kind: RunKind::Apply { photos, level, .. },
            }) if *running == ticket && *epoch == self.folder_load_epoch && !cancel.is_canceled() => {
                (photos.len(), level.is_some())
            }
            _ => return ChangeSet::default(),
        };
        if self.is_closed {
            return ChangeSet::default();
        }
        let text = self.edit_text(|code| {
            if level {
                cull_action_texts::measuring_level(code, done + 1, total)
            } else {
                batch_edit_texts::measuring(code, done + 1, total)
            }
        });
        self.set_status_text(&text)
    }

    pub(super) fn handle_batch_edit_event(&mut self, event: BatchEditEvent) -> ChangeSet {
        let outcome = match event.step {
            BatchStep::Measuring(done) => return self.show_measuring(event.ticket, done),
            BatchStep::Ended(outcome) => outcome,
        };
        let Some(run) = self.batch_edit.run.take_if(|run| run.ticket == event.ticket) else {
            return ChangeSet::default();
        };
        // Before the turn ends: the waiting window close must not run over the report.
        if self.close_deferred.get() {
            self.report_lost_edits(&outcome);
        }
        self.release_active_turn();
        let mut given_up = false;
        let batch = match outcome {
            Ok(Some(batch)) => batch,
            outcome => {
                // Nothing was written: an Undo is still on offer.
                match run.kind {
                    // Offered for good, a write that always fails would hide every older Undo.
                    RunKind::Undo(undo) if outcome.is_ok() => self.batch_edit.undo = Some(undo),
                    RunKind::Undo(undo) if !undo.retried => {
                        self.batch_edit.undo = Some(PastedUndo { retried: true, ..undo });
                    }
                    RunKind::Undo(_) => given_up = true,
                    RunKind::Apply { .. } => self.note_nothing_to_undo(run.ticket),
                }
                if self.is_closed {
                    return ChangeSet::default();
                }
                return match outcome {
                    Err(detail) => {
                        self.log.error(&format!("A batch edit was not saved: {detail}"), None);
                        let mut text = self.edit_text(|code| batch_edit_texts::not_saved(code, &detail));
                        if given_up {
                            text.push(' ');
                            text.push_str(&self.edit_text(batch_edit_texts::undo_given_up));
                        }
                        self.set_failure_status(&text)
                    }
                    Ok(_) => {
                        let text = self.edit_text(batch_edit_texts::stopped);
                        self.set_status_text(&text)
                    }
                };
            }
        };
        let mut result = self.show_written_edits(&batch.updates);
        let failed: HashSet<String> = batch.failed.iter().map(|(path, _)| ignore_case_key(path)).collect();
        let names: Vec<String> = batch
            .failed
            .iter()
            .map(|(path, _)| get_file_name(path).to_owned())
            .collect();
        for name in &names {
            self.log.error(&format!("The edit of {name} was not changed"), None);
        }
        let same_folder = !self.is_closed && run.epoch == self.folder_load_epoch;
        let written = batch.updates.len();
        let (title, summary, again) = match run.kind {
            RunKind::Apply {
                photos,
                database,
                auto,
                level,
                videos,
            } => {
                if batch.updates.is_empty() {
                    self.note_nothing_to_undo(run.ticket);
                } else {
                    self.batch_edit.undo = Some(PastedUndo {
                        stamp: run.ticket,
                        updates: values_only(batch.updates),
                        retried: false,
                    });
                }
                let unchanged = photos.len().saturating_sub(written + failed.len());
                let title = self.edit_text(if level.is_some() {
                    cull_action_texts::level_selected
                } else if auto {
                    batch_edit_texts::auto_title
                } else {
                    batch_edit_texts::paste_title
                });
                let mut summary = self.edit_text(|code| match &level {
                    Some(left) => {
                        let left = left.load(Ordering::SeqCst);
                        let already = unchanged.saturating_sub(left);
                        cull_action_texts::level_summary(code, written, already, left, failed.len())
                    }
                    None => batch_edit_texts::summary(code, written, unchanged, failed.len()),
                });
                if database && written + unchanged > 0 {
                    summary.push(' ');
                    summary.push_str(&self.edit_text(batch_edit_texts::lens_database_note));
                }
                if videos > 0 {
                    summary.push(' ');
                    summary.push_str(&self.edit_text(|code| video_texts::videos_skipped(code, videos)));
                }
                // D5: what failed is selected again, while the set of the key is still the selection.
                let unsaved: Vec<String> = photos
                    .iter()
                    .filter(|(_, file)| failed.contains(&ignore_case_key(file)))
                    .map(|(entry, _)| entry.clone())
                    .collect();
                let selected: Vec<String> = photos.into_iter().map(|(entry, _)| entry).collect();
                let again = (!unsaved.is_empty()
                    && unsaved.len() < selected.len()
                    && pictures_only(self.selected_photos()).0 == selected)
                    .then_some(unsaved);
                (title, summary, again)
            }
            RunKind::Undo(undo) => {
                let kept = undo.updates.len().saturating_sub(written + failed.len());
                // What failed stays for the next Ctrl+Z.
                let left: Vec<EditUpdate> = undo
                    .updates
                    .into_iter()
                    .filter(|update| failed.contains(&ignore_case_key(&update.target.path)))
                    .collect();
                if !left.is_empty() {
                    if undo.retried {
                        given_up = true;
                    } else {
                        self.batch_edit.undo = Some(PastedUndo {
                            stamp: undo.stamp,
                            updates: left,
                            retried: true,
                        });
                    }
                }
                let title = self.edit_text(batch_edit_texts::undo_title);
                let mut summary =
                    self.edit_text(|code| batch_edit_texts::undo_summary(code, written, kept, failed.len()));
                if given_up {
                    summary.push(' ');
                    summary.push_str(&self.edit_text(batch_edit_texts::undo_given_up));
                }
                (title, summary, None)
            }
        };
        if self.is_closed {
            return result;
        }
        if same_folder && let Some(unsaved) = again {
            result.merge(self.select_after_batch(&unsaved));
        }
        result.merge(match (same_folder, names.is_empty()) {
            (true, true) => self.set_status_text(&summary),
            (true, false) => self.set_failure_status(&summary),
            // Never over what the folder opened since shows.
            (false, true) => self.apply_sink_action(SinkAction::LateStatus(summary.clone())),
            (false, false) => self.apply_sink_action(SinkAction::LateFailure(summary.clone())),
        });
        if !names.is_empty() && !self.close_deferred.get() {
            let message = self.edit_text(|code| format!("{summary}\n\n{}", batch_texts::listed(code, &names)));
            self.dialog_service.show_error(&title, &message);
        }
        result
    }

    /// The status line goes with a closing window, so what was not written is shown in a dialog.
    fn report_lost_edits(&mut self, outcome: &Result<Option<EditBatch>, String>) {
        let text = match outcome {
            Err(detail) => self.edit_text(|code| batch_edit_texts::not_saved(code, detail)),
            Ok(Some(batch)) if !batch.failed.is_empty() => {
                let names: Vec<String> = batch
                    .failed
                    .iter()
                    .map(|(path, _)| get_file_name(path).to_owned())
                    .collect();
                self.edit_text(|code| batch_edit_texts::not_changed(code, &batch_texts::listed(code, &names)))
            }
            Ok(_) => return,
        };
        self.close_failures.push(text);
        self.show_close_failures();
    }

    /// The window learns what one write stored: the screen, the thumbnails, a later export and an open edit session.
    fn show_written_edits(&mut self, updates: &[EditUpdate]) -> ChangeSet {
        if updates.is_empty() || self.is_closed {
            return ChangeSet::default();
        }
        let looks: Vec<(String, EditLook)> = updates
            .iter()
            .map(|update| (update.target.path.clone(), EditLook::of(&update.after)))
            .collect();
        let changes = self.presenter.edits_stored(&looks);
        self.stored_edits_changed();
        let mut result = if changes.is_empty() {
            ChangeSet::default()
        } else {
            self.finish_presenter_call(changes)
        };
        for (file, _) in &looks {
            self.edit_written_elsewhere(file);
        }
        self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
        result.metadata = true;
        result.workspace = self.workspace_layout_on();
        result
    }
}
