//! Rust-only, no C# counterpart: import from a card or a device. Its state, events and hooks; `features` calls them.
//!
//! The command picks the source, a worker lists it, one form asks the rest, a worker names the copies, then one file is
//! copied at a time, each under its own queued turn of the file-action gate, so that what waits for the gate (queued
//! file commands, collection writes, a settings reload) runs between two copies. Undo and duplicate cleanup need the
//! gate alone: they are refused as busy until the import ends or is cancelled. Nothing is recorded for Undo.

use std::fmt;
use std::rc::Rc;
use std::sync::Arc;

use pr_core::abstractions::FormLogic;
use pr_core::file_actions::errors::path_to_journal_string;
use pr_core::output::import_plan::{ImportSettings, SourceScan};
use pr_core::sync::CancelToken;

use super::features::FeatureEvent;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::file_action_gate::{GateTurn, QueuedOutcome};
use crate::coordinators::import::{
    CopyOutcome, IMPORT_THREAD, ImportForm, ImportHost, ImportRun, ImportTally, PlanFailure, copy_job, plan_job,
    scan_job,
};
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::FeatureKey;
use crate::localization::import_texts as texts;
use crate::menus::model::{MenuItemKind, MenuItemModel};

const START: &str = "Feature.Import.Start";
const CANCEL: &str = "Feature.Import.Cancel";

enum Stage {
    /// With the settings of a caller that needs no form.
    Scanning(Option<ImportSettings>),
    Asking,
    Planning,
    Copying {
        run: Box<ImportRun>,
        settings: ImportSettings,
        /// Held while one file is copied.
        turn: Option<GateTurn>,
    },
    /// A worker writes the full report; a window close waits for it.
    Saving {
        tally: Box<ImportTally>,
        destination: String,
    },
}

struct Job {
    id: u64,
    cancel: CancelToken,
    source: String,
    stage: Stage,
}

#[derive(Default)]
pub(super) struct ImportState {
    host: Option<Arc<dyn ImportHost>>,
    job: Option<Job>,
    next_id: u64,
}

impl fmt::Debug for ImportState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportState")
            .field("running", &self.job.is_some())
            .finish_non_exhaustive()
    }
}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum ImportEvent {
    Scanned {
        id: u64,
        scan: Result<Option<(SourceScan, ImportSettings)>, String>,
    },
    Planned {
        id: u64,
        settings: ImportSettings,
        run: Result<Box<ImportRun>, PlanFailure>,
    },
    /// The turn for the next copy.
    Turn {
        id: u64,
        turn: GateTurn,
    },
    /// What waited for the gate was served, or an exclusive holder is done: ask for the turn again.
    GateFree {
        id: u64,
    },
    Copied {
        id: u64,
        outcome: CopyOutcome,
    },
    /// The path of the written report.
    Saved {
        id: u64,
        saved: Result<String, String>,
    },
}

fn event(event: ImportEvent) -> MainEvent {
    MainEvent::Feature(FeatureEvent::Import(event))
}

fn repaint() -> ChangeSet {
    ChangeSet {
        features: true,
        ..ChangeSet::default()
    }
}

