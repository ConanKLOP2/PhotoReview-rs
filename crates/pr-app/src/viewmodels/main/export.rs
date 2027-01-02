//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E6): the JPEG export of the view model.
//!
//! - One export at a time, on its own worker. Only its `Done` event ends it, so a cancel leaves the state running until
//!   the worker has removed its temp file.
//! - A window close cancels the export and waits for `Done`. File commands do not wait for an export.
//! - An export reads the sidecar, so while a write of the photo's files is on its way the job is kept and started by the
//!   last report of that write. It is the running export all along; a cancel starts it, and it ends without reading.
//! - The export of a selection is a queue over that one job (`batch_export`); it takes the current edit only.
//! - Stored versions of the photo in edit mode are exported by one such job, which reports every file at its end.
//! - The last options and the presets are in `export.json` (E4): read once a photo is on screen, written after a change,
//!   one write at a time. A job started before the read answered, or after it failed, reads the options itself.
//! - The options dialog (E6, E7) is modal. What it was opened for is checked again when it closes; its preset changes
//!   are stored in their order, one job at a time.

use std::cell::RefCell;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::abstractions::{FileStat, FileSystem, UiAction};
use pr_core::catalog::types::is_video_path;
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_name::EXPORT_FOLDER;
use pr_core::edit::export_settings::{
    ExportChanges, ExportDialogRequest, ExportDialogResult, ExportPreset, ExportPresetChange, ExportSaveOutcome,
    ExportStore, Watermark,
};
use pr_core::edit::store::Fingerprint;
use pr_core::library::json_store::StoreError;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::eq_ignore_case;

use super::batch_export::{BatchExport, RetryNumbers};
use super::selection::{PhotoCommand, pictures_only};
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::develop::EditLook;
use crate::coordinators::export::{
    ChosenOptions, EXPORT_SETTINGS_THREAD, EXPORT_THREAD, ExportEvent, ExportFailure, ExportNote, ExportOptions,
    ExportSettingsEvent, ExportStage, Exported, JpegExporter, LONG_SIDE_CHOICES, PresetProblem, QUALITY_CHOICES,
    UpscaleFailure, VersionExport, VersionExportJob, may_read_later, run_export, run_version_export,
};
use crate::coordinators::zoom_detail::{BackgroundJob, catch_job};
use crate::localization::feature_texts::{ExportText, FeatureText, text_for};
use crate::localization::{
    batch_export_texts, batch_texts, export_dialog_texts, export_texts, merge_texts, proof_texts,
};
use crate::menus::export::{ExportMenuAction, ExportMenuState};

/// The export on its way.
struct Running {
    id: u64,
    cancel: CancelToken,
    source: String,
    stage: ExportStage,
}

/// What the options dialog was opened for.
#[derive(Debug, Clone)]
enum ExportScope {
    /// The one photo an export takes.
    Photo(String),
    Selection(Vec<String>),
    /// All versions of the photo in edit mode.
    Versions {
        photo: String,
        of: Fingerprint,
    },
}

/// An options dialog to be shown: what it is opened with, and what it was asked about.
#[derive(Debug, Clone)]
pub struct ExportDialogAsk {
    pub request: ExportDialogRequest,
    scope: ExportScope,
    epoch: i64,
    folder: i64,
}

/// Stores the preset changes of one dialog, each one whatever became of those before it. Returns why the first one was
/// not made, and those that were.
fn store_presets(
    store: &ExportStore,
    changes: Vec<ExportPresetChange>,
) -> (Option<PresetProblem>, Vec<ExportPresetChange>) {
    let mut first = None;
    let mut made = Vec::new();
    for change in changes {
        let problem = match &change {
            ExportPresetChange::Save {
                name,
                options,
                replacing,
            } => match store.save_preset(name, options.clone(), replacing.as_ref()) {
                Ok(ExportSaveOutcome::Saved | ExportSaveOutcome::Unchanged) => None,
                Ok(ExportSaveOutcome::NameTaken(taken)) => Some(PresetProblem::NameTaken(taken.name)),
                Ok(ExportSaveOutcome::InvalidName | ExportSaveOutcome::Full) => Some(PresetProblem::Refused),
                Err(error) => Some(PresetProblem::Failed(error)),
            },
            ExportPresetChange::Delete { name } => store.delete_preset(name).err().map(PresetProblem::Failed),
        };
        match problem {
            None => made.push(change),
            Some(problem) => {
                first.get_or_insert(problem);
            }
        }
    }
    (first, made)
}

/// Does to the list what the changes do to the file.
fn apply_preset_changes(presets: &mut Vec<ExportPreset>, changes: &[ExportPresetChange]) {
    for change in changes {
        match change {
            ExportPresetChange::Save { name, options, .. } => {
                let preset = ExportPreset {
                    name: name.clone(),
                    options: options.clone(),
                };
                match presets.iter_mut().find(|old| eq_ignore_case(&old.name, name)) {
                    Some(old) => *old = preset,
                    None => presets.push(preset),
                }
            }
            ExportPresetChange::Delete { name } => presets.retain(|old| !eq_ignore_case(&old.name, name)),
        }
    }
}

/// `export.json` of one window: what was read from it and what still has to be written.
#[derive(Default)]
struct Remembered {
    store: Option<Arc<ExportStore>>,
    /// The one read was started.
    asked: bool,
    /// It answered.
    loaded: bool,
    /// It failed: what the file holds is still not known.
    unread: bool,
    /// It failed in a way that may not happen again.
    read_again: bool,
    presets: Vec<ExportPreset>,
    /// The watermark that was set up last, also while it is switched off.
    mark: Option<Arc<Watermark>>,
    /// Preset changes not handed to a write yet, in their order.
    preset_changes: Vec<ExportPresetChange>,
    /// A write of presets is on its way.
    storing_presets: bool,
    /// Chosen before the read answered: applied over what it brings.
    early: ExportChanges,
    /// The model that enlarges an export is installed, as last looked.
    can_enlarge: bool,
    /// Not handed to a write yet.
    unwritten: ExportChanges,
    /// The write on its way.
    writing: Option<ExportChanges>,
    failure_shown: bool,
    /// Close waiters that wait for the write.
    waiters: RefCell<Vec<UiAction>>,
}

/// What the log takes of a store error: the text of an I/O error may name a path.
fn without_paths(error: &StoreError) -> String {
    match error {
        StoreError::Io(error) => format!("{:?}", error.kind()),
        other => other.to_string(),
    }
}

/// The exporter of one window and what it is doing.
/// Starts Explorer with these arguments, passed raw.
pub type ExplorerOpener = Box<dyn FnMut(&str) -> io::Result<()>>;

