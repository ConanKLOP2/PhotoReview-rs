//! Rust-only, no C# counterpart: the job of the local AI tools. One job in the whole app, with progress and cancel;
//! a model that fails on the graphics card is run once more on the processor, and that card with its driver is noted
//! in `ai-state.json` and not used again until the driver changes. The models are behind [`AiEngine`].
//!
//! A job only reads: whatever fails, no edit is changed. The answer names the job, the photo and the file it was made
//! from, so that a late one is dropped ([`AiTicket::matches`]).

use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use pr_core::abstractions::{FileStat, FileSystem};
use pr_core::edit::blob_store::BlobKey;
use pr_core::sync::CancelToken;
use pr_core::text::eq_ignore_case;
use pr_imaging::ai::noise;
use pr_imaging::ai::refine::Mask;
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::raw_linear::{HighlightMode, LinearImage};
use serde_json::{Value, json};

/// Thread name of the AI job.
pub const AI_THREAD: &str = "PhotoReviewRs.Ai";
/// The file of the adapters that are not used, in the data folder.
pub const AI_STATE_FILE: &str = "ai-state.json";
/// The first Windows build the AI tools run on (Windows 10 1903).
pub const MIN_AI_BUILD: u32 = 18_362;
/// The worker ends after this long without a job.
pub const AI_IDLE_LIMIT: Duration = Duration::from_secs(60);

const MIB: u64 = 1024 * 1024;
/// Left free beyond the peak of the model.
const MEMORY_RESERVE: u64 = 512 * MIB;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiFeature {
    Subject,
    Sky,
    Fill,
    Noise,
    FaceDetect,
    FaceEmbed,
    Upscale,
}

impl AiFeature {
    /// The `feature` of its models in the model list.
    #[must_use]
    pub fn model_feature(self) -> &'static str {
        match self {
            Self::Subject => "subject-mask",
            Self::Sky => "segmentation",
            Self::Fill => "erase",
            Self::Noise => "raw-denoise",
            Self::FaceDetect => "face-detect",
            Self::FaceEmbed => "face-embed",
            Self::Upscale => "upscale",
        }
    }

    /// Peak memory of the worker with this model, the upper end. Measured for the first four (subject 5.1 GB; sky
    /// 2.2 GB, more for wide photos); estimates for the face models and upscaling.
    #[must_use]
    pub fn peak_bytes(self) -> u64 {
        match self {
            Self::Subject => 5300 * MIB,
            Self::Sky => 2900 * MIB,
            Self::Fill => 922 * MIB,
            Self::Noise | Self::FaceDetect | Self::FaceEmbed => 512 * MIB,
            Self::Upscale => 2048 * MIB,
        }
    }

    /// The other models are refused by the graphics card or crash on it.
    #[must_use]
    pub fn may_use_gpu(self) -> bool {
        self == Self::Noise
    }
}

/// The sensor data of a RAW to denoise.
#[derive(Debug, Clone)]
pub struct AiNoiseRequest {
    pub image: Arc<LinearImage>,
    /// How `image` was decoded; stored with the result.
    pub highlight: HighlightMode,
    /// The folder of the blob store that takes the result.
    pub folder: PathBuf,
}

/// What one job is asked to do. Pictures are upright.
#[derive(Debug)]
pub enum AiRequest {
    Subject(Arc<PixelBuffer>),
    Sky(Arc<PixelBuffer>),
    /// `painted` has one byte per pixel of `picture`.
    Fill {
        picture: Arc<PixelBuffer>,
        painted: Vec<u8>,
    },
    Noise(AiNoiseRequest),
}

impl AiRequest {
    #[must_use]
    pub fn feature(&self) -> AiFeature {
        match self {
            Self::Subject(_) => AiFeature::Subject,
            Self::Sky(_) => AiFeature::Sky,
            Self::Fill { .. } => AiFeature::Fill,
            Self::Noise(_) => AiFeature::Noise,
        }
    }