/// The drive or network share of a path, to tell whether two paths are on one.
fn volume(path: &str) -> String {
    let parts = if path.starts_with(r"\\") { 4 } else { 1 };
    path.split('\\')
        .take(parts)
        .collect::<Vec<_>>()
        .join(r"\")
        .to_lowercase()
}

impl MainViewModel {
    /// Connects the import; without it there is no menu entry.
    pub fn set_import_host(&mut self, host: Arc<dyn ImportHost>) {
        self.features.import.host = Some(host);
    }

    /// Imports from `source`: the form asks for the rest, unless `settings` already say it.
    pub fn import_from(&mut self, source: String, settings: Option<ImportSettings>) -> ChangeSet {
        if self.is_closed || source.trim().is_empty() {
            return ChangeSet::default();
        }
        let Some(host) = self.features.import.host.clone() else {
            return ChangeSet::default();
        };
        if self.other_heavy_job() {
            return self.show_operation_busy();
        }
        self.features.import.next_id = self.features.import.next_id.wrapping_add(1);
        let id = self.features.import.next_id;
        let cancel = CancelToken::new();
        self.features.import.job = Some(Job {
            id,
            cancel: cancel.clone(),
            source: source.clone(),
            stage: Stage::Scanning(settings),
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            IMPORT_THREAD,
            Box::new(move || {
                let scan = catch_job(|| scan_job(host.as_ref(), &source, &cancel), Err);
                inbox.send(event(ImportEvent::Scanned { id, scan }));
            }),
        );
        let text = texts::scanning(&self.language());
        let mut result = self.import_progress(&text);
        result.merge(repaint());
        result
    }

    pub(super) fn import_idle(&self) -> bool {
        self.features.import.job.is_none()
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn import_heavy(&self) -> bool {
        self.features.import.job.is_some()
    }

    /// Cancels the heavy job because the window closes; `import_heavy` stays true until it has cleaned up.
    pub(super) fn import_stop_job(&self) {
        if let Some(job) = &self.features.import.job {
            job.cancel.cancel();
        }
    }

    pub(super) fn import_menu(&self) -> Vec<MenuItemModel> {
        let state = &self.features.import;
        if state.host.is_none() {
            return Vec::new();
        }
        let code = self.language();
        let (id, text) = if state.job.is_some() {
            (CANCEL, texts::stop(&code))
        } else {
            (START, texts::menu(&code))
        };
        vec![MenuItemModel {
            id: id.to_owned(),
            kind: MenuItemKind::Command,
            automation_name: Some(text.clone()),
            text,
            shortcut_text: None,
            is_enabled: true,
            is_checked: false,
            children: Vec::new(),
        }]
    }

    pub(super) fn import_action(&mut self, id: &str) -> ChangeSet {
        match id {
            START => self.import_pick_source(),
            CANCEL => {
                self.import_cancel();
                repaint()
            }
            _ => ChangeSet::default(),
        }
    }

    fn import_pick_source(&mut self) -> ChangeSet {
        if self.is_closed || self.features.import.host.is_none() {
            return ChangeSet::default();
        }
        if self.other_heavy_job() {
            return self.show_operation_busy();
        }
        let mut result = self.slideshow_stop_for_dialog();
        let Some(picked) = self.dialog_service.pick_folder(None) else {
            return result;
        };
        // A lossy name would list another folder.
        let Ok(source) = path_to_journal_string(&picked) else {
            self.log.error(
                "The picked folder has an unrepresentable name; nothing is imported",
                None,
            );
            return result;
        };
        result.merge(self.import_from(source, None));
        result
    }

    pub(super) fn import_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn import_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn import_event(&mut self, event: ImportEvent) -> ChangeSet {
        match event {
            ImportEvent::Scanned { id, scan } => self.import_scanned(id, scan),
            ImportEvent::Planned { id, settings, run } => self.import_planned(id, settings, run),
            ImportEvent::Turn { id, turn } => self.import_copy(id, turn),
            ImportEvent::GateFree { id } => {
                if self.import_is(id) {
                    self.import_next()
                } else {
                    ChangeSet::default()
                }
            }
            ImportEvent::Copied { id, outcome } => self.import_copied(id, outcome),
            ImportEvent::Saved { id, saved } => self.import_saved(id, saved),
        }
    }

    fn import_is(&self, id: u64) -> bool {
        self.features.import.job.as_ref().is_some_and(|job| job.id == id)
    }

    /// Shows how far the import is; a failure shown meanwhile stays.
    fn import_progress(&mut self, text: &str) -> ChangeSet {
        if self.event_status.failed && !self.event_status.text.is_empty() {
            ChangeSet::default()
        } else {
            self.set_status_text(text)
        }
    }

    /// Ends the job without a report, with `text` on the status line.
    fn import_abandon(&mut self, text: &str, failed: bool) -> ChangeSet {
        self.features.import.job = None;
        let mut result = if failed {
            self.set_failure_status(text)
        } else {
            self.set_status_beside_failure(text)
        };
        result.merge(repaint());
        result
    }

    fn import_stopped(&self) -> bool {
        self.is_closed
            || self
                .features
                .import
                .job
                .as_ref()
                .is_none_or(|job| job.cancel.is_canceled())
    }

    fn import_scanned(&mut self, id: u64, scan: Result<Option<(SourceScan, ImportSettings)>, String>) -> ChangeSet {
        let Some(job) = self.features.import.job.as_mut().filter(|job| job.id == id) else {
            return ChangeSet::default();
        };
        let preset = match std::mem::replace(&mut job.stage, Stage::Asking) {
            Stage::Scanning(preset) => preset,
            other => {
                job.stage = other;
                return ChangeSet::default();
            }
        };
        let code = self.language();
        let (scan, stored) = match scan {
            Ok(Some(found)) if !self.import_stopped() => found,
            Ok(_) => return self.import_abandon(&texts::canceled(&code), false),
            Err(error) => return self.import_abandon(&texts::scan_failed(&code, &error), true),
        };
        if scan.candidates(true).0 == 0 {
            return self.import_found_nothing(&code, &scan);
        }
        let settings = match preset {
            Some(settings) => settings,
            None => {
                let form = Rc::new(ImportForm::new(&code, &scan, stored));
                let logic: Rc<dyn FormLogic> = form.clone();
                let answer = self.dialog_service.show_form(&texts::title(&code), logic);
                // The dialog ran a nested loop.
                match answer {
                    Some(values) if !self.import_stopped() => form.settings(&values),
                    _ => return self.import_abandon(&texts::canceled(&code), false),
                }
            }
        };
        let (Some(host), Some(job)) = (self.features.import.host.clone(), self.features.import.job.as_mut()) else {
            return ChangeSet::default();
        };
        job.stage = Stage::Planning;
        let cancel = job.cancel.clone();
        let inbox = self.inbox.clone();
        self.runner.run(
            IMPORT_THREAD,
            Box::new(move || {
                let run = catch_job(
                    || plan_job(host.as_ref(), scan, &settings, &cancel).map(Box::new),
                    |text| Err(PlanFailure::Broken(text)),
                );
                inbox.send(event(ImportEvent::Planned { id, settings, run }));
            }),
        );
        self.import_progress(&texts::planning(&code))
    }

    /// Neither an unreadable folder nor one that was not searched may look like an empty card.
    fn import_found_nothing(&mut self, code: &str, scan: &SourceScan) -> ChangeSet {
        let (head, failed) = match scan.unreadable.first() {
            Some((path, error)) => (texts::scan_failed(code, &format!("{path}: {error}")), true),
            None => (texts::nothing_found(code), false),
        };
        let result = self.import_abandon(&head, failed);
        let not_copied: Vec<(String, usize)> = scan.not_media().into_iter().collect();
        if !scan.skipped.is_empty() || !not_copied.is_empty() {
            if !scan.skipped.is_empty() {
                let count = scan.skipped.len();
                self.log.warn(&format!("Import did not search {count} folder(s)"));
            }
            let text = texts::nothing_to_import(code, &head, &scan.skipped, &not_copied);
            self.dialog_service.show_message(&texts::title(code), &text);
        }
        result
    }

    fn import_planned(
        &mut self,
        id: u64,
        settings: ImportSettings,
        run: Result<Box<ImportRun>, PlanFailure>,
    ) -> ChangeSet {
        if !self.import_is(id) {
            return ChangeSet::default();
        }
        let code = self.language();
        match run {
            Ok(run) => {
                if let Some(job) = self.features.import.job.as_mut() {
                    job.stage = Stage::Copying {
                        run,
                        settings,
                        turn: None,
                    };
                }
                self.import_next()
            }
            Err(PlanFailure::Canceled) => self.import_abandon(&texts::canceled(&code), false),
            Err(failure) => {
                let text = texts::plan_failed(&code, &failure);
                let result = self.import_abandon(&text, true);
                if !self.is_closed && !self.close_deferred.get() {
                    self.dialog_service.show_error(&texts::title(&code), &text);
                }
                result
            }
        }
    }

    /// Asks for the turn of the next copy, or ends the import.
    fn import_next(&mut self) -> ChangeSet {
        let Some(job) = &self.features.import.job else {
            return ChangeSet::default();
        };
        let Stage::Copying { run, .. } = &job.stage else {
            return ChangeSet::default();
        };
        if job.cancel.is_canceled() || run.next_item().is_none() {
            return self.import_finish();
        }
        let id = job.id;
        let inbox = self.inbox.clone();
        let gate = self.file_action_gate.clone();
        let outcome = gate.run_queued(move |turn| inbox.send(event(ImportEvent::Turn { id, turn })));
        if outcome == QueuedOutcome::Rejected {
            // An Undo or a duplicate cleanup holds the gate alone.
            let inbox = self.inbox.clone();
            gate.when_released(Box::new(move || inbox.send(event(ImportEvent::GateFree { id }))));
        }
        ChangeSet::default()
    }

    fn import_copy(&mut self, id: u64, turn: GateTurn) -> ChangeSet {
        if !self.import_is(id) {
            turn.finish();
            return ChangeSet::default();
        }
        let (Some(host), Some(job)) = (self.features.import.host.clone(), self.features.import.job.as_mut()) else {
            turn.finish();
            return ChangeSet::default();
        };
        if job.cancel.is_canceled() {
            turn.finish();
            return self.import_finish();
        }
        let Stage::Copying {
            run,
            settings,
            turn: held,
        } = &mut job.stage
        else {
            turn.finish();
            return ChangeSet::default();
        };
        let Some(item) = run.next_item().cloned() else {
            turn.finish();
            return self.import_finish();
        };
        *held = Some(turn);
        let verify = settings.verify;
        let source = job.source.clone();
        let cancel = job.cancel.clone();
        let inbox = self.inbox.clone();
        self.runner.run(
            IMPORT_THREAD,
            Box::new(move || {
                let outcome = catch_job(
                    || copy_job(host.as_ref(), &source, &item, verify, &cancel),
                    |text| CopyOutcome::Failed {
                        failure: pr_core::output::import_plan::ImportFailure::Copy(text),
                        source_gone: false,
                    },
                );
                inbox.send(event(ImportEvent::Copied { id, outcome }));
            }),
        );
        ChangeSet::default()
    }

    fn import_copied(&mut self, id: u64, outcome: CopyOutcome) -> ChangeSet {
        let Some(job) = self.features.import.job.as_mut().filter(|job| job.id == id) else {
            return ChangeSet::default();
        };
        let Stage::Copying { run, turn, .. } = &mut job.stage else {
            return ChangeSet::default();
        };
        if let Some(turn) = turn.take() {
            turn.finish();
        }
        run.record(outcome);
        let (done, total) = (run.done(), run.plan().copies.len());
        let text = texts::progress(&self.language(), done, total);
        let result = self.import_progress(&text);
        // Posted, so that the waiters the finished turn has just posted see a free gate before the next copy takes it.
        let inbox = self.inbox.clone();
        self.file_action_gate
            .post(Box::new(move || inbox.send(event(ImportEvent::GateFree { id }))));
        result
    }

    /// The last copy is done or the import was cancelled: keeps what the report may not show, then reports.
    fn import_finish(&mut self) -> ChangeSet {
        if !matches!(
            self.features.import.job,
            Some(Job {
                stage: Stage::Copying { .. },
                ..
            })
        ) {
            return ChangeSet::default();
        }
        let Some(job) = self.features.import.job.take() else {
            return ChangeSet::default();
        };
        let Stage::Copying { run, settings, .. } = job.stage else {
            return ChangeSet::default();
        };
        let tally = run.finish();
        for line in texts::log_lines(&tally) {
            self.log.warn(&line);
        }
        let code = self.language();
        let mut result = self.set_status_beside_failure(&texts::summary(&code, &tally));
        result.merge(repaint());
        let destination = settings.destination;
        // Logging is off by default and a close shows no report: a list not shown in full goes to a file.
        let keep = !tally.failed.is_empty() || !tally.unreadable.is_empty() || texts::is_cut(&tally);
        let Some(host) = self.features.import.host.clone().filter(|_| keep) else {
            result.merge(self.import_report(&job.source, &destination, &tally, None));
            return result;
        };
        let card_untouched = volume(&job.source) != volume(&destination);
        let report = texts::full_report(&code, &tally, card_untouched);
        let id = job.id;
        self.features.import.job = Some(Job {
            stage: Stage::Saving {
                tally: Box::new(tally),
                destination,
            },
            ..job
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            IMPORT_THREAD,
            Box::new(move || {
                let saved = catch_job(|| host.save_report(&report).map_err(|error| error.to_string()), Err);
                inbox.send(event(ImportEvent::Saved { id, saved }));
            }),
        );
        result
    }

    fn import_saved(&mut self, id: u64, saved: Result<String, String>) -> ChangeSet {
        if !self.import_is(id) {
            return ChangeSet::default();
        }
        let Some(Job {
            source,
            stage: Stage::Saving { tally, destination },
            ..
        }) = self.features.import.job.take()
        else {
            return ChangeSet::default();
        };
        if let Err(error) = &saved {
            self.log
                .error(&format!("Could not save the import report: {error}"), None);
        }
        let mut result = repaint();
        result.merge(self.import_report(&source, &destination, &tally, Some(saved)));
        result
    }

    /// The report, and the offer to open the folder. `saved`: the file of the full report.
    fn import_report(
        &mut self,
        source: &str,
        destination: &str,
        tally: &ImportTally,
        saved: Option<Result<String, String>>,
    ) -> ChangeSet {
        let mut result = ChangeSet::default();
        if self.is_closed || self.close_deferred.get() {
            return result;
        }
        let code = self.language();
        let card_untouched = volume(source) != volume(destination);
        let report = match saved {
            None => texts::report(&code, tally, card_untouched),
            Some(Ok(path)) => {
                let report = texts::report(&code, tally, card_untouched);
                format!("{report}\n{}", texts::report_saved(&code, &path))
            }
            // With no file, nothing may be left out.
            Some(Err(error)) => {
                let report = texts::full_report(&code, tally, card_untouched);
                format!("{report}\n{}", texts::report_not_saved(&code, &error))
            }
        };
        let question = format!("{report}\n\n{}", texts::open_question(&code));
        if self.dialog_service.show_confirmation(&texts::title(&code), &question) && !self.is_closed {
            match self.open_folder(destination, None) {
                Ok(changes) => result.merge(changes),
                Err(error) => self.log.error("Could not open the imported folder", Some(&error)),
            }
        }
        result
    }

    pub(super) fn import_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    /// An import does not belong to the folder on screen: it goes on.
    pub(super) fn import_source_left(&mut self) {}

    pub(super) fn import_close(&mut self) {
        self.import_stop_job();
    }

    /// Esc: true when this call stopped something.
    pub(super) fn import_cancel(&mut self) -> bool {
        match &self.features.import.job {
            Some(job) if !job.cancel.is_canceled() => {
                job.cancel.cancel();
                true
            }
            _ => false,
        }
    }
}