#[derive(Default)]
pub(super) struct ExportState {
    explorer: Option<ExplorerOpener>,
    /// The file written by the last export of this window.
    last_export: Option<PathBuf>,
    exporter: Option<Arc<dyn JpegExporter>>,
    running: Option<Running>,
    /// The job of `running`, not started yet: it waits for the metadata writes of its photo.
    held: RefCell<Option<BackgroundJob>>,
    next_id: u64,
    options: ExportOptions,
    remembered: Remembered,
    /// The export of the selected photos (`batch_export`), from the key to its report.
    pub(super) batch: Option<BatchExport>,
    /// The numbers of the photos the last export of a selection left, for their retry.
    pub(super) retry: Option<RetryNumbers>,
    /// Close waiters that wait for the export to end.
    waiters: RefCell<Vec<UiAction>>,
}

impl MainViewModel {
    /// Connect the exporter. Without one there is no export command.
    pub fn set_exporter(&mut self, exporter: Arc<dyn JpegExporter>) {
        self.export.exporter = Some(exporter);
    }

    /// Connects Explorer for "Show in Explorer" and "Open export folder". Without one there are no such entries.
    pub fn set_explorer_opener(&mut self, opener: ExplorerOpener) {
        self.export.explorer = Some(opener);
    }

    /// Rust-only: `/select` for the photo on screen.
    fn show_photo_in_explorer(&mut self) -> ChangeSet {
        let Some(path) = self.current_file_path() else {
            return ChangeSet::default();
        };
        // A quote would end the argument early.
        if path.contains('"') || !self.file_system.file_exists(Path::new(&path)) {
            let text = export_texts::explorer_failed(&self.language_code());
            return self.set_failure_status(&text);
        }
        self.start_explorer(&format!("/select,\"{path}\""))
    }

    fn open_export_folder(&mut self) -> ChangeSet {
        let folder = self
            .export
            .last_export
            .as_deref()
            .and_then(Path::parent)
            .map(|folder| folder.to_string_lossy().into_owned());
        let Some(folder) = folder.filter(|folder| !folder.contains('"')) else {
            return ChangeSet::default();
        };
        if !self.file_system.directory_exists(Path::new(&folder)) {
            let text = export_texts::explorer_failed(&self.language_code());
            return self.set_failure_status(&text);
        }
        self.start_explorer(&format!("\"{folder}\""))
    }

    fn start_explorer(&mut self, arguments: &str) -> ChangeSet {
        let Some(opener) = self.export.explorer.as_mut() else {
            return ChangeSet::default();
        };
        if let Err(error) = opener(arguments) {
            self.log.error("Explorer could not be started", Some(&error));
            let text = export_texts::explorer_failed(&self.language_code());
            return self.set_failure_status(&text);
        }
        ChangeSet::default()
    }

    /// Connects `export.json`. Once, before the first photo; nothing is read until one is on screen.
    pub fn set_export_store(&mut self, store: Arc<ExportStore>) {
        self.export.remembered.store = Some(store);
    }

    /// Presets were added to `export.json` elsewhere in the app: reads them again. A write that runs reads them
    /// itself, and a file not asked for yet is read later.
    pub(super) fn reload_export_presets(&mut self) {
        let remembered = &mut self.export.remembered;
        if !remembered.asked || remembered.storing_presets {
            return;
        }
        let Some(store) = remembered.store.clone() else {
            return;
        };
        remembered.storing_presets = true;
        let inbox = self.inbox.clone();
        self.runner.run(
            EXPORT_SETTINGS_THREAD,
            Box::new(move || {
                let read = catch_job(|| store.load(), |text| Err(StoreError::Io(io::Error::other(text))));
                inbox.send(MainEvent::ExportSettings(ExportSettingsEvent::PresetsStored {
                    problem: None,
                    made: Vec::new(),
                    read,
                }));
            }),
        );
    }

    /// Starts the one read of `export.json`, once a photo is on screen.
    pub(super) fn read_export_settings(&mut self) {
        if self.export.remembered.asked || self.is_closed || self.presenter.current_image().is_none() {
            return;
        }
        let Some(store) = self.export.remembered.store.clone() else {
            return;
        };
        self.export.remembered.asked = true;
        let exporter = self.export.exporter.clone();
        let inbox = self.inbox.clone();
        self.runner.run(
            EXPORT_SETTINGS_THREAD,
            Box::new(move || {
                // Before the settings: the dialog opens once they are read.
                if exporter.is_some_and(|exporter| exporter.can_enlarge()) {
                    inbox.send(MainEvent::ExportSettings(ExportSettingsEvent::CanEnlarge(true)));
                }
                let result = catch_job(|| store.load(), |text| Err(StoreError::Io(io::Error::other(text))));
                inbox.send(MainEvent::ExportSettings(ExportSettingsEvent::Loaded(result)));
            }),
        );
    }

    /// The models were listed: whether one of them enlarges an export.
    pub(super) fn note_upscale_model(&mut self, installed: bool) {
        self.export.remembered.can_enlarge = installed;
    }

    /// The options for a job that starts now. The Classic layout never enlarges; the stored choice stays.
    pub(super) fn chosen_options(&self) -> ChosenOptions {
        let classic = !self.workspace_layout_on();
        let remembered = &self.export.remembered;
        match &remembered.store {
            Some(store) if !remembered.loaded || remembered.unread => {
                let mut changes = remembered.early.clone();
                if classic {
                    changes.upscale = Some(None);
                }
                ChosenOptions::Stored {
                    store: Arc::clone(store),
                    changes,
                }
            }
            _ => {
                let mut options = self.export.options.clone();
                if classic {
                    options.upscale = None;
                }
                ChosenOptions::Known(options)
            }
        }
    }

    fn change_export_options(&mut self, changes: ExportChanges) {
        let before = self.export.options.watermark.clone();
        self.export.options = changes.over(std::mem::take(&mut self.export.options));
        let remembered = &mut self.export.remembered;
        if let Some(mark) = self.export.options.watermark.clone().or(before) {
            remembered.mark = Some(mark);
        }
        if remembered.store.is_none() {
            return;
        }
        if !remembered.loaded || remembered.unread {
            remembered.early = std::mem::take(&mut remembered.early).then(changes.clone());
        }
        remembered.unwritten = std::mem::take(&mut remembered.unwritten).then(changes);
        self.write_export_settings();
    }

    /// One write at a time: what is chosen while it runs goes into the next one.
    fn write_export_settings(&mut self) {
        let remembered = &mut self.export.remembered;
        if remembered.writing.is_some() || remembered.unwritten.is_empty() {
            return;
        }
        let Some(store) = remembered.store.clone() else {
            return;
        };
        let changes = std::mem::take(&mut remembered.unwritten);
        remembered.writing = Some(changes.clone());
        let inbox = self.inbox.clone();
        self.runner.run(
            EXPORT_SETTINGS_THREAD,
            Box::new(move || {
                let result = catch_job(
                    || store.remember(changes),
                    |text| Err(StoreError::Io(io::Error::other(text))),
                );
                inbox.send(MainEvent::ExportSettings(ExportSettingsEvent::Written(result)));
            }),
        );
    }

