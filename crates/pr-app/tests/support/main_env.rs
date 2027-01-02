//! The whole-window fixture: a real `MainViewModel` over real coordinators, a real presenter over a fake
//! decoder, real (tiny) files under a `TempRoot`, and test doubles for everything that blocks or is native.
//!
//! Deterministic (AGENTS.md "Tests"): coordinator jobs queue in [`ManualRunner`] and run only when the test says so
//! ([`MainEnv::settle`]); waits are bounded by [`TIMEOUT`], never a sleep.

// Each test binary uses a different subset of this fixture.
#![allow(dead_code)]

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::thread::ThreadId;
use std::time::{Duration, Instant};

use pr_app::coordinators::duplicate_cleanup::{
    DuplicateCleanupController, DuplicateCleanupDeps, DuplicateCleanupEvent,
};
use pr_app::coordinators::file_action_gate::FileActionGate;
use pr_app::coordinators::file_actions::recycle::{FileActionController, FileActionDeps, TextSource};
use pr_app::coordinators::folder_load::state::{FolderLoadCoordinator, FolderLoadDeps, WorkerLane, WorkerPort};
use pr_app::coordinators::presenter::state::{ImageChange, ImagePresenter, ImagePresenterDeps};
use pr_app::coordinators::sibling_navigator::SiblingFolderNavigator;
use pr_app::coordinators::traits::{
    FileActionServiceExecutor, IFileActionExecutor, IFolderPicker, IPreloadController, IPresentationSink,
};
use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner, CompletionInbox};
use pr_app::misc::file_hash::FileHasher;
use pr_app::viewmodels::compare::CompareViewModel;
use pr_app::viewmodels::format::context::FormatContext;
use pr_app::viewmodels::main::{
    ChangeSet, FormatContextSource, MainEvent, MainViewModel, MainViewModelDeps, PresentationBridge, SettingsSource,
    ViewerHandle, remember_move_copy_folder,
};
use pr_app::viewmodels::viewer_state::ViewerState;
use pr_core::abstractions::{
    BatchReviewItem, DialogService, ExplorerOrderProvider, FileSystem, FormLogic, FormValues, Log, RecycleBin,
    RestoreSession, SettingsTarget, SkippedEntry, SystemClock,
};
use pr_core::app_paths::AppPaths;
use pr_core::catalog::explorer_types::{
    ExplorerGroupState, ExplorerOrderStatus, ExplorerQueryProgress, ExplorerViewSnapshot,
};
use pr_core::catalog::generation::GenerationClock;
use pr_core::catalog::natural_cmp::ManagedNaturalComparer;
use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::diagnostics::metrics::ReviewMetrics;
use pr_core::edit::export_settings::{ExportDialogRequest, ExportDialogResult};
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::service::FileActionService;
use pr_core::file_actions::undo::{EnglishUndoTexts, FileActionGate as ServiceGate, MoveOverride, UndoService};
use pr_core::instance::ownership::{FolderOpenDecision, FolderOwnership, FolderOwnershipError};
use pr_core::io::navigation_stat::NavigationStatWorker;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::model::{FileOperationType, ImageSortMode, LoadingMode};
use pr_core::session::store::SessionStore;
use pr_core::session::writer::{Completion, DebounceTimer, RunningTimer, SessionWriter, TimerError, TimerOutcome};
use pr_core::settings::app_settings::{AppSettings, EnglishSettingsTexts};
use pr_core::settings::shortcuts::ReviewAction;
use pr_core::settings::store::SettingsStore;
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_imaging::cache_key::ImageCacheKey;
use pr_imaging::decode_types::{DecodeBox, PlatformImage};
use pr_imaging::decoder_traits::ImageDecoder;
use pr_imaging::preload::scheduler::RunHandle;
use pr_imaging::service::{PreviewImageService, PreviewServiceConfig};
use pr_test_support::{QueuedUiScheduler, RecordingLog, TempRoot};

use crate::file_action_fakes::EnglishTexts;

use super::presenter_fakes::{FakeHasher, FormatFixture, build_thumbnail_cache};
use super::preview_fakes::{FakePayloadCodec, GIB, PixelsCodec, SizedDecoder, TIMEOUT, lock};

// ---- worker queue -----------------------------------------------------------------------------------------------------------

/// A [`BackgroundRunner`] that queues every job (tagged with the name it was submitted under, or the worker lane) until the test runs it.
#[derive(Default)]
pub struct ManualRunner {
    jobs: Mutex<VecDeque<(String, BackgroundJob)>>,
}

impl std::fmt::Debug for ManualRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ManualRunner")
            .field("pending", &self.pending())
            .finish()
    }
}

impl ManualRunner {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn push(&self, tag: String, job: BackgroundJob) {
        lock(&self.jobs).push_back((tag, job));
    }

    pub fn pending(&self) -> usize {
        lock(&self.jobs).len()
    }

    /// Number of queued jobs with this tag (`"Scan"`, `"Explorer"`, `"Probe"`, `"FileAction"`, `"Hashing"`, `"CacheClear"`, or a runner name).
    pub fn count_of(&self, tag: &str) -> usize {
        lock(&self.jobs).iter().filter(|(t, _)| t == tag).count()
    }

    /// Runs the OLDEST queued job with this tag on the calling thread; false when there is none.
    pub fn run_tagged(&self, tag: &str) -> bool {
        let job = {
            let mut jobs = lock(&self.jobs);
            let at = jobs.iter().position(|(t, _)| t == tag);
            at.and_then(|at| jobs.remove(at)).map(|(_, job)| job)
        };
        match job {
            Some(job) => {
                job();
                true
            }
            None => false,
        }
    }

    /// Removes the oldest queued job with this tag, for a test that runs it on a thread of its own.
    pub fn take_tagged(&self, tag: &str) -> Option<BackgroundJob> {
        let mut jobs = lock(&self.jobs);
        let at = jobs.iter().position(|(t, _)| t == tag)?;
        jobs.remove(at).map(|(_, job)| job)
    }

    /// Runs the queued job number `index` (0 = oldest) on the calling thread.
    pub fn run_at(&self, index: usize) -> bool {
        let job = lock(&self.jobs).remove(index).map(|(_, job)| job);
        match job {
            Some(job) => {
                job();
                true
            }
            None => false,
        }
    }

    /// Index of the oldest queued job whose tag is not in `hold`.
    pub fn position_not_in(&self, hold: &[&str]) -> Option<usize> {
        lock(&self.jobs)
            .iter()
            .position(|(tag, _)| !hold.contains(&tag.as_str()))
    }

    /// Runs every queued job, oldest first, including the ones they queue. Returns how many ran.
    pub fn run_all(&self) -> usize {
        let mut ran = 0;
        loop {
            let job = lock(&self.jobs).pop_front().map(|(_, job)| job);
            let Some(job) = job else { return ran };
            job();
            ran += 1;
        }
    }
}

impl BackgroundRunner for ManualRunner {
    fn run(&self, name: &'static str, job: BackgroundJob) {
        self.push(name.to_owned(), job);
    }
}

/// The `WorkerPort` of one coordinator: queues the job under its lane name and, when it runs, sends the wrapped event into the
/// view model's inbox (what `MainWorkerPort` does in production, but lane-aware so a test can hold one lane back).
pub struct LanePort<E> {
    runner: Arc<ManualRunner>,
    inbox: CompletionInbox<MainEvent>,
    wrap: fn(E) -> MainEvent,
}