    /// What the answer takes in this process, which the peak of the worker does not count.
    fn result_bytes(&self) -> u64 {
        let four_each = |count: usize| u64::try_from(count).unwrap_or(u64::MAX).saturating_mul(4);
        match self {
            Self::Subject(_) | Self::Sky(_) => 0,
            Self::Fill { painted, .. } => four_each(painted.len()),
            Self::Noise(request) => {
                let side = |length: i32| u32::try_from(length).unwrap_or(0);
                noise::working_bytes(side(request.image.width), side(request.image.height))
            }
        }
    }
}

#[derive(Debug)]
pub enum AiOutput {
    /// `None`: nothing of the kind was found.
    Mask(Option<Mask>),
    Filled(PixelBuffer),
    /// The stored denoised picture (`pr_imaging::ai::base_file`); no edit names it yet.
    Denoised(BlobKey),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiStage {
    Starting,
    /// `done` of `total` parts went through the model.
    Working {
        done: usize,
        total: usize,
    },
    Refining,
    /// Reported by whoever keeps the answer.
    Storing,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiDevice {
    Cpu,
    Gpu,
}

/// The graphics adapter the worker would use, with its driver.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiAdapter {
    pub name: String,
    pub driver: String,
}

/// What the machine can still give.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AiMemory {
    pub free_ram: u64,
    /// Memory that can still be committed.
    pub free_commit: u64,
}

/// Why a feature is not offered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiUnavailable {
    OldWindows,
    FilesMissing,
    NotInstalled,
}

/// Why a model gave no answer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiError {
    Canceled,
    DeviceLost,
    Crashed,
    TimedOut,
    /// An answer that is not a finite number.
    NotFinite,
    OutOfMemory,
    /// The model file is not the listed one.
    ModelDamaged,
    /// The result could not be written here: the processor would fail the same way.
    Storage(String),
    Failed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AiFailure {
    Unavailable(AiUnavailable),
    /// Said before the start.
    NotEnoughMemory {
        needed: u64,
        free: u64,
    },
    Model(AiError),
}

/// The models. Every call but [`end_worker`](Self::end_worker) blocks: workers only.
pub trait AiEngine: Send + Sync {
    fn availability(&self, feature: AiFeature, cancel: &CancelToken) -> Result<(), AiUnavailable>;

    /// `None` when unknown: nothing is refused.
    fn memory(&self) -> Option<AiMemory>;

    /// `None` when unknown: the graphics card is then not used, as a failure of it could not be noted.
    fn adapter(&self, cancel: &CancelToken) -> Option<AiAdapter>;

