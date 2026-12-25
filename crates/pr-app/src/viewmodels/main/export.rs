//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E6): the JPEG export of the view model.
//!
//! - One export at a time, on its own worker. Only its `Done` event ends it, so a cancel leaves the state running until
//!   the worker has removed its temp file.
//! - A window close cancels the export and waits for `Done`. File commands do not wait for an export.
//! - The export of a selection is a queue over that one job (`batch_export`).

use std::cell::RefCell;
use std::path::Path;
use std::sync::Arc;

use pr_core::abstractions::{FileStat, FileSystem, UiAction};
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::eq_ignore_case;

use super::batch_export::BatchExport;
use super::selection::PhotoCommand;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::develop::EditLook;
use crate::coordinators::export::{
    EXPORT_THREAD, ExportEvent, ExportFailure, ExportOptions, ExportStage, Exported, JpegExporter, LONG_SIDE_CHOICES,
    QUALITY_CHOICES, run_export,
};
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::feature_texts::{ExportText, FeatureText, text_for};
use crate::localization::{batch_export_texts, merge_texts};
use crate::menus::export::{ExportMenuAction, ExportMenuState};

/// The export on its way.
struct Running {
    id: u64,
    cancel: CancelToken,
    source: String,
    stage: ExportStage,
}

/// The exporter of one window and what it is doing.
#[derive(Default)]
pub(super) struct ExportState {
    exporter: Option<Arc<dyn JpegExporter>>,
    running: Option<Running>,
    next_id: u64,
    options: ExportOptions,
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

    /// True from the key that starts an export until its end was applied.
    pub fn is_exporting(&self) -> bool {
        self.export.running.is_some() || self.export.batch.is_some()
    }

    /// The exporter and the chosen options; `None` without an exporter.
    pub(super) fn exporter(&self) -> Option<(Arc<dyn JpegExporter>, ExportOptions)> {
        let exporter = self.export.exporter.clone()?;
        Some((exporter, self.export.options))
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
            return self.show_merge_text(merge_texts::export_waits);
        }
        // Keys wait to move on: the photo on screen is not certainly the one meant.
        if !self.deferred.is_empty() {
            return self.show_action_not_run();
        }
        let Some(source) = self.export_source() else {
            return ChangeSet::default();
        };
        let options = self.export.options;
        self.start_export_job(exporter, source, options, CancelToken::new(), None);
        self.show_export_progress()
    }

    /// Starts the one export job of `source`. `planned`: the file as the question of a batch saw it; another one, or
    /// none, is not exported.
    pub(super) fn start_export_job(
        &mut self,
        exporter: Arc<dyn JpegExporter>,
        source: String,
        options: ExportOptions,
        cancel: CancelToken,
        planned: Option<(Arc<dyn FileSystem>, FileStat)>,
    ) {
        let id = self.next_export_id();
        self.export.running = Some(Running {
            id,
            cancel: cancel.clone(),
            source: source.clone(),
            stage: ExportStage::Reading,
        });
        // What is on screen: a recipe not stored yet, else the look this window read or set, wins over the saved one.
        let unsaved = self
            .unsaved_edit(&source)
            .map(|recipe| EditLook::of(&recipe))
            .or_else(|| self.presenter.window_look(&source));
        let edits = self.edit.source.clone();
        let inbox = self.inbox.clone();
        self.runner.run(
            EXPORT_THREAD,
            Box::new(move || {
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
            }),
        );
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
            options: self.export.options,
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
            ExportMenuAction::Quality(quality) => {
                if QUALITY_CHOICES.contains(&quality) {
                    self.export.options.quality = quality;
                }
            }
            ExportMenuAction::LongestSide(side) => {
                if LONG_SIDE_CHOICES.contains(&side) {
                    self.export.options.longest_side = side;
                }
            }
        }
        ChangeSet::default()
    }

    pub(super) fn handle_export_event(&mut self, event: ExportEvent) -> ChangeSet {
        match event {
            ExportEvent::Planned { id, stats } => {
                let changes = self.on_batch_export_planned(id, stats);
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
        }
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