impl<E> LanePort<E> {
    pub fn new(runner: Arc<ManualRunner>, inbox: CompletionInbox<MainEvent>, wrap: fn(E) -> MainEvent) -> Self {
        Self { runner, inbox, wrap }
    }
}

impl<E: Send + 'static> WorkerPort<E> for LanePort<E> {
    fn submit(&self, lane: WorkerLane, job: Box<dyn FnOnce() -> E + Send>) {
        let inbox = self.inbox.clone();
        let wrap = self.wrap;
        self.runner
            .push(format!("{lane:?}"), Box::new(move || inbox.send(wrap(job()))));
    }
}

// ---- presentation sink ------------------------------------------------------------------------------------------------------

/// What the sink saw (for the tests that count presentations).
#[derive(Debug, Default)]
pub struct SinkSeen {
    pub images: usize,
    pub statuses: Vec<String>,
    pub presented: Vec<String>,
}

type InitialViewAction = Box<dyn FnMut(&PresentationBridge)>;
pub type InitialViewCallback = Box<dyn FnMut(&PresentationBridge, &AppSettings)>;

/// Production's `WpfPresentationSink` wiring in miniature: the image and status callbacks feed the [`PresentationBridge`].
pub struct BridgeSink {
    bridge: PresentationBridge,
    seen: Arc<Mutex<SinkSeen>>,
    initial_view: Option<InitialViewAction>,
}

impl IPresentationSink for BridgeSink {
    fn set_current_image(&mut self, image: Option<PlatformImage>, is_file_change: bool, change: &ImageChange<'_>) {
        if image.is_some() {
            lock(&self.seen).images += 1;
        }
        self.bridge.on_set_current_image(change, is_file_change);
    }

    fn take_viewer_zoom_change(&mut self) -> Option<Option<f64>> {
        self.bridge.take_viewer_zoom_change()
    }

    fn set_status_text(&mut self, status: &str) {
        lock(&self.seen).statuses.push(status.to_owned());
        self.bridge.on_set_status_text();
    }

    fn apply_initial_view_mode(&mut self) {
        if let Some(apply) = self.initial_view.as_mut() {
            apply(&self.bridge);
        }
    }

    fn on_presented(&mut self, path: &str) {
        lock(&self.seen).presented.push(path.to_owned());
    }

    fn trace_presented(&mut self, _token: i64, _kind: &str, _assigned_timestamp: i64) {}
}

// ---- format -----------------------------------------------------------------------------------------------------------------

/// The texts for the view model (English unless the test starts in Vietnamese or switches); local time = UTC (the tests compare
/// invariant text). The language can be switched while the view model lives (ADR 0006).
pub struct TestFormat {
    fixture: std::sync::RwLock<FormatFixture>,
}

impl TestFormat {
    /// The live language switch of the tests.
    pub fn use_language(&self, vietnamese: bool) {
        let fixture = if vietnamese {
            FormatFixture::vietnamese()
        } else {
            FormatFixture::new()
        };
        *self.fixture.write().unwrap_or_else(std::sync::PoisonError::into_inner) = fixture;
    }
}

impl FormatContextSource for TestFormat {
    fn with_context(&self, run: &mut dyn FnMut(&FormatContext<'_>)) {
        run(&self
            .fixture
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .ctx());
    }

    fn to_local_time(&self, utc: DateTimeUtc) -> DateTimeUtc {
        utc
    }
}

// ---- explorer ---------------------------------------------------------------------------------------------------------------

/// Explorer provider: `NativeViewUnavailable` unless the test gave an order.
#[derive(Default)]
pub struct FakeExplorer {
    order: Mutex<Option<Vec<String>>>,
    queries: AtomicUsize,
}

impl std::fmt::Debug for FakeExplorer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeExplorer").finish_non_exhaustive()
    }
}

impl FakeExplorer {
    pub fn set_order(&self, order: Vec<String>) {
        *lock(&self.order) = Some(order);
    }

    pub fn queries(&self) -> usize {
        self.queries.load(Ordering::SeqCst)
    }
}

impl ExplorerOrderProvider for FakeExplorer {
    fn try_get_snapshot_progressive(
        &self,
        folder: &Path,
        _timeout: Duration,
        _progress: Option<&(dyn Fn(ExplorerQueryProgress) + Sync)>,
        _batch_size: usize,
        _cancel: &CancelToken,
    ) -> ExplorerViewSnapshot {
        self.queries.fetch_add(1, Ordering::SeqCst);
        let order = lock(&self.order).clone();
        ExplorerViewSnapshot {
            folder: folder.to_string_lossy().into_owned(),
            ordered_paths: order.clone().unwrap_or_default(),
            sort_columns: Vec::new(),
            group_state: ExplorerGroupState::None,
            status: if order.is_some() {
                ExplorerOrderStatus::Available
            } else {
                ExplorerOrderStatus::NativeViewUnavailable
            },
            reason: None,
            captured_utc: DateTimeUtc::now(),
        }
    }
}

// ---- dialogs and picker -----------------------------------------------------------------------------------------------------

type SettingsHook = Box<dyn FnMut(SettingsTarget) -> bool + Send>;

/// What a form dialog "open" with this title and logic answers.
pub type FormHook = Box<dyn FnMut(&str, &dyn FormLogic) -> Option<FormValues> + Send>;

/// A scripted [`DialogService`] that records every call.
pub type EditorChoiceCall = (Vec<pr_core::settings::external_editors::ExternalEditor>, Option<String>);

pub struct TestDialog {
    /// How a form dialog is left; without one it is cancelled.
    pub on_form: Mutex<Option<FormHook>>,
    pub added_editor: Mutex<Option<pr_core::settings::external_editors::ExternalEditor>>,
    pub editor_initials: Mutex<Vec<Option<PathBuf>>>,
    pub chosen_editor: Mutex<Option<String>>,
    pub editor_choices: Mutex<Vec<EditorChoiceCall>>,
    pub confirm_answer: AtomicBool,
    /// Runs while a confirmation is "open" (the nested loop of the C# dialog): it may change what the shared clock says.
    pub on_confirm: Mutex<Option<Box<dyn FnMut() + Send>>>,
    pub confirmations: Mutex<Vec<(String, String)>>,
    pub errors: Mutex<Vec<(String, String)>>,
    pub messages: Mutex<Vec<(String, String)>>,
    pub picked: Mutex<Option<PathBuf>>,
    /// What the file dialog answers.
    pub picked_file: Mutex<Option<PathBuf>>,
    pub pick_initials: Mutex<Vec<Option<PathBuf>>>,
    pub on_settings: Mutex<Option<SettingsHook>>,
    pub settings_targets: Mutex<Vec<SettingsTarget>>,
    pub batch_review_answer: AtomicBool,
    /// Runs while the batch review is open (the nested loop of the C# dialog).
    pub on_batch_review: Mutex<Option<Box<dyn FnMut() + Send>>>,
    pub batch_reviews: Mutex<Vec<Vec<BatchReviewItem>>>,
    pub benchmark_folders: Mutex<Vec<Option<PathBuf>>>,
    pub skipped_shown: Mutex<Vec<Vec<SkippedEntry>>>,
    pub recovery_shown: AtomicUsize,
    pub diagnostics_shown: AtomicUsize,
    /// What the one-line name box answers; `None` is Cancel.
    pub text_answer: Mutex<Option<String>>,
    /// `prompt_text` answers a blank box as a cancel, as the real one does. Off by default.
    pub blank_is_cancel: AtomicBool,
    /// `(title, initial)` of each time it was shown.
    pub text_prompts: Mutex<Vec<(String, String)>>,
    /// How the export options dialog is left; `None` is Cancel with nothing changed.
    pub export_answer: Mutex<Option<ExportDialogResult>>,
    pub export_requests: Mutex<Vec<ExportDialogRequest>>,
    /// What an option form answers; `None` is Cancel.
    pub form_answer: Mutex<Option<FormValues>>,
    /// The title of each option form shown.
    pub forms: Mutex<Vec<String>>,
}