    /// Queues the writes of the preset changes of a dialog: the list shows a change once it is stored. Without a store
    /// it is all there is.
    fn change_export_presets(&mut self, changes: Vec<ExportPresetChange>) {
        let remembered = &mut self.export.remembered;
        if remembered.store.is_some() {
            remembered.preset_changes.extend(changes);
            self.write_export_presets();
        } else {
            apply_preset_changes(&mut remembered.presets, &changes);
        }
    }

    /// One job at a time, so that the changes of two dialogs keep their order.
    fn write_export_presets(&mut self) {
        let remembered = &mut self.export.remembered;
        if remembered.storing_presets || remembered.preset_changes.is_empty() {
            return;
        }
        let Some(store) = remembered.store.clone() else {
            return;
        };
        let changes = std::mem::take(&mut remembered.preset_changes);
        remembered.storing_presets = true;
        let inbox = self.inbox.clone();
        self.runner.run(
            EXPORT_SETTINGS_THREAD,
            Box::new(move || {
                let (problem, made) = catch_job(
                    || store_presets(&store, changes),
                    |text| {
                        let failed = PresetProblem::Failed(StoreError::Io(io::Error::other(text)));
                        (Some(failed), Vec::new())
                    },
                );
                let read = catch_job(|| store.load(), |text| Err(StoreError::Io(io::Error::other(text))));
                inbox.send(MainEvent::ExportSettings(ExportSettingsEvent::PresetsStored {
                    problem,
                    made,
                    read,
                }));
            }),
        );
    }

    /// Once nothing of `export.json` is being written, the close waiters are asked again.
    fn release_export_settings_waiters(&mut self) {
        if self.export_settings_writing() {
            return;
        }
        let waiters = std::mem::take(self.export.remembered.waiters.get_mut());
        for waiter in waiters {
            self.when_file_action_idle(waiter);
        }
    }

    pub(super) fn handle_export_settings_event(&mut self, event: ExportSettingsEvent) -> ChangeSet {
        match event {
            ExportSettingsEvent::CanEnlarge(installed) => {
                self.note_upscale_model(installed);
                ChangeSet::default()
            }
            ExportSettingsEvent::Loaded(result) => {
                let remembered = &mut self.export.remembered;
                remembered.loaded = true;
                match result {
                    Ok(read) => {
                        remembered.unread = false;
                        remembered.read_again = false;
                        remembered.presets = read.presets;
                        self.export.options = remembered.early.over(read.last);
                        let mark = self.export.options.watermark.clone().or(read.mark);
                        remembered.mark = mark.or(remembered.mark.take());
                        ChangeSet::default()
                    }
                    Err(error) => {
                        remembered.unread = true;
                        remembered.read_again = may_read_later(&error);
                        let text = format!("Export settings could not be read: {}", without_paths(&error));
                        self.log.error(&text, None);
                        let told = if may_read_later(&error) {
                            export_texts::settings_read_again
                        } else {
                            export_texts::settings_not_read
                        };
                        let text = self.with_ctx(|ctx| told(ctx.texts.code()));
                        self.set_failure_status(&text)
                    }
                }
            }
            ExportSettingsEvent::Written(result) => {
                let sent = self.export.remembered.writing.take().unwrap_or_default();
                let mut changes = ChangeSet::default();
                match result {
                    Ok(()) => self.write_export_settings(),
                    Err(error) => {
                        let text = format!("Export settings could not be saved: {}", without_paths(&error));
                        self.log.error(&text, None);
                        // Kept for the next write; only a newer choice starts one.
                        let remembered = &mut self.export.remembered;
                        let newer = !remembered.unwritten.is_empty();
                        remembered.unwritten = sent.then(std::mem::take(&mut remembered.unwritten));
                        if !std::mem::replace(&mut remembered.failure_shown, true) {
                            let text = self.with_ctx(|ctx| export_texts::settings_not_saved(ctx.texts.code()));
                            changes = self.set_failure_status(&text);
                        }
                        if newer {
                            self.write_export_settings();
                        }
                    }
                }
                self.release_export_settings_waiters();
                changes
            }
            ExportSettingsEvent::PresetsStored { problem, made, read } => {
                let remembered = &mut self.export.remembered;
                remembered.storing_presets = false;
                match read {
                    Ok(read) => remembered.presets = read.presets,
                    Err(_) => apply_preset_changes(&mut remembered.presets, &made),
                }
                self.write_export_presets();
                let changes = match problem {
                    None => ChangeSet::default(),
                    Some(problem) => self.show_preset_problem(&problem),
                };
                self.release_export_settings_waiters();
                changes
            }
        }
    }

    fn show_preset_problem(&mut self, problem: &PresetProblem) -> ChangeSet {
        let logged = match problem {
            PresetProblem::NameTaken(_) => "the name is taken".to_owned(),
            PresetProblem::Refused => "refused".to_owned(),
            PresetProblem::Failed(error) => without_paths(error),
        };
        self.log
            .error(&format!("An export preset was not stored: {logged}"), None);
        let text = self.with_ctx(|ctx| match problem {
            PresetProblem::NameTaken(name) => export_texts::preset_name_taken(ctx.texts.code(), name),
            PresetProblem::Refused | PresetProblem::Failed(_) => export_texts::presets_not_saved(ctx.texts.code()),
        });
        self.set_failure_status(&text)
    }

    /// A window close waits for this.
    pub(super) fn export_settings_writing(&self) -> bool {
        self.export.remembered.writing.is_some() || self.export.remembered.storing_presets
    }

    pub(super) fn keep_export_settings_waiter(&self, waiter: UiAction) {
        self.export.remembered.waiters.borrow_mut().push(waiter);
    }

    /// No read and no write of `export.json` is on its way.
    pub(super) fn export_settings_idle(&self) -> bool {
        let remembered = &self.export.remembered;
        remembered.writing.is_none() && !remembered.storing_presets && (!remembered.asked || remembered.loaded)
    }

    /// Makes the preset of this name the current options; nothing is exported. Nothing happens for a name not read.
    pub fn apply_export_preset(&mut self, name: &str) -> ChangeSet {
        if self.basic_mode() {
            return ChangeSet::default();
        }
        let options = self
            .export
            .remembered
            .presets
            .iter()
            .find(|preset| eq_ignore_case(&preset.name, name))
            .map(|preset| preset.options.clone());
        if let Some(options) = options {
            self.change_export_options(ExportChanges::all(options));
        }
        ChangeSet::default()
    }

    /// True from the key that starts an export until its end was applied.
    pub fn is_exporting(&self) -> bool {
        self.export.running.is_some() || self.export.batch.is_some()
    }

