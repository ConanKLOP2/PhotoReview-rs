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
use std::sync::atomic::{AtomicU64, Ordering};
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
    ApiProblem, ApiResponse, AuthorizedRequest, MessagesTransport, SendFailure, Verdict, judge, may_be_billed,
    request_id,
};
use pr_core::file_actions::undo::RewriteLog;
use pr_core::library::analysis_results::{AnalysisResults, StoredResult};
use pr_core::library::analysis_spending::{AnalysisSpending, MonthSpending, Reserved};
use pr_core::library::json_store::StoreError;
use pr_core::settings::analysis_settings::AnalysisSettingsFile;
use pr_core::sync::CancelToken;
use pr_core::text::eq_ignore_case;
use pr_core::time::DateTimeUtc;
use serde_json::Value;

use super::develop::EditLook;
use super::reduced_picture::{ReducedPictureError, ReducedPictureSource};
use super::zoom_detail::catch_job;
use crate::misc::app_log::AppLog;

/// Failed requests in a row after which a run stops.
const MAX_FAILURES_IN_A_ROW: u32 = 3;
const MAX_ERROR_TYPE_CHARS: usize = 40;
/// How often a booking is tried at once while another window holds the spending record.
const SETTLE_TRIES: u32 = 3;

/// What a run works with.
pub struct AnalysisBackend {
    pub transport: Arc<dyn MessagesTransport>,
    pub secrets: Arc<dyn SecretSource>,
    pub pictures: Arc<dyn ReducedPictureSource>,
    pub file_system: Arc<dyn FileSystem>,
    pub results: Arc<AnalysisResults>,
    /// What was spent, month by month. Nothing is sent that cannot be recorded there.
    pub spending: Arc<AnalysisSpending>,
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
    MonthLimitCents(u64),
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
            AnalysisSettingChange::MonthLimitCents(cents) => file.settings.month_limit_cents = cents,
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
    /// The window's own rewrites of photos: a photo it only rated meanwhile is still the one asked about.
    pub rewrites: RewriteLog,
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
    /// The user stopped the run while the answer was on its way.
    StoppedMaybeBilled,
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
    /// The next request does not fit the month limit.
    MonthLimit {
        month: MonthSpending,
        /// In nano-dollars.
        limit: u64,
        /// A request of this run was sent before.
        sent: bool,
    },
    /// The spending record cannot take a request, so it is not paid for.
    Spending {
        problem: ResultsProblem,
        /// A request of this run was sent before.
        sent: bool,
    },
    TooManyFailures,
    Panicked,
    /// The stored results cannot be read or written, so a paid description could not be kept.
    Results(ResultsProblem),
    /// A paid description could not be kept, and the next one would not be either.
    NotStored,
}

/// Why `analysis-results.json` cannot take a description, or `analysis-spending.json` a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ResultsProblem {
    Busy,
    Damaged,
    Newer,
    Unreadable,
}

impl ResultsProblem {
    pub(crate) fn of(error: &StoreError) -> Self {
        match error {
            StoreError::Busy => Self::Busy,
            StoreError::Damaged | StoreError::TooLarge => Self::Damaged,
            StoreError::Newer => Self::Newer,
            StoreError::Io(_) => Self::Unreadable,
        }
    }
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
    let RunInput {
        consent,
        held,
        rewrites,
    } = input;
    let job = consent.job().clone();
    let resolved = vec![false; job.items.len()];
    let mut run = Run {
        backend,
        cancel,
        report,
        consent,
        job,
        rewrites,
        resolved,
        done: 0,
        failed: 0,
        unknown: false,
        open: None,
        reservation: None,
        unbooked: Vec::new(),
        record_problem: None,
        sent: false,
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
    rewrites: RewriteLog,
    /// The photos whose outcome is told.
    resolved: Vec<bool>,
    done: usize,
    failed: usize,
    unknown: bool,
    /// The request that is authorized and not settled, and whether the transport was called for it.
    open: Option<(usize, bool)>,
    /// The month reservation of the open request.
    reservation: Option<Reservation>,
    /// Settled requests the spending record did not take yet.
    unbooked: Vec<Booking>,
    /// Why the spending record takes no booking; no further request is sent.
    record_problem: Option<ResultsProblem>,
    /// The transport was called.
    sent: bool,
    failures_in_a_row: u32,
}

/// The reservation of the open request, and what the consent had counted before it.
struct Reservation {
    id: String,
    before: u64,
}

struct Booking {
    id: String,
    sure: u64,
    at_most: u64,
}

/// An id no other request of any window has.
fn reservation_id(now: DateTimeUtc) -> String {
    static COUNTER: AtomicU64 = AtomicU64::new(0);
    let count = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{}-{}-{count}", std::process::id(), now.ticks())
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
        // Nothing is paid for that could not be kept. A comparison is not kept.
        if self.job.kind == AnalysisKind::Describe
            && let Err(error) = self.backend.results.check_writable()
        {
            // The error may name the file.
            AppLog::global().error("analysis results not usable, nothing sent", None);
            return Err(StopReason::Results(ResultsProblem::of(&error)));
        }
        let secret: Secret = self.backend.secrets.load(self.job.secret).map_err(StopReason::Secret)?;
        for request in 0..self.consent.requests() {
            if self.cancel.is_canceled() {
                return Err(StopReason::Canceled);
            }
            self.book();
            if let Some(problem) = self.record_problem {
                return Err(StopReason::Spending {
                    problem,
                    sent: self.sent,
                });
            }
            self.stage(request, RunStage::Preparing);
            let photos = match self.job.kind {
                AnalysisKind::Describe => request..request.saturating_add(1),
                AnalysisKind::Compare => 0..self.job.items.len(),
            };
            let Some(pictures) = self.prepare(photos.clone(), held)? else {
                continue;
            };
            let before = self.consent.spent();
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
            self.reserve(request, before)?;
            self.exchange(request, photos, &authorized)?;
        }
        Ok(())
    }