impl std::fmt::Debug for TestDialog {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestDialog").finish_non_exhaustive()
    }
}

impl TestDialog {
    pub fn new() -> Arc<Self> {
        Arc::new(Self {
            on_form: Mutex::new(None),
            added_editor: Mutex::new(None),
            editor_initials: Mutex::new(Vec::new()),
            chosen_editor: Mutex::new(None),
            editor_choices: Mutex::new(Vec::new()),
            confirm_answer: AtomicBool::new(true),
            on_confirm: Mutex::new(None),
            confirmations: Mutex::new(Vec::new()),
            errors: Mutex::new(Vec::new()),
            messages: Mutex::new(Vec::new()),
            picked: Mutex::new(None),
            picked_file: Mutex::new(None),
            pick_initials: Mutex::new(Vec::new()),
            on_settings: Mutex::new(None),
            settings_targets: Mutex::new(Vec::new()),
            batch_review_answer: AtomicBool::new(true),
            on_batch_review: Mutex::new(None),
            batch_reviews: Mutex::new(Vec::new()),
            benchmark_folders: Mutex::new(Vec::new()),
            skipped_shown: Mutex::new(Vec::new()),
            recovery_shown: AtomicUsize::new(0),
            diagnostics_shown: AtomicUsize::new(0),
            text_answer: Mutex::new(None),
            blank_is_cancel: AtomicBool::new(false),
            text_prompts: Mutex::new(Vec::new()),
            export_answer: Mutex::new(None),
            export_requests: Mutex::new(Vec::new()),
            form_answer: Mutex::new(None),
            forms: Mutex::new(Vec::new()),
        })
    }

    /// What the settings dialog does when the user opens it: `hook` may change the store and returns "saved".
    pub fn on_settings(&self, hook: impl FnMut(SettingsTarget) -> bool + Send + 'static) {
        *lock(&self.on_settings) = Some(Box::new(hook));
    }
}

impl DialogService for TestDialog {
    fn prompt_text(&self, title: &str, _label: &str, initial: &str) -> Option<String> {
        lock(&self.text_prompts).push((title.to_owned(), initial.to_owned()));
        let answer = lock(&self.text_answer).clone();
        answer.filter(|text| !self.blank_is_cancel.load(Ordering::SeqCst) || !text.trim().is_empty())
    }

    fn prompt_text_allow_empty(&self, title: &str, label: &str, initial: &str) -> Option<String> {
        let blank = self.blank_is_cancel.swap(false, Ordering::SeqCst);
        let answer = self.prompt_text(title, label, initial);
        self.blank_is_cancel.store(blank, Ordering::SeqCst);
        answer
    }

    fn prompt_add_external_editor(
        &self,
        initial: Option<&Path>,
    ) -> Option<pr_core::settings::external_editors::ExternalEditor> {
        lock(&self.editor_initials).push(initial.map(Path::to_path_buf));
        lock(&self.added_editor).clone()
    }

    fn prompt_default_external_editor(
        &self,
        editors: &[pr_core::settings::external_editors::ExternalEditor],
        current_id: Option<&str>,
    ) -> Option<String> {
        lock(&self.editor_choices).push((editors.to_vec(), current_id.map(str::to_owned)));
        lock(&self.chosen_editor).clone()
    }
    fn show_export_options(&self, request: &ExportDialogRequest) -> Option<ExportDialogResult> {
        lock(&self.export_requests).push(request.clone());
        lock(&self.export_answer).clone()
    }

    fn show_form(&self, title: &str, logic: Rc<dyn FormLogic>) -> Option<FormValues> {
        lock(&self.forms).push(title.to_owned());
        if let Some(hook) = lock(&self.on_form).as_mut() {
            return hook(title, &*logic);
        }
        lock(&self.form_answer).clone()
    }

    fn show_confirmation(&self, title: &str, message: &str) -> bool {
        lock(&self.confirmations).push((title.to_owned(), message.to_owned()));
        if let Some(hook) = lock(&self.on_confirm).as_mut() {
            hook();
        }
        self.confirm_answer.load(Ordering::SeqCst)
    }

    fn show_message(&self, title: &str, message: &str) {
        lock(&self.messages).push((title.to_owned(), message.to_owned()));
    }

    fn show_error(&self, title: &str, message: &str) {
        lock(&self.errors).push((title.to_owned(), message.to_owned()));
    }

    fn pick_folder(&self, initial_folder: Option<&Path>) -> Option<PathBuf> {
        lock(&self.pick_initials).push(initial_folder.map(Path::to_path_buf));
        lock(&self.picked).clone()
    }

    fn pick_file(&self, _title: &str, _extension: &str) -> Option<PathBuf> {
        lock(&self.picked_file).clone()
    }

    fn show_batch_review(&self, items: &[BatchReviewItem]) -> bool {
        lock(&self.batch_reviews).push(items.to_vec());
        if let Some(hook) = lock(&self.on_batch_review).as_mut() {
            hook();
        }
        self.batch_review_answer.load(Ordering::SeqCst)
    }

    fn show_recovery(&self) {
        self.recovery_shown.fetch_add(1, Ordering::SeqCst);
    }

    fn show_diagnostics(&self) {
        self.diagnostics_shown.fetch_add(1, Ordering::SeqCst);
    }

    fn show_settings(&self) -> bool {
        self.show_settings_at(SettingsTarget::Default)
    }

    fn show_settings_at(&self, target: SettingsTarget) -> bool {
        lock(&self.settings_targets).push(target);
        match lock(&self.on_settings).as_mut() {
            Some(hook) => hook(target),
            None => false,
        }
    }

    fn show_benchmark(&self, folder: Option<&Path>) {
        lock(&self.benchmark_folders).push(folder.map(Path::to_path_buf));
    }

    fn show_skipped_files(&self, entries: &[SkippedEntry]) {
        lock(&self.skipped_shown).push(entries.to_vec());
    }
}

/// What runs while the picker is "open".
pub type PickerHook = Box<dyn FnMut() + Send>;

/// `(title, initial folder)` of one picker call.
pub type PickerCall = (String, Option<String>);

/// The Move-to / Copy-to folder picker: answers a fixed folder and records the folder it was asked to start in.
#[derive(Clone, Default)]
pub struct TestPicker {
    pub answer: Arc<Mutex<Option<String>>>,
    pub calls: Arc<Mutex<Vec<PickerCall>>>,
    /// Runs while the dialog is "open" (C# `WhileOpen`: stands in for the nested message loop of the modal dialog).
    pub while_open: Arc<Mutex<Option<PickerHook>>>,
}

