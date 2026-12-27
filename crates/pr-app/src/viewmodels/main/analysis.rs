//! Rust-only, no C# counterpart: the photo analysis by a hosted model, everything but its panel.
//!
//! Nothing is sent without a click on Describe or Compare and a yes to the question that follows. The run works on a
//! worker ([`run`]) and goes on while the user browses; closing the window cancels it. Results are only shown, until
//! the user applies their keywords, rating or title and caption. The settings and the stored results are read and written on workers, one
//! operation at a time and in the order asked for.

use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, PoisonError};

use pr_core::abstractions::{FileStat, UiAction};
use pr_core::analysis::AnswerLanguage;
use pr_core::analysis::answer::{Comparison, Description};
use pr_core::analysis::consent::{AnalysisConsent, AnalysisItem, AnalysisJob, AnalysisQuestion};
use pr_core::analysis::models::{AnalysisKind, AnalysisModel, COMPARE_MAX, COMPARE_MIN, LONG_EDGE, estimate};
use pr_core::analysis::secret::{SecretKind, SecretProblem};
use pr_core::analysis::transport::ApiProblem;
use pr_core::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension, is_raw_path};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::analysis_results::StoredResult;
use pr_core::library::analysis_spending::MonthSpending;
use pr_core::library::json_store::StoreError;
use pr_core::metadata::{KeywordEdit, Rating, TextEdit, TextField, XmpChange, metadata_key, parse_text};
use pr_core::settings::analysis_settings::{
    AnalysisSettings, AnalysisSettingsFile, MONTH_LIMITS_CENTS, RUN_LIMITS_CENTS,
};
use pr_core::sync::CancelToken;
use pr_core::text::untrusted::clean_text;
use pr_core::text::{eq_ignore_case, ignore_case_key};

use super::batch_rating::EachQuestion;
use super::photo_info::PhotoInfoRead;
use super::rating::NamedApply;
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::analysis::{
    AnalysisBackend, AnalysisSettingChange, ItemFailure, ItemOutcome, ResultsProblem, RunEnd, RunEvent, RunInput,
    RunStage, StopReason, run,
};
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::analysis_texts::{self, PanelText};
use crate::localization::photo_info_texts;
use crate::misc::app_log::AppLog;
use crate::workspace::panels::photo_info as info_panel;

const RUN_THREAD: &str = "photo-analysis";
const KEY_THREAD: &str = "photo-analysis-key";
const STORE_THREAD: &str = "photo-analysis-store";

/// The most characters of the name of an unknown model, and those of a date.
const MAX_MODEL_CHARS: usize = 40;
const DATE_CHARS: usize = 10;
/// The most characters of one old text a question names.
const OLD_TEXT_CHARS: usize = 200;

/// What the workers of the analysis answer.
#[derive(Debug)]
pub enum AnalysisEvent {
    /// The settings were read or changed.
    Settings {
        file: Box<AnalysisSettingsFile>,
        /// A change was not saved.
        failed: bool,
    },
    /// The stored results were read, or cannot be.
    Results {
        load: u64,
        results: Result<Vec<StoredResult>, StoreError>,
    },
    /// The spending record of this month was read, or cannot be.
    Spending(Result<MonthSpending, StoreError>),
    /// Results asked to be deleted are still on the disk.
    NotForgotten,
    Key {
        check: u64,
        found: Result<Option<SecretKind>, SecretProblem>,
    },
    Run {
        id: u64,
        event: RunEvent,
    },
    /// A change of the settings or of the stored results is done with, saved or not.
    Written,
}

/// What the panel can do now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AnalysisViewState {
    /// The settings or the key are not known yet.
    Loading,
    Off,
    NoKey {
        help: String,
        command: &'static str,
    },
    KeyProblem(String),
    Ready {
        /// The photos "Describe" would send.
        count: usize,
        model: AnalysisModel,
        price: String,
        limit: String,
        /// The month limit, as an amount or "none".
        month_limit: String,
        /// What this PC spent this month; empty while the record was not read.
        month: Vec<String>,
    },
    Running {
        done: usize,
        total: usize,
        stage: String,
        /// What the requests answered or given up so far cost, each unknown one with its most.
        spent: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisKeywordView {
    pub word: String,
    pub ticked: bool,
    /// The photo has it already.
    pub present: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisDescriptionView {
    pub title: String,
    pub caption: String,
    pub keywords: Vec<AnalysisKeywordView>,
    pub technical: String,
    pub aesthetic: String,
    pub rating: u8,
    /// A suggested title or caption differs from what the photo shows.
    pub new_text: bool,
    /// The model that answered, as it is shown.
    pub model: String,
    /// The day of the answer (UTC), `yyyy-MM-dd`.
    pub date: String,
    pub applied_keywords: bool,
    pub applied_rating: bool,
}

/// What the analysis has of the photo on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisPhotoView {
    pub path: String,
    pub result: Option<AnalysisDescriptionView>,
    /// Why the last run gave nothing for it.
    pub failure: Option<String>,
}

/// One photo of the last comparison, the best first.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisRow {
    pub path: String,
    pub reason: String,
    /// The number the photo was sent under, from 1: the model may name it by that in its texts.
    pub sent: usize,
    /// The photo is in the list on screen.
    pub listed: bool,
}

/// Everything a panel draws.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AnalysisView {
    pub state: AnalysisViewState,
    /// `None` until they were read.
    pub settings: Option<AnalysisSettings>,
    /// The settings file is left as it is.
    pub damaged: Option<String>,
    pub photo: Option<AnalysisPhotoView>,
    pub comparison: Vec<AnalysisRow>,
    pub summary: String,
    pub note: Option<String>,
    /// The photos of the last run that have a result, counted up to 2, when it was about more than one photo; else 0.
    pub analysed: usize,
    /// Results are stored.
    pub stored: bool,
    /// Why the stored results are not shown.
    pub results_problem: Option<String>,
    /// The last run stopped at the key: the command to store one is offered again.
    pub key_rejected: bool,
}

enum StoreOp {
    LoadSettings,
    Change(AnalysisSettingChange),
    LoadResults(u64),
    LoadSpending,
    Restat {
        path: String,
        before: FileStat,
        after: FileStat,
    },
    Unmark {
        paths: Vec<String>,
        keywords: bool,
        rating: bool,
    },
    Mark {
        paths: Vec<String>,
        keywords: bool,
        rating: bool,
    },
    Forget(Option<Vec<String>>),
    Rename(PathKeyMap),
}

impl StoreOp {
    fn writes(&self) -> bool {
        !matches!(self, Self::LoadSettings | Self::LoadResults(_) | Self::LoadSpending)
    }
}

/// The reads and writes that wait, and the turn of the worker that does them.
#[derive(Default)]
struct StoreQueue {
    ops: Mutex<VecDeque<StoreOp>>,
    turn: Mutex<()>,
}

impl StoreQueue {
    fn push(&self, op: StoreOp) {
        self.ops.lock().unwrap_or_else(PoisonError::into_inner).push_back(op);
    }

    fn take(&self) -> Option<StoreOp> {
        self.ops.lock().unwrap_or_else(PoisonError::into_inner).pop_front()
    }
}