    /// The month limit as the settings are now. Settings that cannot be read may hold a lower one than the default.
    fn month_limit(&self) -> Result<Option<u64>, StopReason> {
        let file = self.backend.settings.load();
        if file.is_writable() {
            Ok(file.settings.month_limit_nano())
        } else {
            Err(StopReason::Off)
        }
    }

    fn over_month(&self, month: MonthSpending, limit: Option<u64>) -> StopReason {
        StopReason::MonthLimit {
            month,
            // Only a limit refuses.
            limit: limit.unwrap_or_default(),
            sent: self.sent,
        }
    }

    fn unrecorded(&self, error: &StoreError) -> StopReason {
        // The error may name the file.
        AppLog::global().error("analysis spending not recorded, run stopped", None);
        StopReason::Spending {
            problem: ResultsProblem::of(error),
            sent: self.sent,
        }
    }

    /// Records in the month what the consent has just reserved. When that fails, the request is not sent.
    fn reserve(&mut self, request: usize, before: u64) -> Result<(), StopReason> {
        let nano = self.consent.spent().saturating_sub(before);
        let now = self.backend.clock.utc_now();
        let id = reservation_id(now);
        let limit = match self.month_limit() {
            Ok(limit) => limit,
            Err(reason) => {
                self.settle(request, Billing::Nothing);
                return Err(reason);
            }
        };
        let reason = match self.backend.spending.reserve(&id, now, nano, limit) {
            Ok(Reserved::Yes) => {
                self.reservation = Some(Reservation { id, before });
                return Ok(());
            }
            Ok(Reserved::Refused(month)) => self.over_month(month, limit),
            Err(error) => self.unrecorded(&error),
        };
        self.settle(request, Billing::Nothing);
        Err(reason)
    }

    /// Records one more attempt of the open request. When that fails, it is not sent again.
    fn raise(&self, extra: u64) -> Result<(), StopReason> {
        let limit = self.month_limit()?;
        // The open request always has a reservation here.
        let id = self
            .reservation
            .as_ref()
            .map_or("", |reservation| reservation.id.as_str());
        match self.backend.spending.raise(id, extra, limit) {
            Ok(Reserved::Yes) => Ok(()),
            Ok(Reserved::Refused(month)) => Err(self.over_month(month, limit)),
            Err(error) => Err(self.unrecorded(&error)),
        }
    }

