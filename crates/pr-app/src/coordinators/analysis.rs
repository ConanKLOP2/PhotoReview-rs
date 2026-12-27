//! Rust-only, no C# counterpart: the worker side of one analysis run the user said yes to. It makes the reduced
//! pictures, sends one request at a time, retries, stops and keeps the descriptions. Every part that touches the
//! outside is injected. [`run`] is the only code of this crate that calls [`MessagesTransport::send`].
//!
//! Logs hold no path, text, header or body (see [`request_log_line`]).

use std::fmt;
use std::io;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use pr_core::abstractions::{Clock, FileSystem};
use pr_core::analysis::AnswerLanguage;
use pr_core::analysis::answer::{Answer, AnswerProblem, Comparison, Description, parse};
use pr_core::analysis::consent::{
    AnalysisConsent, AnalysisItem, AnalysisJob, Billing, ConsentRefusal, PreparedPicture,
};
use pr_core::analysis::models::{AnalysisKind, AnalysisModel, LONG_EDGE, Usage, cost};
use pr_core::analysis::secret::{Secret, SecretProblem, SecretSource};
use pr_core::analysis::transport::{
    ApiProblem, ApiResponse, AuthorizedRequest, MessagesTransport, SendFailure, Verdict, judge, request_id,
};
use pr_core::library::analysis_results::{AnalysisResults, StoredResult};
use pr_core::settings::analysis_settings::AnalysisSettingsFile;
use pr_core::sync::CancelToken;
use pr_core::text::eq_ignore_case;
use serde_json::Value;

use super::develop::EditLook;
use super::reduced_picture::{ReducedPictureError, ReducedPictureSource};
use super::zoom_detail::catch_job;
use crate::misc::app_log::AppLog;

/// Failed requests in a row after which a run stops.
const MAX_FAILURES_IN_A_ROW: u32 = 3;
const MAX_ERROR_TYPE_CHARS: usize = 40;

/// What a run works with.
pub struct AnalysisBackend {
    pub transport: Arc<dyn MessagesTransport>,
    pub secrets: Arc<dyn SecretSource>,
    pub pictures: Arc<dyn ReducedPictureSource>,
    pub file_system: Arc<dyn FileSystem>,
    pub results: Arc<AnalysisResults>,
    pub settings: Arc<dyn AnalysisSettingsStore>,
    pub clock: Arc<dyn Clock>,
    pub wait: Arc<dyn AnalysisWait>,
}

impl fmt::Debug for AnalysisBackend {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AnalysisBackend").finish_non_exhaustive()
    }
}

/// The analysis settings as a run and the settings dialog see them.
pub trait AnalysisSettingsStore: Send + Sync {
    fn load(&self) -> AnalysisSettingsFile;

    /// Applies one change to the settings as they are now and saves them.
    ///
    /// # Errors
    /// `PermissionDenied` for a file that must be left as it is, else what the write gives.
    fn change(&self, change: &AnalysisSettingChange) -> io::Result<AnalysisSettingsFile>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AnalysisSettingChange {
    Enabled(bool),
    Model(AnalysisModel),
    RunLimitCents(u32),
}

/// The settings in `analysis-settings.json`, read afresh on every call. No call belongs on the UI thread.
pub struct FileAnalysisSettings {
    file_system: Arc<dyn FileSystem>,
    path: PathBuf,
}

impl FileAnalysisSettings {
    /// `path`: `AppPaths::analysis_settings_file`.
    pub fn new(file_system: Arc<dyn FileSystem>, path: PathBuf) -> Self {
        Self { file_system, path }
    }
}

impl fmt::Debug for FileAnalysisSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileAnalysisSettings").finish_non_exhaustive()
    }
}

impl AnalysisSettingsStore for FileAnalysisSettings {
    fn load(&self) -> AnalysisSettingsFile {
        AnalysisSettingsFile::load(&*self.file_system, &self.path)
    }