    /// The exporter and the chosen options; `None` without an exporter.
    pub(super) fn exporter(&self) -> Option<(Arc<dyn JpegExporter>, ExportOptions)> {
        let exporter = self.export.exporter.clone()?;
        Some((exporter, self.export.options.clone()))
    }

    /// A new id for an export job or for the planning of a batch.
    pub(super) fn next_export_id(&mut self) -> u64 {
        self.export.next_id = self.export.next_id.wrapping_add(1);
        self.export.next_id
    }

    /// Exports the current photo (in Compare: the selected one) with its saved edit.
    pub fn export_current(&mut self) -> ChangeSet {
        if self.basic_mode() {
            return ChangeSet::default();
        }
        let Some(exporter) = self.export.exporter.clone() else {
            return ChangeSet::default();
        };
        if self.is_closed {
            return ChangeSet::default();
        }
        if let Some(refused) = self.route_photo_command(PhotoCommand::Export) {
            return refused;
        }
        if self.export_source().is_some_and(|source| is_video_path(&source)) {
            return self.refuse_video();
        }
        if self.is_exporting() {
            let text = self.export_sentence(ExportText::Busy);
            return self.set_status_text(&text);
        }
        if self.is_merging() {
            return self.show_export_waits();
        }
        if self.is_ai_running() {
            return self.show_ai_waits();
        }
        // A job of a feature.
        if self.other_heavy_job() {
            return self.show_operation_busy();
        }
        // Keys wait to move on: the photo on screen is not certainly the one meant.
        if !self.deferred.is_empty() {
            return self.show_action_not_run();
        }
        let Some(source) = self.export_source() else {
            return ChangeSet::default();
        };
        let options = self.chosen_options();
        self.stacks_action_done(self.stacks_left(std::slice::from_ref(&source)));
        let number = self.retry_number();
        self.start_export_job(exporter, source, number, options, CancelToken::new(), None);
        self.show_export_progress()
    }

    /// Starts the one export job of `source`. `planned`: the file as the question of a batch saw it; another one, or
    /// none, is not exported.
    pub(super) fn start_export_job(
        &mut self,
        exporter: Arc<dyn JpegExporter>,
        source: String,
        number: usize,
        options: ChosenOptions,
        cancel: CancelToken,
        planned: Option<(Arc<dyn FileSystem>, FileStat)>,
    ) {
        // The export decodes the sensor data itself.
        self.presenter.release_raw_sensor();
        self.end_ai_worker();
        let id = self.next_export_id();
        self.export.running = Some(Running {
            id,
            cancel: cancel.clone(),
            source: source.clone(),
            stage: ExportStage::Reading,
        });
        let unsaved = self.held_look(&source);
        let edits = self.edit.source.clone();
        let inbox = self.inbox.clone();
        self.run_export_job(Box::new(move || {
            let progress = inbox.clone();
            let result = catch_job(
                || {
                    if let Some((file_system, seen)) = planned {
                        match file_system.get_file_stat(Path::new(&source)) {
                            None => return Err(ExportFailure::PhotoMissing),
                            Some(now) if now != seen => return Err(ExportFailure::Changed),
                            Some(_) => {}
                        }
                    }
                    let options = options.resolve().map_err(|_| ExportFailure::SettingsUnreadable)?;
                    run_export(
                        exporter.as_ref(),
                        edits.as_deref(),
                        unsaved,
                        source,
                        options,
                        number,
                        &cancel,
                        &|stage| progress.send(MainEvent::Export(ExportEvent::Stage { id, stage })),
                    )
                },
                |text| Err(ExportFailure::Process(text)),
            );
            inbox.send(MainEvent::Export(ExportEvent::Done { id, result }));
        }));
    }

    /// True while a write of the files of the running export's photo is not reported back.
    fn export_must_wait(&self) -> bool {
        self.export.running.as_ref().is_some_and(|running| {
            !running.cancel.is_canceled()
                && self
                    .metadata
                    .as_ref()
                    .is_some_and(|metadata| metadata.has_writes_for(&running.source))
        })
    }

    /// Starts the job of the running export, or keeps it while its photo is being written.
    fn run_export_job(&mut self, job: BackgroundJob) {
        if self.export_must_wait() {
            *self.export.held.get_mut() = Some(job);
        } else {
            self.runner.run(EXPORT_THREAD, job);
        }
    }

    /// Starts a kept export job once nothing is left to write for its photo.
    pub(super) fn start_held_export(&self) {
        if !self.export_must_wait() {
            let job = self.export.held.borrow_mut().take();
            if let Some(job) = job {
                self.runner.run(EXPORT_THREAD, job);
            }
        }
    }

    /// What is on screen: a recipe not stored yet, else the look this window read or set, wins over the saved one.
    pub(super) fn held_look(&self, photo: &str) -> Option<EditLook> {
        self.unsaved_edit(photo)
            .map(|recipe| EditLook::of(&recipe))
            .or_else(|| self.presenter.window_look(photo))
    }

    /// Whether the export buttons of the versions panel take a click; `None` without an exporter. False while
    /// [`Self::export_version`] would refuse.
    pub fn version_export_ready(&self) -> Option<bool> {
        self.export.exporter.as_ref()?;
        let refused = self.is_closed
            || self.multi_view_visible()
            || self.other_heavy_job()
            || !self.deferred.is_empty()
            || self.file_action_gate.is_held()
            || self.batch_edit_running()
            || self.versions_writing();
        Some(!refused)
    }

    /// Exports the stored version `id` of `photo`, the photo in edit mode, as `<stem> v2.jpg`. `photo` and
    /// `folder_epoch` are those of the [`VersionsView`](super::VersionsView) the command was built from.
    pub fn export_version(&mut self, photo: &str, folder_epoch: i64, id: u64) -> ChangeSet {
        self.start_version_export(photo, folder_epoch, Some(id))
    }

    /// As [`Self::export_version`], for the current edit of the photo and each of its versions.
    pub fn export_all_versions(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        self.start_version_export(photo, folder_epoch, None)
    }