impl IFolderPicker for TestPicker {
    fn pick_folder(&mut self, title: &str, initial_folder: Option<&str>) -> Option<String> {
        lock(&self.calls).push((title.to_owned(), initial_folder.map(str::to_owned)));
        if let Some(hook) = lock(&self.while_open).as_mut() {
            hook();
        }
        lock(&self.answer).clone()
    }
}

// ---- instance ownership -----------------------------------------------------------------------------------------------------

/// C# `RecordingOwnership`: scripted decisions per folder (default `Proceed`), every call recorded, the thread of `before_open` noted.
#[derive(Default)]
pub struct RecordingOwnership {
    decisions: Mutex<HashMap<String, FolderOpenDecision>>,
    pub before_opens: Mutex<Vec<String>>,
    pub before_threads: Mutex<Vec<ThreadId>>,
    pub initial_paths: Mutex<Vec<Option<String>>>,
    /// When set, `before_open` fails with this error (the negotiation broke).
    pub fail_with: Mutex<Option<FolderOwnershipError>>,
    pub shown: Mutex<Vec<String>>,
    pub after_opens: Mutex<Vec<(String, Option<String>)>>,
}

impl RecordingOwnership {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn decide(&self, folder: &str, decision: FolderOpenDecision) {
        lock(&self.decisions).insert(folder.to_owned(), decision);
    }

    pub fn before_opens(&self) -> Vec<String> {
        lock(&self.before_opens).clone()
    }

    pub fn shown(&self) -> Vec<String> {
        lock(&self.shown).clone()
    }

    pub fn after_opens(&self) -> Vec<(String, Option<String>)> {
        lock(&self.after_opens).clone()
    }
}

impl FolderOwnership for RecordingOwnership {
    fn before_open(
        &self,
        folder: &str,
        initial_path: Option<&str>,
        _cancel: &CancelToken,
    ) -> Result<FolderOpenDecision, FolderOwnershipError> {
        lock(&self.before_opens).push(folder.to_owned());
        lock(&self.initial_paths).push(initial_path.map(str::to_owned));
        lock(&self.before_threads).push(std::thread::current().id());
        if let Some(error) = *lock(&self.fail_with) {
            return Err(error);
        }
        Ok(lock(&self.decisions)
            .get(folder)
            .copied()
            .unwrap_or(FolderOpenDecision::Proceed))
    }

    fn on_folder_shown(&self, folder: &str) {
        lock(&self.shown).push(folder.to_owned());
    }

    fn after_open(&self, folder: &str, shown_folder: Option<&str>) {
        lock(&self.after_opens).push((folder.to_owned(), shown_folder.map(str::to_owned)));
    }
}

/// A debounce timer that never fires: a started timer ends only when it is cancelled (by `flush` or `dispose`), so the session is
/// written exactly when a test flushes it and never concurrently with the test's own reads (no timer thread racing a reopen).
#[derive(Debug, Default)]
pub struct NeverFiringTimer;

struct WaitForCancel {
    cancel: CancelToken,
}

impl RunningTimer for WaitForCancel {
    fn wait(self: Box<Self>) -> Result<TimerOutcome, TimerError> {
        while !self.cancel.is_canceled() {
            std::thread::sleep(Duration::from_millis(10));
        }
        Ok(TimerOutcome::Canceled)
    }
}

impl DebounceTimer for NeverFiringTimer {
    fn start(&self, _span: Duration, cancel: &CancelToken) -> Result<Box<dyn RunningTimer>, TimerError> {
        Ok(Box::new(WaitForCancel { cancel: cancel.clone() }))
    }
}

// ---- preload controller -----------------------------------------------------------------------------------------------------

/// The preload seam with an ORDERED event log (`cancel`, `preload:<i>`, `clear`, `evict:<path>`, `low:<on>`): the tests assert that `cancel` comes
/// before `preload_around` (R2-F-01). `notify_navigation` is not recorded.
#[derive(Default)]
pub struct EventPreload {
    events: Mutex<Vec<String>>,
}

impl std::fmt::Debug for EventPreload {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("EventPreload").finish_non_exhaustive()
    }
}

impl EventPreload {
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    pub fn events(&self) -> Vec<String> {
        lock(&self.events).clone()
    }

    pub fn clear_events(&self) {
        lock(&self.events).clear();
    }

    pub fn count_of(&self, event: &str) -> usize {
        lock(&self.events).iter().filter(|recorded| *recorded == event).count()
    }

    pub fn preload_centers(&self) -> Vec<i32> {
        lock(&self.events)
            .iter()
            .filter_map(|event| event.strip_prefix("preload:").and_then(|center| center.parse().ok()))
            .collect()
    }
}

impl IPreloadController for EventPreload {
    fn preload_around(&self, center: i32) -> RunHandle {
        lock(&self.events).push(format!("preload:{center}"));
        RunHandle::completed()
    }

    fn try_consume_preloaded_key(&self, _key: &ImageCacheKey) -> bool {
        false
    }

    fn cancel(&self) {
        lock(&self.events).push("cancel".to_owned());
    }

    fn remove_preloaded_keys_for_path(&self, normalized_path: &str) {
        lock(&self.events).push(format!("evict:{normalized_path}"));
    }

    fn clear_preloaded_keys(&self) {
        lock(&self.events).push("clear".to_owned());
    }

    fn notify_navigation(&self, _index: i32) {}

    fn set_low_resource(&self, on: bool) {
        lock(&self.events).push(format!("low:{on}"));
    }

    fn set_window_only(&self, on: bool) {
        lock(&self.events).push(format!("window:{on}"));
    }

    fn suspend_for_trim(&self) {
        lock(&self.events).push("suspend".to_owned());
    }

    fn resume_after_trim(&self) {
        lock(&self.events).push("resume".to_owned());
    }
}

// ---- recycle bin ------------------------------------------------------------------------------------------------------------

/// C# `FakeRecycleBin`: "recycling" moves the file into a folder of the test root (nothing outside it is touched, AGENTS.md);
/// `no_bin` simulates a removable / network drive, `fail_send` a locked file.
pub struct TestBin {
    dir: PathBuf,
    pub no_bin: AtomicBool,
    pub fail_send: AtomicBool,
    pub recycled: Mutex<Vec<String>>,
    /// Paths whose recycling fails (a locked file), compared ignoring case.
    failing: Mutex<std::collections::HashSet<String>>,
    /// Paths on a "drive without a Recycle Bin" (the others keep their bin), compared ignoring case.
    no_bin_paths: Mutex<std::collections::HashSet<String>>,
    pub permanently_deleted: Mutex<Vec<String>>,
    pub restore_calls: AtomicUsize,
    /// Runs inside each restore, between the journal line before it and the one after it.
    pub on_restore: Mutex<Option<Box<dyn FnMut() + Send>>>,
    stored: Mutex<HashMap<String, PathBuf>>,
    counter: AtomicUsize,
    /// Runs at the start of each recycling, between the journal line before it and the one after it.
    pub on_send: Mutex<Option<Box<dyn FnMut() + Send>>>,
    /// Makes `restore_session` offer a session (default: none).
    pub restore_sessions: AtomicBool,
    sessions_open: AtomicUsize,
    me: Weak<TestBin>,
}

impl std::fmt::Debug for TestBin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TestBin").finish_non_exhaustive()
    }
}