/// Runs on a worker.
fn store_op(backend: &AnalysisBackend, op: StoreOp) -> Option<AnalysisEvent> {
    let settings = |file, failed| {
        Some(AnalysisEvent::Settings {
            file: Box::new(file),
            failed,
        })
    };
    let written = match op {
        StoreOp::LoadSettings => return settings(backend.settings.load(), false),
        StoreOp::Change(change) => {
            return match backend.settings.change(&change) {
                Ok(file) => settings(file, false),
                Err(error) => {
                    AppLog::global().error(&format!("analysis settings not saved: {}", error.kind()), None);
                    settings(backend.settings.load(), true)
                }
            };
        }
        StoreOp::LoadResults(load) => {
            let results = backend.results.load();
            return Some(AnalysisEvent::Results { load, results });
        }
        StoreOp::LoadSpending => {
            let month = backend.spending.month(backend.clock.utc_now());
            return Some(AnalysisEvent::Spending(month));
        }
        StoreOp::Restat { path, before, after } => backend.results.restat(&path, &before, &after),
        StoreOp::Unmark {
            paths,
            keywords,
            rating,
        } => backend.results.mark_not_applied_many(&paths, keywords, rating),
        StoreOp::Mark {
            paths,
            keywords,
            rating,
        } => backend.results.mark_applied_many(&paths, keywords, rating),
        StoreOp::Forget(paths) => {
            return backend.results.forget(paths.as_deref()).err().map(|_| {
                AppLog::global().error("analysis results not deleted", None);
                AnalysisEvent::NotForgotten
            });
        }
        StoreOp::Rename(renames) => backend.results.rename(&renames),
    };
    if written.is_err() {
        // The error may name the file.
        AppLog::global().error("analysis results not written", None);
    }
    None
}

struct Setup {
    backend: Arc<AnalysisBackend>,
    queue: Arc<StoreQueue>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum KeyState {
    #[default]
    Unknown,
    Found(Option<SecretKind>),
    Problem(SecretProblem),
}

struct RunItem {
    /// Where the file is now.
    path: String,
    /// The path the run knows it by, and keeps its result under.
    sent_path: String,
    /// The stat the picture is made from.
    sent: FileStat,
    /// The stat the file has after the writes of this window.
    now: FileStat,
}

struct Running {
    id: u64,
    cancel: CancelToken,
    model: AnalysisModel,
    language: AnswerLanguage,
    limit: u64,
    items: Vec<RunItem>,
    left_out: usize,
    stage: RunStage,
    done: usize,
    /// One for each photo of a description, one for a comparison.
    requests: usize,
    /// In nano-dollars.
    spent: u64,
    /// Descriptions that are only in memory.
    unsaved: usize,
}

struct Compared {
    /// In the order they were sent.
    paths: Vec<String>,
    comparison: Comparison,
}

/// What "Set title and caption" would write to one photo, and the texts it would replace.
#[derive(PartialEq, Eq)]
struct TextPlan {
    edit: TextEdit,
    /// One line for each field that holds another text; empty when there is none, or none is known.
    old: String,
}

/// What one apply of the analysis marked, for when it is dropped or undone.
struct Applied {
    /// The stamp of its writes.
    stamp: u64,
    keywords: bool,
    /// The photos whose mark it set; one marked before keeps its mark.
    photos: Vec<String>,
}

/// Moves what is kept under the old path keys of `renames` to the new ones.
fn rekey<V>(map: &mut HashMap<String, V>, renames: &PathKeyMap) {
    let moved: Vec<(String, V)> = renames
        .iter()
        .filter_map(|(from, to)| Some((ignore_case_key(to), map.remove(&ignore_case_key(from))?)))
        .collect();
    map.extend(moved);
}

/// The notes that are there, as one text.
fn joined(notes: &[&Option<String>]) -> Option<String> {
    let notes: Vec<&str> = notes.iter().filter_map(|note| note.as_deref()).collect();
    (!notes.is_empty()).then(|| notes.join(" "))
}

/// Folder load, list, selection and selected photos a selection was counted for.
type SelectionKey = (i64, i32, u64, usize);

/// The photo analysis of one window.
#[derive(Default)]
pub(super) struct AnalysisState {
    setup: Option<Setup>,
    wanted: bool,
    /// The photos of the selection that "Describe" would send, kept: walking a large one at every read would block the
    /// keys.
    selected_count: Cell<Option<(SelectionKey, usize)>>,
    settings: Option<AnalysisSettingsFile>,
    /// Reads and changes of the settings that have not answered.
    pending_settings: u32,
    /// Writes to the settings and the stored results that have not finished; a window close waits for them.
    writing: u32,
    /// The window-close waiters kept until then.
    waiters: RefCell<Vec<UiAction>>,
    key: KeyState,
    key_check: Option<u64>,
    /// The check that runs was asked for by a click: its answer is told.
    key_asked: bool,
    key_rejected: bool,
    applied: Vec<Applied>,
    results_problem: Option<String>,
    /// By path key.
    results: HashMap<String, StoredResult>,
    results_asked: bool,
    /// The read of the results that counts, while it has not answered.
    results_load: Option<u64>,
    /// This month as last read; `None` before the first read.
    month: Option<Result<MonthSpending, ResultsProblem>>,
    running: Option<Running>,
    last_run: Vec<String>,
    comparison: Option<Compared>,
    failures: HashMap<String, ItemFailure>,
    note: Option<String>,
    /// The answer of a key button, shown after the note so that it never takes the place of a run's last words.
    key_note: Option<String>,
    /// By path key, the keys of the words the user unticked.
    unticked: HashMap<String, HashSet<String>>,
    next_id: u64,
}

impl AnalysisState {
    fn take_id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }

    pub(super) fn idle(&self) -> bool {
        self.running.is_none()
            && self.pending_settings == 0
            && self.writing == 0
            && self.key_check.is_none()
            && self.results_load.is_none()
    }
}

/// A RAW and the JPEG of the same name are one photo here: the JPEG is sent.
fn one_per_pair(photos: Vec<String>) -> Vec<String> {
    let stem = |path: &str| ignore_case_key(&path[..path.len() - get_extension(path).len()]);
    let jpegs: HashSet<String> = photos
        .iter()
        .filter(|path| extension_in(JPEG_EXTENSIONS, get_extension(path)))
        .map(|path| stem(path))
        .collect();
    photos
        .into_iter()
        .filter(|path| !(is_raw_path(path) && jpegs.contains(&stem(path))))
        .collect()
}

impl MainViewModel {
    /// Connects the analysis. Once; nothing is read until the panel is shown.
    pub fn set_analysis(&mut self, backend: AnalysisBackend) {
        self.analysis.setup = Some(Setup {
            backend: Arc::new(backend),
            queue: Arc::default(),
        });
    }

    fn analysis_backend(&self) -> Option<Arc<AnalysisBackend>> {
        self.analysis.setup.as_ref().map(|setup| Arc::clone(&setup.backend))
    }

    fn analysis_changed(&self) -> ChangeSet {
        ChangeSet {
            metadata: true,
            workspace: self.workspace_layout_on(),
            ..ChangeSet::default()
        }
    }

