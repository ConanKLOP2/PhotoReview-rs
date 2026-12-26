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

use std::cell::RefCell;
use std::io;
use std::path::Path;
use std::sync::Arc;

use pr_core::abstractions::{FileStat, FileSystem, UiAction};
use pr_core::edit::export_settings::{ExportChanges, ExportPreset, ExportStore};
use pr_core::library::json_store::StoreError;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::eq_ignore_case;

use super::batch_export::BatchExport;
use super::selection::PhotoCommand;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::develop::EditLook;
use crate::coordinators::export::{
    ChosenOptions, EXPORT_SETTINGS_THREAD, EXPORT_THREAD, ExportEvent, ExportFailure, ExportOptions,
    ExportSettingsEvent, ExportStage, Exported, JpegExporter, LONG_SIDE_CHOICES, QUALITY_CHOICES, VersionExport,
    VersionExportJob, may_read_later, run_export, run_version_export,
};
use crate::coordinators::zoom_detail::{BackgroundJob, catch_job};
use crate::localization::feature_texts::{ExportText, FeatureText, text_for};
use crate::localization::{batch_export_texts, batch_texts, export_texts, merge_texts};
use crate::menus::export::{ExportMenuAction, ExportMenuState};

/// The export on its way.
struct Running {
    id: u64,
    cancel: CancelToken,
    source: String,
    stage: ExportStage,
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
    presets: Vec<ExportPreset>,
    /// Chosen before the read answered: applied over what it brings.
    early: ExportChanges,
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
#[derive(Default)]
pub(super) struct ExportState {
    exporter: Option<Arc<dyn JpegExporter>>,
    running: Option<Running>,
    /// The job of `running`, not started yet: it waits for the metadata writes of its photo.
    held: RefCell<Option<BackgroundJob>>,
    next_id: u64,
    options: ExportOptions,
    remembered: Remembered,
    /// The export of the selected photos (`batch_export`), from the key to its report.
    pub(super) batch: Option<BatchExport>,
    /// Close waiters that wait for the export to end.
    waiters: RefCell<Vec<UiAction>>,
}

impl MainViewModel {
    /// Connect the exporter. Without one there is no export command.
    pub fn set_exporter(&mut self, exporter: Arc<dyn JpegExporter>) {
        self.export.exporter = Some(exporter);
    }

    /// Connects `export.json`. Once, before the first photo; nothing is read until one is on screen.
    pub fn set_export_store(&mut self, store: Arc<ExportStore>) {
        self.export.remembered.store = Some(store);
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
        let inbox = self.inbox.clone();
        self.runner.run(
            EXPORT_SETTINGS_THREAD,
            Box::new(move || {
                let result = catch_job(|| store.load(), |text| Err(StoreError::Io(io::Error::other(text))));
                inbox.send(MainEvent::ExportSettings(ExportSettingsEvent::Loaded(result)));
            }),
        );
    }

    /// The options for a job that starts now.
    pub(super) fn chosen_options(&self) -> ChosenOptions {
        let remembered = &self.export.remembered;
        match &remembered.store {
            Some(store) if !remembered.loaded || remembered.unread => ChosenOptions::Stored {
                store: Arc::clone(store),
                changes: remembered.early.clone(),
            },
            _ => ChosenOptions::Known(self.export.options.clone()),
        }
    }