impl TestBin {
    pub fn new(dir: PathBuf) -> Arc<Self> {
        Arc::new_cyclic(|me| Self {
            me: me.clone(),
            on_send: Mutex::new(None),
            restore_sessions: AtomicBool::new(false),
            sessions_open: AtomicUsize::new(0),
            dir,
            no_bin: AtomicBool::new(false),
            fail_send: AtomicBool::new(false),
            recycled: Mutex::new(Vec::new()),
            failing: Mutex::new(std::collections::HashSet::new()),
            no_bin_paths: Mutex::new(std::collections::HashSet::new()),
            permanently_deleted: Mutex::new(Vec::new()),
            restore_calls: AtomicUsize::new(0),
            on_restore: Mutex::new(None),
            stored: Mutex::new(HashMap::new()),
            counter: AtomicUsize::new(0),
        })
    }

    /// Makes `path` count as lying on a drive without a Recycle Bin.
    pub fn no_bin_for(&self, path: &str) {
        lock(&self.no_bin_paths).insert(path.to_lowercase());
    }

    fn lacks_bin(&self, path: &Path) -> bool {
        self.no_bin.load(Ordering::SeqCst) || lock(&self.no_bin_paths).contains(&Self::key(path))
    }

    /// Makes the recycling of `path` fail with an I/O error.
    pub fn fail_for(&self, path: &str) {
        lock(&self.failing).insert(path.to_lowercase());
    }

    pub fn recycled(&self) -> Vec<String> {
        lock(&self.recycled).clone()
    }

    pub fn permanently_deleted(&self) -> Vec<String> {
        lock(&self.permanently_deleted).clone()
    }

    pub fn restore_calls(&self) -> usize {
        self.restore_calls.load(Ordering::SeqCst)
    }

    /// Restore sessions not yet dropped.
    pub fn sessions_open(&self) -> usize {
        self.sessions_open.load(Ordering::SeqCst)
    }

    fn key(path: &Path) -> String {
        path.to_string_lossy().to_lowercase()
    }
}

impl RecycleBin for TestBin {
    fn send_to_recycle_bin(&self, path: &Path) -> std::io::Result<()> {
        if let Some(hook) = lock(&self.on_send).as_mut() {
            hook();
        }
        if self.lacks_bin(path) {
            return Err(std::io::Error::other("no recycle bin"));
        }
        if self.fail_send.load(Ordering::SeqCst) {
            return Err(std::io::Error::other("locked by another process"));
        }
        if lock(&self.failing).contains(&Self::key(path)) {
            return Err(std::io::Error::other("locked by another process"));
        }
        std::fs::create_dir_all(&self.dir)?;
        let number = self.counter.fetch_add(1, Ordering::SeqCst);
        let name = path
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        let target = self.dir.join(format!("{number}_{name}"));
        std::fs::rename(path, &target)?;
        lock(&self.recycled).push(path.to_string_lossy().into_owned());
        lock(&self.stored).insert(Self::key(path), target);
        Ok(())
    }

    fn can_recycle(&self, path: &Path) -> bool {
        !self.lacks_bin(path)
    }

    fn delete_permanently(&self, path: &Path) -> std::io::Result<()> {
        if !self.lacks_bin(path) {
            return Err(std::io::Error::other(
                "a drive with a Recycle Bin must never be deleted from permanently",
            ));
        }
        lock(&self.permanently_deleted).push(path.to_string_lossy().into_owned());
        std::fs::remove_file(path)
    }