    fn subject(
        &self,
        picture: &PixelBuffer,
        device: AiDevice,
        cancel: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<Option<Mask>, AiError>;

    fn sky(
        &self,
        picture: &PixelBuffer,
        device: AiDevice,
        cancel: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<Option<Mask>, AiError>;

    fn fill(
        &self,
        picture: &PixelBuffer,
        painted: &[u8],
        device: AiDevice,
        cancel: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<PixelBuffer, AiError>;

    fn noise(
        &self,
        request: &AiNoiseRequest,
        device: AiDevice,
        cancel: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<BlobKey, AiError>;

    /// Ends the idle worker. Does not wait for a running call, which ends by its cancel token.
    fn end_worker(&self);
}

/// The adapters on which a model failed, each with the driver it had then.
#[derive(Clone)]
pub struct AiStateStore {
    file_system: Arc<dyn FileSystem>,
    path: PathBuf,
}

impl std::fmt::Debug for AiStateStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiStateStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl AiStateStore {
    #[must_use]
    pub fn new(file_system: Arc<dyn FileSystem>, path: PathBuf) -> Self {
        Self { file_system, path }
    }

    /// A missing or damaged file notes nothing.
    fn unusable(&self) -> Vec<AiAdapter> {
        let Some(state) = self
            .file_system
            .read_all_text(&self.path)
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(&text).ok())
        else {
            return Vec::new();
        };
        let Some(entries) = state.get("unusable").and_then(Value::as_array) else {
            return Vec::new();
        };
        let text = |entry: &Value, key: &str| entry.get(key).and_then(Value::as_str).map(str::to_owned);
        entries
            .iter()
            .filter_map(|entry| {
                Some(AiAdapter {
                    name: text(entry, "adapter")?,
                    driver: text(entry, "driver")?,
                })
            })
            .collect()
    }

    #[must_use]
    pub fn is_unusable(&self, adapter: &AiAdapter) -> bool {
        self.unusable().contains(adapter)
    }

    /// Replaces what was noted for an earlier driver of the adapter.
    pub fn note(&self, adapter: &AiAdapter) -> std::io::Result<()> {
        let mut entries = self.unusable();
        entries.retain(|entry| entry.name != adapter.name);
        entries.push(adapter.clone());
        let list: Vec<Value> = entries
            .iter()
            .map(|entry| json!({ "adapter": entry.name, "driver": entry.driver }))
            .collect();
        if let Some(folder) = self.path.parent() {
            self.file_system.create_directory(folder)?;
        }
        self.file_system
            .write_all_text_atomic(&self.path, &json!({ "unusable": list }).to_string(), false)
    }
}

fn check(cancel: &CancelToken) -> Result<(), AiFailure> {
    if cancel.is_canceled() {
        Err(AiFailure::Model(AiError::Canceled))
    } else {
        Ok(())
    }
}

/// An idle worker holds memory too, so it is ended before a job is refused.
fn check_memory(engine: &dyn AiEngine, request: &AiRequest) -> Result<(), AiFailure> {
    let needed = request
        .feature()
        .peak_bytes()
        .saturating_add(MEMORY_RESERVE)
        .saturating_add(request.result_bytes());
    let free = || {
        engine
            .memory()
            .map(|memory| memory.free_ram.min(memory.free_commit))
            .filter(|&free| free < needed)
    };
    if free().is_none() {
        return Ok(());
    }
    engine.end_worker();
    match free() {
        Some(free) => Err(AiFailure::NotEnoughMemory { needed, free }),
        None => Ok(()),
    }
}

fn call(
    engine: &dyn AiEngine,
    request: &AiRequest,
    device: AiDevice,
    cancel: &CancelToken,
    stage: &dyn Fn(AiStage),
) -> Result<AiOutput, AiError> {
    match request {
        AiRequest::Subject(picture) => engine.subject(picture, device, cancel, stage).map(AiOutput::Mask),
        AiRequest::Sky(picture) => engine.sky(picture, device, cancel, stage).map(AiOutput::Mask),
        AiRequest::Fill { picture, painted } => engine
            .fill(picture, painted, device, cancel, stage)
            .map(AiOutput::Filled),
        AiRequest::Noise(request) => engine.noise(request, device, cancel, stage).map(AiOutput::Denoised),
    }
}

/// The whole job, on a worker.
pub fn run_ai(
    engine: &dyn AiEngine,
    state: &AiStateStore,
    request: &AiRequest,
    cancel: &CancelToken,
    stage: &dyn Fn(AiStage),
) -> Result<AiOutput, AiFailure> {
    let feature = request.feature();
    check(cancel)?;
    let available = engine.availability(feature, cancel);
    check(cancel)?;
    available.map_err(AiFailure::Unavailable)?;
    check_memory(engine, request)?;
    stage(AiStage::Starting);
    let gpu = if feature.may_use_gpu() {
        engine.adapter(cancel).filter(|adapter| !state.is_unusable(adapter))
    } else {
        None
    };
    check(cancel)?;
    let device = if gpu.is_some() { AiDevice::Gpu } else { AiDevice::Cpu };
    let mut result = call(engine, request, device, cancel, stage);
    if let (Some(adapter), Err(error)) = (&gpu, &result)
        && !cancel.is_canceled()
        && !matches!(error, AiError::Canceled | AiError::ModelDamaged | AiError::Storage(_))
    {
        if matches!(
            error,
            AiError::DeviceLost | AiError::Crashed | AiError::TimedOut | AiError::NotFinite
        ) {
            // Without the note the card is only tried again next time.
            let _ = state.note(adapter);
        }
        stage(AiStage::Starting);
        check(cancel)?;
        result = call(engine, request, AiDevice::Cpu, cancel, stage);
    }
    // A cancel wins over what the model said meanwhile.
    check(cancel)?;
    result.map_err(AiFailure::Model)
}

/// Which job, photo and file an answer belongs to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiTicket {
    pub job: u64,
    pub photo: String,
    pub stat: FileStat,
}

impl AiTicket {
    /// Whether the answer is still the one that is waited for: the same job and photo, and the file unchanged.
    #[must_use]
    pub fn matches(&self, job: u64, photo: &str, stat: Option<FileStat>) -> bool {
        self.job == job && eq_ignore_case(&self.photo, photo) && stat == Some(self.stat)
    }
}

/// The answer keeps the place of its job: drop it only after it has been stored or thrown away.
#[derive(Debug)]
pub struct AiAnswer {
    pub ticket: AiTicket,
    pub result: Result<AiOutput, AiFailure>,
    cancel: CancelToken,
    _place: Place,
}

impl AiAnswer {
    /// Whether the answer may be kept: no cancel since the job ran, and [`AiTicket::matches`]. Asked right before
    /// it is applied.
    #[must_use]
    pub fn is_wanted(&self, job: u64, photo: &str, stat: Option<FileStat>) -> bool {
        !self.cancel.is_canceled() && self.ticket.matches(job, photo, stat)
    }
}

/// The one place for a job, freed on drop.
#[derive(Debug)]
struct Place(AiJobs);

impl Drop for Place {
    fn drop(&mut self) {
        self.0.finished();
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiRefusal {
    /// Another AI job runs.
    Busy,
    /// An export or a merge runs.
    AppBusy,
    Closed,
}

#[derive(Default)]
struct Slot {
    running: Option<CancelToken>,
    last_job: u64,
    idle_timer: Option<CancelToken>,
    low_resource: bool,
    closed: bool,
}

fn lock(slot: &Mutex<Slot>) -> MutexGuard<'_, Slot> {
    slot.lock().unwrap_or_else(PoisonError::into_inner)
}

/// An idle timer is not left to end the worker under its new holder.
fn take_place(slot: &mut Slot) -> CancelToken {
    if let Some(timer) = slot.idle_timer.take() {
        timer.cancel();
    }
    let cancel = CancelToken::new();
    slot.running = Some(cancel.clone());
    cancel
}

/// The one AI job of the app and the life of its worker. Clones share it. An export or a merge must not start while
/// [`is_running`](Self::is_running), and a full RAW export calls [`end_worker`](Self::end_worker) first.
#[derive(Clone)]
pub struct AiJobs {
    engine: Arc<dyn AiEngine>,
    state: AiStateStore,
    idle: Duration,
    slot: Arc<Mutex<Slot>>,
}

impl std::fmt::Debug for AiJobs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiJobs").finish_non_exhaustive()
    }
}

impl AiJobs {
    #[must_use]
    pub fn new(engine: Arc<dyn AiEngine>, state: AiStateStore, idle: Duration) -> Self {
        Self {
            engine,
            state,
            idle,
            slot: Arc::default(),
        }
    }

