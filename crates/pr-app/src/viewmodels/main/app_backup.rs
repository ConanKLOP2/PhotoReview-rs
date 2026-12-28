//! Rust-only, no C# counterpart: the backup of the app's own data. Its state, events and hooks; `features` calls them.
//!
//! Two commands, each on workers. A backup writes a new folder under a picked one. Adding from a backup plans on a
//! worker, asks in one form, and only then merges; with a folder change it plans once more and asks again. The merge
//! only adds, so there is nothing to undo.

use std::fmt;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use pr_core::abstractions::{FormField, FormFieldKind, FormLogic, FormState, FormValue, FormValues};
use pr_core::output::app_backup::{BackupError, ExportReport, MergeReport, Part, Plan, PrefixChange};
use pr_core::sync::CancelToken;

use super::collections::CollectionOp;
use super::features::FeatureEvent;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::zoom_detail::catch_job;
use crate::input::feature_keys::FeatureKey;
use crate::localization::backup_texts as texts;
use crate::menus::model::{MenuItemKind, MenuItemModel};

const BACK_UP: &str = "Feature.AppBackup.Export";
const ADD: &str = "Feature.AppBackup.Import";
const CANCEL: &str = "Feature.AppBackup.Cancel";
const WORKER: &str = "app-backup";

const SUMMARY: &str = "summary";
const OUTCOME: &str = "outcome";
const HINT: &str = "hint";
const FROM: &str = "from";
const TO: &str = "to";

/// The core calls of the backup. All of them read files: they run on workers only.
pub trait AppBackupHost: Send + Sync {
    fn export(&self, chosen: &Path, cancel: &CancelToken) -> Result<ExportReport, BackupError>;
    fn plan(&self, folder: &Path, prefix: Option<PrefixChange>) -> Result<Plan, BackupError>;
    fn apply(&self, plan: &Plan, cancel: &CancelToken) -> Result<MergeReport, BackupError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Stage {
    Exporting,
    Planning,
    Applying,
}

struct Job {
    id: u64,
    cancel: CancelToken,
    stage: Stage,
}

#[derive(Default)]
pub(super) struct AppBackupState {
    host: Option<Arc<dyn AppBackupHost>>,
    job: Option<Job>,
    next_id: u64,
}

impl fmt::Debug for AppBackupState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppBackupState")
            .field("running", &self.job.is_some())
            .finish_non_exhaustive()
    }
}

/// What a worker of this feature answered.
#[derive(Debug)]
pub enum AppBackupEvent {
    Exported {
        id: u64,
        result: Result<ExportReport, BackupError>,
    },
    Planned {
        id: u64,
        result: Result<Box<Plan>, BackupError>,
    },
    Applied {
        id: u64,
        /// The stores the plan held, to say which a cancel left out.
        planned: Vec<Part>,
        result: Result<MergeReport, BackupError>,
    },
}

/// The form asked before anything is added.
struct AddForm {
    language: String,
    summary: String,
    outcome: String,
}

impl AddForm {
    fn new(language: &str, plan: &Plan) -> Self {
        Self {
            language: language.to_owned(),
            summary: texts::form_summary(language, plan),
            outcome: texts::plan_outcome(language, &plan.merge),
        }
    }

    /// The folder change `values` stand for; `Err` when only one of the two folders is given.
    fn change(values: &FormValues) -> Result<Option<PrefixChange>, ()> {
        let text = |id| values.text(id).unwrap_or_default().trim().to_owned();
        let (from, to) = (text(FROM), text(TO));
        match (from.is_empty(), to.is_empty()) {
            (true, true) => Ok(None),
            (false, false) => Ok(Some(PrefixChange { from, to })),
            _ => Err(()),
        }
    }
}

fn field(id: &'static str, label: String, kind: FormFieldKind) -> FormField {
    FormField {
        id,
        label,
        kind,
        tab_group: String::new(),
    }
}

impl FormLogic for AddForm {
    fn fields(&self) -> Vec<FormField> {
        let code = &self.language;
        vec![
            field(SUMMARY, self.summary.clone(), FormFieldKind::Note),
            field(OUTCOME, self.outcome.clone(), FormFieldKind::Note),
            field(HINT, texts::change_hint(code), FormFieldKind::Note),
            field(FROM, texts::change_from(code), FormFieldKind::Text { max: 1024 }),
            field(TO, texts::change_to(code), FormFieldKind::Folder),
        ]
    }

    fn initial(&self) -> FormValues {
        FormValues::default()
            .with(FROM, FormValue::Text(String::new()))
            .with(TO, FormValue::Text(String::new()))
    }

    fn state(&self, values: &FormValues) -> FormState {
        FormState {
            error: Self::change(values)
                .is_err()
                .then(|| texts::change_needs_both(&self.language)),
            ..FormState::default()
        }
    }