    fn change(&self, change: &AnalysisSettingChange) -> io::Result<AnalysisSettingsFile> {
        let mut file = self.load();
        match *change {
            AnalysisSettingChange::Enabled(enabled) => file.settings.enabled = enabled,
            AnalysisSettingChange::Model(model) => file.settings.model = model,
            AnalysisSettingChange::RunLimitCents(cents) => file.settings.run_limit_cents = cents,
        }
        file.save(&*self.file_system, &self.path)?;
        // As saved: a limit that is not listed was written as a listed one.
        Ok(self.load())
    }
}

/// The wait before a request is sent again.
pub trait AnalysisWait: Send + Sync {
    /// Waits for `time`; `false` when the run was cancelled.
    fn wait(&self, time: Duration, cancel: &CancelToken) -> bool;
}

/// The production [`AnalysisWait`]: it wakes as soon as the token is cancelled.
#[derive(Clone, Copy, Debug, Default)]
pub struct TokenWait;

impl AnalysisWait for TokenWait {
    fn wait(&self, time: Duration, cancel: &CancelToken) -> bool {
        !cancel.wait_timeout(time)
    }
}

#[derive(Debug)]
pub struct RunInput {
    pub consent: AnalysisConsent,
    /// The looks the window shows, by path; they win over the saved edits.
    pub held: Vec<(String, EditLook)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RunStage {
    Preparing,
    Sending,
    Waiting { seconds: u64 },
}

/// What a run tells while it works. `index` is the position of a photo in the job.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RunEvent {
    Stage {
        request: usize,
        stage: RunStage,
    },
    Item {
        index: usize,
        outcome: ItemOutcome,
    },
    Compared(Comparison),
    /// What the settled requests cost so far, in nano-dollars.
    Spent(u64),
    /// Always the last event.
    Ended(RunEnd),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ItemOutcome {
    Described {
        description: Description,
        /// In nano-dollars; `None` when the answer did not say what it used.
        cost: Option<u64>,
        /// `false` when the description could not be kept.
        stored: bool,
    },
    Failed(ItemFailure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ItemFailure {
    Changed,
    Missing,
    EditNotDrawable,
    Unreadable,
    Refused,
    CutOff,
    BadAnswer,
    TooLarge,
    Busy,
    MaybeBilled,
    NotTried,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunEnd {
    /// Photos, as `failed` and `not_tried` are.
    pub done: usize,
    pub failed: usize,
    pub not_tried: usize,
    /// In nano-dollars.
    pub spent: u64,
    /// `false` when a request may have been billed with an amount that is not known; it counts with its most.
    pub spent_is_exact: bool,
    pub stopped: Option<StopReason>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StopReason {
    Canceled,
    Off,
    Secret(SecretProblem),
    Api(ApiProblem),
    Offline,
    Limit,
    TooManyFailures,
    Panicked,
}

/// The one line logged for a response: status, error type, request id and token counts, nothing else of it.
pub fn request_log_line(response: &ApiResponse, usage: Option<Usage>) -> String {
    // A good answer is about photos and is not looked into here.
    let body = match response.status {
        200 => Value::Null,
        _ => serde_json::from_slice(&response.body).unwrap_or(Value::Null),
    };
    let kind: String = body
        .pointer("/error/type")
        .and_then(Value::as_str)
        .unwrap_or("")
        .chars()
        .filter(|&c| c.is_ascii_alphabetic() || c == '_')
        .take(MAX_ERROR_TYPE_CHARS)
        .collect();
    let kind = if kind.is_empty() { "-" } else { kind.as_str() };
    let id = request_id(response);
    let usage = usage.unwrap_or_default();
    format!(
        "analysis request status={} type={kind} id={} in={} out={}",
        response.status,
        id.as_deref().unwrap_or("-"),
        usage.input_tokens,
        usage.output_tokens
    )
}

fn log_response(response: &ApiResponse, usage: Option<Usage>) {
    AppLog::global().info(&request_log_line(response, usage));
}

/// Does the job the user said yes to. It blocks: call it on a worker. `report` is called on the same thread.
pub fn run(input: RunInput, backend: &AnalysisBackend, cancel: &CancelToken, report: &dyn Fn(RunEvent)) {
    let RunInput { consent, held } = input;
    let job = consent.job().clone();
    let resolved = vec![false; job.items.len()];
    let mut run = Run {
        backend,
        cancel,
        report,
        consent,
        job,
        resolved,
        done: 0,
        failed: 0,
        unknown: false,
        open: None,
        failures_in_a_row: 0,
    };
    // The panic text may name files, so it is not logged here.
    let stopped = catch_job(
        || run.work(&held).err(),
        |_| {
            AppLog::global().error("analysis run panicked", None);
            Some(StopReason::Panicked)
        },
    );
    run.end(stopped);
}

struct Run<'a> {
    backend: &'a AnalysisBackend,
    cancel: &'a CancelToken,
    report: &'a dyn Fn(RunEvent),
    consent: AnalysisConsent,
    job: AnalysisJob,
    /// The photos whose outcome is told.
    resolved: Vec<bool>,
    done: usize,
    failed: usize,
    unknown: bool,
    /// The request that is authorized and not settled, and whether the transport was called for it.
    open: Option<(usize, bool)>,
    failures_in_a_row: u32,
}

impl Run<'_> {
    /// The settings as they are now still allow this job.
    fn allowed(&self) -> bool {
        let settings = self.backend.settings.load().settings;
        settings.enabled && settings.model == self.job.model
    }

    fn work(&mut self, held: &[(String, EditLook)]) -> Result<(), StopReason> {
        if !self.allowed() {
            return Err(StopReason::Off);
        }
        let secret: Secret = self.backend.secrets.load(self.job.secret).map_err(StopReason::Secret)?;
        for request in 0..self.consent.requests() {
            if self.cancel.is_canceled() {
                return Err(StopReason::Canceled);
            }
            self.stage(request, RunStage::Preparing);
            let photos = match self.job.kind {
                AnalysisKind::Describe => request..request.saturating_add(1),
                AnalysisKind::Compare => 0..self.job.items.len(),
            };
            let Some(pictures) = self.prepare(photos.clone(), held)? else {
                continue;
            };
            let authorized = match self.consent.authorize(request, pictures, &secret) {
                Ok(authorized) => authorized,
                Err(ConsentRefusal::LimitReached) => return Err(StopReason::Limit),
                Err(_) => {
                    for index in photos {
                        self.item(index, ItemOutcome::Failed(ItemFailure::Changed));
                    }
                    continue;
                }
            };
            self.open = Some((request, false));
            self.exchange(request, photos, &authorized)?;
        }
        Ok(())
    }

    /// The pictures of one request; `None` when one of them failed, which is then told.
    fn prepare(
        &mut self,
        photos: Range<usize>,
        held: &[(String, EditLook)],
    ) -> Result<Option<Vec<PreparedPicture>>, StopReason> {
        let mut pictures = Vec::with_capacity(photos.len());
        for index in photos {
            if self.cancel.is_canceled() {
                return Err(StopReason::Canceled);
            }
            match self.picture(index, held) {
                Ok(picture) => pictures.push(picture),
                Err(None) => return Err(StopReason::Canceled),
                Err(Some(failure)) => {
                    self.item(index, ItemOutcome::Failed(failure));
                    return Ok(None);
                }
            }
        }
        Ok(Some(pictures))
    }

    /// The error is `None` when the run was cancelled.
    fn picture(&self, index: usize, held: &[(String, EditLook)]) -> Result<PreparedPicture, Option<ItemFailure>> {
        let item = self.job.items.get(index).ok_or(Some(ItemFailure::Changed))?;
        self.unchanged(item)?;
        let look = held
            .iter()
            .find(|(path, _)| eq_ignore_case(path, &item.path))
            .map(|(_, look)| look.clone());
        let longest_side = i32::try_from(LONG_EDGE).unwrap_or(i32::MAX);
        let picture = self
            .backend
            .pictures
            .render(&item.path, look, longest_side, self.cancel)
            .map_err(|error| match error {
                ReducedPictureError::Canceled => None,
                ReducedPictureError::Missing => Some(ItemFailure::Missing),
                ReducedPictureError::Unreadable(_) => Some(ItemFailure::Unreadable),
                // Never the photo without its edit.
                ReducedPictureError::EditUnreadable | ReducedPictureError::EditNotDrawable(_) => {
                    Some(ItemFailure::EditNotDrawable)
                }
            })?;
        // The file may have changed while it was read.
        self.unchanged(item)?;
        let (Ok(width), Ok(height)) = (u32::try_from(picture.width), u32::try_from(picture.height)) else {
            return Err(Some(ItemFailure::Unreadable));
        };
        Ok(PreparedPicture {
            path: item.path.clone(),
            stat: item.stat,
            jpeg: picture.jpeg,
            width,
            height,
        })
    }

    fn unchanged(&self, item: &AnalysisItem) -> Result<(), Option<ItemFailure>> {
        match self.backend.file_system.get_file_stat(Path::new(&item.path)) {
            None => Err(Some(ItemFailure::Missing)),
            Some(stat) if stat != item.stat => Err(Some(ItemFailure::Changed)),
            Some(_) => Ok(()),
        }
    }

    /// Sends one authorized request until it is answered, given up or the run stops.
    fn exchange(
        &mut self,
        request: usize,
        photos: Range<usize>,
        authorized: &AuthorizedRequest,
    ) -> Result<(), StopReason> {
        let mut attempt = 0_u32;
        loop {
            if self.cancel.is_canceled() {
                self.settle(request, Billing::Nothing);
                return Err(StopReason::Canceled);
            }
            // The user may have switched it off since the last send.
            if !self.allowed() {
                self.settle(request, Billing::Nothing);
                return Err(StopReason::Off);
            }
            self.stage(request, RunStage::Sending);
            self.open = Some((request, true));
            let response = match self.backend.transport.send(authorized, self.cancel) {
                Ok(response) => response,
                Err(failure) => return self.unanswered(request, photos, failure),
            };
            match judge(&response, attempt) {
                Verdict::Answer => return self.answered(request, photos, &response),
                Verdict::Retry { after } => {
                    log_response(&response, None);
                    self.stage(
                        request,
                        RunStage::Waiting {
                            seconds: after.as_secs(),
                        },
                    );
                    if !self.backend.wait.wait(after, self.cancel) {
                        self.settle(request, Billing::Nothing);
                        return Err(StopReason::Canceled);
                    }
                    attempt = attempt.saturating_add(1);
                }
                Verdict::SkipPhoto(problem) => {
                    log_response(&response, None);
                    let (billing, failure) = match problem {
                        ApiProblem::TooLarge => (Billing::Nothing, ItemFailure::TooLarge),
                        ApiProblem::ServerTimeout => (Billing::Unknown, ItemFailure::MaybeBilled),
                        _ => (Billing::Nothing, ItemFailure::Busy),
                    };
                    self.settle(request, billing);
                    return self.lost(photos, failure);
                }
                Verdict::Stop(problem) => {
                    log_response(&response, None);
                    self.settle(request, Billing::Nothing);
                    return Err(StopReason::Api(problem));
                }
            }
        }
    }

    fn unanswered(&mut self, request: usize, photos: Range<usize>, failure: SendFailure) -> Result<(), StopReason> {
        match failure {
            SendFailure::NotSent => {
                self.settle(request, Billing::Nothing);
                Err(StopReason::Offline)
            }
            // A second try could be billed twice.
            SendFailure::MaybeSent | SendFailure::TooLarge => {
                self.settle(request, Billing::Unknown);
                self.lost(photos, ItemFailure::MaybeBilled)
            }
            SendFailure::Canceled { maybe_sent } => {
                if maybe_sent {
                    self.settle(request, Billing::Unknown);
                    for index in photos {
                        self.item(index, ItemOutcome::Failed(ItemFailure::MaybeBilled));
                    }
                } else {
                    self.settle(request, Billing::Nothing);
                }
                Err(StopReason::Canceled)
            }
        }
    }

    fn answered(&mut self, request: usize, photos: Range<usize>, response: &ApiResponse) -> Result<(), StopReason> {
        let parsed = parse(self.job.kind, photos.len(), &response.body);
        log_response(response, parsed.usage);
        let model = self.job.model;
        let paid = parsed.usage.map(|usage| cost(model, usage));
        self.settle(request, parsed.usage.map_or(Billing::Unknown, Billing::Used));
        match parsed.result {
            Ok(Answer::Description(description)) => {
                let index = photos.start;
                let stored = self.store(index, &description, paid);
                self.failures_in_a_row = 0;
                self.item(
                    index,
                    ItemOutcome::Described {
                        description,
                        cost: paid,
                        stored,
                    },
                );
                Ok(())
            }
            Ok(Answer::Comparison(comparison)) => {
                self.failures_in_a_row = 0;
                for index in photos {
                    if let Some(resolved) = self.resolved.get_mut(index) {
                        *resolved = true;
                        self.done = self.done.saturating_add(1);
                    }
                }
                (self.report)(RunEvent::Compared(comparison));
                Ok(())
            }
            Err(problem) => {
                let failure = match problem {
                    AnswerProblem::Refused => ItemFailure::Refused,
                    AnswerProblem::CutOff => ItemFailure::CutOff,
                    AnswerProblem::SchemaNotKept | AnswerProblem::OtherStop | AnswerProblem::Unreadable => {
                        ItemFailure::BadAnswer
                    }
                };
                self.lost(photos, failure)
            }
        }
    }

    /// A request that reached the server, or may have, gave nothing.
    fn lost(&mut self, photos: Range<usize>, failure: ItemFailure) -> Result<(), StopReason> {
        for index in photos {
            self.item(index, ItemOutcome::Failed(failure));
        }
        self.failures_in_a_row = self.failures_in_a_row.saturating_add(1);
        if self.failures_in_a_row >= MAX_FAILURES_IN_A_ROW {
            Err(StopReason::TooManyFailures)
        } else {
            Ok(())
        }
    }

    fn store(&self, index: usize, description: &Description, paid: Option<u64>) -> bool {
        let Some(item) = self.job.items.get(index) else {
            return false;
        };
        let language = match self.job.language {
            AnswerLanguage::English => "en",
            AnswerLanguage::Vietnamese => "vi",
        };
        let result = StoredResult {
            path: item.path.clone(),
            length: item.stat.length,
            modified: item.stat.last_write_utc.to_json(),
            model: self.job.model.id().to_owned(),
            at: self.backend.clock.utc_now().to_json(),
            language: language.to_owned(),
            description: description.clone(),
            cost: paid.unwrap_or(0),
            applied_keywords: false,
            applied_rating: false,
        };
        self.backend.results.put(&[result]).is_ok()
    }

    fn settle(&mut self, request: usize, billing: Billing) {
        self.consent.settle(request, billing);
        self.unknown |= billing == Billing::Unknown;
        self.open = None;
        (self.report)(RunEvent::Spent(self.consent.spent()));
    }

    fn stage(&self, request: usize, stage: RunStage) {
        (self.report)(RunEvent::Stage { request, stage });
    }

    fn item(&mut self, index: usize, outcome: ItemOutcome) {
        match outcome {
            ItemOutcome::Described { .. } => self.done = self.done.saturating_add(1),
            ItemOutcome::Failed(ItemFailure::NotTried) => {}
            ItemOutcome::Failed(_) => self.failed = self.failed.saturating_add(1),
        }
        if let Some(resolved) = self.resolved.get_mut(index) {
            *resolved = true;
        }
        (self.report)(RunEvent::Item { index, outcome });
    }

    fn end(mut self, stopped: Option<StopReason>) {
        // Only a panic leaves a request open.
        if let Some((request, called)) = self.open {
            self.settle(request, if called { Billing::Unknown } else { Billing::Nothing });
            if called {
                let photos = match self.job.kind {
                    AnalysisKind::Describe => request..request.saturating_add(1),
                    AnalysisKind::Compare => 0..self.job.items.len(),
                };
                for index in photos {
                    self.item(index, ItemOutcome::Failed(ItemFailure::MaybeBilled));
                }
            }
        }
        let left: Vec<usize> = self
            .resolved
            .iter()
            .enumerate()
            .filter_map(|(index, resolved)| (!resolved).then_some(index))
            .collect();
        let not_tried = left.len();
        for index in left {
            self.item(index, ItemOutcome::Failed(ItemFailure::NotTried));
        }
        (self.report)(RunEvent::Ended(RunEnd {
            done: self.done,
            failed: self.failed,
            not_tried,
            spent: self.consent.spent(),
            spent_is_exact: !self.unknown,
            stopped,
        }));
    }
}