    fn try_restore(
        &self,
        original_path: &Path,
        _expected_size: u64,
        _expected_last_write_utc: DateTimeUtc,
    ) -> std::io::Result<bool> {
        self.restore_calls.fetch_add(1, Ordering::SeqCst);
        if let Some(hook) = lock(&self.on_restore).as_mut() {
            hook();
        }
        let stored = lock(&self.stored).remove(&Self::key(original_path));
        match stored {
            Some(target) => {
                std::fs::rename(target, original_path)?;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    fn restore_session(&self) -> Option<Box<dyn RestoreSession>> {
        if !self.restore_sessions.load(Ordering::SeqCst) {
            return None;
        }
        let bin = self.me.upgrade()?;
        self.sessions_open.fetch_add(1, Ordering::SeqCst);
        Some(Box::new(TestSession(bin)))
    }
}

/// A restore session of a [`TestBin`], counted while it lives.
struct TestSession(Arc<TestBin>);

impl RestoreSession for TestSession {
    fn try_restore(&mut self, path: &Path, size: u64, last_write_utc: DateTimeUtc) -> std::io::Result<bool> {
        self.0.try_restore(path, size, last_write_utc)
    }
}

impl Drop for TestSession {
    fn drop(&mut self) {
        self.0.sessions_open.fetch_sub(1, Ordering::SeqCst);
    }
}

// ---- the environment --------------------------------------------------------------------------------------------------------

/// The controllers' texts when the window starts in Vietnamese (the shipped `vi.json`).
struct VietnameseTexts {
    localizer: Arc<pr_l10n::localizer::Localizer>,
    numbers: Arc<pr_l10n::template::NumberCulture>,
}

impl VietnameseTexts {
    fn new() -> Self {
        let mut warnings = Vec::new();
        let catalog = pr_l10n::catalog::LanguageCatalog::try_parse(
            include_str!("../../../../assets/languages/vi.json"),
            "vi.json",
            &mut warnings,
        )
        .unwrap_or_else(|| panic!("vi.json did not parse: {warnings:?}"));
        Self {
            localizer: Arc::new(pr_l10n::localizer::Localizer::create(&catalog, &[], &warnings)),
            numbers: Arc::new(pr_l10n::template::NumberCulture::invariant()),
        }
    }
}

impl TextSource for VietnameseTexts {
    fn localizer(&self) -> Arc<pr_l10n::localizer::Localizer> {
        Arc::clone(&self.localizer)
    }

    fn numbers(&self) -> Arc<pr_l10n::template::NumberCulture> {
        Arc::clone(&self.numbers)
    }
}

/// Builds a catalog from the photos folder of the environment.
pub type CatalogBuilder = Box<dyn FnOnce(&Path) -> ReviewCatalog>;

/// Optional parts of a [`MainEnv`].
pub struct EnvOptions {
    /// Optional native-host counterpart of MainViewModelCompositionRoot.ApplyInitialView.
    pub initial_view: Option<InitialViewCallback>,
    pub decoder: Arc<dyn ImageDecoder>,
    pub explorer: Arc<FakeExplorer>,
    pub settings: Box<dyn FnOnce(&mut AppSettings)>,
    /// A catalog filled before the view model exists (the C# tests call `_catalog.Reset` on the object they pass in).
    pub catalog: Option<ReviewCatalog>,
    /// Builds the catalog from the photos folder of the environment (the files must exist under it, so the folder is given).
    pub catalog_builder: Option<CatalogBuilder>,
    /// A scripted executor instead of the real `FileActionService` over the test root.
    pub executor: Option<Arc<dyn IFileActionExecutor + Send + Sync>>,
    /// C# `moveOverride`: replaces the physical move of the service AND of the undo service (fail / observe a move).
    pub move_override: Option<MoveOverride>,
    /// The file actions carry the `.xmp` / `.acr` sidecars of their photos.
    pub carry_sidecars: bool,
    pub reset_caches: Option<Box<dyn FnMut()>>,
    pub picker: Option<TestPicker>,
    pub session_debounce: Option<Duration>,
    /// Start with the Vietnamese texts.
    pub vietnamese: bool,
    /// The RAW full decoder of the preview service (its use follows the live `raw_full_decode` setting).
    pub raw_full_decoder: Option<Arc<dyn ImageDecoder>>,
    /// Replaces the sibling navigator's "RAW support enabled" getter (a getter that panics makes the sibling search jobs panic).
    pub sibling_raw_getter: Option<pr_app::coordinators::sibling_navigator::SettingGetter>,
    /// The log drops everything, as with the default settings.
    pub log_disabled: bool,
}

impl Default for EnvOptions {
    fn default() -> Self {
        Self {
            initial_view: None,
            decoder: SizedDecoder::new(),
            explorer: Arc::new(FakeExplorer::default()),
            settings: Box::new(|_| {}),
            catalog: None,
            catalog_builder: None,
            executor: None,
            move_override: None,
            carry_sidecars: false,
            reset_caches: None,
            picker: None,
            session_debounce: None,
            vietnamese: false,
            raw_full_decoder: None,
            sibling_raw_getter: None,
            log_disabled: false,
        }
    }
}

/// A `MainViewModel` with all its collaborators; the test thread is the UI thread.
pub struct MainEnv {
    /// `{:?}` of the `MainViewModelDeps` the view model was built from (the deps are moved into it).
    pub deps_debug: String,
    pub vm: MainViewModel,
    pub photos: PathBuf,
    pub paths: AppPaths,
    pub runner: Arc<ManualRunner>,
    pub scheduler: Arc<QueuedUiScheduler>,
    pub inbox: CompletionInbox<MainEvent>,
    pub clock: Arc<GenerationClock>,
    pub settings: SettingsSource,
    pub store: Arc<SettingsStore>,
    pub sessions: Arc<SessionStore>,
    pub session_writer: Arc<SessionWriter>,
    pub preload: Arc<EventPreload>,
    pub hasher: Arc<FakeHasher>,
    pub dialog: Arc<TestDialog>,
    pub explorer: Arc<FakeExplorer>,
    pub service: Arc<FileActionService>,
    pub bin: Arc<TestBin>,
    pub log: Arc<RecordingLog>,
    pub gate: FileActionGate,
    pub sink_seen: Arc<Mutex<SinkSeen>>,
    pub viewer: ViewerHandle,
    pub format: Arc<TestFormat>,
    pub bridge: PresentationBridge,
    pub picker: TestPicker,
    pub metrics: Arc<ReviewMetrics>,
    pub undo: Arc<Mutex<UndoService>>,
    pub preview_service: Arc<PreviewImageService>,
    /// Merged result of every `settle` / `pump` of this env.
    pub changes: ChangeSet,
    /// LAST on purpose: fields drop in declaration order, and dropping the session writer flushes into this folder (a root removed
    /// first would be re-created by that flush and leak a stale session that a later run with the same name would load).
    pub root: TempRoot,
}

impl std::fmt::Debug for MainEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MainEnv").finish_non_exhaustive()
    }
}

/// The RAW full decoder of the service and the live "is it enabled" check.
type RawFullDecode = (Option<Arc<dyn ImageDecoder>>, Arc<dyn Fn() -> bool + Send + Sync>);

/// A preview service whose "original loading mode" follows the live settings (C# `() => _settings.LoadingMode == Original`).
fn build_live_service(
    dir: &Path,
    decoder: Arc<dyn ImageDecoder>,
    original_mode: Arc<dyn Fn() -> bool + Send + Sync>,
    raw_full: RawFullDecode,
    metrics: Arc<ReviewMetrics>,
) -> Arc<PreviewImageService> {
    let mut config = PreviewServiceConfig::new(
        metrics,
        original_mode,
        Arc::new(|| DecodeBox::new(1920, 1080)),
        Arc::new(PixelsCodec),
        Arc::new(FakePayloadCodec),
    );
    config.capacity_bytes = 2 * GIB;
    config.disk_cache_directory = Some(dir.to_path_buf());
    config.disable_disk_cache_override = Some(true);
    config.decoder = Some(decoder);
    config.physical_memory_bytes = 32 * GIB;
    config.raw_full_decoder = raw_full.0;
    config.is_raw_full_decode_enabled = Some(raw_full.1);
    match PreviewImageService::new(config) {
        Ok(service) => Arc::new(service),
        Err(error) => panic!("the preview service did not build: {error}"),
    }
}

/// The English text of a catalog key with its placeholders filled.
pub fn en_with(key: &str, args: &[pr_l10n::template::LocArg]) -> String {
    let fixture = FormatFixture::new();
    let ctx = fixture.ctx();
    ctx.texts.format_with(key, args, ctx.numbers)
}

/// The three profiles of the C# file-action fixtures: Move to `Sorted`, Copy to `Backup`, Recycle with confirmation.
pub fn default_actions() -> Vec<ReviewAction> {
    let action = |name: &str, operation: FileOperationType, destination: &str, confirm: bool| ReviewAction {
        name: name.to_owned(),
        operation,
        destination: destination.to_owned(),
        confirm,
        ..ReviewAction::new(name)
    };
    vec![
        action("MoveToSub", FileOperationType::Move, "Sorted", false),
        action("CopyToBackup", FileOperationType::Copy, "Backup", false),
        action("ConfirmRecycle", FileOperationType::Recycle, "", true),
    ]
}

/// Writes the settings through the store (`SettingsStore::save`), like the Settings dialog does.
pub fn update_settings(store: &SettingsStore, change: impl FnOnce(&mut AppSettings)) {
    let mut settings = (*store.current()).clone();
    change(&mut settings);
    assert!(store.save(settings).is_ok(), "settings save failed");
}

impl MainEnv {
    pub fn new() -> Self {
        Self::with_options(EnvOptions::default())
    }