    fn accept_label(&self) -> String {
        texts::accept(&self.language)
    }
}

fn event(event: AppBackupEvent) -> MainEvent {
    MainEvent::Feature(FeatureEvent::AppBackup(event))
}

fn repaint() -> ChangeSet {
    ChangeSet {
        features: true,
        ..ChangeSet::default()
    }
}

fn broken(text: String) -> BackupError {
    BackupError::Io(std::io::Error::other(text))
}

impl MainViewModel {
    /// Connects the backup; without it there is no menu entry.
    pub fn set_app_backup_host(&mut self, host: Arc<dyn AppBackupHost>) {
        self.features.app_backup.host = Some(host);
    }

    pub(super) fn app_backup_idle(&self) -> bool {
        self.features.app_backup.job.is_none()
    }

    /// A job runs that no other heavy job may run beside.
    pub(super) fn app_backup_heavy(&self) -> bool {
        self.features.app_backup.job.is_some()
    }

    /// Cancels the heavy job because the window closes; `app_backup_heavy` stays true until it has cleaned up.
    pub(super) fn app_backup_stop_job(&self) {
        if let Some(job) = &self.features.app_backup.job {
            job.cancel.cancel();
        }
    }

    pub(super) fn app_backup_menu(&self) -> Vec<MenuItemModel> {
        let state = &self.features.app_backup;
        if state.host.is_none() {
            return Vec::new();
        }
        let code = self.language();
        let entries = match &state.job {
            None => vec![(BACK_UP, texts::menu_back_up(&code)), (ADD, texts::menu_add(&code))],
            Some(job) if job.stage == Stage::Exporting => vec![(CANCEL, texts::menu_cancel_back_up(&code))],
            Some(_) => vec![(CANCEL, texts::menu_cancel_add(&code))],
        };
        entries
            .into_iter()
            .map(|(id, text)| MenuItemModel {
                id: id.to_owned(),
                kind: MenuItemKind::Command,
                automation_name: Some(text.clone()),
                text,
                shortcut_text: None,
                is_enabled: true,
                is_checked: false,
                children: Vec::new(),
            })
            .collect()
    }

    pub(super) fn app_backup_action(&mut self, id: &str) -> ChangeSet {
        match id {
            BACK_UP => self.app_backup_start_export(),
            ADD => self.app_backup_start_add(),
            CANCEL => {
                self.app_backup_cancel();
                repaint()
            }
            _ => ChangeSet::default(),
        }
    }

    pub(super) fn app_backup_takes(&self, _key: FeatureKey) -> bool {
        false
    }

    pub(super) fn app_backup_key(&mut self, _key: FeatureKey) -> ChangeSet {
        ChangeSet::default()
    }

    pub(super) fn app_backup_event(&mut self, event: AppBackupEvent) -> ChangeSet {
        match event {
            AppBackupEvent::Exported { id, result } => self.app_backup_exported(id, result),
            AppBackupEvent::Planned { id, result } => self.app_backup_planned(id, result),
            AppBackupEvent::Applied { id, planned, result } => self.app_backup_applied(id, &planned, result),
        }
    }

    pub(super) fn app_backup_pumped(&mut self) -> ChangeSet {
        ChangeSet::default()
    }

    /// A backup does not belong to the folder on screen: it goes on.
    pub(super) fn app_backup_source_left(&mut self) {}

    pub(super) fn app_backup_close(&mut self) {
        self.app_backup_stop_job();
    }

    /// Esc: true when this call stopped something.
    pub(super) fn app_backup_cancel(&mut self) -> bool {
        match &self.features.app_backup.job {
            Some(job) if !job.cancel.is_canceled() => {
                job.cancel.cancel();
                true
            }
            _ => false,
        }
    }

    /// Asks for a folder of the command; `None` when the command is refused or nothing was picked.
    fn app_backup_pick(&mut self, result: &mut ChangeSet) -> Option<(Arc<dyn AppBackupHost>, PathBuf)> {
        if self.is_closed {
            return None;
        }
        let host = self.features.app_backup.host.clone()?;
        result.merge(self.slideshow_stop_for_dialog());
        let folder = self.dialog_service.pick_folder(None)?;
        // The dialog ran a nested loop.
        if self.is_closed || self.other_heavy_job() {
            return None;
        }
        Some((host, folder))
    }

    fn app_backup_new_job(&mut self, stage: Stage) -> (u64, CancelToken) {
        let state = &mut self.features.app_backup;
        state.next_id = state.next_id.wrapping_add(1);
        let cancel = CancelToken::new();
        state.job = Some(Job {
            id: state.next_id,
            cancel: cancel.clone(),
            stage,
        });
        (state.next_id, cancel)
    }

