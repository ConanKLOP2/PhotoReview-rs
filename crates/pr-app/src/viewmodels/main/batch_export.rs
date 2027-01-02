//! Rust-only, no C# counterpart (ADR-D-2026-12-24, multi-select): the export of the selected photos.
//!
//! A queue over the one export job: the files are looked at on a worker, asked about once, then exported one after the
//! other. The file gate is not held, so photos can be browsed and filed meanwhile; one that changed or left is reported.
//! Esc, a window close and another folder stop it; what was exported stays.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;

use pr_core::abstractions::FileStat;
use pr_core::file_actions::batch::BatchStop;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::{eq_ignore_case, ignore_case_key};

use super::export::{failure_reason, gather_dng_notes, push_dng_notes};
use super::notify_move::SinkAction;
use super::selection::pictures_only;
use super::state::{ChangeSet, EventStatus, MainEvent, MainViewModel};
use crate::coordinators::export::{
    ChosenOptions, EXPORT_THREAD, ExportEvent, ExportFailure, ExportNote, ExportOptions, Exported, JpegExporter,
};
use crate::coordinators::presenter::state::PresentRequest;
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::feature_texts::ExportText;
use crate::localization::{batch_export_texts, batch_texts, export_texts, video_texts};

/// One selected photo.
struct Item {
    /// The listed path.
    entry: String,
    /// The file that is exported: of the current photo, the member of its capture on screen.
    source: String,
    /// `None` until the files were looked at, or not found then.
    seen: Option<FileStat>,
    /// What `{n}` stands for, set when the question is answered.
    number: usize,
}

/// The photos an export of the selection did not write, with their `{n}`: a retry keeps it. Of one folder load.
pub(super) struct RetryNumbers {
    epoch: i64,
    /// By the key of the listed path.
    numbers: HashMap<String, usize>,
}

/// An export of the selection from the key to its report.
pub(super) struct BatchExport {
    pub(super) cancel: CancelToken,
    ticket: u64,
    /// The folder load, list version and set the question is about.
    epoch: i64,
    list: i32,
    selected: Vec<String>,
    exporter: Arc<dyn JpegExporter>,
    options: ExportOptions,
    /// After the question: the photos that run.
    items: Vec<Item>,
    /// The question was answered with yes.
    confirmed: bool,
    /// Photos whose export ended; the running one is `items[ran]`.
    ran: usize,
    done: usize,
    /// (listed path, line of the report).
    failed: Vec<(String, String)>,
    /// Names of the files written from a RAW's preview.
    previews: Vec<String>,
    /// What the DNG files written leave out; `None` without one.
    dng: Option<BTreeSet<ExportNote>>,
    /// Selected videos, which are not exported.
    videos: usize,
}