    /// Takes the one place. The caller runs [`AiJob::run`] on a worker; the place is free again when the job, or
    /// the answer it gives, is dropped.
    pub fn start(&self, photo: String, stat: FileStat, request: AiRequest, app_busy: bool) -> Result<AiJob, AiRefusal> {
        let mut slot = lock(&self.slot);
        if slot.closed {
            return Err(AiRefusal::Closed);
        }
        if slot.running.is_some() {
            return Err(AiRefusal::Busy);
        }
        if app_busy {
            return Err(AiRefusal::AppBusy);
        }
        slot.last_job = slot.last_job.wrapping_add(1);
        let cancel = take_place(&mut slot);
        Ok(AiJob {
            place: Place(self.clone()),
            ticket: AiTicket {
                job: slot.last_job,
                photo,
                stat,
            },
            request,
            cancel,
        })
    }

    /// Takes the one place for a long job of many calls to the engine, as a scan of a folder. `None` while a job or
    /// a reservation holds it, and once closed. The caller refuses it first while an export or a merge runs.
    #[must_use]
    pub fn reserve(&self, feature: AiFeature) -> Option<AiReservation> {
        let mut slot = lock(&self.slot);
        if slot.closed || slot.running.is_some() {
            return None;
        }
        let cancel = take_place(&mut slot);
        Some(AiReservation {
            place: Place(self.clone()),
            feature,
            cancel,
        })
    }

