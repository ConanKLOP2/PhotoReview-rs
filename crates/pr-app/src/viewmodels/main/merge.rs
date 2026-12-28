//! Rust-only, no C# counterpart: "Blend exposures", "Make panorama" and "Merge to HDR" of the view model. They are one
//! kind of job ([`MergeKind`]); "blend" below means any of them.
//!
//! The command looks at the selected files on a worker, asks one question, then runs the one blend job. Only its
//! `Done` event ends it, so a cancel leaves it running until the worker is done. A window close cancels it and waits.
//! A blend and an export refuse each other; browsing and filing go on meanwhile.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::abstractions::UiAction;
use pr_core::catalog::types::{is_raw_path, is_video_path};
use pr_core::edit::export_name::merged_folder;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::eq_ignore_case;

use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::develop::EditLook;
use crate::coordinators::export::QUALITY_CHOICES;
use crate::coordinators::merge::{
    MAX_MERGE_PHOTOS, MAX_PANORAMA_PHOTOS, MERGE_THREAD, MIN_MERGE_PHOTOS, MergeCandidate, MergeEvent, MergeFailure,
    MergeKind, MergeOptions, MergeSeen, MergeStage, Merged, Merger, exposure_range, look_at, run_merge,
};
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::merge_texts::{self, hdr, panorama};
use crate::menus::edit::{MergeAction, MergeMenuState};

/// What the question is about.
#[derive(Clone)]
struct Asked {
    /// The folder load, list version and set.
    epoch: i64,
    list: i32,
    selected: Vec<String>,
    /// The files that are read: of the current photo, the member of its capture on screen.
    sources: Vec<String>,
}

enum Phase {
    /// From the command to the answer of the question.
    Planning(Asked),
    Running(Option<MergeStage>),
}

struct Job {
    id: u64,
    cancel: CancelToken,
    merger: Arc<dyn Merger>,
    options: MergeOptions,
    phase: Phase,
}

/// The merger of one window and what it is doing.
#[derive(Default)]
pub(super) struct MergeState {
    merger: Option<Arc<dyn Merger>>,
    job: Option<Job>,
    next_id: u64,
    /// Kept for the session only.
    options: MergeOptions,
    /// Close waiters that wait for the blend to end.
    waiters: RefCell<Vec<UiAction>>,
}

impl MainViewModel {
    /// Connect the merger. Without one there is no blend command.
    pub fn set_merger(&mut self, merger: Arc<dyn Merger>) {
        self.merge.merger = Some(merger);
    }

    /// True from the command that starts a blend until its end was applied.
    pub fn is_merging(&self) -> bool {
        self.merge.job.is_some()
    }

    /// Asks the blend to stop; true only when this call did it.
    pub fn cancel_merge(&self) -> bool {
        match &self.merge.job {
            Some(job) if !job.cancel.is_canceled() => {
                job.cancel.cancel();
                true
            }
            _ => false,
        }
    }

    /// Blends the selected photos (workspace Library). One question comes first.
    pub fn merge_selection(&mut self) -> ChangeSet {
        self.start_planning(MergeKind::Blend)
    }

    /// Joins the selected photos into a panorama (workspace Library). One question comes first.
    pub fn panorama_selection(&mut self) -> ChangeSet {
        self.start_planning(MergeKind::Panorama)
    }

    /// Merges the selected RAW photos to an HDR DNG (workspace Library). One question comes first.
    pub fn hdr_selection(&mut self) -> ChangeSet {
        self.start_planning(MergeKind::Hdr)
    }

    /// The files a job would read for `selected`: of the current photo, the member of its capture on screen.
    fn merge_sources(&self, selected: &[String]) -> Vec<String> {
        let current = self.catalog.current().map(|entry| entry.path().to_owned());
        let shown = self.presented_path_of_current_entry();
        selected
            .iter()
            .map(|entry| {
                let is_current = current.as_deref().is_some_and(|path| eq_ignore_case(path, entry));
                shown.clone().filter(|_| is_current).unwrap_or_else(|| entry.clone())
            })
            .collect()
    }