    fn change_export_options(&mut self, changes: ExportChanges) {
        self.export.options = changes.over(std::mem::take(&mut self.export.options));
        let remembered = &mut self.export.remembered;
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

    pub(super) fn handle_export_settings_event(&mut self, event: ExportSettingsEvent) -> ChangeSet {
        match event {
            ExportSettingsEvent::Loaded(result) => {
                let remembered = &mut self.export.remembered;
                remembered.loaded = true;
                match result {
                    Ok(read) => {
                        remembered.presets = read.presets;
                        self.export.options = remembered.early.over(read.last);
                        ChangeSet::default()
                    }
                    Err(error) => {
                        remembered.unread = true;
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
                if self.export.remembered.writing.is_none() {
                    let waiters = std::mem::take(self.export.remembered.waiters.get_mut());
                    for waiter in waiters {
                        self.when_file_action_idle(waiter);
                    }
                }
                changes
            }
        }
    }

    /// A window close waits for this.
    pub(super) fn export_settings_writing(&self) -> bool {
        self.export.remembered.writing.is_some()
    }

    pub(super) fn keep_export_settings_waiter(&self, waiter: UiAction) {
        self.export.remembered.waiters.borrow_mut().push(waiter);
    }

    /// No read and no write of `export.json` is on its way.
    pub(super) fn export_settings_idle(&self) -> bool {
        let remembered = &self.export.remembered;
        remembered.writing.is_none() && (!remembered.asked || remembered.loaded)
    }

    /// Makes the preset of this name the current options; nothing is exported. Nothing happens for a name not read.
    pub fn apply_export_preset(&mut self, name: &str) -> ChangeSet {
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
        let Some(exporter) = self.export.exporter.clone() else {
            return ChangeSet::default();
        };
        if self.is_closed {
            return ChangeSet::default();
        }
        if let Some(refused) = self.route_photo_command(PhotoCommand::Export) {
            return refused;
        }
        if self.is_exporting() {
            let text = self.export_sentence(ExportText::Busy);
            return self.set_status_text(&text);
        }
        if self.is_merging() {
            return self.show_export_waits();
        }
        // Keys wait to move on: the photo on screen is not certainly the one meant.
        if !self.deferred.is_empty() {
            return self.show_action_not_run();
        }
        let Some(source) = self.export_source() else {
            return ChangeSet::default();
        };
        let options = self.chosen_options();
        self.start_export_job(exporter, source, options, CancelToken::new(), None);
        self.show_export_progress()
    }

    /// Starts the one export job of `source`. `planned`: the file as the question of a batch saw it; another one, or
    /// none, is not exported.
    pub(super) fn start_export_job(
        &mut self,
        exporter: Arc<dyn JpegExporter>,
        source: String,
        options: ChosenOptions,
        cancel: CancelToken,
        planned: Option<(Arc<dyn FileSystem>, FileStat)>,
    ) {
        // The export decodes the sensor data itself.
        self.presenter.release_raw_sensor();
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
    fn held_look(&self, photo: &str) -> Option<EditLook> {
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
            || self.is_exporting()
            || self.is_merging()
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
        self.export.exporter.as_ref()?;
        if !self.has_images() {
            return None;
        }
        Some(ExportMenuState {
            language: self.with_ctx(|ctx| ctx.texts.code().to_owned()),
            options: self.export.options.clone(),
            presets: self.export.remembered.presets.clone(),
            running: self.is_exporting(),
        })
    }

    /// An entry of that submenu was chosen.
    pub fn apply_export_action(&mut self, action: ExportMenuAction) -> ChangeSet {
        match action {
            ExportMenuAction::Run => return self.export_current(),
            ExportMenuAction::Cancel => {
                self.cancel_export();
            }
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
            ExportEvent::Planned { id, stats, options } => {
                let changes = self.on_batch_export_planned(id, stats, options);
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
        for VersionExport { version, result } in results {
            match result {
                Ok(exported) => {
                    done += 1;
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
                let text = self.export_sentence(ExportText::Done {
                    name: &name,
                    width: exported.width,
                    height: exported.height,
                    size: &size,
                    preview_only: exported.preview_only,
                });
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

pub(super) fn failure_reason(language: &str, failure: &ExportFailure) -> String {
    let text = match failure {
        ExportFailure::Changed => return batch_export_texts::changed(language),
        ExportFailure::OtherPicture => return batch_export_texts::other_picture(language),
        ExportFailure::VersionGone => return batch_export_texts::version_gone(language),
        ExportFailure::Watermark(detail) => return export_texts::watermark_failed(language, detail),
        ExportFailure::SettingsUnreadable => return export_texts::settings_unreadable(language),
        ExportFailure::PhotoInfo(detail) => return export_texts::photo_info_unreadable(language, detail),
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