    /// Writes what is settled into the spending record. What another window keeps from it waits for the next call.
    fn book(&mut self) {
        let spending = &self.backend.spending;
        let mut problem = None;
        self.unbooked.retain(|booking| {
            let settle = || spending.settle(&booking.id, booking.sure, booking.at_most);
            let mut result = settle();
            for _ in 1..SETTLE_TRIES {
                if !matches!(result, Err(StoreError::Busy)) {
                    break;
                }
                result = settle();
            }
            match result {
                Ok(()) => false,
                Err(StoreError::Busy) => true,
                // The reservation stays in the record, as money that is not confirmed.
                Err(error) => {
                    AppLog::global().error("analysis spending not recorded", None);
                    problem = Some(ResultsProblem::of(&error));
                    false
                }
            }
        });
        self.record_problem = self.record_problem.or(problem);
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
            Some(stat) if stat != item.stat && !self.rewrites.is_rewrite_of(&item.path, item.stat, stat) => {
                Err(Some(ItemFailure::Changed))
            }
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
        // An earlier attempt may have been billed; it is counted already.
        let mut billed = false;
        loop {
            if self.cancel.is_canceled() {
                return self.abandon(request, photos, Billing::Nothing, billed, StopReason::Canceled);
            }
            // The user may have switched it off since the last send.
            if !self.allowed() {
                return self.abandon(request, photos, Billing::Nothing, billed, StopReason::Off);
            }
            self.stage(request, RunStage::Sending);
            self.open = Some((request, true));
            self.sent = true;
            let response = match self.backend.transport.send(authorized, self.cancel) {
                Ok(response) => response,
                Err(failure) => return self.unanswered(request, photos, failure, billed),
            };
            let perhaps = if may_be_billed(response.status) {
                Billing::Unknown
            } else {
                Billing::Nothing
            };
            match judge(&response, attempt) {
                Verdict::Answer => return self.answered(request, photos, &response),
                Verdict::Retry { after } => {
                    log_response(&response, None);
                    if perhaps == Billing::Unknown {
                        billed = true;
                        self.unknown = true;
                        let before = self.consent.spent();
                        let room = self.consent.bill_attempt(request);
                        (self.report)(RunEvent::Spent(self.consent.spent()));
                        if !room {
                            return self.abandon(request, photos, Billing::Nothing, billed, StopReason::Limit);
                        }
                        if let Err(reason) = self.raise(self.consent.spent().saturating_sub(before)) {
                            return self.abandon(request, photos, Billing::Nothing, billed, reason);
                        }
                    }
                    self.stage(
                        request,
                        RunStage::Waiting {
                            seconds: after.as_secs(),
                        },
                    );
                    if !self.backend.wait.wait(after, self.cancel) {
                        return self.abandon(request, photos, Billing::Nothing, billed, StopReason::Canceled);
                    }
                    attempt = attempt.saturating_add(1);
                }
                Verdict::SkipPhoto(problem) => {
                    log_response(&response, None);
                    let billing = match problem {
                        ApiProblem::ServerTimeout => Billing::Unknown,
                        _ => perhaps,
                    };
                    let failure = match problem {
                        ApiProblem::TooLarge => ItemFailure::TooLarge,
                        _ if billed || billing == Billing::Unknown => ItemFailure::MaybeBilled,
                        _ => ItemFailure::Busy,
                    };
                    self.settle(request, billing);
                    return self.lost(photos, failure);
                }
                Verdict::Stop(problem) => {
                    log_response(&response, None);
                    return self.abandon(request, photos, perhaps, billed, StopReason::Api(problem));
                }
            }
        }
    }

    /// Ends the open request without an answer and stops the run. A photo that may have been paid for says so.
    fn abandon(
        &mut self,
        request: usize,
        photos: Range<usize>,
        billing: Billing,
        billed: bool,
        reason: StopReason,
    ) -> Result<(), StopReason> {
        self.settle(request, billing);
        if billed || billing == Billing::Unknown {
            let failure = if reason == StopReason::Canceled {
                ItemFailure::StoppedMaybeBilled
            } else {
                ItemFailure::MaybeBilled
            };
            for index in photos {
                self.item(index, ItemOutcome::Failed(failure));
            }
        }
        Err(reason)
    }

    fn unanswered(
        &mut self,
        request: usize,
        photos: Range<usize>,
        failure: SendFailure,
        billed: bool,
    ) -> Result<(), StopReason> {
        match failure {
            SendFailure::NotSent => self.abandon(request, photos, Billing::Nothing, billed, StopReason::Offline),
            // A second try could be billed twice.
            SendFailure::MaybeSent | SendFailure::TooLarge => {
                self.settle(request, Billing::Unknown);
                self.lost(photos, ItemFailure::MaybeBilled)
            }
            SendFailure::Canceled { maybe_sent } => {
                let billing = if maybe_sent { Billing::Unknown } else { Billing::Nothing };
                self.abandon(request, photos, billing, billed, StopReason::Canceled)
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
                        stored: stored.is_ok(),
                    },
                );
                match stored {
                    // Another window lets go of the file by itself.
                    Ok(()) | Err(StoreError::Busy) => Ok(()),
                    Err(_) => {
                        AppLog::global().error("analysis result not saved, run stopped", None);
                        Err(StopReason::NotStored)
                    }
                }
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

    fn store(&self, index: usize, description: &Description, paid: Option<u64>) -> Result<(), StoreError> {
        let item = self.job.items.get(index).ok_or(StoreError::Damaged)?;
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
        self.backend.results.put(&[result])
    }

    fn settle(&mut self, request: usize, billing: Billing) {
        self.consent.settle(request, billing);
        self.unknown |= billing == Billing::Unknown;
        self.open = None;
        if let Some(Reservation { id, before }) = self.reservation.take() {
            let billed = self.consent.spent().saturating_sub(before);
            let sure = match billing {
                Billing::Used(usage) => cost(self.job.model, usage).min(billed),
                Billing::Nothing | Billing::Unknown => 0,
            };
            // The rest is the attempts that may have been billed.
            let at_most = billed.saturating_sub(sure);
            self.unbooked.push(Booking { id, sure, at_most });
            self.book();
        }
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

    fn end(mut self, mut stopped: Option<StopReason>) {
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
        // The last try for what another window kept from the record.
        self.book();
        let busy = (!self.unbooked.is_empty()).then_some(ResultsProblem::Busy);
        if let Some(problem) = self.record_problem.or(busy) {
            stopped = stopped.or(Some(StopReason::Spending {
                problem,
                sent: self.sent,
            }));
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