    fn start_planning(&mut self, kind: MergeKind) -> ChangeSet {
        let Some(job_merger) = self.merge.merger.clone() else {
            return ChangeSet::default();
        };
        if self.is_closed || !self.workspace_layout_on() {
            return ChangeSet::default();
        }
        if self.is_merging() {
            let busy = of_kind(self.running_kind(), merge_texts::busy, panorama::busy, hdr::busy);
            return self.show_merge_text(busy);
        }
        if self.is_exporting() {
            let waits = of_kind(
                kind,
                merge_texts::blend_waits,
                panorama::waits_for_export,
                hdr::waits_for_export,
            );
            return self.show_merge_text(waits);
        }
        if self.is_ai_running() {
            return self.show_ai_waits();
        }
        // A job of a feature.
        if self.other_heavy_job() {
            return self.show_operation_busy();
        }
        if self.batch_refused_now() {
            return self.show_operation_busy();
        }
        let selected = self.selected_photos();
        let mut sources = self.merge_sources(&selected);
        // A video is left out of a blend or a panorama; an HDR merge refuses it with the other files that are no RAW.
        if kind != MergeKind::Hdr {
            sources.retain(|source| !is_video_path(source));
        }
        if !(MIN_MERGE_PHOTOS..=most_photos(kind)).contains(&sources.len()) {
            let limits = of_kind(kind, merge_texts::limits, panorama::limits, hdr::limits);
            return self.show_merge_text(limits);
        }
        if kind == MergeKind::Hdr && !sources.iter().all(|source| is_raw_path(source)) {
            let text = self.with_ctx(|ctx| hdr::failed(ctx.texts.code(), &MergeFailure::NeedsRawBracket));
            return self.set_failure_status(&text);
        }
        self.merge.next_id = self.merge.next_id.wrapping_add(1);
        let id = self.merge.next_id;
        let cancel = CancelToken::new();
        self.merge.job = Some(Job {
            id,
            cancel: cancel.clone(),
            merger: Arc::clone(&job_merger),
            options: MergeOptions {
                kind,
                ..self.merge.options
            },
            phase: Phase::Planning(Asked {
                epoch: self.folder_load_epoch,
                list: self.catalog.structural_version(),
                selected,
                sources: sources.clone(),
            }),
        });
        let file_system = Arc::clone(&self.file_system);
        let previews = Arc::clone(&self.preview_service);
        let reader = Arc::clone(&job_merger);
        let inbox = self.inbox.clone();
        self.runner.run(
            MERGE_THREAD,
            Box::new(move || {
                let seen = catch_job(
                    || {
                        let cached = |path: &str| {
                            previews
                                .peek_cached_preview_path(path)
                                .and_then(|image| image.exif().cloned())
                        };
                        let raw = |path: &str| reader.raw_exif(path);
                        Ok(look_at(file_system.as_ref(), &sources, &cached, &raw, &cancel))
                    },
                    Err,
                );
                inbox.send(MainEvent::Merge(MergeEvent::Planned { id, seen }));
            }),
        );
        self.show_merge_progress()
    }

    /// What the submenu shows now; `None` when it is not offered. The workspace layout only.
    pub(super) fn merge_menu_state(&self) -> Option<MergeMenuState> {
        self.merge.merger.as_ref()?;
        if !self.workspace_layout_on() {
            return None;
        }
        let selected = self.selected_count();
        let running = self.is_merging();
        if !running && (self.is_edit_mode() || selected < MIN_MERGE_PHOTOS) {
            return None;
        }
        let in_range = |most: usize| !running && (MIN_MERGE_PHOTOS..=most).contains(&selected);
        let can_hdr = in_range(MAX_MERGE_PHOTOS)
            && self
                .merge_sources(&self.selected_photos())
                .iter()
                .all(|source| is_raw_path(source));
        Some(MergeMenuState {
            can_run: in_range(MAX_MERGE_PHOTOS),
            can_join: in_range(MAX_PANORAMA_PHOTOS),
            can_hdr,
            running,
            joining: running && self.running_kind() == MergeKind::Panorama,
            merging_hdr: running && self.running_kind() == MergeKind::Hdr,
            options: self.merge.options,
        })
    }