    fn start_version_export(&mut self, photo: &str, folder_epoch: i64, only: Option<u64>) -> ChangeSet {
        let (Some(exporter), Some(store)) = (self.export.exporter.clone(), self.version_store()) else {
            return ChangeSet::default();
        };
        if self.is_closed || folder_epoch != self.folder_load_epoch || self.multi_view_visible() {
            return ChangeSet::default();
        }
        if self.is_exporting() {
            let text = self.export_sentence(ExportText::Busy);
            return self.set_status_text(&text);
        }
        if self.is_merging() {
            return self.show_merge_text(merge_texts::export_waits);
        }
        if self.is_ai_running() {
            return self.show_ai_waits();
        }
        if self.other_heavy_job() {
            return self.show_operation_busy();
        }
        if !self.deferred.is_empty() {
            return self.show_action_not_run();
        }
        // A file that moves takes its versions along, and a change of them may not be in the store yet.
        if self.file_action_gate.is_held() || self.batch_edit_running() || self.versions_writing() {
            return self.show_operation_busy();
        }
        let Some((source, picture, _)) = self
            .version_subject()
            .filter(|(shown, ..)| eq_ignore_case(shown, photo))
        else {
            return ChangeSet::default();
        };
        // A version never takes what the window shows.
        let unsaved = if only.is_none() { self.held_look(&source) } else { None };
        let job = VersionExportJob {
            source: source.clone(),
            picture,
            only,
            unsaved,
            options: self.export.options.clone(),
        };
        let options = self.chosen_options();
        // The export decodes the sensor data itself.
        self.presenter.release_raw_sensor();
        self.end_ai_worker();
        let id = self.next_export_id();
        let cancel = CancelToken::new();
        self.export.running = Some(Running {
            id,
            cancel: cancel.clone(),
            source,
            stage: ExportStage::Reading,
        });
        let edits = self.edit.source.clone();
        let inbox = self.inbox.clone();
        self.run_export_job(Box::new(move || {
            let progress = inbox.clone();
            let results = catch_job(
                || {
                    let Ok(options) = options.resolve() else {
                        return vec![VersionExport {
                            version: None,
                            result: Err(ExportFailure::SettingsUnreadable),
                        }];
                    };
                    let job = VersionExportJob { options, ..job };
                    run_version_export(exporter.as_ref(), &store, edits.as_deref(), job, &cancel, &|stage| {
                        progress.send(MainEvent::Export(ExportEvent::Stage { id, stage }))
                    })
                },
                |text| {
                    vec![VersionExport {
                        version: None,
                        result: Err(ExportFailure::Process(text)),
                    }]
                },
            );
            inbox.send(MainEvent::Export(ExportEvent::VersionsDone { id, results }));
        }));
        self.show_export_progress()
    }

    /// Rust-only (W9): the photo an export takes now. What is on screen: the selected cell, else the shown member of a
    /// capture pair (the RAW after a toggle), else the current photo.
    pub fn export_source(&self) -> Option<String> {
        self.presenter
            .multi_selected_path()
            .map(str::to_owned)
            .or_else(|| self.presented_path_of_current_entry())
            .or_else(|| self.action_source())
    }

    /// Rust-only (W9): [`Self::export_current`] for a button drawn for `photo` of that folder load: nothing is exported
    /// when another photo is on screen by now or keys wait to move on.
    pub fn export_photo(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if folder_epoch != self.folder_load_epoch || self.is_closed {
            return ChangeSet::default();
        }
        let same = self
            .export_source()
            .is_some_and(|source| eq_ignore_case(&source, photo));
        if !self.deferred.is_empty() || !same {
            return self.show_action_not_run();
        }
        self.export_current()
    }

    /// Shows the export options for what Export takes now (the photo or the selection) and does what the dialog says.
    pub fn export_with_options(&mut self) -> ChangeSet {
        let (refused, asked) = self.begin_export_options();
        match asked {
            Some(asked) => self.show_export_dialog(asked),
            None => refused,
        }
    }

    /// [`Self::export_with_options`] for a button drawn for `photo` of that folder load, as [`Self::export_photo`].
    pub fn export_photo_with_options(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        if folder_epoch != self.folder_load_epoch || self.is_closed {
            return ChangeSet::default();
        }
        let same = self
            .export_source()
            .is_some_and(|source| eq_ignore_case(&source, photo));
        if !self.deferred.is_empty() || !same {
            return self.show_action_not_run();
        }
        self.export_with_options()
    }

    /// [`Self::export_with_options`] for all versions of `photo`, as [`Self::export_all_versions`].
    pub fn export_versions_with_options(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        let (refused, asked) = self.begin_version_export_options(photo, folder_epoch);
        match asked {
            Some(asked) => self.show_export_dialog(asked),
            None => refused,
        }
    }

    fn show_export_dialog(&mut self, asked: ExportDialogAsk) -> ChangeSet {
        // Rust-only: a slideshow ends before the dialog covers it.
        let mut changes = self.slideshow_interrupt();
        let result = self.dialog_service.show_export_options(&asked.request);
        changes.merge(self.finish_export_options(asked, result));
        changes
    }

    /// The first half of [`Self::export_with_options`]: what the dialog is for, or `None` and what was told.
    pub fn begin_export_options(&mut self) -> (ChangeSet, Option<ExportDialogAsk>) {
        // No dialog over a window that is closing.
        if self.export.exporter.is_none() || self.is_closed || self.close_deferred.get() {
            return (ChangeSet::default(), None);
        }
        if self.batch_running() {
            return (self.show_operation_busy(), None);
        }
        let selected = self.selected_photos();
        let waits = !selected.is_empty() && self.selection_export_waits();
        if let Some(refused) = self.refuse_export_dialog(waits) {
            return (refused, None);
        }
        let code = self.with_ctx(|ctx| ctx.texts.code().to_owned());
        let (pictures, videos) = pictures_only(selected.clone());
        if pictures.is_empty() && videos > 0 {
            return (self.show_videos_skipped(videos), None);
        }
        let (scope, text) = if selected.is_empty() {
            let Some(source) = self.export_source() else {
                return (ChangeSet::default(), None);
            };
            if is_video_path(&source) {
                return (self.refuse_video(), None);
            }
            let text = export_dialog_texts::scope_one(&code, get_file_name(&source));
            (ExportScope::Photo(source), text)
        } else {
            let text = export_dialog_texts::scope_many(&code, pictures.len());
            (ExportScope::Selection(selected), text)
        };
        (ChangeSet::default(), Some(self.export_dialog_ask(scope, code, text)))
    }

    /// The first half of [`Self::export_versions_with_options`].
    pub fn begin_version_export_options(
        &mut self,
        photo: &str,
        folder_epoch: i64,
    ) -> (ChangeSet, Option<ExportDialogAsk>) {
        if self.export.exporter.is_none()
            || self.version_store().is_none()
            || self.is_closed
            || self.close_deferred.get()
            || folder_epoch != self.folder_load_epoch
            || self.multi_view_visible()
        {
            return (ChangeSet::default(), None);
        }
        let waits = self.batch_edit_running() || self.versions_writing();
        if let Some(refused) = self.refuse_export_dialog(waits) {
            return (refused, None);
        }
        let Some((source, of, _)) = self
            .version_subject()
            .filter(|(shown, ..)| eq_ignore_case(shown, photo))
        else {
            return (ChangeSet::default(), None);
        };
        let code = self.with_ctx(|ctx| ctx.texts.code().to_owned());
        let text = export_dialog_texts::scope_versions(&code, get_file_name(&source));
        let scope = ExportScope::Versions { photo: source, of };
        (ChangeSet::default(), Some(self.export_dialog_ask(scope, code, text)))
    }