impl MainViewModel {
    /// The export command with photos selected. Nothing is queued: with anything else under way it is refused.
    pub(super) fn export_selection(&mut self) -> ChangeSet {
        let Some((exporter, options)) = self.exporter() else {
            return ChangeSet::default();
        };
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
        if self.other_heavy_job() {
            return self.show_operation_busy();
        }
        if self.selection_export_waits() {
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
        let current = self.catalog.current().map(|entry| entry.path().to_owned());
        let shown = self.presented_path_of_current_entry();
        let items: Vec<Item> = pictures
            .iter()
            .map(|entry| {
                let is_current = current.as_deref().is_some_and(|path| eq_ignore_case(path, entry));
                Item {
                    entry: entry.clone(),
                    source: shown.clone().filter(|_| is_current).unwrap_or_else(|| entry.clone()),
                    seen: None,
                    number: 0,
                }
            })
            .collect();
        let sources: Vec<String> = items.iter().map(|item| item.source.clone()).collect();
        let ticket = self.next_export_id();
        self.export.batch = Some(BatchExport {
            cancel: CancelToken::new(),
            ticket,
            epoch: self.folder_load_epoch,
            list: self.catalog.structural_version(),
            selected,
            exporter,
            options,
            items,
            confirmed: false,
            ran: 0,
            done: 0,
            failed: Vec::new(),
            previews: Vec::new(),
            dng: None,
            videos,
        });
        let file_system = Arc::clone(&self.file_system);
        let chosen = self.chosen_options();
        let inbox = self.inbox.clone();
        self.runner.run(
            EXPORT_THREAD,
            Box::new(move || {
                let options = chosen.resolve().ok();
                let stats = catch_job(
                    || {
                        Ok(sources
                            .iter()
                            .map(|source| file_system.get_file_stat(Path::new(source)))
                            .collect())
                    },
                    Err,
                );
                // Asked once here: an unplugged drive would else fail every photo after the question.
                let folder_missing = options
                    .as_ref()
                    .and_then(|options| options.target.folder.as_deref())
                    .map(Path::new)
                    .is_some_and(|folder| !folder.is_absolute() || !file_system.directory_exists(folder));
                inbox.send(MainEvent::Export(ExportEvent::Planned {
                    id: ticket,
                    stats,
                    options,
                    folder_missing,
                }));
            }),
        );
        self.show_export_progress()
    }

    /// `{n}` of an export of the current photo alone: the one it had in the run that left it, else 1.
    pub(super) fn retry_number(&self) -> usize {
        let current = self.catalog.current().map(|entry| ignore_case_key(entry.path()));
        self.export
            .retry
            .as_ref()
            .filter(|retry| retry.epoch == self.folder_load_epoch)
            .zip(current)
            .and_then(|(retry, key)| retry.numbers.get(&key).copied())
            .unwrap_or(1)
    }

    /// Something is under way that an export of the selection must not overtake.
    pub(super) fn selection_export_waits(&self) -> bool {
        self.is_file_action_in_progress()
            || !self.queued_file_commands.is_empty()
            || !self.deferred.is_empty()
            || self.pending_open.is_some()
            || self.folder_coordinator.pending_order()
            || self.is_library_view_pending()
            || self.metadata_outstanding()
            || self.collections_outstanding()
            || self.edit_outstanding()
    }

    /// The status line of a batch around `line`, that of its running job; `line` itself without a batch.
    pub(super) fn batch_export_progress(&self, line: Option<String>) -> Option<String> {
        let Some(run) = self.export.batch.as_ref() else {
            return line;
        };
        Some(self.with_ctx(|ctx| match &line {
            Some(line) => batch_export_texts::progress(ctx.texts.code(), run.ran + 1, run.items.len(), line),
            None => batch_export_texts::preparing(ctx.texts.code()),
        }))
    }

    pub(super) fn on_batch_export_planned(
        &mut self,
        ticket: u64,
        stats: Result<Vec<Option<FileStat>>, String>,
        options: Option<ExportOptions>,
        folder_missing: bool,
    ) -> ChangeSet {
        let Some(run) = self
            .export
            .batch
            .as_ref()
            .filter(|run| run.ticket == ticket && !run.confirmed)
        else {
            return ChangeSet::default();
        };
        let (epoch, list, selected, cancel) = (run.epoch, run.list, run.selected.clone(), run.cancel.clone());
        if cancel.is_canceled() || self.is_closed {
            self.export.batch = None;
            let text = self.export_sentence(ExportText::Canceled);
            return self.set_status_text(&text);
        }
        let stats = match stats {
            Ok(stats) => stats,
            Err(text) => {
                self.log.error(&format!("Planning a batch export threw: {text}"), None);
                self.export.batch = None;
                return self.set_failure_status(&text);
            }
        };
        let Some(options) = options else {
            self.export.batch = None;
            let text = self.with_ctx(|ctx| failure_reason(ctx.texts.code(), &ExportFailure::SettingsUnreadable));
            return self.set_failure_status(&text);
        };
        if !self.batch_set_unchanged(epoch, list, &selected) {
            return self.refuse_changed_export();
        }
        if folder_missing {
            let folder = options.target.folder.unwrap_or_default();
            self.export.batch = None;
            let (title, text) = self.with_ctx(|ctx| {
                let code = ctx.texts.code();
                (
                    batch_export_texts::title(code),
                    failure_reason(code, &ExportFailure::FolderUnavailable(folder)),
                )
            });
            self.dialog_service.show_error(&title, &text);
            return self.set_failure_status(&text);
        }
        let Some(run) = self.export.batch.as_mut() else {
            return ChangeSet::default();
        };
        for (item, stat) in run.items.iter_mut().zip(stats) {
            item.seen = stat;
        }
        let (format, upscale) = (options.format, options.effective_upscale());
        let target = options.target.folder.clone();
        run.options = options;
        let all = run.items.len();
        run.items.retain(|item| item.seen.is_some());
        let photos = run.items.len();
        let missing = all - photos;
        let title = self.with_ctx(|ctx| batch_export_texts::title(ctx.texts.code()));
        if photos == 0 {
            let text = self.with_ctx(|ctx| batch_export_texts::nothing_to_export(ctx.texts.code(), missing));
            self.export.batch = None;
            self.dialog_service.show_error(&title, &text);
            return self.set_failure_status(&text);
        }
        let question = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            let mut question = batch_export_texts::confirm(code, photos, missing, format, target.as_deref());
            if let Some(upscale) = upscale {
                question.push_str("\n\n");
                question.push_str(&export_texts::enlarge_question(code, upscale));
            }
            question
        });
        let folder_before = self.clock.current_folder();
        if !self.dialog_service.show_confirmation(&title, &question) {
            self.export.batch = None;
            return self.set_status_text("");
        }
        // The dialog ran a nested loop.
        if cancel.is_canceled()
            || self.clock.current_folder() != folder_before
            || !self.batch_set_unchanged(epoch, list, &selected)
            || self.is_file_action_in_progress()
        {
            return self.refuse_changed_export();
        }
        // A retry: every photo is one the last run left. Else the numbering starts anew.
        let retry = self.export.retry.take().filter(|retry| retry.epoch == epoch);
        if let Some(run) = self.export.batch.as_mut() {
            run.confirmed = true;
            let kept: Option<Vec<usize>> = retry.and_then(|retry| {
                run.items
                    .iter()
                    .map(|item| retry.numbers.get(&ignore_case_key(&item.entry)).copied())
                    .collect()
            });
            for (place, item) in run.items.iter_mut().enumerate() {
                item.number = kept.as_ref().map_or(place + 1, |kept| kept[place]);
            }
        }
        self.stacks_action_done(self.stacks_left(&selected));
        // An export has no Undo, and it takes its own place in the order of Ctrl+Z.
        let stamp = self.next_ticket;
        self.next_ticket += 1;
        self.note_nothing_to_undo(stamp);
        self.submit_batch_export()
    }

    fn refuse_changed_export(&mut self) -> ChangeSet {
        self.export.batch = None;
        let text = self.with_ctx(|ctx| batch_export_texts::list_changed(ctx.texts.code()));
        self.set_failure_status(&text)
    }

    fn submit_batch_export(&mut self) -> ChangeSet {
        let Some(run) = self.export.batch.as_ref() else {
            return ChangeSet::default();
        };
        let Some(item) = run.items.get(run.ran) else {
            return self.finish_batch_export(None);
        };
        let exporter = Arc::clone(&run.exporter);
        let source = item.source.clone();
        let planned = item.seen.map(|seen| (Arc::clone(&self.file_system), seen));
        let (number, options, cancel) = (item.number, run.options.clone(), run.cancel.clone());
        self.start_export_job(exporter, source, number, ChosenOptions::Known(options), cancel, planned);
        self.show_export_progress()
    }

    /// The job of one photo ended. A failure leaves the others to run. `line`: the progress line while it ran.
    pub(super) fn on_batch_export_done(
        &mut self,
        source: &str,
        result: Result<Exported, ExportFailure>,
        line: Option<&str>,
    ) -> ChangeSet {
        let name = get_file_name(source);
        let failure = match &result {
            Ok(_) | Err(ExportFailure::Canceled) => None,
            Err(failure) => {
                self.log
                    .error(&format!("Export failed path={source}: {failure:?}"), None);
                let reason = self.with_ctx(|ctx| failure_reason(ctx.texts.code(), failure));
                Some(format!("{name}: {reason}"))
            }
        };
        let here = self.folder_load_epoch;
        let closed = self.is_closed;
        // In a folder opened since, the report is written only to an empty status: not this queue's own line.
        if self.export.batch.as_ref().is_some_and(|run| run.epoch != here)
            && line == Some(self.event_status.text.as_str())
        {
            self.event_status = EventStatus::default();
        }
        let Some(run) = self.export.batch.as_mut() else {
            return ChangeSet::default();
        };
        let mut canceled = false;
        match result {
            Ok(exported) => {
                run.done += 1;
                run.ran += 1;
                gather_dng_notes(&mut run.dng, &exported);
                if exported.preview_only {
                    run.previews.push(name.to_owned());
                }
            }
            Err(ExportFailure::Canceled) => canceled = true,
            Err(_) => {
                if let (Some(item), Some(line)) = (run.items.get(run.ran), failure) {
                    run.failed.push((item.entry.clone(), line));
                }
                run.ran += 1;
            }
        }
        let stop = if canceled || closed || run.cancel.is_canceled() {
            Some(BatchStop::Cancelled)
        } else if run.epoch != here {
            Some(BatchStop::FolderChanged)
        } else {
            None
        };
        // A stop after the last photo left nothing out.
        let more = run.ran < run.items.len();
        if more && stop.is_none() {
            self.submit_batch_export()
        } else {
            self.finish_batch_export(stop.filter(|_| more))
        }
    }

    /// Selects the failed and unrun photos again, when the set was left alone, and reports.
    fn finish_batch_export(&mut self, stop: Option<BatchStop>) -> ChangeSet {
        let Some(run) = self.export.batch.take() else {
            return ChangeSet::default();
        };
        let same_folder = !self.is_closed && run.epoch == self.folder_load_epoch;
        let not_run = run.items.len() - run.ran;
        let left: HashSet<String> = run
            .failed
            .iter()
            .map(|(entry, _)| entry)
            .chain(run.items.iter().skip(run.ran).map(|item| &item.entry))
            .map(|entry| ignore_case_key(entry))
            .collect();
        let numbers: HashMap<String, usize> = run
            .items
            .iter()
            .map(|item| (ignore_case_key(&item.entry), item.number))
            .filter(|(key, _)| left.contains(key))
            .collect();
        self.export.retry = (!numbers.is_empty()).then_some(RetryNumbers {
            epoch: run.epoch,
            numbers,
        });
        let mut result = ChangeSet::default();
        if left.len() >= 2
            && left.len() < run.selected.len()
            && self.batch_set_unchanged(run.epoch, run.list, &run.selected)
        {
            let again: Vec<String> = run
                .selected
                .iter()
                .filter(|path| left.contains(&ignore_case_key(path)))
                .cloned()
                .collect();
            if let Some(first) = again.first() {
                // Presenting a capture pair anew shows its primary member: a retry would export the other file.
                let current_stays = self
                    .catalog
                    .current()
                    .is_some_and(|entry| left.contains(&ignore_case_key(entry.path())));
                if !current_stays {
                    let index = self.catalog.index_of(first);
                    self.catalog.set_current(index);
                    let path_override = run
                        .items
                        .iter()
                        .find(|item| eq_ignore_case(&item.entry, first))
                        .filter(|item| !eq_ignore_case(&item.source, first))
                        .map(|item| item.source.clone());
                    result.merge(self.present_request(PresentRequest {
                        path_override,
                        ..PresentRequest::new(index)
                    }));
                }
                result.merge(self.select_again(&again));
            }
        }
        let summary = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            let mut text = batch_export_texts::summary(code, run.done, run.failed.len(), not_run);
            if !run.previews.is_empty() {
                text.push(' ');
                text.push_str(&batch_export_texts::preview_count(code, run.previews.len()));
            }
            push_dng_notes(&mut text, code, run.dng.as_ref());
            if run.videos > 0 {
                text.push(' ');
                text.push_str(&video_texts::videos_skipped(code, run.videos));
            }
            if let Some(stop) = stop {
                text.push(' ');
                text.push_str(&batch_texts::stop_reason(code, stop));
            }
            text
        });
        let bad = !run.failed.is_empty() || stop == Some(BatchStop::FolderChanged);
        result.merge(match (same_folder, bad) {
            (true, true) => self.set_failure_status(&summary),
            (true, false) => self.set_status_text(&summary),
            // Never over what the folder opened since shows.
            (false, true) => self.apply_sink_action(SinkAction::LateFailure(summary.clone())),
            (false, false) => self.apply_sink_action(SinkAction::LateStatus(summary.clone())),
        });
        // A window that is closing shows no dialog.
        if self.is_closed || self.close_deferred.get() || (run.failed.is_empty() && run.previews.is_empty()) {
            return result;
        }
        let title = self.with_ctx(|ctx| batch_export_texts::title(ctx.texts.code()));
        let message = self.with_ctx(|ctx| {
            let code = ctx.texts.code();
            let mut text = summary.clone();
            if !run.failed.is_empty() {
                let lines: Vec<String> = run.failed.iter().map(|(_, line)| line.clone()).collect();
                text.push_str("\n\n");
                text.push_str(&batch_texts::listed(code, &lines));
            }
            if !run.previews.is_empty() {
                text.push_str("\n\n");
                text.push_str(&batch_export_texts::preview_heading(code));
                text.push('\n');
                text.push_str(&batch_texts::listed(code, &run.previews));
            }
            text
        });
        if run.failed.is_empty() {
            self.dialog_service.show_message(&title, &message);
        } else {
            self.dialog_service.show_error(&title, &message);
        }
        result
    }
}