    #[must_use]
    pub fn is_running(&self) -> bool {
        lock(&self.slot).running.is_some()
    }

    /// Asks the job to stop; true only when this call did it.
    pub fn cancel(&self) -> bool {
        match &lock(&self.slot).running {
            Some(cancel) if !cancel.is_canceled() => {
                cancel.cancel();
                true
            }
            _ => false,
        }
    }

    /// "Save CPU and RAM": the worker ends after each job.
    pub fn set_low_resource(&self, on: bool) {
        lock(&self.slot).low_resource = on;
        if on {
            self.end_worker();
        }
    }

    /// Ends an idle worker now.
    pub fn end_worker(&self) {
        let slot = lock(&self.slot);
        if slot.running.is_none() {
            self.engine.end_worker();
        }
    }

    /// The window closes: the job is canceled and no new one starts.
    pub fn close(&self) {
        let mut slot = lock(&self.slot);
        slot.closed = true;
        if let Some(cancel) = &slot.running {
            cancel.cancel();
        }
        if let Some(timer) = slot.idle_timer.take() {
            timer.cancel();
        }
        self.engine.end_worker();
    }

    fn finished(&self) {
        let mut slot = lock(&self.slot);
        slot.running = None;
        if slot.closed || slot.low_resource {
            self.engine.end_worker();
            return;
        }
        let timer = CancelToken::new();
        slot.idle_timer = Some(timer.clone());
        let engine = Arc::clone(&self.engine);
        let shared = Arc::clone(&self.slot);
        let idle = self.idle;
        std::thread::spawn(move || {
            if timer.wait_timeout(idle) {
                return;
            }
            // The timer is canceled only under this lock, so no job can start before the worker has ended.
            let slot = lock(&shared);
            if !timer.is_canceled() && slot.running.is_none() {
                engine.end_worker();
            }
        });
    }
}

/// The one place, held for many calls to the engine; free again on drop. The worker is not ended meanwhile, and
/// [`AiJobs::cancel`] and [`AiJobs::close`] cancel its token.
pub struct AiReservation {
    place: Place,
    feature: AiFeature,
    cancel: CancelToken,
}

impl std::fmt::Debug for AiReservation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiReservation")
            .field("feature", &self.feature)
            .finish_non_exhaustive()
    }
}

impl AiReservation {
    #[must_use]
    pub fn feature(&self) -> AiFeature {
        self.feature
    }

    /// For every call made under this reservation.
    #[must_use]
    pub fn cancel_token(&self) -> &CancelToken {
        &self.cancel
    }

    /// The models; its calls block.
    #[must_use]
    pub fn engine(&self) -> &dyn AiEngine {
        self.place.0.engine.as_ref()
    }
}

/// The running job.
pub struct AiJob {
    place: Place,
    ticket: AiTicket,
    request: AiRequest,
    cancel: CancelToken,
}

impl std::fmt::Debug for AiJob {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiJob")
            .field("ticket", &self.ticket)
            .finish_non_exhaustive()
    }
}

impl AiJob {
    #[must_use]
    pub fn ticket(&self) -> &AiTicket {
        &self.ticket
    }

    /// Runs the job. The place stays taken until the answer is dropped, so that no other job, export or merge
    /// starts while it is stored and [`AiJobs::cancel`] still reaches it. Blocks: a worker only.
    #[must_use]
    pub fn run(self, stage: &dyn Fn(AiStage)) -> AiAnswer {
        let result = run_ai(
            self.place.0.engine.as_ref(),
            &self.place.0.state,
            &self.request,
            &self.cancel,
            stage,
        );
        AiAnswer {
            ticket: self.ticket,
            result,
            cancel: self.cancel,
            _place: self.place,
        }
    }
}