    /// Why the dialog does not open now; `waits`: something of this scope is under way.
    fn refuse_export_dialog(&mut self, waits: bool) -> Option<ChangeSet> {
        if self.is_exporting() {
            let text = self.export_sentence(ExportText::Busy);
            return Some(self.set_status_text(&text));
        }
        if self.is_merging() {
            return Some(self.show_export_waits());
        }
        if self.is_ai_running() {
            return Some(self.show_ai_waits());
        }
        if self.other_heavy_job() {
            return Some(self.show_operation_busy());
        }
        if !self.deferred.is_empty() {
            return Some(self.show_action_not_run());
        }
        if waits || self.file_action_gate.is_held() {
            return Some(self.show_operation_busy());
        }
        // The dialog never shows defaults in place of options that are not read yet.
        let remembered = &self.export.remembered;
        if remembered.store.is_some() && !remembered.loaded {
            return Some(self.show_operation_busy());
        }
        if remembered.read_again {
            // Read once more, for the next try.
            let remembered = &mut self.export.remembered;
            remembered.asked = false;
            remembered.loaded = false;
            remembered.read_again = false;
            self.read_export_settings();
            let text = self.with_ctx(|ctx| export_texts::settings_unreadable(ctx.texts.code()));
            return Some(self.set_failure_status(&text));
        }
        None
    }

    fn export_dialog_ask(&self, scope: ExportScope, language: String, text: String) -> ExportDialogAsk {
        ExportDialogAsk {
            request: ExportDialogRequest {
                options: self.export.options.clone(),
                mark: self.export.remembered.mark.clone(),
                // Also without the model while an enlargement is chosen: it can then be switched off.
                upscale_offered: self.workspace_layout_on()
                    && (self.export.remembered.can_enlarge || self.export.options.upscale.is_some()),
                presets: self.export.remembered.presets.clone(),
                language,
                scope: text,
            },
            scope,
            epoch: self.folder_load_epoch,
            folder: self.clock.current_folder(),
        }
    }

    /// The dialog closed with `result`. It ran a nested message loop, so what it was opened for is checked again; the
    /// options and presets are kept either way.
    pub fn finish_export_options(&mut self, asked: ExportDialogAsk, result: Option<ExportDialogResult>) -> ChangeSet {
        let Some(result) = result else {
            return ChangeSet::default();
        };
        self.change_export_presets(result.preset_changes);
        // Cancel after a preset change gives the options back as they were: nothing was chosen then.
        if result.run || result.options != asked.request.options {
            self.change_export_options(ExportChanges::all(result.options));
        }
        if !result.run || self.is_closed || self.close_deferred.get() {
            return ChangeSet::default();
        }
        let here = asked.epoch == self.folder_load_epoch && asked.folder == self.clock.current_folder();
        match asked.scope {
            ExportScope::Photo(photo) => {
                let same = here
                    && self.selected_count() == 0
                    && self
                        .export_source()
                        .is_some_and(|source| eq_ignore_case(&source, &photo));
                if same {
                    return self.export_current();
                }
            }
            ExportScope::Selection(selected) => {
                if here && self.selected_photos() == selected {
                    return self.export_current();
                }
            }
            ExportScope::Versions { photo, of } => {
                let same = here
                    && self
                        .version_subject()
                        .is_some_and(|(shown, now, _)| now == of && eq_ignore_case(&shown, &photo));
                if same {
                    return self.export_all_versions(&photo, asked.epoch);
                }
            }
        }
        self.show_action_not_run()
    }

    /// Asks the running export to stop; true only when this call did it.
    pub fn cancel_export(&self) -> bool {
        // A batch and its running job share one token.
        let cancel = match (&self.export.batch, &self.export.running) {
            (Some(batch), _) => &batch.cancel,
            (None, Some(running)) => &running.cancel,
            (None, None) => return false,
        };
        if cancel.is_canceled() {
            return false;
        }
        cancel.cancel();
        // A kept job sees the cancel first and reports the end like any other.
        self.start_held_export();
        true
    }

    /// What the "Export" submenu shows now; `None` without an exporter or a photo.
    pub fn export_menu_state(&self) -> Option<ExportMenuState> {
        if self.basic_mode() {
            return None;
        }
        self.export.exporter.as_ref()?;
        if !self.has_images() {
            return None;
        }
        Some(ExportMenuState {
            language: self.with_ctx(|ctx| ctx.texts.code().to_owned()),
            options: self.export.options.clone(),
            presets: self.export.remembered.presets.clone(),
            watermark_set_up: self.export.options.watermark.is_some() || self.export.remembered.mark.is_some(),
            running: self.is_exporting(),
            explorer: self.export.explorer.is_some(),
            export_folder: self.export.last_export.is_some(),
        })
    }

    /// An entry of that submenu was chosen.
    pub fn apply_export_action(&mut self, action: ExportMenuAction) -> ChangeSet {
        if self.basic_mode() {
            return ChangeSet::default();
        }
        match action {
            ExportMenuAction::Run => return self.export_current(),
            ExportMenuAction::Options => return self.export_with_options(),
            ExportMenuAction::Watermark => {
                let chosen = match &self.export.options.watermark {
                    Some(_) => Some(None),
                    None => self.export.remembered.mark.clone().map(Some),
                };
                if let Some(watermark) = chosen {
                    self.change_export_options(ExportChanges {
                        watermark: Some(watermark),
                        ..ExportChanges::default()
                    });
                }
            }
            ExportMenuAction::Cancel => {
                self.cancel_export();
            }
            ExportMenuAction::ShowPhoto => return self.show_photo_in_explorer(),
            ExportMenuAction::OpenFolder => return self.open_export_folder(),
            ExportMenuAction::Format(format) => self.change_export_options(ExportChanges {
                format: Some(format),
                ..ExportChanges::default()
            }),
            ExportMenuAction::Quality(quality) => {
                if QUALITY_CHOICES.contains(&quality) {
                    self.change_export_options(ExportChanges {
                        quality: Some(quality),
                        ..ExportChanges::default()
                    });
                }
            }
            ExportMenuAction::LongestSide(side) => {
                if LONG_SIDE_CHOICES.contains(&side) {
                    self.change_export_options(ExportChanges {
                        longest_side: Some(side),
                        ..ExportChanges::default()
                    });
                }
            }
        }
        ChangeSet::default()
    }