    fn analysis_store(&mut self, op: StoreOp) {
        let Some(setup) = &self.analysis.setup else {
            return;
        };
        let (backend, queue) = (Arc::clone(&setup.backend), Arc::clone(&setup.queue));
        // A read of the results on its way would bring back what this changes.
        let reread = self.analysis.results_load.is_some()
            && matches!(
                op,
                StoreOp::Restat { .. }
                    | StoreOp::Mark { .. }
                    | StoreOp::Unmark { .. }
                    | StoreOp::Forget(_)
                    | StoreOp::Rename(_)
            );
        if op.writes() {
            self.analysis.writing = self.analysis.writing.saturating_add(1);
        }
        queue.push(op);
        if reread {
            let load = self.analysis.take_id();
            self.analysis.results_load = Some(load);
            queue.push(StoreOp::LoadResults(load));
        }
        let inbox = self.inbox.clone();
        self.runner.run(
            STORE_THREAD,
            Box::new(move || {
                let _turn = queue.turn.lock().unwrap_or_else(PoisonError::into_inner);
                while let Some(op) = queue.take() {
                    let writes = op.writes();
                    // A panic must not leave a close waiting.
                    let event = catch_job(
                        || store_op(&backend, op),
                        |_| {
                            AppLog::global().error("analysis store panicked", None);
                            None
                        },
                    );
                    if let Some(event) = event {
                        inbox.send(MainEvent::Analysis(event));
                    }
                    if writes {
                        inbox.send(MainEvent::Analysis(AnalysisEvent::Written));
                    }
                }
            }),
        );
    }

    /// A write of the analysis has not finished.
    pub(super) fn analysis_outstanding(&self) -> bool {
        self.analysis.writing > 0
    }

    /// Asks `when_file_action_idle` again for `waiter` once the writes are done.
    pub(super) fn hold_for_analysis(&self, waiter: UiAction) {
        self.analysis.waiters.borrow_mut().push(waiter);
    }

    fn analysis_written(&mut self) {
        self.analysis.writing = self.analysis.writing.saturating_sub(1);
        if self.analysis_outstanding() {
            return;
        }
        for waiter in std::mem::take(self.analysis.waiters.get_mut()) {
            self.when_file_action_idle(waiter);
        }
        // What waited for a rating waited for this write as well.
        self.release_idle_waiters();
    }

    /// The panel is on screen, or not any more. The first time reads the settings and the stored results; each time
    /// looks for the key again.
    pub fn analysis_want(&mut self, visible: bool) -> ChangeSet {
        if self.analysis.setup.is_none() || self.analysis.wanted == visible {
            return ChangeSet::default();
        }
        self.analysis.wanted = visible;
        if !visible {
            return ChangeSet::default();
        }
        if self.analysis.settings.is_none() && self.analysis.pending_settings == 0 {
            self.analysis.pending_settings = 1;
            self.analysis_store(StoreOp::LoadSettings);
        }
        self.analysis_load_results();
        // Another window may have spent meanwhile.
        self.analysis_store(StoreOp::LoadSpending);
        self.analysis_look_for_key(false)
    }

    /// Reads the stored results once, and again while the last read failed: a file that was busy hides paid results.
    fn analysis_load_results(&mut self) {
        let again = self.analysis.results_problem.is_some() && self.analysis.results_load.is_none();
        if self.analysis.results_asked && !again {
            return;
        }
        self.analysis.results_asked = true;
        let load = self.analysis.take_id();
        self.analysis.results_load = Some(load);
        self.analysis_store(StoreOp::LoadResults(load));
    }

    /// "Check again".
    pub fn analysis_check_key(&mut self) -> ChangeSet {
        self.analysis_look_for_key(true)
    }

    fn analysis_look_for_key(&mut self, asked: bool) -> ChangeSet {
        let Some(backend) = self.analysis_backend() else {
            return ChangeSet::default();
        };
        let check = self.analysis.take_id();
        self.analysis.key_check = Some(check);
        self.analysis.key_asked = asked;
        if asked {
            // The same answer as before must be seen to come again.
            self.analysis.key_note = None;
        }
        let inbox = self.inbox.clone();
        self.runner.run(
            KEY_THREAD,
            Box::new(move || {
                let found = catch_job(|| backend.secrets.find(), |_| Err(SecretProblem::Unreadable));
                inbox.send(MainEvent::Analysis(AnalysisEvent::Key { check, found }));
            }),
        );
        self.analysis_changed()
    }

    pub fn analysis_copy_key_command(&mut self) -> ChangeSet {
        if self.analysis.setup.is_none() {
            return ChangeSet::default();
        }
        if self.clipboard.try_set_text(analysis_texts::KEY_COMMAND) {
            self.analysis.key_note = Some(analysis_texts::command_copied(&self.language()));
            return self.analysis_changed();
        }
        let text = analysis_texts::command_not_copied(&self.language());
        let mut result = self.set_failure_status(&text);
        self.analysis.key_note = Some(text);
        result.merge(self.analysis_changed());
        result
    }

    /// Saves the change, and shows it at once when the file may be written.
    fn analysis_change(&mut self, change: AnalysisSettingChange) -> ChangeSet {
        if self.analysis.setup.is_none() || self.is_closed {
            return ChangeSet::default();
        }
        if let Some(file) = self.analysis.settings.as_mut().filter(|file| file.is_writable()) {
            match change {
                AnalysisSettingChange::Enabled(enabled) => file.settings.enabled = enabled,
                AnalysisSettingChange::Model(model) => file.settings.model = model,
                AnalysisSettingChange::RunLimitCents(cents) => file.settings.run_limit_cents = cents,
                AnalysisSettingChange::MonthLimitCents(cents) => file.settings.month_limit_cents = cents,
            }
        }
        self.analysis.pending_settings = self.analysis.pending_settings.saturating_add(1);
        self.analysis_store(StoreOp::Change(change));
        self.analysis_changed()
    }

    /// Saves the setting only: nothing is sent and nothing is asked.
    pub fn analysis_set_enabled(&mut self, enabled: bool) -> ChangeSet {
        self.analysis_change(AnalysisSettingChange::Enabled(enabled))
    }

    pub fn analysis_set_model(&mut self, model: AnalysisModel) -> ChangeSet {
        self.analysis_change(AnalysisSettingChange::Model(model))
    }

    /// The next of the run limits, after the highest the lowest.
    pub fn analysis_cycle_limit(&mut self) -> ChangeSet {
        let Some(file) = &self.analysis.settings else {
            return ChangeSet::default();
        };
        let current = file.settings.run_limit_cents;
        let [lowest, ..] = RUN_LIMITS_CENTS;
        let next = RUN_LIMITS_CENTS
            .into_iter()
            .find(|&limit| limit > current)
            .unwrap_or(lowest);
        self.analysis_change(AnalysisSettingChange::RunLimitCents(next))
    }

    /// The next of the month limits; "no limit" is the last one. An amount that is not listed is followed by the next
    /// higher one.
    pub fn analysis_cycle_month_limit(&mut self) -> ChangeSet {
        let Some(file) = &self.analysis.settings else {
            return ChangeSet::default();
        };
        let current = file.settings.month_limit_cents;
        let next = MONTH_LIMITS_CENTS
            .into_iter()
            .find(|&limit| limit > current)
            .unwrap_or(0);
        self.analysis_change(AnalysisSettingChange::MonthLimitCents(next))
    }

    /// The lines of this month against the limit as it is set; empty while the record was not read.
    fn analysis_month_lines(&self, code: &str) -> Vec<String> {
        let limit = self
            .analysis
            .settings
            .as_ref()
            .and_then(|file| file.settings.month_limit_nano());
        match self.analysis.month {
            Some(Ok(month)) => analysis_texts::month_lines(code, month, limit),
            Some(Err(problem)) => vec![analysis_texts::month_unreadable(code, problem)],
            None => Vec::new(),
        }
    }

    /// The note, also in the status line.
    fn analysis_tell(&mut self, text: String) -> ChangeSet {
        let mut result = self.set_failure_status(&text);
        self.analysis.note = Some(text);
        self.analysis.key_note = None;
        result.merge(self.analysis_changed());
        result
    }