    /// An entry of that submenu was chosen.
    pub(super) fn apply_merge_action(&mut self, action: MergeAction) -> ChangeSet {
        match action {
            MergeAction::Run => return self.merge_selection(),
            MergeAction::Panorama => return self.panorama_selection(),
            MergeAction::Hdr => return self.hdr_selection(),
            MergeAction::Trim => self.merge.options.trim = !self.merge.options.trim,
            MergeAction::Cancel => {
                self.cancel_merge();
            }
            MergeAction::Align => self.merge.options.align = !self.merge.options.align,
            MergeAction::ReduceMoving => self.merge.options.reduce_moving = !self.merge.options.reduce_moving,
            MergeAction::Size(size) => self.merge.options.size = size,
            MergeAction::Quality(quality) => {
                if QUALITY_CHOICES.contains(&quality) {
                    self.merge.options.quality = quality;
                }
            }
        }
        ChangeSet::default()
    }

    pub(super) fn handle_merge_event(&mut self, event: MergeEvent) -> ChangeSet {
        match event {
            MergeEvent::Planned { id, seen } => {
                let planning = self
                    .merge
                    .job
                    .as_ref()
                    .is_some_and(|job| job.id == id && matches!(job.phase, Phase::Planning(_)));
                if !planning {
                    return ChangeSet::default();
                }
                match self.ask_merge(seen) {
                    Ok(photos) => self.start_merge(photos),
                    Err(changes) => {
                        self.merge.job = None;
                        self.release_merge_waiters();
                        changes
                    }
                }
            }
            MergeEvent::Stage { id, stage } => {
                match self.merge.job.as_mut() {
                    Some(job) if job.id == id => job.phase = Phase::Running(Some(stage)),
                    _ => return ChangeSet::default(),
                }
                // A failure reported while the job runs stays; the next photo clears it and progress shows again.
                if self.failure_on_status_line() {
                    return ChangeSet::default();
                }
                self.show_merge_progress()
            }
            MergeEvent::Done { id, result } => {
                let Some(job) = self.merge.job.take_if(|job| job.id == id) else {
                    return ChangeSet::default();
                };
                let changes = self.finish_merge(job.options.kind, result);
                self.release_merge_waiters();
                changes
            }
        }
    }