    fn app_backup_start_export(&mut self) -> ChangeSet {
        if self.other_heavy_job() {
            return self.show_operation_busy();
        }
        // An edit still waiting for its delay belongs in the backup.
        self.flush_edit();
        let mut result = ChangeSet::default();
        let Some((host, chosen)) = self.app_backup_pick(&mut result) else {
            return result;
        };
        let (id, cancel) = self.app_backup_new_job(Stage::Exporting);
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let result = catch_job(|| host.export(&chosen, &cancel), |text| Err(broken(text)));
                inbox.send(event(AppBackupEvent::Exported { id, result }));
            }),
        );
        let text = texts::backing_up(&self.language());
        result.merge(self.set_status_text(&text));
        result.merge(repaint());
        result
    }

    /// A batch or a heavy job writes the stores, or Develop has a change that is not stored yet.
    fn app_backup_add_refused(&mut self) -> Option<ChangeSet> {
        if self.other_heavy_job() || self.batch_running() || self.rating_batch.is_some() {
            return Some(self.show_operation_busy());
        }
        self.app_backup_unsaved()
    }

    /// Saves what waits, the usual way; refuses until it is stored.
    fn app_backup_unsaved(&mut self) -> Option<ChangeSet> {
        self.flush_edit();
        if !self.edit_outstanding() && !self.edit_retry_waiting() {
            return None;
        }
        let text = texts::save_first(&self.language());
        Some(self.set_status_text(&text))
    }

    fn app_backup_start_add(&mut self) -> ChangeSet {
        if let Some(refused) = self.app_backup_add_refused() {
            return refused;
        }
        let mut result = ChangeSet::default();
        let Some((host, folder)) = self.app_backup_pick(&mut result) else {
            return result;
        };
        let (id, _) = self.app_backup_new_job(Stage::Planning);
        self.app_backup_plan(id, host, folder, None);
        let text = texts::checking(&self.language());
        result.merge(self.set_status_text(&text));
        result.merge(repaint());
        result
    }

    fn app_backup_plan(
        &mut self,
        id: u64,
        host: Arc<dyn AppBackupHost>,
        folder: PathBuf,
        prefix: Option<PrefixChange>,
    ) {
        let inbox = self.inbox.clone();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let result = catch_job(|| host.plan(&folder, prefix).map(Box::new), |text| Err(broken(text)));
                inbox.send(event(AppBackupEvent::Planned { id, result }));
            }),
        );
    }

    /// The running job when it is `id`.
    fn app_backup_job(&self, id: u64) -> Option<&Job> {
        self.features.app_backup.job.as_ref().filter(|job| job.id == id)
    }

    fn app_backup_stopped(&self, id: u64) -> bool {
        self.is_closed || self.app_backup_job(id).is_none_or(|job| job.cancel.is_canceled())
    }

    /// Ends the job with `text` on the status line.
    fn app_backup_end(&mut self, text: &str) -> ChangeSet {
        self.features.app_backup.job = None;
        let mut result = self.set_status_beside_failure(text);
        result.merge(repaint());
        result
    }

    /// Ends the job after a failure, which a dialog shows unless the window is closing.
    fn app_backup_fail(&mut self, title: &str, error: &BackupError) -> ChangeSet {
        self.features.app_backup.job = None;
        let code = self.language();
        let text = texts::error(&code, error);
        self.log.error(&format!("App data backup: {error}"), None);
        let mut result = self.set_failure_status(&text);
        result.merge(repaint());
        if !self.is_closed && !self.close_deferred.get() {
            self.dialog_service.show_error(title, &text);
        }
        result
    }

    fn app_backup_exported(&mut self, id: u64, result: Result<ExportReport, BackupError>) -> ChangeSet {
        if self.app_backup_job(id).is_none() {
            return ChangeSet::default();
        }
        let code = self.language();
        match result {
            Ok(report) => {
                let changes = self.app_backup_end(&texts::summary_back_up(&code));
                if !self.is_closed && !self.close_deferred.get() {
                    let text = texts::export_report(&code, &report);
                    self.dialog_service.show_message(&texts::back_up_title(&code), &text);
                }
                changes
            }
            Err(BackupError::Canceled) => self.app_backup_end(&texts::canceled_back_up(&code)),
            Err(error) => self.app_backup_fail(&texts::back_up_title(&code), &error),
        }
    }

    fn app_backup_planned(&mut self, id: u64, result: Result<Box<Plan>, BackupError>) -> ChangeSet {
        if self.app_backup_job(id).is_none() {
            return ChangeSet::default();
        }
        let code = self.language();
        let title = texts::add_title(&code);
        if self.app_backup_stopped(id) || self.close_deferred.get() {
            return self.app_backup_end(&texts::canceled_add(&code));
        }
        let plan = match result {
            Ok(plan) => plan,
            Err(error) => return self.app_backup_fail(&title, &error),
        };
        match plan.prefix.clone() {
            None => {
                let form: Rc<dyn FormLogic> = Rc::new(AddForm::new(&code, &plan));
                let answer = self.dialog_service.show_form(&title, form);
                // The dialog ran a nested loop.
                let change = answer.and_then(|values| AddForm::change(&values).ok());
                match change {
                    Some(change) if !self.app_backup_stopped(id) => match change {
                        None => self.app_backup_apply(id, plan),
                        Some(change) => {
                            let Some(host) = self.features.app_backup.host.clone() else {
                                return self.app_backup_end(&texts::canceled_add(&code));
                            };
                            self.app_backup_plan(id, host, plan.folder, Some(change));
                            self.set_status_text(&texts::checking(&code))
                        }
                    },
                    _ => self.app_backup_end(&texts::canceled_add(&code)),
                }
            }
            // Planned again with the folder change of the form: its numbers are confirmed before anything is written.
            Some(change) => {
                let question = texts::confirm_change(&code, &change.from, &change.to, &plan.merge);
                if self.dialog_service.show_confirmation(&title, &question) && !self.app_backup_stopped(id) {
                    self.app_backup_apply(id, plan)
                } else {
                    self.app_backup_end(&texts::canceled_add(&code))
                }
            }
        }
    }

    fn app_backup_apply(&mut self, id: u64, plan: Box<Plan>) -> ChangeSet {
        // A timer may have changed the photo while the dialog was open.
        if let Some(mut refused) = self.app_backup_unsaved() {
            self.features.app_backup.job = None;
            refused.merge(repaint());
            return refused;
        }
        let Some(host) = self.features.app_backup.host.clone() else {
            return ChangeSet::default();
        };
        let Some(job) = self.features.app_backup.job.as_mut().filter(|job| job.id == id) else {
            return ChangeSet::default();
        };
        job.stage = Stage::Applying;
        let cancel = job.cancel.clone();
        let inbox = self.inbox.clone();
        let planned: Vec<Part> = plan.merge.parts.iter().map(|part| part.part).collect();
        self.runner.run(
            WORKER,
            Box::new(move || {
                let result = catch_job(|| host.apply(&plan, &cancel), |text| Err(broken(text)));
                inbox.send(event(AppBackupEvent::Applied { id, planned, result }));
            }),
        );
        let text = texts::adding(&self.language());
        let mut result = self.set_status_text(&text);
        result.merge(repaint());
        result
    }

    fn app_backup_applied(&mut self, id: u64, planned: &[Part], result: Result<MergeReport, BackupError>) -> ChangeSet {
        if self.app_backup_job(id).is_none() {
            return ChangeSet::default();
        }
        let code = self.language();
        let title = texts::add_title(&code);
        let merge = match result {
            Ok(merge) => merge,
            Err(error) => return self.app_backup_fail(&title, &error),
        };
        let not_done: Vec<Part> = planned
            .iter()
            .copied()
            .filter(|part| merge.parts.iter().all(|done| done.part != *part))
            .collect();
        for part in &merge.parts {
            if let Some(why) = &part.failed {
                self.log.warn(&format!(
                    "A backup was not merged into {}: {why:?}",
                    part.part.file_name()
                ));
            }
        }
        if !not_done.is_empty() {
            let names: Vec<&str> = not_done.iter().map(|part| part.file_name()).collect();
            self.log
                .warn(&format!("A backup merge was stopped; not merged: {}", names.join(", ")));
        }
        let report = texts::merge_report(&code, &merge, &not_done);
        let summary = if not_done.is_empty() {
            texts::summary_add(&code)
        } else if merge.parts.is_empty() {
            texts::canceled_add(&code)
        } else {
            texts::stopped_add(&code)
        };
        let mut changes = self.app_backup_end(&summary);
        if self.is_closed || self.close_deferred.get() {
            return changes;
        }
        let edits_added = merge
            .parts
            .iter()
            .any(|part| part.part == Part::Edits && (part.added > 0 || part.versions > 0));
        changes.merge(self.app_backup_reload(edits_added));
        self.dialog_service.show_message(&title, &report);
        changes
    }

    /// This window reads again what a merge may have added to; other windows do at their next read.
    fn app_backup_reload(&mut self, edits_added: bool) -> ChangeSet {
        self.queue_collection_op(CollectionOp::Load);
        self.reload_saved_searches();
        self.load_presets();
        self.reload_export_presets();
        self.reload_stacks();
        let mut result = ChangeSet::default();
        if edits_added {
            self.presenter.stored_edits_added();
            self.stored_edits_changed();
            self.edits_added_elsewhere();
            self.reload_versions();
            self.workspace.edit_rev = self.workspace.edit_rev.wrapping_add(1);
            result.metadata = true;
            result.workspace = self.workspace_layout_on();
        }
        result
    }
}