    fn analysis_busy(&self) -> bool {
        self.is_closed
            || self.close_deferred.get()
            || self.analysis.running.is_some()
            || self.analysis.pending_settings > 0
            || self.is_exporting()
            || self.is_merging()
            || self.is_ai_running()
            || self.is_file_action_in_progress()
            || !self.queued_file_commands.is_empty()
            || self.batch_running()
            || !self.deferred.is_empty()
            || self.pending_open.is_some()
    }

    /// The photos a run of `kind` is about: the selection, else for a description the photo on screen.
    fn analysis_targets(&self, kind: AnalysisKind) -> Vec<String> {
        let mut photos = self.selected_photos();
        if photos.is_empty() && kind == AnalysisKind::Describe {
            photos.extend(self.action_source());
        }
        one_per_pair(photos)
    }

    /// How many photos "Describe" would send; 0 while the panel does not show it.
    fn analysis_describe_count(&self) -> usize {
        if !self.analysis.wanted {
            return 0;
        }
        let selected = self.selected_count();
        if selected == 0 {
            return usize::from(self.action_source().is_some());
        }
        let revisions = self.workspace_revisions();
        let key = (revisions.folder, revisions.list, revisions.selection, selected);
        if let Some((_, count)) = self
            .analysis
            .selected_count
            .get()
            .filter(|(counted, _)| *counted == key)
        {
            return count;
        }
        let count = self.analysis_targets(AnalysisKind::Describe).len();
        self.analysis.selected_count.set(Some((key, count)));
        count
    }

    /// The size and time the list holds of `photo`.
    fn analysis_stat(&self, photo: &str) -> Option<FileStat> {
        let entry = self.catalog.find(photo)?;
        Some(FileStat {
            length: u64::try_from(entry.length?).ok()?,
            last_write_utc: entry.last_write_utc?,
        })
    }

    fn analysis_items(&self, photos: &[String]) -> Vec<AnalysisItem> {
        photos
            .iter()
            .filter_map(|path| {
                Some(AnalysisItem {
                    path: path.clone(),
                    stat: self.analysis_stat(path)?,
                })
            })
            .collect()
    }

    fn analysis_ask(&self, question: &AnalysisQuestion<'_>) -> bool {
        let code = self.language();
        let again = match question.job.kind {
            AnalysisKind::Describe => question
                .job
                .items
                .iter()
                .filter(|item| self.analysis_result(&item.path).is_some())
                .count(),
            // No comparison is stored.
            AnalysisKind::Compare => 0,
        };
        self.dialog_service.show_confirmation(
            &analysis_texts::question_title(&code),
            &analysis_texts::question(&code, question, again, &self.analysis_month_lines(&code)),
        )
    }

    /// "Describe" or "Compare": the question, and after a yes the run.
    pub fn analysis_start(&mut self, kind: AnalysisKind) -> ChangeSet {
        self.analysis_start_asking(kind, |vm, question| vm.analysis_ask(question))
    }