    /// The files were looked at: the one question. `Ok`: the photos to blend. `Err`: nothing is blended, and why.
    fn ask_merge(&mut self, seen: Result<Vec<Option<MergeSeen>>, String>) -> Result<Vec<MergeCandidate>, ChangeSet> {
        let Some(job) = self.merge.job.as_ref() else {
            return Err(ChangeSet::default());
        };
        let Phase::Planning(asked) = &job.phase else {
            return Err(ChangeSet::default());
        };
        let (asked, cancel, options) = (asked.clone(), job.cancel.clone(), job.options);
        let kind = options.kind;
        if cancel.is_canceled() || self.is_closed {
            return Err(self.show_merge_canceled(kind));
        }
        let seen = match seen {
            Ok(seen) => seen,
            Err(text) => {
                self.log.error(&format!("Planning a blend threw: {text}"), None);
                return Err(self.set_failure_status(&text));
            }
        };
        if !self.batch_set_unchanged(asked.epoch, asked.list, &asked.selected) {
            return Err(self.refuse_changed_merge());
        }
        let mut found = Vec::with_capacity(seen.len());
        for (source, one) in asked.sources.iter().zip(seen) {
            let Some(one) = one else {
                let name = get_file_name(source);
                let missing = match kind {
                    MergeKind::Blend => merge_texts::missing,
                    MergeKind::Panorama => panorama::missing,
                    MergeKind::Hdr => hdr::missing,
                };
                let text = self.with_ctx(|ctx| missing(ctx.texts.code(), name));
                return Err(self.set_failure_status(&text));
            };
            found.push(one);
        }
        let files: Vec<String> = asked
            .sources
            .iter()
            .map(|source| get_file_name(source).to_owned())
            .collect();
        let folder = common_merged_folder(&asked.sources);
        let range = exposure_range(&found);
        // Known now, so no decode is wasted on a bracket that cannot be merged.
        if kind == MergeKind::Hdr && range.is_none() {
            let text = self.with_ctx(|ctx| hdr::failed(ctx.texts.code(), &MergeFailure::ExposureUnknown));
            return Err(self.set_failure_status(&text));
        }
        let (title, question) = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            let question = merge_texts::Question {
                files: &files,
                folder: folder.as_deref(),
                options,
                range,
            };
            match kind {
                MergeKind::Blend => (merge_texts::title(code), merge_texts::confirm(code, &question)),
                MergeKind::Panorama => (panorama::title(code), panorama::confirm(code, &question)),
                MergeKind::Hdr => (hdr::title(code), hdr::confirm(code, &question)),
            }
        });
        let folder_before = self.clock.current_folder();
        if !self.dialog_service.show_confirmation(&title, &question) {
            return Err(self.set_status_text(""));
        }
        // The dialog ran a nested loop.
        if cancel.is_canceled() || self.is_closed {
            return Err(self.show_merge_canceled(kind));
        }
        if self.clock.current_folder() != folder_before
            || !self.batch_set_unchanged(asked.epoch, asked.list, &asked.selected)
            || self.is_file_action_in_progress()
        {
            return Err(self.refuse_changed_merge());
        }
        Ok(asked
            .sources
            .into_iter()
            .zip(found)
            .map(|(path, one)| {
                // What is on screen: a recipe not stored yet, else the look this window read or set.
                let unsaved = self
                    .unsaved_edit(&path)
                    .map(|recipe| EditLook::of(&recipe))
                    .or_else(|| self.presenter.window_look(&path));
                MergeCandidate {
                    path,
                    stat: one.stat,
                    unsaved,
                }
            })
            .collect())
    }

    fn start_merge(&mut self, photos: Vec<MergeCandidate>) -> ChangeSet {
        let Some(job) = self.merge.job.as_mut() else {
            return ChangeSet::default();
        };
        job.phase = Phase::Running(None);
        let (id, cancel, options) = (job.id, job.cancel.clone(), job.options);
        let merger = Arc::clone(&job.merger);
        // The merge plans its size from the free memory, and decodes its sources itself.
        self.presenter.release_raw_sensor();
        self.end_ai_worker();
        let edits = self.edit.source.clone();
        let inbox = self.inbox.clone();
        self.runner.run(
            MERGE_THREAD,
            Box::new(move || {
                let progress = inbox.clone();
                let result = catch_job(
                    || {
                        run_merge(merger.as_ref(), edits.as_deref(), photos, options, &cancel, &|stage| {
                            progress.send(MainEvent::Merge(MergeEvent::Stage { id, stage }));
                        })
                    },
                    |text| Err(MergeFailure::Decode(text)),
                );
                inbox.send(MainEvent::Merge(MergeEvent::Done { id, result }));
            }),
        );
        // A blend has no Undo, and it takes its own place in the order of Ctrl+Z.
        let stamp = self.next_ticket;
        self.next_ticket += 1;
        self.note_nothing_to_undo(stamp);
        self.show_merge_progress()
    }

    fn refuse_changed_merge(&mut self) -> ChangeSet {
        let changed = of_kind(
            self.running_kind(),
            merge_texts::selection_changed,
            panorama::selection_changed,
            hdr::selection_changed,
        );
        let text = self.with_ctx(|ctx| changed(ctx.texts.code()));
        self.set_failure_status(&text)
    }

    fn finish_merge(&mut self, kind: MergeKind, result: Result<Merged, MergeFailure>) -> ChangeSet {
        match result {
            Ok(merged) => {
                let name = merged
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let text = self.with_ctx(|ctx| {
                    let code = ctx.texts.code();
                    let size = crate::viewmodels::format::status::format_file_size(merged.bytes, ctx);
                    let done = match kind {
                        MergeKind::Blend => merge_texts::done,
                        MergeKind::Panorama => panorama::done,
                        MergeKind::Hdr => hdr::done,
                    };
                    let mut text = done(code, &name, merged.width, merged.height, &size);
                    if merged.reduced {
                        let reduced = of_kind(
                            kind,
                            merge_texts::done_reduced,
                            panorama::done_reduced,
                            hdr::done_reduced,
                        );
                        text.push(' ');
                        text.push_str(&reduced(code));
                    }
                    if merged.preview_only {
                        text.push(' ');
                        text.push_str(&merge_texts::done_preview_only(code));
                    }
                    text
                });
                self.set_status_beside_failure(&text)
            }
            Err(MergeFailure::Canceled) => self.show_merge_canceled(kind),
            Err(failure) => {
                let (what, failed): (_, fn(&str, &MergeFailure) -> String) = match kind {
                    MergeKind::Blend => ("Blend", merge_texts::failed),
                    MergeKind::Panorama => ("Panorama", panorama::failed),
                    MergeKind::Hdr => ("HDR merge", hdr::failed),
                };
                self.log.error(&format!("{what} failed: {failure:?}"), None);
                let text = self.with_ctx(|ctx| failed(ctx.texts.code(), &failure));
                self.set_failure_status(&text)
            }
        }
    }

    fn failure_on_status_line(&self) -> bool {
        self.event_status.failed && !self.event_status.text.is_empty()
    }

    /// Shows `text`, the late outcome of work the user went on beside; a failure shown meanwhile stays above it.
    pub(super) fn set_status_beside_failure(&mut self, text: &str) -> ChangeSet {
        if self.failure_on_status_line() {
            let both = format!("{}\n{text}", self.event_status.text);
            self.set_failure_status(&both)
        } else {
            self.set_status_text(text)
        }
    }

    fn show_merge_canceled(&mut self, kind: MergeKind) -> ChangeSet {
        let sentence = of_kind(kind, merge_texts::canceled, panorama::canceled, hdr::canceled);
        let text = self.with_ctx(|ctx| sentence(ctx.texts.code()));
        self.set_status_beside_failure(&text)
    }

    pub(super) fn show_merge_text(&mut self, sentence: fn(&str) -> String) -> ChangeSet {
        let text = self.with_ctx(|ctx| sentence(ctx.texts.code()));
        self.set_status_text(&text)
    }

    /// The status line of the blend under way.
    pub(super) fn merge_progress_text(&self) -> Option<String> {
        let job = self.merge.job.as_ref()?;
        Some(self.with_ctx(|ctx| match &job.phase {
            Phase::Planning(_) => merge_texts::preparing(ctx.texts.code()),
            Phase::Running(stage) => match job.options.kind {
                MergeKind::Blend => merge_texts::progress(ctx.texts.code(), *stage),
                MergeKind::Panorama => panorama::progress(ctx.texts.code(), *stage),
                MergeKind::Hdr => hdr::progress(ctx.texts.code(), *stage),
            },
        }))
    }

    /// The kind of the job under way; a blend when there is none.
    fn running_kind(&self) -> MergeKind {
        self.merge.job.as_ref().map_or(MergeKind::Blend, |job| job.options.kind)
    }

    /// An export asked for while a blend or a panorama runs.
    pub(super) fn show_export_waits(&mut self) -> ChangeSet {
        let waits = of_kind(
            self.running_kind(),
            merge_texts::export_waits,
            panorama::export_waits,
            hdr::export_waits,
        );
        self.show_merge_text(waits)
    }

    /// The status line of a close that waits for the job.
    pub(super) fn merge_closing_text(&self) -> String {
        let closing = of_kind(
            self.running_kind(),
            merge_texts::closing,
            panorama::closing,
            hdr::closing,
        );
        self.with_ctx(|ctx| closing(ctx.texts.code()))
    }

    fn show_merge_progress(&mut self) -> ChangeSet {
        match self.merge_progress_text() {
            Some(text) => self.set_status_text(&text),
            None => ChangeSet::default(),
        }
    }

    /// Asks `when_file_action_idle` again for `waiter` once the blend has ended.
    pub(super) fn keep_merge_waiter(&self, waiter: UiAction) {
        self.merge.waiters.borrow_mut().push(waiter);
    }

    fn release_merge_waiters(&mut self) {
        let waiters = std::mem::take(self.merge.waiters.get_mut());
        for waiter in waiters {
            self.when_file_action_idle(waiter);
        }
    }
}

type Sentence = fn(&str) -> String;

fn of_kind(kind: MergeKind, blend: Sentence, panorama: Sentence, hdr: Sentence) -> Sentence {
    match kind {
        MergeKind::Blend => blend,
        MergeKind::Panorama => panorama,
        MergeKind::Hdr => hdr,
    }
}

fn most_photos(kind: MergeKind) -> usize {
    match kind {
        MergeKind::Blend | MergeKind::Hdr => MAX_MERGE_PHOTOS,
        MergeKind::Panorama => MAX_PANORAMA_PHOTOS,
    }
}

/// The `Merged` folder of the result when every photo would give the same one.
fn common_merged_folder(sources: &[String]) -> Option<PathBuf> {
    let mut folders = sources.iter().map(|source| merged_folder(Path::new(source)));
    let first = folders.next()??;
    let text = first.to_string_lossy().into_owned();
    folders
        .all(|folder| folder.is_some_and(|folder| eq_ignore_case(&folder.to_string_lossy(), &text)))
        .then_some(first)
}