    pub fn with_options(options: EnvOptions) -> Self {
        // Unique per environment even when the process id and the counter repeat across runs (a leftover folder of a crashed run).
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        let root = TempRoot::new(&format!("main-vm-{stamp}"));
        let photos = root.join("photos");
        std::fs::create_dir_all(&photos).unwrap_or_else(|error| panic!("create photos: {error}"));
        let paths = AppPaths::new(&root.join("appdata"), None, false);
        let fs: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
        let log = Arc::new(RecordingLog::with_enabled(!options.log_disabled));
        let log_dyn: Arc<dyn Log> = log.clone();

        let store = Arc::new(SettingsStore::new(
            paths.clone(),
            Arc::clone(&fs),
            Arc::clone(&log_dyn),
            Arc::new(SystemClock),
            Arc::new(EnglishSettingsTexts),
        ));
        update_settings(&store, |settings| {
            settings.loading_mode = Some(LoadingMode::Preview);
            settings.image_sort_mode = Some(ImageSortMode::Name);
            settings.actions = default_actions();
        });
        update_settings(&store, options.settings);
        let settings = SettingsSource::new(Arc::clone(&store));
        let sessions = Arc::new(SessionStore::new(&paths, Arc::clone(&fs), None));
        let session_writer = Arc::new(
            SessionWriter::new(
                Arc::clone(&sessions),
                Some(Arc::clone(&log_dyn)),
                options.session_debounce,
                Some(Arc::new(NeverFiringTimer)),
            )
            .unwrap_or_else(|error| panic!("session writer: {error:?}")),
        );

        // A flush writes on the calling thread (the bounded save worker of production would outlive the flush under CPU load).
        session_writer.set_save_spawner_for_tests(Some(Box::new(|work| {
            work();
            Ok(Completion::completed())
        })));

        let runner = ManualRunner::new();
        let scheduler = Arc::new(QueuedUiScheduler::new());
        let wakes = Arc::new(AtomicUsize::new(0));
        let wake_counter = Arc::clone(&wakes);
        let wake: Arc<dyn Fn() + Send + Sync> = Arc::new(move || {
            wake_counter.fetch_add(1, Ordering::SeqCst);
        });
        let inbox: CompletionInbox<MainEvent> = CompletionInbox::new(Arc::clone(&wake));
        let clock = Arc::new(GenerationClock::default());
        let metrics = Arc::new(ReviewMetrics::new());
        let format = FormatFixture::new();
        let test_format = Arc::new(TestFormat {
            fixture: std::sync::RwLock::new(if options.vietnamese {
                FormatFixture::vietnamese()
            } else {
                FormatFixture::new()
            }),
        });
        let preload = EventPreload::new();
        let preload_dyn: Arc<dyn IPreloadController> = preload.clone();
        let viewer = ViewerHandle::new(ViewerState::new());
        let bridge = PresentationBridge::new(viewer.clone());
        let sink_seen = Arc::new(Mutex::new(SinkSeen::default()));
        let fake_hasher = FakeHasher::new("HASH");
        let hasher: Arc<dyn FileHasher> = fake_hasher.clone();

        let original_mode_settings = settings.clone();
        let raw_full_settings = settings.clone();
        let preview_service = build_live_service(
            &root.join("cache"),
            options.decoder,
            Arc::new(move || original_mode_settings.current().loading_mode_or_default() == LoadingMode::Original),
            (
                options.raw_full_decoder,
                Arc::new(move || raw_full_settings.current().raw_full_decode == pr_core::model::RawFullDecode::OnZoom),
            ),
            Arc::clone(&metrics),
        );
        let thumbnails = build_thumbnail_cache(&root.join("thumbs"));
        let initial_view = options.initial_view.map(|mut apply| {
            let settings = settings.clone();
            Box::new(move |bridge: &PresentationBridge| apply(bridge, &settings.current())) as InitialViewAction
        });
        let presenter = ImagePresenter::new(
            ImagePresenterDeps {
                clock: Arc::clone(&clock),
                preview_service: Arc::clone(&preview_service),
                thumbnail_cache: Arc::clone(&thumbnails),
                preload: Arc::clone(&preload_dyn),
                hasher: Arc::clone(&hasher),
                metrics: Arc::clone(&metrics),
                session_store: Some(Arc::clone(&sessions)),
                session_writer: Some(Arc::clone(&session_writer)),
                sink: Box::new(BridgeSink {
                    bridge: bridge.clone(),
                    seen: Arc::clone(&sink_seen),
                    initial_view,
                }),
                file_system: Some(Arc::clone(&fs)),
                on_presented_hook: None,
                ui_scheduler: None,
                busy_retry_delay: Some(Arc::new(|_delay: Duration, _cancel: &CancelToken| true)),
                runner: None,
                stat_worker: Some(NavigationStatWorker::new()),
                wake: Arc::clone(&wake),
                indicator_delay: None,
            },
            CompareViewModel::new(&format.ctx()),
        );

        let explorer = options.explorer;
        let folder_coordinator = FolderLoadCoordinator::new(FolderLoadDeps {
            clock: Arc::clone(&clock),
            explorer_order: Arc::clone(&explorer) as Arc<dyn ExplorerOrderProvider>,
            file_system: Arc::clone(&fs),
            session_store: Arc::clone(&sessions),
            settings_store: Arc::clone(&store),
            session_writer: Some(Arc::clone(&session_writer)),
            latest_explorer: None,
            worker: Arc::new(LanePort::new(Arc::clone(&runner), inbox.clone(), MainEvent::FolderLoad)),
            log: Arc::clone(&log_dyn),
            perf: None,
        });

        let texts: Arc<dyn TextSource> = if options.vietnamese {
            Arc::new(VietnameseTexts::new())
        } else {
            Arc::new(EnglishTexts::new())
        };
        let dialog = TestDialog::new();
        let dialog_dyn: Arc<dyn DialogService> = dialog.clone();
        let bin = TestBin::new(root.join("bin"));
        let journal = Arc::new(OperationJournal::new(&paths, Arc::clone(&fs), Arc::new(SystemClock)));
        let service = {
            let mut service = FileActionService::new(
                Arc::clone(&journal),
                Arc::clone(&fs),
                Arc::new(SystemClock),
                bin.clone() as Arc<dyn RecycleBin>,
            );
            if let Some(over) = options.move_override.clone() {
                service = service.with_move_override(over);
            }
            if options.carry_sidecars {
                service = service.with_carry_sidecars(Arc::new(|| true));
            }
            Arc::new(service)
        };
        let executor: Arc<dyn IFileActionExecutor + Send + Sync> = options
            .executor
            .clone()
            .unwrap_or_else(|| Arc::new(FileActionServiceExecutor::new(Arc::clone(&service))));
        let undo = {
            let mut undo = UndoService::new(
                Arc::clone(&journal),
                Arc::clone(&fs),
                bin.clone() as Arc<dyn RecycleBin>,
                Arc::new(EnglishUndoTexts),
            )
            .with_gate(Arc::clone(&service) as Arc<dyn ServiceGate>);
            if let Some(over) = options.move_override.clone() {
                undo = undo.with_move_override(over);
            }
            Arc::new(Mutex::new(undo))
        };
        let settings_for_controller = settings.clone();
        let settings_for_remember = settings.clone();
        let log_for_remember = Arc::clone(&log_dyn);
        let file_action_controller = FileActionController::new(FileActionDeps {
            clock: Arc::clone(&clock),
            file_actions: Some(Arc::clone(&executor)),
            undo_service: Some(Arc::clone(&undo)),
            dialog_service: Some(Arc::clone(&dialog_dyn)),
            preload_controller: Some(Arc::clone(&preload_dyn)),
            natural_comparer: Arc::new(ManagedNaturalComparer),
            get_settings: Box::new(move || settings_for_controller.current()),
            file_system: Some(Arc::clone(&fs)),
            remember_folder: Some(Box::new(move |operation: FileOperationType, folder: &str| {
                remember_move_copy_folder(&settings_for_remember, log_for_remember.as_ref(), operation, folder);
            })),
            worker: Arc::new(LanePort::new(Arc::clone(&runner), inbox.clone(), MainEvent::FileAction)),
            texts: Arc::clone(&texts),
            log: Arc::clone(&log_dyn),
        });
        let duplicate_controller = DuplicateCleanupController::new(DuplicateCleanupDeps {
            clock: Arc::clone(&clock),
            file_actions: Some(Arc::clone(&executor)),
            hash_service: Some(Arc::clone(&hasher)),
            file_system: Arc::clone(&fs),
            dialog_service: Some(Arc::clone(&dialog_dyn)),
            preload_controller: Some(Arc::clone(&preload_dyn)),
            thumbnail_cache: Some(Arc::clone(&thumbnails)),
            preview_service: Some(Arc::clone(&preview_service)),
            clear_disk_caches: None,
            worker: Arc::new(LanePort::<DuplicateCleanupEvent>::new(
                Arc::clone(&runner),
                inbox.clone(),
                MainEvent::Duplicate,
            )),
            texts: Arc::clone(&texts),
            log: Arc::clone(&log_dyn),
        });

        let raw_settings = settings.clone();
        let webp_settings = settings.clone();
        let sibling_raw_getter = options
            .sibling_raw_getter
            .unwrap_or_else(|| Arc::new(move || raw_settings.current().raw_support_enabled));
        let sibling_navigator = Arc::new(SiblingFolderNavigator::new(
            Arc::clone(&clock),
            Arc::clone(&fs),
            Some(sibling_raw_getter),
            Some(Arc::new(move || webp_settings.current().webp_heic_support_enabled)),
        ));

        let gate = FileActionGate::new(scheduler.clone());
        let mut user_reset = options.reset_caches;
        let picker = options.picker.unwrap_or_default();

        let deps = MainViewModelDeps {
            catalog: match options.catalog_builder {
                Some(builder) => builder(&photos),
                None => options.catalog.unwrap_or_default(),
            },
            clock: Arc::clone(&clock),
            folder_coordinator,
            presenter,
            viewer: viewer.clone(),
            bridge: bridge.clone(),
            settings: settings.clone(),
            file_system: Arc::clone(&fs),
            file_action_controller,
            file_action_gate: gate.clone(),
            sibling_navigator,
            duplicate_controller,
            dialog_service: Arc::clone(&dialog_dyn),
            session_writer: Arc::clone(&session_writer),
            undo_service: Arc::clone(&undo),
            preview_service: Arc::clone(&preview_service),
            preload_controller: Some(Arc::clone(&preload_dyn)),
            reset_caches_action: Some(Box::new(move || {
                if let Some(action) = user_reset.as_mut() {
                    action();
                }
            })),
            metrics: Arc::clone(&metrics),
            folder_picker: Some(Box::new(picker.clone())),
            clipboard: None,
            external_editor: None,
            texts,
            format: Arc::clone(&test_format) as Arc<dyn FormatContextSource>,
            inbox: inbox.clone(),
            runner: runner.clone(),
            log: log_dyn,
        };
        let deps_debug = format!("{deps:?}");
        let vm = MainViewModel::new(deps);

        Self {
            deps_debug,
            vm,
            photos,
            paths,
            runner,
            scheduler,
            inbox,
            clock,
            settings,
            store,
            sessions,
            session_writer,
            preload,
            hasher: fake_hasher,
            dialog,
            explorer,
            service,
            bin,
            log,
            gate,
            sink_seen,
            viewer,
            format: test_format,
            bridge,
            picker,
            metrics,
            undo,
            preview_service,
            changes: ChangeSet::default(),
            root,
        }
    }