    pub(super) fn handle_export_event(&mut self, event: ExportEvent) -> ChangeSet {
        match event {
            ExportEvent::Planned {
                id,
                stats,
                options,
                folder_missing,
            } => {
                let changes = self.on_batch_export_planned(id, stats, options, folder_missing);
                self.release_export_waiters();
                changes
            }
            ExportEvent::Stage { id, stage } => {
                match self.export.running.as_mut() {
                    Some(running) if running.id == id => running.stage = stage,
                    _ => return ChangeSet::default(),
                }
                self.show_export_progress()
            }
            ExportEvent::Done { id, result } => {
                let line = self.export_progress_text();
                let Some(running) = self.export.running.take_if(|running| running.id == id) else {
                    return ChangeSet::default();
                };
                if let Ok(exported) = &result {
                    self.export.last_export = Some(exported.path.clone());
                }
                let changes = if self.export.batch.is_some() {
                    self.on_batch_export_done(&running.source, result, line.as_deref())
                } else {
                    self.finish_export(&running.source, result)
                };
                self.release_export_waiters();
                changes
            }
            ExportEvent::VersionsDone { id, results } => {
                let Some(running) = self.export.running.take_if(|running| running.id == id) else {
                    return ChangeSet::default();
                };
                let changes = self.finish_version_export(&running.source, results);
                self.release_export_waiters();
                changes
            }
        }
    }

    /// One file is reported like any export; more get one summary, and a dialog that names what failed.
    fn finish_version_export(&mut self, source: &str, mut results: Vec<VersionExport>) -> ChangeSet {
        if let Some(exported) = results.iter().rev().find_map(|one| one.result.as_ref().ok()) {
            self.export.last_export = Some(exported.path.clone());
        }
        if results.len() <= 1 {
            return match results.pop() {
                Some(only) => self.finish_export(source, only.result),
                None => ChangeSet::default(),
            };
        }
        let file = get_file_name(source);
        let (mut done, mut not_run) = (0_usize, 0_usize);
        let mut failed = Vec::new();
        let mut previews = Vec::new();
        let mut dng = None;
        for VersionExport { version, result } in results {
            match result {
                Ok(exported) => {
                    done += 1;
                    gather_dng_notes(&mut dng, &exported);
                    if exported.preview_only {
                        let name = exported.path.file_name().unwrap_or_default();
                        previews.push(name.to_string_lossy().into_owned());
                    }
                }
                Err(ExportFailure::Canceled) => not_run += 1,
                Err(failure) => {
                    self.log.error(
                        &format!("Export failed path={source} version={version:?}: {failure:?}"),
                        None,
                    );
                    let label = match version {
                        None => file.to_owned(),
                        Some((id, name)) if name.is_empty() => format!("{file} v{id}"),
                        Some((_, name)) => name,
                    };
                    let reason = self.with_ctx(|ctx| failure_reason(ctx.texts.code(), &failure));
                    failed.push(format!("{label}: {reason}"));
                }
            }
        }
        let summary = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            let mut text = batch_export_texts::summary(code, done, failed.len(), not_run);
            if !previews.is_empty() {
                text.push(' ');
                text.push_str(&batch_export_texts::preview_count(code, previews.len()));
            }
            push_dng_notes(&mut text, code, dng.as_ref());
            text
        });
        let result = if failed.is_empty() {
            self.set_status_text(&summary)
        } else {
            self.set_failure_status(&summary)
        };
        // A window that is closing shows no dialog.
        if self.is_closed || self.close_deferred.get() || (failed.is_empty() && previews.is_empty()) {
            return result;
        }
        let title = self.with_ctx(|ctx| batch_export_texts::title(ctx.texts.code()));
        let message = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            let mut text = summary.clone();
            if !failed.is_empty() {
                text.push_str("\n\n");
                text.push_str(&batch_texts::listed(code, &failed));
            }
            if !previews.is_empty() {
                text.push_str("\n\n");
                text.push_str(&batch_export_texts::preview_heading(code));
                text.push('\n');
                text.push_str(&batch_texts::listed(code, &previews));
            }
            text
        });
        if failed.is_empty() {
            self.dialog_service.show_message(&title, &message);
        } else {
            self.dialog_service.show_error(&title, &message);
        }
        result
    }

    /// Once no export is left: the close waiters are asked again, a write may have started while it ran.
    fn release_export_waiters(&mut self) {
        if self.is_exporting() {
            return;
        }
        let waiters = std::mem::take(self.export.waiters.get_mut());
        for waiter in waiters {
            self.when_file_action_idle(waiter);
        }
    }

    /// The status line of the running export.
    pub(super) fn export_progress_text(&self) -> Option<String> {
        let line = self.export.running.as_ref().map(|running| {
            let file = get_file_name(&running.source);
            self.export_sentence(match running.stage {
                ExportStage::Reading => ExportText::Reading { file },
                ExportStage::Processing => ExportText::Processing { file },
                ExportStage::Writing => ExportText::Writing { file },
                ExportStage::Enlarging { upscale, percent } => {
                    return self.with_ctx(|ctx| export_texts::enlarging(ctx.texts.code(), file, upscale, percent));
                }
            })
        });
        self.batch_export_progress(line)
    }

    /// Asks `when_file_action_idle` again for `waiter` once the running export has ended.
    pub(super) fn keep_export_waiter(&self, waiter: UiAction) {
        self.export.waiters.borrow_mut().push(waiter);
    }

    pub(super) fn export_sentence(&self, text: ExportText<'_>) -> String {
        self.with_ctx(|ctx| text_for(ctx.texts.code(), FeatureText::Export(text)))
    }

    pub(super) fn show_export_progress(&mut self) -> ChangeSet {
        match self.export_progress_text() {
            Some(text) => self.set_status_text(&text),
            None => ChangeSet::default(),
        }
    }

    fn finish_export(&mut self, source: &str, result: Result<Exported, ExportFailure>) -> ChangeSet {
        let failure = match result {
            Ok(exported) => {
                let name = exported
                    .path
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let size =
                    self.with_ctx(|ctx| crate::viewmodels::format::status::format_file_size(exported.bytes, ctx));
                let mut text = self.export_sentence(ExportText::Done {
                    name: &name,
                    width: exported.width,
                    height: exported.height,
                    size: &size,
                    preview_only: exported.preview_only,
                });
                // The sentence names the Export folder; a file that went elsewhere says where.
                if let Some(folder) = exported.path.parent()
                    && !folder.as_os_str().is_empty()
                    && folder.file_name().is_none_or(|name| name != EXPORT_FOLDER)
                {
                    let folder = folder.to_string_lossy();
                    text = self.with_ctx(|ctx| export_texts::done_in(ctx.texts.code(), text, &folder));
                }
                if let Some(deep) = exported.levels16 {
                    text.push(' ');
                    text.push_str(&self.with_ctx(|ctx| export_texts::depth_done(ctx.texts.code(), deep)));
                }
                let mut dng = None;
                gather_dng_notes(&mut dng, &exported);
                self.with_ctx(|ctx| push_dng_notes(&mut text, ctx.texts.code(), dng.as_ref()));
                return self.set_status_text(&text);
            }
            Err(ExportFailure::Canceled) => {
                let text = self.export_sentence(ExportText::Canceled);
                return self.set_status_text(&text);
            }
            Err(failure) => failure,
        };
        self.log
            .error(&format!("Export failed path={source}: {failure:?}"), None);
        let text = self.with_ctx(|ctx| {
            let language = ctx.texts.code();
            let reason = failure_reason(language, &failure);
            text_for(
                language,
                FeatureText::Export(ExportText::Failed {
                    file: get_file_name(source),
                    reason: &reason,
                }),
            )
        });
        self.set_failure_status(&text)
    }
}