    /// [`analysis_start`](Self::analysis_start) with the question put by `ask`. For tests: a dialog cannot reach the
    /// window, but what its nested loop may change has to be noticed.
    #[doc(hidden)]
    pub fn analysis_start_asking(
        &mut self,
        kind: AnalysisKind,
        ask: impl FnOnce(&mut Self, &AnalysisQuestion<'_>) -> bool,
    ) -> ChangeSet {
        let Some(backend) = self.analysis_backend() else {
            return ChangeSet::default();
        };
        if self.analysis_busy() {
            return self.show_operation_busy();
        }
        let Some(settings) = self
            .analysis
            .settings
            .as_ref()
            .map(|file| file.settings.clone())
            .filter(|settings| settings.enabled)
        else {
            return ChangeSet::default();
        };
        let code = self.language();
        let secret = match self.analysis.key {
            KeyState::Found(Some(secret)) => secret,
            KeyState::Found(None) => return self.analysis_tell(analysis_texts::no_key(&code)),
            KeyState::Problem(problem) => {
                return self.analysis_tell(analysis_texts::secret_problem(&code, problem));
            }
            KeyState::Unknown => return ChangeSet::default(),
        };
        let targets = self.analysis_targets(kind);
        if kind == AnalysisKind::Compare && !(COMPARE_MIN..=COMPARE_MAX).contains(&targets.len()) {
            return self.analysis_tell(analysis_texts::compare_needs(&code));
        }
        let items = self.analysis_items(&targets);
        let left_out = targets.len().saturating_sub(items.len());
        let limit = settings.limit_nano();
        let language = AnswerLanguage::from_ui_code(&code);
        let job = AnalysisJob {
            kind,
            model: settings.model,
            language,
            secret,
            items: items.clone(),
            limit,
        };
        let epoch = self.folder_load_epoch;
        let folder_before = self.clock.current_folder();
        let consent = match AnalysisConsent::ask(job, |question: &AnalysisQuestion<'_>| ask(self, question)) {
            Ok(Some(consent)) => consent,
            Ok(None) => return ChangeSet::default(),
            Err(refusal) => return self.analysis_tell(analysis_texts::refusal(&code, refusal, limit)),
        };
        // The dialog ran a nested loop.
        if self.analysis_busy()
            || self.clock.current_folder() != folder_before
            || epoch != self.folder_load_epoch
            || self.analysis.settings.as_ref().map(|file| &file.settings) != Some(&settings)
            || self.analysis.key != KeyState::Found(Some(secret))
            || self.analysis_targets(kind) != targets
            || self.analysis_items(&targets) != items
        {
            return self.analysis_tell(analysis_texts::changed_list(&code));
        }

        let held: Vec<_> = items
            .iter()
            .filter_map(|item| self.held_look(&item.path).map(|look| (item.path.clone(), look)))
            .collect();
        let id = self.analysis.take_id();
        let cancel = CancelToken::new();
        let requests = consent.requests();
        for item in &items {
            self.analysis.failures.remove(&ignore_case_key(&item.path));
        }
        self.analysis.last_run = items.iter().map(|item| item.path.clone()).collect();
        if kind == AnalysisKind::Compare {
            self.analysis.comparison = None;
        }
        self.analysis.note = (left_out > 0).then(|| analysis_texts::left_out(&code, left_out));
        self.analysis.key_rejected = false;
        self.analysis.key_note = None;
        self.analysis.running = Some(Running {
            id,
            cancel: cancel.clone(),
            model: settings.model,
            language,
            limit,
            items: items
                .into_iter()
                .map(|item| RunItem {
                    sent_path: item.path.clone(),
                    path: item.path,
                    sent: item.stat,
                    now: item.stat,
                })
                .collect(),
            left_out,
            stage: RunStage::Preparing,
            done: 0,
            requests,
            spent: 0,
            unsaved: 0,
        });
        let inbox = self.inbox.clone();
        let rewrites = self.rewrites.clone().unwrap_or_default();
        self.runner.run(
            RUN_THREAD,
            Box::new(move || {
                let input = RunInput {
                    consent,
                    held,
                    rewrites,
                };
                run(input, &backend, &cancel, &|event| {
                    inbox.send(MainEvent::Analysis(AnalysisEvent::Run { id, event }));
                });
            }),
        );
        let text = self.analysis.note.clone().unwrap_or_default();
        let mut result = self.set_status_text(&text);
        result.merge(self.analysis_changed());
        result
    }

    /// Asks the run to stop; a request that was sent is still billed.
    pub fn analysis_cancel(&mut self) -> ChangeSet {
        self.stop_analysis();
        ChangeSet::default()
    }

    /// For a closing window: it does not wait for the run.
    pub(super) fn stop_analysis(&self) {
        if let Some(run) = &self.analysis.running {
            run.cancel.cancel();
        }
    }

    pub(super) fn handle_analysis_event(&mut self, event: AnalysisEvent) -> ChangeSet {
        match event {
            AnalysisEvent::Settings { file, failed } => {
                self.analysis.pending_settings = self.analysis.pending_settings.saturating_sub(1);
                let writable = file.is_writable();
                self.analysis.settings = Some(*file);
                if failed {
                    let code = self.language();
                    let text = if writable {
                        analysis_texts::settings_not_saved(&code)
                    } else {
                        analysis_texts::settings_damaged(&code)
                    };
                    return self.analysis_tell(text);
                }
            }
            AnalysisEvent::Results { load, results } => {
                if self.analysis.results_load != Some(load) {
                    return ChangeSet::default();
                }
                self.analysis.results_load = None;
                match results {
                    Ok(results) => {
                        self.analysis.results_problem = None;
                        for result in results {
                            // What a run brought meanwhile is newer.
                            self.analysis
                                .results
                                .entry(ignore_case_key(&result.path))
                                .or_insert(result);
                        }
                    }
                    Err(error) => {
                        let text = analysis_texts::results_unreadable(&self.language(), &error);
                        self.analysis.results_problem = Some(text);
                    }
                }
            }
            AnalysisEvent::Spending(month) => {
                self.analysis.month = Some(month.map_err(|error| ResultsProblem::of(&error)));
            }
            AnalysisEvent::NotForgotten => {
                // What the disk still holds comes back.
                let load = self.analysis.take_id();
                self.analysis.results_load = Some(load);
                self.analysis_store(StoreOp::LoadResults(load));
                let text = analysis_texts::not_deleted(&self.language());
                return self.analysis_tell(text);
            }
            AnalysisEvent::Key { check, found } => {
                if self.analysis.key_check != Some(check) {
                    return ChangeSet::default();
                }
                self.analysis.key_check = None;
                let key = match found {
                    Ok(kind) => KeyState::Found(kind),
                    Err(problem) => KeyState::Problem(problem),
                };
                // What a button answered about another state of the key is not true any more.
                if key != self.analysis.key || matches!(found, Ok(Some(_))) {
                    self.analysis.key_note = None;
                }
                self.analysis.key = key;
                if std::mem::take(&mut self.analysis.key_asked) {
                    let code = self.language();
                    self.analysis.key_note = match found {
                        Ok(Some(_)) => None,
                        Ok(None) => Some(analysis_texts::no_key(&code)),
                        Err(problem) => Some(analysis_texts::checked_again(&code, problem)),
                    };
                }
            }
            AnalysisEvent::Written => {
                self.analysis_written();
                return ChangeSet::default();
            }
            AnalysisEvent::Run { id, event } => {
                if self.analysis.running.as_ref().is_none_or(|run| run.id != id) {
                    return ChangeSet::default();
                }
                return self.handle_run_event(event);
            }
        }
        self.analysis_changed()
    }

    fn handle_run_event(&mut self, event: RunEvent) -> ChangeSet {
        match event {
            RunEvent::Stage { stage, .. } => {
                if let Some(run) = self.analysis.running.as_mut() {
                    run.stage = stage;
                }
            }
            RunEvent::Item { index, outcome } => self.analysis_item(index, outcome),
            RunEvent::Compared(comparison) => {
                if let Some(run) = self.analysis.running.as_mut() {
                    run.done = run.items.len();
                    self.analysis.comparison = Some(Compared {
                        paths: run.items.iter().map(|item| item.path.clone()).collect(),
                        comparison,
                    });
                }
            }
            RunEvent::Spent(nano) => {
                if let Some(run) = self.analysis.running.as_mut() {
                    run.spent = nano;
                }
            }
            RunEvent::Ended(end) => return self.analysis_ended(&end),
        }
        self.analysis_changed()
    }

    fn analysis_item(&mut self, index: usize, outcome: ItemOutcome) {
        let Some(backend) = self.analysis_backend() else {
            return;
        };
        let Some(run) = self.analysis.running.as_mut() else {
            return;
        };
        let Some(item) = run.items.get(index) else {
            return;
        };
        let (path, sent, now) = (item.path.clone(), item.sent, item.now);
        let sent_path = item.sent_path.clone();
        let key = ignore_case_key(&path);
        match outcome {
            ItemOutcome::Described {
                description,
                cost,
                stored,
            } => {
                run.done = run.done.saturating_add(1);
                if !stored {
                    run.unsaved = run.unsaved.saturating_add(1);
                }
                let language = match run.language {
                    AnswerLanguage::English => "en",
                    AnswerLanguage::Vietnamese => "vi",
                };
                let result = StoredResult {
                    path: path.clone(),
                    length: now.length,
                    modified: now.last_write_utc.to_json(),
                    model: run.model.id().to_owned(),
                    at: backend.clock.utc_now().to_json(),
                    language: language.to_owned(),
                    description,
                    cost: cost.unwrap_or(0),
                    applied_keywords: false,
                    applied_rating: false,
                };
                self.analysis.failures.remove(&key);
                self.analysis.unticked.remove(&key);
                self.analysis.results.insert(key, result);
                // The run kept it under the path it knew; the file was renamed meanwhile.
                if stored && path != sent_path {
                    let renames = std::iter::once((sent_path, path.clone())).collect();
                    self.analysis_store(StoreOp::Rename(renames));
                }
                // The run kept it under the stat it read; a rating was written into the file meanwhile.
                if stored && now != sent {
                    self.analysis_store(StoreOp::Restat {
                        path,
                        before: sent,
                        after: now,
                    });
                }
            }
            ItemOutcome::Failed(ItemFailure::NotTried) => {}
            ItemOutcome::Failed(failure) => {
                run.done = run.done.saturating_add(1);
                self.analysis.failures.insert(key, failure);
            }
        }
    }

    fn analysis_ended(&mut self, end: &RunEnd) -> ChangeSet {
        let Some(run) = self.analysis.running.take() else {
            return ChangeSet::default();
        };
        let code = self.language();
        self.analysis.key_rejected = matches!(
            end.stopped,
            Some(StopReason::Secret(_) | StopReason::Api(ApiProblem::SignIn))
        );
        let stop = end
            .stopped
            .and_then(|reason| analysis_texts::stop(&code, reason, run.limit));
        let failed = end.stopped.is_some_and(|reason| reason != StopReason::Canceled) || run.unsaved > 0;
        let parts = [
            (run.left_out > 0).then(|| analysis_texts::left_out(&code, run.left_out)),
            stop,
            Some(analysis_texts::end(&code, end)),
            (run.unsaved > 0).then(|| analysis_texts::not_saved(&code, run.unsaved)),
        ];
        let text = parts.into_iter().flatten().collect::<Vec<_>>().join(" ");
        let mut result = if failed {
            self.set_failure_status(&text)
        } else {
            self.set_status_text(&text)
        };
        self.analysis.note = Some(text);
        self.analysis.key_note = None;
        self.analysis_store(StoreOp::LoadSpending);
        if self.analysis.results_problem.is_some() {
            self.analysis_load_results();
        }
        result.merge(self.analysis_changed());
        result
    }

    /// A write of this window changed the stat of `path`, not its pixels: what was made for `before` stays good.
    pub(super) fn analysis_file_rewritten(&mut self, path: &str, before: FileStat, after: FileStat) {
        if self.analysis.setup.is_none() {
            return;
        }
        if let Some(run) = self.analysis.running.as_mut() {
            for item in &mut run.items {
                if item.now == before && eq_ignore_case(&item.path, path) {
                    item.now = after;
                }
            }
        }
        if let Some(result) = self.analysis.results.get_mut(&ignore_case_key(path))
            && result.matches(&before)
        {
            result.length = after.length;
            result.modified = after.last_write_utc.to_json();
        }
        self.analysis_store(StoreOp::Restat {
            path: path.to_owned(),
            before,
            after,
        });
    }

    /// Files were renamed or moved (old path to new): what is kept of them follows.
    pub(super) fn retarget_analysis(&mut self, renames: &PathKeyMap) {
        if self.analysis.setup.is_none() || renames.is_empty() {
            return;
        }
        let state = &mut self.analysis;
        let moved: Vec<StoredResult> = renames
            .iter()
            .filter_map(|(from, to)| {
                let mut result = state.results.remove(&ignore_case_key(from))?;
                result.path.clone_from(to);
                Some(result)
            })
            .collect();
        state
            .results
            .extend(moved.into_iter().map(|result| (ignore_case_key(&result.path), result)));
        rekey(&mut state.failures, renames);
        rekey(&mut state.unticked, renames);
        let follow = |path: &mut String| {
            if let Some(to) = renames.get(path) {
                path.clone_from(to);
            }
        };
        state.last_run.iter_mut().for_each(follow);
        if let Some(compared) = state.comparison.as_mut() {
            compared.paths.iter_mut().for_each(follow);
        }
        if let Some(run) = state.running.as_mut() {
            run.items.iter_mut().map(|item| &mut item.path).for_each(follow);
        }
        state
            .applied
            .iter_mut()
            .flat_map(|applied| &mut applied.photos)
            .for_each(follow);
        self.analysis_store(StoreOp::Rename(renames.clone()));
    }

    /// The result of `photo` while the file is still the one that was described.
    fn analysis_result(&self, photo: &str) -> Option<&StoredResult> {
        let stat = self.analysis_stat(photo)?;
        self.analysis
            .results
            .get(&ignore_case_key(photo))
            .filter(|result| result.matches(&stat))
    }

    /// The keys of the keywords `photo` has, as far as they are known.
    fn analysis_present_words(&self, photo: &str) -> HashSet<String> {
        let shown = self.metadata_value(photo).keywords;
        let indexed = (self.photo_info_read(photo) != PhotoInfoRead::Known)
            .then(|| self.indexed_keywords(photo))
            .flatten();
        shown
            .iter()
            .chain(indexed.iter().flat_map(|words| words.iter()))
            .map(|word| ignore_case_key(word))
            .collect()
    }

    /// The ticked words of the result of `photo` that it does not have yet, with the spelling of the folder.
    fn analysis_new_words(&self, photo: &str, folder: &[(String, usize)]) -> Vec<String> {
        let Some(result) = self.analysis_result(photo) else {
            return Vec::new();
        };
        let present = self.analysis_present_words(photo);
        let unticked = self.analysis.unticked.get(&ignore_case_key(photo));
        result
            .description
            .keywords
            .iter()
            .filter(|word| {
                let key = ignore_case_key(word);
                !present.contains(&key) && unticked.is_none_or(|unticked| !unticked.contains(&key))
            })
            .map(|word| {
                folder
                    .iter()
                    .find(|(spelling, _)| eq_ignore_case(spelling, word))
                    .map_or_else(|| word.clone(), |(spelling, _)| spelling.clone())
            })
            .collect()
    }

    fn analysis_rating(&self, photo: &str) -> Option<Rating> {
        self.analysis_result(photo)
            .and_then(|result| Rating::new(result.description.rating))
    }

    pub fn analysis_toggle_keyword(&mut self, photo: &str, word: &str) -> ChangeSet {
        if self.analysis_result(photo).is_none() {
            return ChangeSet::default();
        }
        let words = self.analysis.unticked.entry(ignore_case_key(photo)).or_default();
        let word = ignore_case_key(word);
        if !words.remove(&word) {
            words.insert(word);
        }
        self.analysis_changed()
    }

    /// Marks the results of `photos` as applied, here and in the store, by the writes with `stamp`.
    fn analysis_mark(&mut self, photos: &[String], keywords: bool, rating: bool, stamp: u64) -> ChangeSet {
        let mut newly = Vec::new();
        let mut marked = Vec::new();
        for path in photos {
            if let Some(result) = self.analysis.results.get_mut(&ignore_case_key(path)) {
                if (keywords && !result.applied_keywords) || (rating && !result.applied_rating) {
                    newly.push(path.clone());
                }
                result.applied_keywords |= keywords;
                result.applied_rating |= rating;
                marked.push(path.clone());
            }
        }
        if !marked.is_empty() {
            self.analysis_store(StoreOp::Mark {
                paths: marked,
                keywords,
                rating,
            });
        }
        // An apply that marked nothing new has nothing to take back, and its write may leave the Undo of an earlier
        // one on offer.
        if !newly.is_empty() {
            self.analysis.applied.push(Applied {
                stamp,
                keywords,
                photos: newly,
            });
        }
        self.analysis_changed()
    }

    /// Takes a mark of the result of `photo` back here, not in the store; false when it has none of them.
    fn analysis_clear_mark(&mut self, photo: &str, keywords: bool, rating: bool) -> bool {
        let Some(result) = self.analysis.results.get_mut(&ignore_case_key(photo)) else {
            return false;
        };
        let keywords = keywords && result.applied_keywords;
        let rating = rating && result.applied_rating;
        if !keywords && !rating {
            return false;
        }
        result.applied_keywords &= !keywords;
        result.applied_rating &= !rating;
        true
    }

    /// A write of `photo` failed: when it was the one of its result, that is not applied any more.
    pub(super) fn analysis_not_applied(&mut self, photo: &str, change: &XmpChange) -> ChangeSet {
        let keywords = matches!(change, XmpChange::Keywords(_));
        let rating = matches!(change, XmpChange::Rating(_));
        if !self.analysis_clear_mark(photo, keywords, rating) {
            return ChangeSet::default();
        }
        self.analysis_store(StoreOp::Unmark {
            paths: vec![photo.to_owned()],
            keywords,
            rating,
        });
        self.analysis_changed()
    }

    /// The writes with `stamp` for `photos` were dropped or undone: the results they marked are not applied.
    pub(super) fn analysis_taken_back(&mut self, stamp: u64, photos: &[String]) {
        let (paths, keywords) = self.analysis_clear_marks(stamp, photos);
        self.analysis_store_unmark(paths, keywords);
    }

    /// As [`analysis_taken_back`](Self::analysis_taken_back), here and not in the store: the photos that lost a mark,
    /// and true when it is the one of the keywords.
    pub(super) fn analysis_clear_marks(&mut self, stamp: u64, photos: &[String]) -> (Vec<String>, bool) {
        let Some(at) = self.analysis.applied.iter().position(|applied| applied.stamp == stamp) else {
            return (Vec::new(), false);
        };
        let Some(applied) = self.analysis.applied.get_mut(at) else {
            return (Vec::new(), false);
        };
        // A RAW and its JPEG share what is written.
        let written: HashSet<String> = photos.iter().map(|photo| metadata_key(photo)).collect();
        let keywords = applied.keywords;
        let (mut gone, kept): (Vec<String>, Vec<String>) = std::mem::take(&mut applied.photos)
            .into_iter()
            .partition(|photo| written.contains(&metadata_key(photo)));
        if kept.is_empty() {
            self.analysis.applied.remove(at);
        } else {
            applied.photos = kept;
        }
        gone.retain(|photo| self.analysis_clear_mark(photo, keywords, !keywords));
        (gone, keywords)
    }

    /// Takes the marks of `paths` back in the store, in one write.
    pub(super) fn analysis_store_unmark(&mut self, paths: Vec<String>, keywords: bool) {
        if !paths.is_empty() {
            self.analysis_store(StoreOp::Unmark {
                paths,
                keywords,
                rating: !keywords,
            });
        }
    }

    /// The mark and the ticket of a write of one photo that [`apply_to_photo`](Self::apply_to_photo) answered.
    fn analysis_applied(&mut self, photo: &str, keywords: Option<bool>, applied: NamedApply) -> ChangeSet {
        match applied {
            NamedApply::Started(mut result) => {
                // A ticket of its own, so that only the Undo of this write takes the mark back, and a file command
                // pressed after it counts as newer.
                let stamp = self.next_ticket;
                self.next_ticket = self.next_ticket.saturating_add(1);
                if let Some(keywords) = keywords {
                    result.merge(self.analysis_mark(&[photo.to_owned()], keywords, !keywords, stamp));
                }
                result
            }
            NamedApply::Refused(result) => result,
        }
    }

    fn analysis_apply(&mut self, photo: &str, change: XmpChange) -> ChangeSet {
        let keywords = matches!(change, XmpChange::Keywords(_));
        let applied = self.apply_to_photo(photo, change);
        self.analysis_applied(photo, Some(keywords), applied)
    }

    /// The suggested title and caption that `photo` does not show yet. A field without a suggestion is never named:
    /// no value would remove the text of the photo.
    fn analysis_text_fields(&self, photo: &str) -> Vec<(TextField, Vec<String>)> {
        let Some(result) = self.analysis_result(photo) else {
            return Vec::new();
        };
        [
            (TextField::Title, &result.description.title),
            (TextField::Caption, &result.description.caption),
        ]
        .into_iter()
        .filter_map(|(field, suggested)| {
            let values = parse_text(field, suggested).ok().filter(|values| !values.is_empty())?;
            let row = info_panel::row(self, photo, field);
            (!row.refused && row.values != values).then_some((field, values))
        })
        .collect()
    }

    /// `None` when there is nothing to write. A text is replaced only when it was read, and so can be asked about.
    fn analysis_text_plan(&self, photo: &str) -> Option<TextPlan> {
        let set = self.analysis_text_fields(photo);
        if set.is_empty() {
            return None;
        }
        let known = self.photo_info_read(photo) == PhotoInfoRead::Known;
        let code = self.language();
        let mut only_if = Vec::new();
        let mut old = Vec::new();
        for &(field, _) in &set {
            let row = info_panel::row(self, photo, field);
            let shown = if known { row.values } else { Vec::new() };
            if !shown.is_empty() {
                let label = photo_info_texts::field_label(&code, field);
                let text = clean_text(&info_panel::joined(&shown), OLD_TEXT_CHARS);
                old.push(format!("{label}: {text}"));
            }
            // A text that only the JPEG holds is not in the file that is written.
            only_if.push((field, if row.in_file { Vec::new() } else { shown }));
        }
        Some(TextPlan {
            edit: TextEdit { set, only_if },
            old: old.join("\n"),
        })
    }

    /// Writes the suggested title and caption to `photo`, after a question when it would replace a text.
    pub fn analysis_apply_text(&mut self, photo: &str) -> ChangeSet {
        let Some(plan) = self.analysis_text_plan(photo) else {
            return ChangeSet::default();
        };
        let question = (!plan.old.is_empty()).then(|| analysis_texts::replace_text(&self.language(), &plan.old));
        let change = XmpChange::Text(plan.edit.clone());
        let applied = self.apply_to_photo_asking(photo, change, question, |vm| {
            vm.analysis_text_plan(photo).as_ref() == Some(&plan)
        });
        // The results keep no mark for texts.
        self.analysis_applied(photo, None, applied)
    }

    /// Adds the ticked keywords of the result to `photo`.
    pub fn analysis_apply_keywords(&mut self, photo: &str) -> ChangeSet {
        let words = self.analysis_new_words(photo, &self.folder_keywords());
        if words.is_empty() {
            return ChangeSet::default();
        }
        self.analysis_apply(photo, XmpChange::Keywords(KeywordEdit::adding(words)))
    }

    /// Writes the rating of the result to `photo`.
    pub fn analysis_apply_rating(&mut self, photo: &str) -> ChangeSet {
        match self.analysis_rating(photo) {
            Some(rating) => self.analysis_apply(photo, XmpChange::Rating(rating)),
            None => ChangeSet::default(),
        }
    }

    fn analysis_apply_each(&mut self, changes: Vec<(String, XmpChange)>, question: EachQuestion) -> ChangeSet {
        if changes.is_empty() {
            let code = self.language();
            let text = match question {
                EachQuestion::Keywords => analysis_texts::no_new_keywords(&code),
                EachQuestion::Ratings => analysis_texts::no_stars(&code),
                EachQuestion::Texts => analysis_texts::no_new_texts(&code),
            };
            return self.analysis_tell(text);
        }
        let photos: Vec<String> = changes.iter().map(|(photo, _)| photo.clone()).collect();
        match self.apply_to_each(changes, question) {
            NamedApply::Started(mut result) => {
                let keywords = match question {
                    EachQuestion::Keywords => true,
                    EachQuestion::Ratings => false,
                    // The results keep no mark for texts.
                    EachQuestion::Texts => return result,
                };
                // The batch took the ticket before the next one.
                let stamp = self.next_ticket.saturating_sub(1);
                result.merge(self.analysis_mark(&photos, keywords, !keywords, stamp));
                result
            }
            NamedApply::Refused(result) => result,
        }
    }

    /// The keywords of every result of the last run, with one question and one Undo.
    pub fn analysis_apply_all_keywords(&mut self) -> ChangeSet {
        let folder = self.folder_keywords();
        let changes = self
            .analysis
            .last_run
            .iter()
            .filter_map(|photo| {
                let words = self.analysis_new_words(photo, &folder);
                (!words.is_empty()).then(|| (photo.clone(), XmpChange::Keywords(KeywordEdit::adding(words))))
            })
            .collect();
        self.analysis_apply_each(changes, EachQuestion::Keywords)
    }

    /// The ratings of every result of the last run, with one question and one Undo.
    pub fn analysis_apply_all_ratings(&mut self) -> ChangeSet {
        let changes = self
            .analysis
            .last_run
            .iter()
            .filter_map(|photo| Some((photo.clone(), XmpChange::Rating(self.analysis_rating(photo)?))))
            .collect();
        self.analysis_apply_each(changes, EachQuestion::Ratings)
    }

    /// The titles and captions of every result of the last run, with one question and one Undo. Only empty fields are
    /// filled. A suggestion that was cut at its limit ends with an ellipsis and is left out.
    pub fn analysis_apply_all_text(&mut self) -> ChangeSet {
        // A capture pair shares its sidecar, so a text only inside the JPEG counts for the RAW too. The Info panel holds
        // at most the read of the photo on screen, which need not be in the run.
        let on_screen = self.photo_info_target().and_then(|target| target.photo);
        let inside: Vec<(String, TextField)> = self
            .analysis
            .last_run
            .iter()
            .chain(&on_screen)
            .flat_map(|photo| [TextField::Title, TextField::Caption].map(|field| (photo, field)))
            .filter(|&(photo, field)| info_panel::row(self, photo, field).in_file)
            .map(|(photo, field)| (metadata_key(photo), field))
            .collect();
        let changes = self
            .analysis
            .last_run
            .iter()
            .filter_map(|photo| {
                let mut set = self.analysis_text_fields(photo);
                let key = metadata_key(photo);
                set.retain(|&(field, ref values)| {
                    // A text shown from inside the JPEG is not in the sidecar, so the write would take it as empty.
                    !values.iter().any(|value| value.ends_with('\u{2026}')) && !inside.contains(&(key.clone(), field))
                });
                if set.is_empty() {
                    return None;
                }
                let only_if = set.iter().map(|&(field, _)| (field, Vec::new())).collect();
                Some((photo.clone(), XmpChange::Text(TextEdit { set, only_if })))
            })
            .collect();
        self.analysis_apply_each(changes, EachQuestion::Texts)
    }

    /// Selects a photo of the comparison, as a click on its thumbnail does.
    pub fn analysis_show(&mut self, photo: &str) -> ChangeSet {
        self.show_photo(photo, self.folder_load_epoch)
    }

    /// Removes what is kept of `photo`, or of every photo.
    pub fn analysis_forget(&mut self, photo: Option<&str>) -> ChangeSet {
        if self.analysis.setup.is_none() {
            return ChangeSet::default();
        }
        match photo {
            Some(photo) => {
                let key = ignore_case_key(photo);
                self.analysis.results.remove(&key);
                self.analysis.failures.remove(&key);
                self.analysis.unticked.remove(&key);
            }
            None => {
                self.analysis.results.clear();
                self.analysis.failures.clear();
                self.analysis.unticked.clear();
                self.analysis.comparison = None;
            }
        }
        self.analysis_store(StoreOp::Forget(photo.map(|photo| vec![photo.to_owned()])));
        self.analysis_changed()
    }

    /// "Delete all stored results": asks first.
    pub fn analysis_forget_all(&mut self) -> ChangeSet {
        if self.analysis.setup.is_none() || self.is_closed {
            return ChangeSet::default();
        }
        let code = self.language();
        let title = analysis_texts::panel(&code, PanelText::DeleteAllTitle);
        let question = analysis_texts::panel(&code, PanelText::DeleteAllQuestion);
        // The dialog runs a nested loop.
        if !self.dialog_service.show_confirmation(&title, &question) || self.is_closed {
            return ChangeSet::default();
        }
        self.analysis_forget(None)
    }

    fn analysis_description(&self, photo: &str, result: &StoredResult) -> AnalysisDescriptionView {
        let present = self.analysis_present_words(photo);
        let unticked = self.analysis.unticked.get(&ignore_case_key(photo));
        let new_text = !self.analysis_text_fields(photo).is_empty();
        let Description {
            title,
            caption,
            keywords,
            technical,
            aesthetic,
            rating,
        } = result.description.clone();
        AnalysisDescriptionView {
            title,
            caption,
            keywords: keywords
                .into_iter()
                .map(|word| {
                    let key = ignore_case_key(&word);
                    AnalysisKeywordView {
                        ticked: unticked.is_none_or(|unticked| !unticked.contains(&key)),
                        present: present.contains(&key),
                        word,
                    }
                })
                .collect(),
            technical,
            aesthetic,
            rating,
            new_text,
            model: AnalysisModel::from_id(&result.model).map_or_else(
                || clean_text(&result.model, MAX_MODEL_CHARS),
                |model| model.name().to_owned(),
            ),
            date: clean_text(&result.at.chars().take(DATE_CHARS).collect::<String>(), DATE_CHARS),
            applied_keywords: result.applied_keywords,
            applied_rating: result.applied_rating,
        }
    }

    /// What a panel shows; `None` without a backend.
    pub fn analysis_view(&self) -> Option<AnalysisView> {
        self.analysis.setup.as_ref()?;
        let code = self.language();
        let file = self.analysis.settings.as_ref();
        let state = if let Some(run) = &self.analysis.running {
            AnalysisViewState::Running {
                done: run.done,
                total: run.items.len(),
                stage: analysis_texts::stage(
                    &code,
                    run.stage,
                    run.done.saturating_add(1).min(run.requests),
                    run.requests,
                ),
                spent: analysis_texts::money(&code, run.spent),
            }
        } else {
            match (file.map(|file| &file.settings), self.analysis.key) {
                (Some(settings), _) if !settings.enabled => AnalysisViewState::Off,
                (None, _) | (_, KeyState::Unknown) => AnalysisViewState::Loading,
                (_, KeyState::Problem(problem)) => {
                    AnalysisViewState::KeyProblem(analysis_texts::secret_problem(&code, problem))
                }
                (_, KeyState::Found(None)) => AnalysisViewState::NoKey {
                    help: analysis_texts::key_help(&code),
                    command: analysis_texts::KEY_COMMAND,
                },
                (Some(settings), KeyState::Found(Some(_))) => {
                    let count = self.analysis_describe_count();
                    let likely = estimate(AnalysisKind::Describe, settings.model, LONG_EDGE, count);
                    AnalysisViewState::Ready {
                        count,
                        model: settings.model,
                        price: analysis_texts::price_line(&code, likely),
                        limit: analysis_texts::money(&code, settings.limit_nano()),
                        month_limit: analysis_texts::month_limit(&code, settings.month_limit_nano()),
                        month: {
                            let mut lines = self.analysis_month_lines(&code);
                            if !lines.is_empty() {
                                lines.push(analysis_texts::month_note(&code));
                            }
                            lines
                        },
                    }
                }
            }
        };
        let photo = self.action_source().and_then(|path| {
            let result = self
                .analysis_result(&path)
                .map(|result| self.analysis_description(&path, result));
            let failure = self
                .analysis
                .failures
                .get(&ignore_case_key(&path))
                .map(|&failure| analysis_texts::item_failure(&code, failure));
            (result.is_some() || failure.is_some()).then_some(AnalysisPhotoView { path, result, failure })
        });
        let (comparison, summary) = match &self.analysis.comparison {
            Some(compared) => (
                compared
                    .comparison
                    .ranking
                    .iter()
                    .filter_map(|ranked| {
                        let path = compared.paths.get(ranked.photo)?.clone();
                        Some(AnalysisRow {
                            listed: self.catalog.find(&path).is_some(),
                            path,
                            reason: ranked.reason.clone(),
                            sent: ranked.photo.saturating_add(1),
                        })
                    })
                    .collect::<Vec<_>>(),
                compared.comparison.summary.clone(),
            ),
            None => (Vec::new(), String::new()),
        };
        // Of another folder, or all gone: nothing of it is shown.
        let (comparison, summary) = if comparison.iter().any(|row| row.listed) {
            (comparison, summary)
        } else {
            (Vec::new(), String::new())
        };
        let analysed = if self.analysis.last_run.len() > 1 {
            self.analysis
                .last_run
                .iter()
                .filter(|photo| self.analysis_result(photo).is_some())
                // The panel only asks whether there are several.
                .take(2)
                .count()
        } else {
            0
        };
        Some(AnalysisView {
            analysed,
            stored: !self.analysis.results.is_empty(),
            state,
            settings: file.map(|file| file.settings.clone()),
            damaged: file
                .is_some_and(|file| !file.is_writable())
                .then(|| analysis_texts::settings_damaged(&code)),
            photo,
            comparison,
            summary,
            note: joined(&[&self.analysis.note, &self.analysis.key_note]),
            results_problem: self.analysis.results_problem.clone(),
            key_rejected: self.analysis.key_rejected,
        })
    }
}