    // ---- files ----

    /// Creates `photos/<name>` (a folder) and returns its path.
    pub fn folder(&self, name: &str) -> String {
        let path = self.photos.join(name);
        std::fs::create_dir_all(&path).unwrap_or_else(|error| panic!("create {name}: {error}"));
        path.to_string_lossy().into_owned()
    }

    /// Writes a tiny file (the decoder is a fake) and returns its path.
    pub fn add_image(&self, folder: &str, name: &str) -> String {
        let path = Path::new(folder).join(name);
        std::fs::write(&path, [0xFF, 0xD8, 0xFF, 0xD9]).unwrap_or_else(|error| panic!("write {name}: {error}"));
        path.to_string_lossy().into_owned()
    }

    /// A folder `photos/<name>` holding the given image files; returns `(folder, paths)`.
    pub fn images(&self, name: &str, files: &[&str]) -> (String, Vec<String>) {
        let folder = self.folder(name);
        let paths = files.iter().map(|file| self.add_image(&folder, file)).collect();
        (folder, paths)
    }

    // ---- driving ----

    /// Runs every queued job, pumps the view model, and waits (bounded) for the presenter's worker threads, until nothing is outstanding.
    /// Its return proves idleness: do not assert `vm.is_idle()` after it, a decode thread may still deliver a late wake.
    pub fn settle(&mut self) -> ChangeSet {
        self.settle_until("the view model to become idle", |_| false)
    }

    /// Like [`settle`](Self::settle) but also returns as soon as `done` holds (for states that are never idle, e.g. a command parked
    /// behind the Explorer order).
    pub fn settle_until(&mut self, what: &str, done: impl FnMut(&mut MainEnv) -> bool) -> ChangeSet {
        self.settle_holding(what, &[], done)
    }

    /// Like [`settle_until`](Self::settle_until), but the queued jobs whose tag is in `hold` stay queued (a held-back lane).
    pub fn settle_holding(
        &mut self,
        what: &str,
        hold: &[&str],
        mut done: impl FnMut(&mut MainEnv) -> bool,
    ) -> ChangeSet {
        let deadline = Instant::now() + TIMEOUT;
        let mut all = ChangeSet::default();
        loop {
            let mut progressed = false;
            // Run the queued jobs that are not held back, oldest first (a job may queue more).
            while let Some(index) = self.runner.position_not_in(hold) {
                if self.runner.run_at(index) {
                    progressed = true;
                }
            }
            if self.scheduler.run_pending() > 0 {
                progressed = true;
            }
            let changes = self.vm.pump();
            all.merge(changes.clone());
            self.changes.merge(changes);
            if done(self) {
                return all;
            }
            if progressed || self.runner.position_not_in(hold).is_some() {
                continue;
            }
            let settled = if hold.is_empty() {
                self.vm.is_idle() && self.runner.pending() == 0 && self.scheduler.pending() == 0
            } else {
                self.vm.presenter().is_idle() && self.inbox.is_empty()
            };
            // Edit renders (E3) run on the presenter's own threads and are not part of `is_idle`.
            if settled && !self.vm.presenter().is_developing() {
                return all;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            self.vm.presenter().wait_for_event(Duration::from_millis(20));
        }
    }

    /// One `pump` (events that are already in the inbox / the presenter), merged into [`Self::changes`].
    pub fn pump(&mut self) -> ChangeSet {
        let changes = self.vm.pump();
        self.changes.merge(changes.clone());
        changes
    }

    /// `open_folder` + `settle`.
    pub fn open(&mut self, folder: &str) -> ChangeSet {
        let mut changes = self
            .vm
            .open_folder(folder, None)
            .unwrap_or_else(|error| panic!("open {folder}: {error}"));
        changes.merge(self.settle());
        changes
    }

    /// `open_folder(folder, Some(initial))` + `settle`.
    pub fn open_at(&mut self, folder: &str, initial: &str) -> ChangeSet {
        let mut changes = self
            .vm
            .open_folder(folder, Some(initial))
            .unwrap_or_else(|error| panic!("open {folder}: {error}"));
        changes.merge(self.settle());
        changes
    }

    pub fn update_settings(&self, change: impl FnOnce(&mut AppSettings)) {
        update_settings(&self.store, change);
    }

    /// File names of the catalog, in order.
    pub fn names(&self) -> Vec<String> {
        self.vm
            .catalog()
            .paths()
            .iter()
            .map(|path| {
                Path::new(path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default()
            })
            .collect()
    }

    /// The text of a language-catalog key (English).
    pub fn text(&self, key: &str) -> String {
        FormatFixture::new().ctx().texts.get(key)
    }

    /// `ctx.texts.format_with(key, args)`.
    pub fn text_with(&self, key: &str, args: &[pr_l10n::template::LocArg]) -> String {
        en_with(key, args)
    }

    /// The directory-name part of a path as the UI shows it.
    pub fn leaf(path: &str) -> String {
        Path::new(path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default()
    }
}

impl Default for MainEnv {
    fn default() -> Self {
        Self::new()
    }
}