/// Adds what `exported` leaves out to `notes`, which stay `None` while there is nothing to say: no DNG and no HDR
/// JPEG without highlights. One job has one format, so both are never mixed.
pub(super) fn gather_dng_notes(notes: &mut Option<BTreeSet<ExportNote>>, exported: &Exported) {
    // No other format makes a `.dng`.
    if exported
        .path
        .extension()
        .is_some_and(|extension| extension == ExportFormat::Dng.extension())
        || exported.notes.contains(&ExportNote::NoHighlights)
    {
        notes.get_or_insert_default().extend(exported.notes.iter().copied());
    }
}

/// Ends a report that has a DNG among its files with what the file is and what it does not hold, or one of HDR JPEGs
/// with what a photo without highlights became.
pub(super) fn push_dng_notes(text: &mut String, code: &str, notes: Option<&BTreeSet<ExportNote>>) {
    if let Some(notes) = notes {
        text.push(' ');
        if notes.contains(&ExportNote::NoHighlights) {
            text.push_str(&export_texts::no_highlights(code));
        } else {
            let notes: Vec<ExportNote> = notes.iter().copied().collect();
            text.push_str(&export_texts::dng_done(code, &notes));
        }
    }
}

pub(super) fn failure_reason(language: &str, failure: &ExportFailure) -> String {
    let text = match failure {
        ExportFailure::Changed => return batch_export_texts::changed(language),
        ExportFailure::OtherPicture => return batch_export_texts::other_picture(language),
        ExportFailure::RemovalStale => return batch_export_texts::removal_stale(language),
        ExportFailure::VersionGone => return batch_export_texts::version_gone(language),
        ExportFailure::NeedsRaw => return export_texts::needs_raw(language),
        ExportFailure::NeedsSensorDevelop => return export_texts::needs_sensor_develop(language),
        ExportFailure::HdrRemoval => return export_texts::hdr_removal(language),
        ExportFailure::FolderUnavailable(folder) => return export_texts::folder_unavailable(language, folder),
        ExportFailure::NamePattern => return export_texts::name_pattern_unusable(language),
        ExportFailure::Watermark(detail) => return export_texts::watermark_failed(language, detail),
        ExportFailure::SettingsUnreadable => return export_texts::settings_unreadable(language),
        ExportFailure::PhotoInfo(detail) => return export_texts::photo_info_unreadable(language, detail),
        ExportFailure::LensDatabase(reason) => {
            let reason = text_for(language, FeatureText::LensDatabaseRefused(*reason));
            return export_texts::lens_database_refused(language, &reason);
        }
        ExportFailure::Upscale(failure) => {
            return match failure {
                UpscaleFailure::NotInstalled => export_texts::upscale_not_installed(language),
                UpscaleFailure::TooLarge => export_texts::upscale_too_large(language),
                UpscaleFailure::Memory => export_texts::upscale_memory(language),
                UpscaleFailure::Model(detail) => export_texts::upscale_failed(language, detail),
            };
        }
        ExportFailure::LensProfile(reason) => {
            let reason = reason.map(|reason| text_for(language, FeatureText::LensProfileRefused(reason)));
            return export_texts::lens_profile_refused(language, reason.as_deref());
        }
        ExportFailure::NoiseBase => FeatureText::RawNoiseLost,
        ExportFailure::CameraProfile(reason) => {
            return proof_texts::camera_reason(language, reason).unwrap_or_else(|| reason.clone());
        }
        ExportFailure::Canceled => FeatureText::Export(ExportText::Canceled),
        ExportFailure::EditUnreadable => FeatureText::Export(ExportText::EditUnreadable),
        ExportFailure::PhotoMissing => FeatureText::PhotoMissing,
        ExportFailure::ReducedOnly => FeatureText::Export(ExportText::ReducedOnly),
        ExportFailure::SourcePath => FeatureText::Export(ExportText::SourcePath),
        ExportFailure::NoFreeName => FeatureText::Export(ExportText::NoFreeName),
        ExportFailure::Decode(detail) => FeatureText::Export(ExportText::DecodeFailed { detail }),
        ExportFailure::Process(detail) => FeatureText::Export(ExportText::ProcessFailed { detail }),
        ExportFailure::Write(detail) => FeatureText::Export(ExportText::WriteFailed { detail }),
    };
    text_for(language, text)
}

#[cfg(test)]
mod tests {
    use pr_imaging::develop::ProfileRefusal;

    use super::{ExportFailure, FeatureText, failure_reason, text_for};
    use crate::coordinators::lens_lookup::LensRefusal;

    #[test]
    fn a_refused_lens_correction_is_said_in_the_language_of_the_window() {
        for language in ["en", "vi"] {
            let database = text_for(language, FeatureText::LensDatabaseRefused(LensRefusal::UnknownLens));
            let profile = text_for(language, FeatureText::LensProfileRefused(ProfileRefusal::Damaged));
            let cases = [
                (ExportFailure::LensDatabase(LensRefusal::UnknownLens), database.as_str()),
                (
                    ExportFailure::LensProfile(Some(ProfileRefusal::Damaged)),
                    profile.as_str(),
                ),
                (ExportFailure::LensProfile(None), ""),
            ];
            for (failure, reason) in cases {
                let sentence = failure_reason(language, &failure);

                assert!(sentence.starts_with(reason), "{sentence}");
                // The line around the reason already says that nothing was exported.
                let (repeated, layout) = match language {
                    "vi" => ("chưa được xuất", "bố cục không gian làm việc"),
                    _ => ("not exported", "workspace layout"),
                };
                assert!(!sentence.contains(repeated), "{sentence}");
                assert!(sentence.contains(layout), "{sentence}");
                for debug in ["Refused(", "Some(", "None"] {
                    assert!(!sentence.contains(debug), "{sentence}");
                }
            }
        }
        let english = failure_reason("en", &ExportFailure::LensProfile(None));
        let vietnamese = failure_reason("vi", &ExportFailure::LensProfile(None));
        assert!(english.starts_with("The file has no lens profile."), "{english}");
        assert!(vietnamese.starts_with("Tệp không có hồ sơ ống kính."), "{vietnamese}");
    }
}
