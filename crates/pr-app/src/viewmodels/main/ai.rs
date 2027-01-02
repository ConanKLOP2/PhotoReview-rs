//! Rust-only, no C# counterpart: the AI masks of the workspace Develop ("Select subject", "Select sky") and the model
//! files they need.
//!
//! A click starts a worker that asks the engine whether it can work and makes the picture: the unedited one on screen,
//! or the sensor base of a RAW developed from its sensor data. A missing model offers a download or an installation from
//! a file; nothing is fetched before the click on one of them. The job itself is [`AiJobs`]; its mask is stored by the
//! same worker and added as one history step. Leaving the photo cancels it.
//!
//! The Remove tool (`removal`) asks and runs the same way; its job ends with a patch in place of a mask.
//!
//! AI noise reduction of a RAW decodes the sensor data once more, without any denoised picture, and names the picture
//! the model stored in the recipe. It shows its question, progress and notes in the RAW panel, not in the Masks one.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use pr_core::abstractions::{FileStat, FileSystem};
use pr_core::ai::models::{DiskSpace, DownloadConsent, ModelError, ModelFile, ModelStore, ModelTransport};
use pr_core::catalog::types::is_raw_path;
use pr_core::edit::blob_store::{Blob, BlobKey, BlobKind, BlobShape, BlobStore};
use pr_core::edit::local::{Locals, MAX_MASKS, Mask, MaskTone, Picture, PictureOrigin, Point, Shape};
use pr_core::edit::recipe::{AiNoise, EditRecipe};
use pr_core::sync::CancelToken;
use pr_core::text::eq_ignore_case;
use pr_imaging::ai::{holes, noise, refine};
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::raw_linear::{HighlightMode, LinearImage};

use super::edit::{Gesture, Held};
use super::masks::with_locals;
use super::removal::{self, FillInput, RemovalAsk};
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::ai::{
    AI_IDLE_LIMIT, AI_THREAD, AiAnswer, AiEngine, AiError, AiFailure, AiFeature, AiJobs, AiNoiseRequest, AiOutput,
    AiRefusal, AiRequest, AiReservation, AiStage, AiStateStore, AiUnavailable,
};
use crate::coordinators::develop::{EditLook, SensorSource};
use crate::coordinators::raw_sensor::{BaseValues, RawState};
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::ai_texts::{self, AiText};
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::misc::app_log::AppLog;

/// The strength a first noise reduction gets.
pub const DEFAULT_NOISE_STRENGTH: u8 = 85;
/// Kept free beside the pictures a noise reduction writes, as the engine asks for.
const NOISE_DISK_RESERVE: u64 = 64 * 1024 * 1024;

/// The time the progress of a job is measured with.
pub type AiClock = Arc<dyn Fn() -> Instant + Send + Sync>;

/// The free disk space a noise reduction of a `width` x `height` photo may need: the picture it writes and its copy in
/// the store, 16-bit RGB each and uncompressed.
fn noise_disk_bytes((width, height): (u32, u32)) -> u64 {
    u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(2 * 6)
        .saturating_add(NOISE_DISK_RESERVE)
}

/// The time of one of `parts` done since `since`.
fn per_part(since: Instant, at: Instant, parts: usize) -> Option<Duration> {
    let parts = u32::try_from(parts).ok().filter(|&parts| parts > 0)?;
    Some(at.saturating_duration_since(since) / parts)
}

/// How long the parts of the running job take.
#[derive(Debug, Default)]
struct Timing {
    /// The parts done at the first time that counts, and that time.
    mark: Option<(usize, Instant)>,
    total: usize,
    left: Option<Duration>,
}

impl Timing {
    /// The time of one part, as far as the job has told it at `at`.
    fn stage(&mut self, stage: AiStage, at: Instant) -> Option<Duration> {
        match stage {
            // Also the second start, on the processor.
            AiStage::Starting | AiStage::Working { done: 0, .. } => {
                *self = Self::default();
                if let AiStage::Working { total, .. } = stage {
                    self.total = total;
                }
                None
            }
            AiStage::Working { done, total } => {
                self.total = total;
                // The first part includes loading the model: the time counts from its end.
                let Some((from, since)) = self.mark else {
                    self.mark = Some((done, at));
                    return None;
                };
                let each = per_part(since, at, done.saturating_sub(from))?;
                let left = u32::try_from(total.saturating_sub(done)).unwrap_or(u32::MAX);
                self.left = Some(each.saturating_mul(left));
                Some(each)
            }
            AiStage::Refining => {
                self.left = None;
                let (from, since) = self.mark?;
                per_part(since, at, self.total.saturating_sub(from))
            }
            AiStage::Storing => None,
        }
    }
}

/// What the AI tools need from the machine.
pub struct AiDeps {
    pub engine: Arc<dyn AiEngine>,
    pub state: AiStateStore,
    pub store: Arc<ModelStore>,
    /// Where the masks are stored: the folder of the pictures of the edits.
    pub blobs: Arc<BlobStore>,
    pub transport: Arc<dyn ModelTransport>,
    pub space: Arc<dyn DiskSpace>,
}

impl std::fmt::Debug for AiDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiDeps").finish_non_exhaustive()
    }
}

struct Setup {
    jobs: AiJobs,
    engine: Arc<dyn AiEngine>,
    store: Arc<ModelStore>,
    blobs: Arc<BlobStore>,
    transport: Arc<dyn ModelTransport>,
    space: Arc<dyn DiskSpace>,
}

/// What a click on one of the buttons of the models, or on "Make again", asked for.
#[derive(Debug, Clone)]
pub(super) struct Ask {
    pub(super) photo: String,
    pub(super) folder_epoch: i64,
    pub(super) kind: Kind,
}

#[derive(Debug, Clone)]
pub(super) enum Kind {
    Mask {
        origin: PictureOrigin,
        /// The place and the picture of the mask that is made again. Two masks can hold the same picture, so the place
        /// decides while it still holds it.
        replace: Option<(usize, BlobKey)>,
    },
    Removal(RemovalAsk),
    /// AI noise reduction of the RAW.
    Noise {
        /// "Make again": the recipe had a denoised picture when it was asked for.
        remake: bool,
        /// Development from sensor data was on when it was asked for.
        developed: bool,
    },
}

impl Kind {
    fn feature(&self) -> AiFeature {
        match self {
            Self::Mask {
                origin: PictureOrigin::Subject,
                ..
            } => AiFeature::Subject,
            Self::Mask {
                origin: PictureOrigin::Sky,
                ..
            } => AiFeature::Sky,
            Self::Removal(_) => AiFeature::Fill,
            Self::Noise { .. } => AiFeature::Noise,
        }
    }

    fn is_noise(&self) -> bool {
        matches!(self, Self::Noise { .. })
    }

    fn wait_text(&self) -> AiText {
        match self.feature() {
            AiFeature::Subject => AiText::SubjectWait,
            AiFeature::Fill => AiText::RemoveWait,
            // No `Kind` asks for the last three.
            AiFeature::Sky | AiFeature::Noise | AiFeature::FaceDetect | AiFeature::FaceEmbed | AiFeature::Upscale => {
                AiText::SkyWait
            }
        }
    }
}

enum Busy {
    Preparing {
        id: u64,
        ask: Ask,
        cancel: CancelToken,
    },
    Running {
        id: u64,
        ask: Ask,
        /// The number of the job in [`AiJobs`].
        job: u64,
        model: Box<ModelFile>,
        /// The stat the file is expected to have when the job ends: a rating written into it keeps the pixels.
        stat: FileStat,
        /// The size of the upright photo the picture stands for.
        frame: (u32, u32),
        stage: AiStage,
        timing: Timing,
    },
    Fetching {
        id: u64,
        /// Started once the model is there; `None` once the photo was left.
        ask: Option<Ask>,
        cancel: CancelToken,
        done: u64,
        total: u64,
    },
}

/// The AI tools of one window.
#[derive(Default)]
pub(super) struct AiState {
    setup: Option<Setup>,
    busy: Option<Busy>,
    /// The missing model the user is asked about.
    offer: Option<(Ask, ModelFile)>,
    /// What the last job had to say.
    note: Option<String>,
    /// Why the last download or installation failed, for the AI models panel.
    fetch_error: Option<String>,
    /// The last thing asked for was a noise reduction: the note is for the RAW panel.
    pub(super) noise_asked: bool,
    /// `None`: the clock of the machine.
    clock: Option<AiClock>,
    /// The time of one tile of the noise reduction, as last measured on this machine.
    tile_time: Option<Duration>,
    /// The bytes the stored denoised pictures take, as last listed.
    denoised: u64,
    /// The installed models, once listed.
    installed: Option<Vec<ModelFile>>,
    listing: Option<u64>,
    removing: bool,
    next_id: u64,
}

impl AiState {
    fn take_id(&mut self) -> u64 {
        self.next_id = self.next_id.wrapping_add(1);
        self.next_id
    }
}

/// Why no picture was made for a job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AiPrepareError {
    Unavailable(AiUnavailable),
    Unreadable,
    /// The picture at hand is smaller than the photo; only a removal needs the whole one.
    NotFullSize,
    NothingPainted,
    TooMuchPainted,
    TooManyAreas,
    /// Not enough free disk space for a noise reduction.
    DiskFull {
        needed: u64,
        free: u64,
    },
}

/// What a worker made of the photo for a job.
#[derive(Debug)]
pub enum AiPicture {
    Upright(Arc<PixelBuffer>),
    Fill(Box<FillInput>),
    /// The sensor data a noise model reads.
    Noise(Arc<LinearImage>),
}

/// A mask or a patch that was stored, or why not.
type Stored = Result<StoredPicture, String>;

#[derive(Debug)]
pub struct StoredPicture {
    key: BlobKey,
    pixels: Arc<Blob>,
    /// Where a patch lies; of a mask it says nothing.
    area: (Point, Point),
}

/// What the workers of the AI tools answer.
#[derive(Debug)]
pub enum AiEvent {
    Prepared {
        id: u64,
        result: Result<AiPicture, AiPrepareError>,
    },
    Stage {
        id: u64,
        stage: AiStage,
        /// When the job said it.
        at: Instant,
    },
    /// The job ended; `answer` is `None` when it panicked.
    Done {
        id: u64,
        answer: Option<Box<AiAnswer>>,
        stored: Option<Stored>,
    },
    Progress {
        id: u64,
        done: u64,
        total: u64,
    },
    /// A download or an installation from a file ended.
    Fetched {
        id: u64,
        result: Result<(), ModelError>,
    },
    Listed {
        id: u64,
        installed: Vec<ModelFile>,
        /// The bytes of the stored denoised pictures.
        denoised: u64,
    },
    Removed {
        result: Result<(), ModelError>,
    },
}

/// The question about a missing model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiOfferView {
    pub lines: Vec<String>,
    /// The list gives an address.
    pub download: bool,
}

/// The task a panel shows a bar for.
#[derive(Debug, Clone, PartialEq)]
pub struct AiProgressView {
    pub text: String,
    /// The share done; `None` while it is unknown.
    pub fraction: Option<f32>,
    /// The task can be cancelled.
    pub cancel: bool,
}

/// What the RAW panel shows of AI noise reduction.
#[derive(Debug, Clone, PartialEq)]
pub struct AiNoiseView {
    /// The strength of the denoised picture of the edit; `None` without one.
    pub strength: Option<u8>,
    /// How long a run takes and the disk space it needs.
    pub estimate: Vec<String>,
    /// A run also turns on development from sensor data.
    pub turns_on_sensor: bool,
    pub status: AiPanelView,
}

/// What the Masks panel shows of the AI tools.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct AiPanelView {
    pub offer: Option<AiOfferView>,
    pub progress: Option<AiProgressView>,
    pub note: Option<String>,
}

/// `done` of `total` as a share; `None` while the total is unknown.
fn share(done: u64, total: u64) -> Option<f32> {
    // A bar needs no more precision.
    (total > 0).then(|| (done as f64 / total as f64).min(1.0) as f32)
}

/// How far the running job is, as far as its stage tells.
fn stage_share(stage: AiStage) -> Option<f32> {
    match stage {
        AiStage::Working { done, total } => share(done as u64, total as u64),
        AiStage::Starting | AiStage::Refining | AiStage::Storing => None,
    }
}

fn model_for(store: &ModelStore, feature: AiFeature) -> Option<&ModelFile> {
    let feature = feature.model_feature();
    store.models().iter().find(|model| model.feature == feature)
}

/// The host a model is downloaded from.
fn host_of(url: &str) -> Option<&str> {
    url.strip_prefix("https://")?.split('/').next()
}

/// The upright picture the model looks at, when the engine can work at all. Runs on a worker.
fn prepare(
    engine: &dyn AiEngine,
    feature: AiFeature,
    base: &PlatformImage,
    sensor: Option<&SensorSource>,
    values: BaseValues,
    cancel: &CancelToken,
) -> Result<Arc<PixelBuffer>, AiPrepareError> {
    engine
        .availability(feature, cancel)
        .map_err(AiPrepareError::Unavailable)?;
    let picture = if values.raw.is_on() {
        sensor.and_then(|sensor| sensor.base(values))
    } else {
        base.as_pixels().cloned()
    };
    picture.ok_or(AiPrepareError::Unreadable)
}

/// The sensor data a noise model reads, when the engine can work and the disk has room. Runs on a worker.
fn prepare_noise(
    engine: &dyn AiEngine,
    space: &dyn DiskSpace,
    folder: &Path,
    sensor: Option<&SensorSource>,
    size: (u32, u32),
    cancel: &CancelToken,
) -> Result<AiPicture, AiPrepareError> {
    engine
        .availability(AiFeature::Noise, cancel)
        .map_err(AiPrepareError::Unavailable)?;
    let needed = noise_disk_bytes(size);
    // The folder of the store may not be there yet.
    let free = folder.ancestors().find_map(|folder| space.available_bytes(folder).ok());
    if let Some(free) = free.filter(|&free| free < needed) {
        return Err(AiPrepareError::DiskFull { needed, free });
    }
    sensor
        .and_then(|sensor| sensor.plain(cancel))
        .map(|image| AiPicture::Noise(Arc::new(image)))
        .ok_or(AiPrepareError::Unreadable)
}

fn store_mask(blobs: &BlobStore, mask: &refine::Mask, frame: (u32, u32)) -> Stored {
    let side = |length: usize| u32::try_from(length).map_err(|error| error.to_string());
    let blob = Blob {
        kind: BlobKind::Mask,
        shape: BlobShape {
            width: side(mask.width)?,
            height: side(mask.height)?,
            source_width: frame.0,
            source_height: frame.1,
        },
        pixels: mask.data.clone(),
    };
    store_blob(blobs, blob, Default::default())
}

fn store_patch(blobs: &BlobStore, filled: &PixelBuffer, plan: &holes::Removal) -> Stored {
    let (blob, area) = removal::make_patch(filled, plan).ok_or_else(|| "the patch could not be made".to_owned())?;
    store_blob(blobs, blob, area)
}

fn store_blob(blobs: &BlobStore, blob: Blob, area: (Point, Point)) -> Stored {
    let key = blobs.put(&blob).map_err(|error| error.to_string())?;
    Ok(StoredPicture {
        key,
        pixels: Arc::new(blob),
        area,
    })
}

impl MainViewModel {
    /// Connects the AI tools. Once, before the first photo; nothing is read and nothing is started.
    pub fn set_ai(&mut self, deps: AiDeps) {
        let jobs = AiJobs::new(Arc::clone(&deps.engine), deps.state, AI_IDLE_LIMIT);
        jobs.set_low_resource(self.low_resource_state().is_some_and(|(on, _)| on));
        self.ai.setup = Some(Setup {
            jobs,
            engine: deps.engine,
            store: deps.store,
            blobs: deps.blobs,
            transport: deps.transport,
            space: deps.space,
        });
    }

    /// An AI job runs: no export and no blend starts.
    pub fn is_ai_running(&self) -> bool {
        matches!(self.ai.busy, Some(Busy::Preparing { .. }))
            || self.ai.setup.as_ref().is_some_and(|setup| setup.jobs.is_running())
    }

    /// The place of the AI tools for a long job of many calls: while it is held no other AI job, export, blend or
    /// removal of a model starts. `None` while one of those runs.
    pub fn reserve_ai(&self, feature: AiFeature) -> Option<AiReservation> {
        if self.is_closed
            || self.close_deferred.get()
            || self.ai.removing
            || self.other_heavy_job()
            || self.batch_edit_running()
        {
            return None;
        }
        self.ai.setup.as_ref()?.jobs.reserve(feature)
    }

    pub(super) fn ai_idle(&self) -> bool {
        self.ai.busy.is_none() && self.ai.listing.is_none() && !self.ai.removing
    }

    pub(super) fn show_ai_waits(&mut self) -> ChangeSet {
        let text = self.ai_text(AiText::ExportWaits);
        self.set_status_text(&text)
    }

    /// Ends an idle worker: before an export or a blend, which need the memory.
    pub(super) fn end_ai_worker(&self) {
        if let Some(setup) = &self.ai.setup {
            setup.jobs.end_worker();
        }
    }

    pub(super) fn ai_low_resource(&self, on: bool) {
        if let Some(setup) = &self.ai.setup {
            setup.jobs.set_low_resource(on);
        }
    }

    fn ai_text(&self, text: AiText) -> String {
        self.with_ctx(|ctx| ai_texts::text_for(ctx.texts.code(), text))
    }

    pub(super) fn ai_note(&mut self, text: AiText) -> ChangeSet {
        self.ai.note = Some(self.ai_text(text));
        self.crop_changed()
    }

    /// What the Masks panel shows; `None` while the AI tools are not connected.
    pub fn ai_view(&self) -> Option<AiPanelView> {
        self.ai_status(false)
    }

    /// Test seam: replaces the clock the progress of a job is measured with.
    pub fn set_ai_clock(&mut self, clock: AiClock) {
        self.ai.clock = Some(clock);
    }

    fn ai_clock(&self) -> AiClock {
        self.ai
            .clock
            .clone()
            .unwrap_or_else(|| Arc::new(Instant::now) as AiClock)
    }

    /// The bytes the stored denoised pictures take, as last listed with the models.
    pub fn ai_denoised_bytes(&self) -> u64 {
        self.ai.denoised
    }

    /// The size of the upright photo on screen.
    fn ai_frame(&self) -> Option<(u32, u32)> {
        let (width, height) = self.presenter.uncropped_size()?;
        Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?))
    }

    /// How long a noise reduction of the photo takes on this machine: measured, once a tile was timed.
    fn noise_time_line(&self, code: &str) -> String {
        let whole = self.ai.tile_time.zip(self.ai_frame()).map(|(each, (width, height))| {
            let tiles = u32::try_from(noise::tile_count(width, height)).unwrap_or(u32::MAX);
            each.saturating_mul(tiles)
        });
        ai_texts::noise_time(code, whole)
    }

    /// What the RAW panel shows of AI noise reduction; `None` without the AI tools, and for a photo that is no RAW.
    pub fn ai_noise_view(&self) -> Option<AiNoiseView> {
        self.ai.setup.as_ref()?;
        let recipe = self.edit_recipe()?;
        if !self.edit_photo().is_some_and(is_raw_path) {
            return None;
        }
        let code = self.language();
        let mut estimate = vec![self.noise_time_line(&code)];
        if let Some(size) = self.ai_frame() {
            estimate.push(ai_texts::noise_disk(&code, noise_disk_bytes(size)));
        }
        Some(AiNoiseView {
            strength: recipe.ai_noise.as_ref().map(|noise| noise.strength),
            estimate,
            turns_on_sensor: !recipe.raw.is_on(),
            status: self.ai_status(true)?,
        })
    }

    /// The RAW panel says why the photo has no noise reduction: it is no RAW, and the tools are there.
    pub(crate) fn ai_noise_refused(&self) -> bool {
        self.ai.setup.is_some()
            && self.presenter.raw_unavailable().is_some()
            && self.edit_photo().is_some_and(|photo| !is_raw_path(photo))
    }

    /// "Reduce noise with AI" and its "Make again", on the `photo` and folder load the button was built for.
    pub fn reduce_noise(&mut self, photo: &str, folder_epoch: i64) -> ChangeSet {
        let usable = matches!(self.presenter.raw_unavailable(), Some(None));
        if !usable || !self.takes_mask_commands(photo, folder_epoch) || !self.raw_target(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let remake = self.edit_recipe().is_some_and(|recipe| recipe.ai_noise.is_some());
        let developed = self.edit_recipe().is_some_and(|recipe| recipe.raw.is_on());
        self.start_ai(Ask {
            photo: photo.to_owned(),
            folder_epoch,
            kind: Kind::Noise { remake, developed },
        })
    }

    /// A noise reduction of the photo in edit mode is asked about, prepared, running or waits for its model.
    pub(super) fn noise_pending(&self) -> bool {
        let here =
            |ask: &Ask| ask.kind.is_noise() && self.edit_photo().is_some_and(|photo| eq_ignore_case(&ask.photo, photo));
        self.ai.offer.as_ref().is_some_and(|(ask, _)| here(ask))
            || match &self.ai.busy {
                Some(Busy::Preparing { ask, .. } | Busy::Running { ask, .. }) => here(ask),
                Some(Busy::Fetching { ask, .. }) => ask.as_ref().is_some_and(here),
                None => false,
            }
    }

    /// The noise reduction was taken out of the recipe: no job asked for it goes on. A download does.
    pub(super) fn cancel_noise(&mut self) -> ChangeSet {
        self.cancel_asked(Kind::is_noise)
    }

    /// Painting was taken back: no removal that `wanted` names goes on. "Make again" keeps its own strokes.
    pub(super) fn cancel_new_removal(&mut self, wanted: impl Fn(&RemovalAsk) -> bool) -> ChangeSet {
        self.cancel_asked(|kind| matches!(kind, Kind::Removal(ask) if ask.replace.is_none() && wanted(ask)))
    }

    /// The photo is reset: no job asked for it may add to it again. Where the reset keeps the masks and removals, only
    /// a noise reduction ends. A download goes on.
    pub(super) fn cancel_ai_for_reset(&mut self, keeps_masks: bool) -> ChangeSet {
        if self.ai.busy.is_none() && self.ai.offer.is_none() {
            return ChangeSet::default();
        }
        self.cancel_asked(|kind| !keeps_masks || kind.is_noise())
    }

    /// The question and the job of an `unwanted` kind end. A download goes on, with nothing to follow it.
    fn cancel_asked(&mut self, unwanted: impl Fn(&Kind) -> bool) -> ChangeSet {
        if self.ai.offer.as_ref().is_some_and(|(ask, _)| unwanted(&ask.kind)) {
            self.ai.offer = None;
        }
        match &mut self.ai.busy {
            Some(Busy::Preparing { ask, cancel, .. }) if unwanted(&ask.kind) => {
                cancel.cancel();
                self.ai.busy = None;
            }
            Some(Busy::Running { ask, .. }) if unwanted(&ask.kind) => {
                if let Some(setup) = &self.ai.setup {
                    setup.jobs.cancel();
                }
            }
            Some(Busy::Fetching { ask, .. }) if ask.as_ref().is_some_and(|ask| unwanted(&ask.kind)) => *ask = None,
            _ => {}
        }
        self.crop_changed()
    }

    /// A write of this window changed the stat of `path`, not its pixels: a running job stays valid.
    pub(super) fn ai_file_rewritten(&mut self, path: &str, before: FileStat, after: FileStat) {
        if let Some(Busy::Running { ask, stat, .. }) = &mut self.ai.busy
            && eq_ignore_case(&ask.photo, path)
            && *stat == before
        {
            *stat = after;
        }
    }

    /// A recipe without a noise reduction is shown (undone, reset or written elsewhere): a "Make again" still on its
    /// way has no use any more.
    pub(super) fn cancel_lost_remake(&mut self, recipe: &EditRecipe) -> ChangeSet {
        let remake = |ask: &Ask| matches!(ask.kind, Kind::Noise { remake: true, .. });
        let pending = self.ai.offer.as_ref().is_some_and(|(ask, _)| remake(ask))
            || match &self.ai.busy {
                Some(Busy::Preparing { ask, .. } | Busy::Running { ask, .. }) => remake(ask),
                Some(Busy::Fetching { ask, .. }) => ask.as_ref().is_some_and(remake),
                None => false,
            };
        if recipe.ai_noise.is_some() || !pending {
            return ChangeSet::default();
        }
        self.cancel_noise()
    }

    /// The note of a noise reduction that ran: taken back with the step it speaks of.
    pub(super) fn forget_noise_note(&mut self) {
        if self.ai.noise_asked {
            self.ai.note = None;
        }
    }

    fn wait_line(&self, ask: &Ask, code: &str) -> String {
        if ask.kind.is_noise() {
            self.noise_time_line(code)
        } else {
            ai_texts::text_for(code, ask.kind.wait_text())
        }
    }

    /// The question, progress and note of the noise reduction (`noise`) or of the other tools.
    fn ai_status(&self, noise: bool) -> Option<AiPanelView> {
        self.ai.setup.as_ref()?;
        let code = self.language();
        let offered = self.ai.offer.as_ref().filter(|(ask, _)| ask.kind.is_noise() == noise);
        let offer = offered.map(|(ask, model)| {
            let host = model.url.as_deref().and_then(host_of);
            let mut lines = vec![ai_texts::text_for(&code, AiText::OfferTitle)];
            lines.extend(ai_texts::offer_lines(
                &code,
                &model.id,
                host,
                model.bytes,
                &model.licence,
                &model.attribution,
            ));
            lines.push(self.wait_line(ask, &code));
            AiOfferView {
                lines,
                download: model.url.is_some(),
            }
        });
        let waiting = |ask: &Ask, stage, left: Option<Duration>| {
            let stage = ai_texts::stage_text(&code, stage);
            let wait = match left {
                Some(left) => ai_texts::noise_left(&code, left),
                None => self.wait_line(ask, &code),
            };
            format!("{stage} {wait}")
        };
        let here = |ask: &Ask| ask.kind.is_noise() == noise && Some(ask.photo.as_str()) == self.edit_photo();
        let job = |text: String, fraction: Option<f32>| AiProgressView {
            text,
            fraction,
            cancel: true,
        };
        let running = match &self.ai.busy {
            Some(Busy::Preparing { ask, .. }) if here(ask) => Some(job(waiting(ask, AiStage::Starting, None), None)),
            Some(Busy::Running { ask, stage, timing, .. }) if here(ask) => {
                let left = timing.left.filter(|_| ask.kind.is_noise());
                Some(job(waiting(ask, *stage, left), stage_share(*stage)))
            }
            Some(Busy::Fetching { ask, done, total, .. })
                if ask.as_ref().map_or(self.ai.noise_asked, |ask| ask.kind.is_noise()) == noise =>
            {
                Some(job(ai_texts::fetch_text(&code, *done, *total), share(*done, *total)))
            }
            _ => None,
        };
        // The picture of a noise reduction is built again after its job, or when the photo is opened again.
        let state = if noise { self.presenter.raw_state() } else { None };
        let failed = matches!(state, Some(RawState::Failed(_)));
        let developing =
            state == Some(RawState::Developing) && self.edit_recipe().is_some_and(|recipe| recipe.ai_noise.is_some());
        let rebuilding = noise && running.is_none() && !failed && (developing || self.noise_waits());
        let progress = running.or_else(|| {
            rebuilding.then(|| AiProgressView {
                text: ai_texts::text_for(&code, AiText::Rebuilding),
                fraction: None,
                cancel: false,
            })
        });
        // "Noise reduced." never stands under a picture that does not show it.
        let done = ai_texts::text_for(&code, AiText::NoiseDone);
        let note = self
            .ai
            .note
            .clone()
            .filter(|note| self.ai.noise_asked == noise && !((rebuilding || failed) && note.starts_with(&done)));
        Some(AiPanelView { offer, progress, note })
    }

    /// "Select subject" and "Select sky", on the `photo` and folder load the button was built for.
    pub fn select_ai_mask(&mut self, photo: &str, folder_epoch: i64, origin: PictureOrigin) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        if self.masks().len() >= MAX_MASKS {
            let text = self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), WorkspaceText::MasksFull));
            return self.set_edit_status(text);
        }
        self.start_ai(Ask {
            photo: photo.to_owned(),
            folder_epoch,
            kind: Kind::Mask { origin, replace: None },
        })
    }

    /// "Make again" of the picture mask `index`: its picture is replaced, its other values stay.
    pub fn remake_ai_mask(&mut self, photo: &str, folder_epoch: i64, index: usize) -> ChangeSet {
        if !self.takes_mask_commands(photo, folder_epoch) {
            return ChangeSet::default();
        }
        let Some(mask) = self.masks().get(index).cloned() else {
            return ChangeSet::default();
        };
        let Shape::Picture(picture) = &mask.shape else {
            return ChangeSet::default();
        };
        self.start_ai(Ask {
            photo: photo.to_owned(),
            folder_epoch,
            kind: Kind::Mask {
                origin: picture.origin,
                replace: Some((index, picture.key)),
            },
        })
    }

    pub(super) fn start_ai(&mut self, mut ask: Ask) -> ChangeSet {
        if self.ai.setup.is_none() || self.close_deferred.get() {
            return ChangeSet::default();
        }
        self.ai.offer = None;
        self.ai.note = None;
        self.ai.noise_asked = ask.kind.is_noise();
        let refusal = if self.ai.busy.is_some() || self.is_ai_running() {
            Some(AiRefusal::Busy)
        } else if self.is_exporting() || self.is_merging() || self.batch_edit_running() || self.features_heavy() {
            Some(AiRefusal::AppBusy)
        } else {
            None
        };
        if let Some(refusal) = refusal {
            self.ai.note = Some(ai_texts::refusal_text(&self.language(), refusal));
            return self.crop_changed();
        }
        // The size on screen is that of the source only once it is there.
        if self.presenter.is_developing() {
            return self.ai_note(AiText::Developing);
        }
        let (Some(recipe), Some(base)) = (self.edit_recipe(), self.presenter.unedited_image()) else {
            return self.ai_note(AiText::Unreadable);
        };
        let look = self.placed_look(EditLook::of(&recipe));
        let raw = look.raw;
        let shown_noise = removal::shown_noise(&recipe);
        let values = BaseValues::of(&look);
        let sensor = match &ask.kind {
            Kind::Removal(_) => self.presenter.sensor_source().map(SensorSource::whole),
            Kind::Mask { .. } | Kind::Noise { .. } => self.presenter.sensor_source(),
        };
        let feature = ask.kind.feature();
        let size = self.ai_frame();
        if ask.kind.is_noise() && size.is_none() {
            return self.ai_note(AiText::Unreadable);
        }
        let noisy = size.filter(|_| ask.kind.is_noise());
        let fill = match &mut ask.kind {
            Kind::Mask { .. } | Kind::Noise { .. } => None,
            Kind::Removal(removal) => {
                removal.raw = raw.clamped();
                removal.noise = shown_noise;
                let frame = self
                    .presenter
                    .uncropped_size()
                    .and_then(|(width, height)| Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?)));
                let Some(frame) = frame else {
                    return self.ai_note(AiText::Unreadable);
                };
                let earlier = self.earlier_removals(removal.replace);
                removal.earlier = earlier
                    .iter()
                    .filter(|under| under.on)
                    .map(|under| (under.patch, under.area))
                    .collect();
                Some((frame, removal.strokes.clone(), earlier, removal.raw))
            }
        };
        let Some(setup) = &self.ai.setup else {
            return ChangeSet::default();
        };
        let engine = Arc::clone(&setup.engine);
        let noisy = noisy.map(|size| (size, Arc::clone(&setup.space), setup.blobs.folder().to_path_buf()));
        let cancel = CancelToken::new();
        let id = self.ai.take_id();
        self.ai.busy = Some(Busy::Preparing {
            id,
            ask,
            cancel: cancel.clone(),
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            AI_THREAD,
            Box::new(move || {
                let result = catch_job(
                    || {
                        if let Some((size, space, folder)) = noisy {
                            let sensor = sensor.as_ref();
                            return prepare_noise(engine.as_ref(), space.as_ref(), &folder, sensor, size, &cancel);
                        }
                        let picture = prepare(engine.as_ref(), feature, &base, sensor.as_ref(), values, &cancel)?;
                        match fill {
                            None => Ok(AiPicture::Upright(picture)),
                            Some((frame, strokes, earlier, raw)) => {
                                removal::prepare_fill(picture, frame, &strokes, earlier, raw, &cancel)
                                    .map(AiPicture::Fill)
                            }
                        }
                    },
                    |text| {
                        AppLog::global().error(&format!("Preparing a picture for a model panicked: {text}"), None);
                        Err(AiPrepareError::Unreadable)
                    },
                );
                inbox.send(MainEvent::Ai(AiEvent::Prepared { id, result }));
            }),
        );
        self.crop_changed()
    }

    fn on_ai_prepared(&mut self, id: u64, result: Result<AiPicture, AiPrepareError>) -> ChangeSet {
        if !matches!(&self.ai.busy, Some(Busy::Preparing { id: running, .. }) if *running == id) {
            return ChangeSet::default();
        }
        let Some(Busy::Preparing { ask, .. }) = self.ai.busy.take() else {
            return ChangeSet::default();
        };
        let changed = self.crop_changed();
        // Not the mask commands: a job asked in the workspace goes on after a change to Classic.
        if !self.takes_commands_for(&ask.photo, ask.folder_epoch) {
            return changed;
        }
        self.ai.noise_asked = ask.kind.is_noise();
        let code = self.language();
        let Some(setup) = &self.ai.setup else {
            return changed;
        };
        let model = model_for(&setup.store, ask.kind.feature()).cloned();
        let picture = match (result, &model) {
            (Ok(picture), Some(_)) => picture,
            (Err(AiPrepareError::Unavailable(AiUnavailable::NotInstalled)), Some(model)) => {
                self.ai.offer = Some((ask, model.clone()));
                return self.crop_changed();
            }
            (Err(AiPrepareError::Unreadable), _) => return self.ai_note(AiText::Unreadable),
            (Err(AiPrepareError::NotFullSize), _) => return self.ai_note(AiText::NotFullSize),
            (Err(AiPrepareError::NothingPainted), _) => return self.ai_note(AiText::NothingPainted),
            (Err(AiPrepareError::TooMuchPainted), _) => return self.ai_note(AiText::RemoveTooLarge),
            (Err(AiPrepareError::TooManyAreas), _) => return self.ai_note(AiText::RemoveTooManyAreas),
            (Err(AiPrepareError::DiskFull { needed, free }), _) => {
                self.ai.note = Some(ai_texts::noise_disk_full(&code, needed, free));
                return self.crop_changed();
            }
            (Err(AiPrepareError::Unavailable(why)), _) => {
                self.ai.note = ai_texts::failure_text(&code, &AiFailure::Unavailable(why));
                return self.crop_changed();
            }
            (Ok(_), None) => {
                let missing = AiFailure::Unavailable(AiUnavailable::FilesMissing);
                self.ai.note = ai_texts::failure_text(&code, &missing);
                return self.crop_changed();
            }
        };
        let Some(model) = model else {
            return changed;
        };
        let frame = self
            .presenter
            .uncropped_size()
            .and_then(|(width, height)| Some((u32::try_from(width).ok()?, u32::try_from(height).ok()?)));
        let stat = self.file_system.get_file_stat(Path::new(&ask.photo));
        let (Some(frame), Some(stat)) = (frame, stat) else {
            return self.ai_note(AiText::Unreadable);
        };
        let (request, plan) = match picture {
            AiPicture::Upright(picture) => match ask.kind.feature() {
                AiFeature::Sky => (AiRequest::Sky(picture), None),
                _ => (AiRequest::Subject(picture), None),
            },
            AiPicture::Fill(input) => {
                let FillInput { picture, painted, plan } = *input;
                (AiRequest::Fill { picture, painted }, Some(plan))
            }
            AiPicture::Noise(image) => {
                let Some(setup) = &self.ai.setup else {
                    return changed;
                };
                let request = AiNoiseRequest {
                    image,
                    highlight: HighlightMode::Blend,
                    folder: setup.blobs.folder().to_path_buf(),
                };
                (AiRequest::Noise(request), None)
            }
        };
        let app_busy = self.is_exporting() || self.is_merging() || self.batch_edit_running() || self.features_heavy();
        let Some(setup) = &self.ai.setup else {
            return changed;
        };
        let job = match setup.jobs.start(ask.photo.clone(), stat, request, app_busy) {
            Ok(job) => job,
            Err(refusal) => {
                self.ai.note = Some(ai_texts::refusal_text(&code, refusal));
                return self.crop_changed();
            }
        };
        let blobs = Arc::clone(&setup.blobs);
        let store = Arc::clone(&setup.store);
        let model_id = model.id.clone();
        let id = self.ai.take_id();
        self.ai.busy = Some(Busy::Running {
            id,
            ask,
            job: job.ticket().job,
            model: Box::new(model),
            stat,
            frame,
            stage: AiStage::Starting,
            timing: Timing::default(),
        });
        let clock = self.ai_clock();
        let inbox = self.inbox.clone();
        self.runner.run(
            AI_THREAD,
            Box::new(move || {
                let progress = inbox.clone();
                let ended = catch_job(
                    || {
                        let say = |stage| {
                            let at = clock();
                            progress.send(MainEvent::Ai(AiEvent::Stage { id, stage, at }));
                        };
                        let answer = job.run(&say);
                        let stored = match &answer.result {
                            Ok(AiOutput::Mask(Some(mask))) => {
                                say(AiStage::Storing);
                                Some(store_mask(&blobs, mask, frame))
                            }
                            Ok(AiOutput::Filled(filled)) => plan.as_ref().map(|plan| {
                                say(AiStage::Storing);
                                store_patch(&blobs, filled, plan)
                            }),
                            Err(AiFailure::Model(AiError::ModelDamaged)) => {
                                if let Err(error) = store.remove(&model_id) {
                                    AppLog::global().error("A damaged model was not removed", Some(&error));
                                }
                                None
                            }
                            _ => None,
                        };
                        Some((Box::new(answer), stored))
                    },
                    |text| {
                        AppLog::global().error(&format!("An AI job panicked: {text}"), None);
                        None
                    },
                );
                let (answer, stored) = ended.map_or((None, None), |(answer, stored)| (Some(answer), stored));
                inbox.send(MainEvent::Ai(AiEvent::Done { id, answer, stored }));
            }),
        );
        self.crop_changed()
    }

    fn on_ai_done(&mut self, id: u64, answer: Option<Box<AiAnswer>>, stored: Option<Stored>) -> ChangeSet {
        if !matches!(&self.ai.busy, Some(Busy::Running { id: running, .. }) if *running == id) {
            return ChangeSet::default();
        }
        let Some(Busy::Running {
            ask,
            job,
            model,
            stat: expected,
            frame,
            ..
        }) = self.ai.busy.take()
        else {
            return ChangeSet::default();
        };
        let mut result = self.crop_changed();
        // As in `on_ai_prepared`: the edit is the same in both layouts.
        if !self.takes_commands_for(&ask.photo, ask.folder_epoch) {
            return result;
        }
        self.ai.noise_asked = ask.kind.is_noise();
        let code = self.language();
        // The answer holds the place of the job until the end of this call.
        let Some(answer) = answer else {
            let panicked = AiFailure::Model(AiError::Crashed);
            self.ai.note = ai_texts::failure_text(&code, &panicked);
            return result;
        };
        let found = self.file_system.get_file_stat(Path::new(&ask.photo));
        // A file this window has written since holds the same pixels under a new stat.
        let seen = if found == Some(expected) {
            Some(answer.ticket.stat)
        } else {
            found
        };
        if !answer.is_wanted(job, &ask.photo, seen) {
            // Only the file differs: a canceled job says nothing.
            if answer.is_wanted(job, &ask.photo, Some(answer.ticket.stat)) {
                result.merge(self.ai_note(AiText::PhotoChanged));
            }
            return result;
        }
        match &answer.result {
            Err(failure) => {
                if matches!(failure, AiFailure::Model(AiError::ModelDamaged)) {
                    self.forget_ai_models();
                }
                if let Some(detail) = ai_texts::log_detail(failure) {
                    AppLog::global().error(&format!("An AI job failed: {detail}"), None);
                }
                self.ai.note = ai_texts::failure_text(&code, failure);
            }
            Ok(AiOutput::Mask(None)) => {
                let nothing = match ask.kind.feature() {
                    AiFeature::Sky => AiText::NothingSky,
                    _ => AiText::NothingSubject,
                };
                result.merge(self.ai_note(nothing));
            }
            Ok(AiOutput::Mask(Some(_)) | AiOutput::Filled(_)) => match stored {
                Some(Ok(StoredPicture { key, pixels, area })) => match ask.kind {
                    Kind::Mask { origin, replace } => {
                        let picture = Picture {
                            key,
                            origin,
                            model: model.id,
                            version: model.version,
                            frame,
                            pixels: Some(pixels),
                        };
                        result.merge(self.add_picture_mask(replace, picture));
                    }
                    Kind::Removal(removal) => result.merge(self.add_removal(removal, key, pixels, area)),
                    // Its picture is stored by the engine.
                    Kind::Noise { .. } => {}
                },
                stored => {
                    if let Some(Err(detail)) = stored {
                        AppLog::global().error(&format!("A picture of a model was not stored: {detail}"), None);
                    }
                    let text = match ask.kind {
                        Kind::Mask { .. } => AiText::NotStored,
                        Kind::Removal(_) => AiText::RemoveNotStored,
                        Kind::Noise { .. } => AiText::NotStored,
                    };
                    result.merge(self.ai_note(text));
                }
            },
            Ok(AiOutput::Denoised(key)) => {
                if let Kind::Noise { remake, developed } = ask.kind {
                    let noise = AiNoise {
                        base: *key,
                        model: model.id,
                        version: model.version,
                        strength: DEFAULT_NOISE_STRENGTH,
                    };
                    result.merge(self.finish_noise(noise, remake, developed));
                }
            }
        }
        result
    }

    /// Names the denoised picture in the recipe, as one step, and says what else that did and what may follow.
    fn finish_noise(&mut self, noise: AiNoise, remake: bool, developed: bool) -> ChangeSet {
        let Some(before) = self.edit_recipe() else {
            return ChangeSet::default();
        };
        // Removed or undone while it was made again: it stays away.
        if remake && before.ai_noise.is_none() {
            self.forget_ai_models();
            return ChangeSet::default();
        }
        let base = noise.base;
        // Switched off while the job ran: it stays off.
        let left_off = developed && !before.raw.is_on();
        let mut result = self.add_noise(noise, !left_off);
        // Refused while many photos are written: nothing is to be said then.
        let held = self.edit_recipe().and_then(|recipe| recipe.ai_noise);
        if held.is_none_or(|held| held.base != base) {
            return result;
        }
        // The same picture was stored again: a development that found it lost runs again, with no step.
        if let Some((photo, recipe)) = self.edit_photo_and_recipe()
            && self.presenter.retry_noise(&photo, base)
        {
            let changes = self.presenter.edit_preview(&photo, EditLook::of(&recipe));
            result.merge(self.finish_presenter_call(changes));
        }
        let code = self.language();
        let detail = &before.develop.detail;
        let mut said = vec![ai_texts::text_for(&code, AiText::NoiseDone)];
        if !left_off && !before.raw.is_on() {
            said.push(ai_texts::text_for(&code, AiText::NoiseSensorOn));
        }
        if !left_off && (detail.noise_luminance > 0 || detail.noise_color > 0) {
            said.push(ai_texts::text_for(&code, AiText::NoiseLowerSlider));
        }
        self.ai.note = Some(said.join(" "));
        // The store holds one picture more.
        self.forget_ai_models();
        result.merge(self.crop_changed());
        result
    }

    /// A tool on the photo that an answer arriving late must not close: the crop frame, the spot tool, Guided upright
    /// or the neutral point picker. The Remove tool is not one: a removal belongs to it.
    pub(super) fn is_in_photo_tool(&self) -> bool {
        self.is_cropping() || self.is_spotting() || self.is_guiding() || self.is_picking_neutral()
    }

    /// The mask of `picture`, or that picture in the mask `replace` names, as one step; selected, with the overlay.
    /// While [`Self::is_in_photo_tool`], in the Remove tool or in Classic it only joins the list, and a note says so.
    fn add_picture_mask(&mut self, replace: Option<(usize, BlobKey)>, picture: Picture) -> ChangeSet {
        // Classic has no mask tool to open.
        let in_tool = !self.workspace_layout_on() || self.is_in_photo_tool() || self.is_removing();
        let mut result = ChangeSet::default();
        let count = self.masks().len();
        let index = match replace {
            Some((at, old)) => {
                let masks = self.masks();
                let holds = |mask: &Arc<Mask>| matches!(&mask.shape, Shape::Picture(picture) if picture.key == old);
                let held = if masks.get(at).is_some_and(holds) {
                    Some(at)
                } else {
                    masks.iter().position(holds)
                };
                // The mask was deleted or changed meanwhile.
                let Some(index) = held else {
                    return result;
                };
                index
            }
            None if count >= MAX_MASKS => {
                let text = self.with_ctx(|ctx| workspace_texts::text_for(ctx.texts.code(), WorkspaceText::MasksFull));
                result.merge(self.set_edit_status(text));
                return result;
            }
            None => count,
        };
        let key = picture.key;
        let change = move |locals: &mut Locals| {
            let shape = Shape::Picture(picture.clone());
            if replace.is_none() {
                locals.masks.push(Arc::new(Mask {
                    on: true,
                    invert: false,
                    shape,
                    range: None,
                    tone: MaskTone::default(),
                }));
            } else if let Some(mask) = locals.masks.get_mut(index) {
                Arc::make_mut(mask).shape = shape;
            }
        };
        // What the user holds stays selected.
        let held = self.is_edit_dragging();
        if held {
            result.merge(self.change_beneath_drag(|recipe| with_locals(recipe, &change)));
        } else {
            result.merge(self.change_masks(Gesture::Step, Held::MaskShape, &change));
        }
        let taken = self
            .masks()
            .get(index)
            .is_some_and(|mask| matches!(&mask.shape, Shape::Picture(picture) if picture.key == key));
        if taken && in_tool {
            // Nothing on screen changes with a mask without values.
            result.merge(self.ai_note(AiText::MaskAdded));
        } else if taken && !held {
            result.merge(self.open_mask_tool(index, false, false));
            if let Some(tool) = self.edit.session.as_mut().and_then(|session| session.masking.as_mut()) {
                tool.overlay = true;
                tool.picking = false;
            }
            self.retire_press();
            result.merge(self.crop_changed());
        }
        result
    }

    /// Cancel of the panel: of the job, of the download or of the question.
    pub fn cancel_ai(&mut self) -> ChangeSet {
        self.ai.offer = None;
        self.ai.note = None;
        match &mut self.ai.busy {
            Some(Busy::Preparing { cancel, .. }) => {
                cancel.cancel();
                self.ai.busy = None;
            }
            // The worker answers soon; its answer frees the place.
            Some(Busy::Running { .. }) => {
                if let Some(setup) = &self.ai.setup {
                    setup.jobs.cancel();
                }
            }
            // The model may be there already; the job no longer follows.
            Some(Busy::Fetching { ask, cancel, .. }) => {
                *ask = None;
                cancel.cancel();
            }
            None => {}
        }
        self.crop_changed()
    }

    /// The photo of edit mode is left: its job is canceled and nothing starts on another photo.
    pub(super) fn ai_photo_left(&mut self) {
        self.removal_photo_left();
        self.ai.offer = None;
        self.ai.note = None;
        match &mut self.ai.busy {
            Some(Busy::Preparing { cancel, .. }) => {
                cancel.cancel();
                self.ai.busy = None;
            }
            Some(Busy::Running { .. }) => {
                if let Some(setup) = &self.ai.setup {
                    setup.jobs.cancel();
                }
            }
            // Its progress and Cancel move to the Masks panel: the next photo may have no RAW panel to show them.
            Some(Busy::Fetching { ask, .. }) => {
                *ask = None;
                self.ai.noise_asked = false;
            }
            None => {}
        }
    }

    /// The window closes.
    pub(super) fn ai_close(&mut self) {
        self.ai_photo_left();
        if let Some(Busy::Fetching { cancel, .. }) = &self.ai.busy {
            cancel.cancel();
        }
        if let Some(setup) = &self.ai.setup {
            setup.jobs.close();
        }
    }

    /// The question about a missing model, when it is still about the photo on screen.
    fn take_offer(&mut self) -> Option<(Ask, ModelFile)> {
        let (ask, _) = self.ai.offer.as_ref()?;
        if self.ai.busy.is_some() || !self.takes_mask_commands(&ask.photo, ask.folder_epoch) {
            return None;
        }
        self.ai.offer.take()
    }

    /// "Download": the user agreed to what the question names.
    pub fn ai_download(&mut self) -> ChangeSet {
        if self.ai.offer.as_ref().is_none_or(|(_, model)| model.url.is_none()) {
            return ChangeSet::default();
        }
        let Some((ask, model)) = self.take_offer() else {
            return ChangeSet::default();
        };
        let consent = DownloadConsent::given(&model);
        self.fetch_model(Some(ask), model, move |setup, id, cancel, progress| {
            setup
                .0
                .download(id, &consent, setup.1.as_ref(), setup.2.as_ref(), cancel, progress)
        })
    }

    /// "Install from file".
    pub fn ai_install_from_file(&mut self) -> ChangeSet {
        let Some((ask, model)) = self.take_offer() else {
            return ChangeSet::default();
        };
        let title = self.ai_text(AiText::PickTitle);
        let Some(source) = self.dialog_service.pick_file(&title, "onnx") else {
            self.ai.offer = Some((ask, model));
            return self.crop_changed();
        };
        // The dialog ran a message loop.
        if !self.takes_mask_commands(&ask.photo, ask.folder_epoch) {
            return self.crop_changed();
        }
        self.fetch_model(Some(ask), model, move |setup, id, cancel, progress| {
            setup
                .0
                .install_from_file(id, &source, setup.2.as_ref(), cancel, progress)
        })
    }

    /// The model of `id` when the AI models panel may fetch it now: listed, not installed, nothing else under way.
    fn model_to_fetch(&self, id: &str) -> Option<ModelFile> {
        if self.is_closed || self.close_deferred.get() || self.ai.busy.is_some() || self.ai.removing {
            return None;
        }
        self.ai_model_states()
            .into_iter()
            .find(|(model, installed)| model.id == id && !installed)
            .map(|(model, _)| model.clone())
    }

    /// "Download" of the AI models panel: only a Yes to the question that names the model agrees to it.
    pub fn ai_download_model(&mut self, id: &str) -> ChangeSet {
        let Some(model) = self.model_to_fetch(id) else {
            return ChangeSet::default();
        };
        let Some(host) = model.url.as_deref().and_then(host_of) else {
            return ChangeSet::default();
        };
        let lines = ai_texts::offer_lines(
            &self.language(),
            &model.id,
            Some(host),
            model.bytes,
            &model.licence,
            &model.attribution,
        );
        let title = self.ai_text(AiText::DownloadTitle);
        if !self.dialog_service.show_confirmation(&title, &lines.join("\n")) {
            return ChangeSet::default();
        }
        // The dialog ran a message loop.
        if self.model_to_fetch(id).is_none() {
            return ChangeSet::default();
        }
        let consent = DownloadConsent::given(&model);
        self.fetch_model(None, model, move |setup, id, cancel, progress| {
            setup
                .0
                .download(id, &consent, setup.1.as_ref(), setup.2.as_ref(), cancel, progress)
        })
    }

    /// "Install from file" of the AI models panel.
    pub fn ai_install_model(&mut self, id: &str) -> ChangeSet {
        let Some(model) = self.model_to_fetch(id) else {
            return ChangeSet::default();
        };
        let title = self.ai_text(AiText::PickTitle);
        let Some(source) = self.dialog_service.pick_file(&title, "onnx") else {
            return ChangeSet::default();
        };
        // The dialog ran a message loop.
        if self.model_to_fetch(id).is_none() {
            return ChangeSet::default();
        }
        self.fetch_model(None, model, move |setup, id, cancel, progress| {
            setup
                .0
                .install_from_file(id, &source, setup.2.as_ref(), cancel, progress)
        })
    }

    /// Cancel of the AI models panel: of the download or the copy only.
    pub fn ai_cancel_fetch(&mut self) -> ChangeSet {
        if let Some(Busy::Fetching { ask, cancel, .. }) = &mut self.ai.busy {
            *ask = None;
            cancel.cancel();
        }
        self.crop_changed()
    }

    /// The running download or copy, whatever asked for it.
    pub fn ai_fetch_view(&self) -> Option<AiProgressView> {
        let Some(Busy::Fetching { done, total, .. }) = &self.ai.busy else {
            return None;
        };
        Some(AiProgressView {
            text: ai_texts::fetch_text(&self.language(), *done, *total),
            fraction: share(*done, *total),
            cancel: true,
        })
    }

    /// Why the last download or installation failed.
    pub fn ai_fetch_error(&self) -> Option<&str> {
        self.ai.fetch_error.as_deref()
    }

    /// A model can neither be fetched nor installed now.
    pub fn ai_fetch_blocked(&self) -> bool {
        self.ai.busy.is_some() || self.ai.removing
    }

    /// Every model of the list and whether its file is there; empty until the folder was looked at.
    pub fn ai_model_states(&self) -> Vec<(&ModelFile, bool)> {
        let (Some(setup), Some(installed)) = (&self.ai.setup, &self.ai.installed) else {
            return Vec::new();
        };
        setup
            .store
            .models()
            .iter()
            .map(|model| (model, installed.iter().any(|held| held.id == model.id)))
            .collect()
    }

    fn fetch_model(
        &mut self,
        ask: Option<Ask>,
        model: ModelFile,
        work: impl FnOnce(&FetchPorts, &str, &CancelToken, &mut dyn FnMut(u64, u64)) -> Result<PathBuf, ModelError>
        + Send
        + 'static,
    ) -> ChangeSet {
        let Some(setup) = &self.ai.setup else {
            return ChangeSet::default();
        };
        let ports: FetchPorts = (
            Arc::clone(&setup.store),
            Arc::clone(&setup.transport),
            Arc::clone(&setup.space),
        );
        self.ai.fetch_error = None;
        // A pending question goes, whatever model it names: during a fetch its buttons do nothing and its Cancel would
        // stop the fetch.
        self.ai.offer = None;
        let cancel = CancelToken::new();
        let id = self.ai.take_id();
        self.ai.busy = Some(Busy::Fetching {
            id,
            ask,
            cancel: cancel.clone(),
            done: 0,
            total: model.bytes,
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            MODEL_THREAD,
            Box::new(move || {
                let progress = inbox.clone();
                let mut said = None;
                let mut report = |done: u64, total: u64| {
                    let percent = done.saturating_mul(100) / total.max(1);
                    if said != Some(percent) {
                        said = Some(percent);
                        progress.send(MainEvent::Ai(AiEvent::Progress { id, done, total }));
                    }
                };
                let result = catch_job(
                    || work(&ports, &model.id, &cancel, &mut report).map(drop),
                    |text| Err(ModelError::Io(std::io::Error::other(text))),
                );
                inbox.send(MainEvent::Ai(AiEvent::Fetched { id, result }));
            }),
        );
        self.crop_changed()
    }

    fn on_ai_fetched(&mut self, id: u64, result: Result<(), ModelError>) -> ChangeSet {
        if !matches!(&self.ai.busy, Some(Busy::Fetching { id: running, .. }) if *running == id) {
            return ChangeSet::default();
        }
        let Some(Busy::Fetching { ask, .. }) = self.ai.busy.take() else {
            return ChangeSet::default();
        };
        self.forget_ai_models();
        if let Some(ask) = &ask {
            self.ai.noise_asked = ask.kind.is_noise();
        }
        let mut changes = self.crop_changed();
        match result {
            Ok(()) => {
                if let Some(ask) = ask
                    && self.takes_mask_commands(&ask.photo, ask.folder_epoch)
                {
                    changes.merge(self.start_ai(ask));
                }
            }
            Err(error) => {
                AppLog::global().error("A model was not installed", Some(&error));
                self.ai.note = ai_texts::model_error_text(&self.language(), &error);
                self.ai.fetch_error.clone_from(&self.ai.note);
            }
        }
        changes
    }

    /// The installed models as last listed.
    pub fn ai_models(&self) -> &[ModelFile] {
        self.ai.installed.as_deref().unwrap_or_default()
    }

    /// The model files changed. A list already read stays until the new one is there: a closed section is not asked
    /// for it and, without items, would lose its header.
    fn forget_ai_models(&mut self) {
        self.ai.listing = None;
        if self.ai.installed.is_some() && !self.is_closed {
            self.list_ai_models();
        }
    }

    /// Lists the installed models once the AI models panel is on screen.
    pub fn ai_models_want(&mut self, visible: bool) -> ChangeSet {
        if visible && self.ai.installed.is_none() && self.ai.listing.is_none() {
            self.list_ai_models();
        }
        ChangeSet::default()
    }

    fn list_ai_models(&mut self) {
        let Some(setup) = &self.ai.setup else {
            return;
        };
        let store = Arc::clone(&setup.store);
        let blobs = Arc::clone(&setup.blobs);
        let file_system: Arc<dyn FileSystem> = Arc::clone(&self.file_system);
        let id = self.ai.take_id();
        self.ai.listing = Some(id);
        let inbox = self.inbox.clone();
        self.runner.run(
            MODEL_THREAD,
            Box::new(move || {
                let installed = store
                    .models()
                    .iter()
                    .filter(|model| {
                        file_system
                            .get_file_stat(&store.folder().join(&model.file))
                            .is_some_and(|stat| stat.length == model.bytes)
                    })
                    .cloned()
                    .collect();
                let denoised = blobs.base_bytes();
                inbox.send(MainEvent::Ai(AiEvent::Listed {
                    id,
                    installed,
                    denoised,
                }));
            }),
        );
    }

    /// "Remove" of the AI models panel, after a question.
    pub fn ai_remove_model(&mut self, model: &str) -> ChangeSet {
        if self.is_closed || self.ai.removing {
            return ChangeSet::default();
        }
        if self.ai.busy.is_some() || self.is_ai_running() {
            let text = ai_texts::refusal_text(&self.language(), AiRefusal::Busy);
            return self.set_status_text(&text);
        }
        if self.is_exporting() {
            let text = ai_texts::refusal_text(&self.language(), AiRefusal::AppBusy);
            return self.set_status_text(&text);
        }
        let Some(model) = self
            .ai_models()
            .iter()
            .find(|held| held.id == model)
            .map(|held| held.id.clone())
        else {
            return ChangeSet::default();
        };
        let title = self.ai_text(AiText::RemoveTitle);
        let question = ai_texts::remove_question(&self.language(), &model);
        if !self.dialog_service.show_confirmation(&title, &question) {
            return ChangeSet::default();
        }
        // An idle worker may still hold the file.
        self.end_ai_worker();
        let Some(setup) = &self.ai.setup else {
            return ChangeSet::default();
        };
        let store = Arc::clone(&setup.store);
        self.ai.removing = true;
        let inbox = self.inbox.clone();
        self.runner.run(
            MODEL_THREAD,
            Box::new(move || {
                let result = catch_job(
                    || store.remove(&model),
                    |text| Err(ModelError::Io(std::io::Error::other(text))),
                );
                inbox.send(MainEvent::Ai(AiEvent::Removed { result }));
            }),
        );
        ChangeSet::default()
    }

    pub(super) fn handle_ai_event(&mut self, event: AiEvent) -> ChangeSet {
        match event {
            AiEvent::Prepared { id, result } => self.on_ai_prepared(id, result),
            AiEvent::Stage { id, stage, at } => match &mut self.ai.busy {
                Some(Busy::Running {
                    id: running,
                    ask,
                    stage: shown,
                    timing,
                    ..
                }) if *running == id => {
                    *shown = stage;
                    let each = timing.stage(stage, at);
                    if ask.kind.is_noise() && each.is_some() {
                        self.ai.tile_time = each;
                    }
                    self.crop_changed()
                }
                _ => ChangeSet::default(),
            },
            AiEvent::Done { id, answer, stored } => self.on_ai_done(id, answer, stored),
            AiEvent::Progress { id, done, total } => match &mut self.ai.busy {
                Some(Busy::Fetching {
                    id: running,
                    done: shown,
                    total: of,
                    ..
                }) if *running == id => {
                    *shown = done;
                    *of = total;
                    self.crop_changed()
                }
                _ => ChangeSet::default(),
            },
            AiEvent::Fetched { id, result } => self.on_ai_fetched(id, result),
            AiEvent::Listed {
                id,
                installed,
                denoised,
            } => {
                if self.ai.listing != Some(id) {
                    return ChangeSet::default();
                }
                self.ai.listing = None;
                let upscale = AiFeature::Upscale.model_feature();
                self.note_upscale_model(installed.iter().any(|model| model.feature == upscale));
                self.ai.installed = Some(installed);
                self.ai.denoised = denoised;
                self.crop_changed()
            }
            AiEvent::Removed { result } => {
                self.ai.removing = false;
                self.forget_ai_models();
                let mut changes = self.crop_changed();
                if let Err(error) = result {
                    AppLog::global().error("A model was not removed", Some(&error));
                    if let Some(text) = ai_texts::model_error_text(&self.language(), &error) {
                        changes.merge(self.set_failure_status(&text));
                    }
                }
                changes
            }
        }
    }
}

/// Thread name of the downloads, copies and removals of models.
const MODEL_THREAD: &str = "PhotoReviewRs.AiModel";

/// What a download or a copy works with.
type FetchPorts = (Arc<ModelStore>, Arc<dyn ModelTransport>, Arc<dyn DiskSpace>);

#[cfg(test)]
mod tests {
    use super::{AiStage, share, stage_share};

    #[test]
    fn the_bar_shows_the_share_of_the_parts_done() {
        let working = |done, total| stage_share(AiStage::Working { done, total });
        assert_eq!(working(0, 0), None);
        assert_eq!(working(0, 8), Some(0.0));
        assert_eq!(working(3, 8), Some(0.375));
        assert_eq!(working(8, 8), Some(1.0));
        assert_eq!(working(9, 8), Some(1.0));
        for stage in [AiStage::Starting, AiStage::Refining, AiStage::Storing] {
            assert_eq!(stage_share(stage), None, "{stage:?}");
        }
    }

    #[test]
    fn a_download_of_unknown_size_has_no_share() {
        assert_eq!(share(5, 0), None);
        assert_eq!(share(0, 4), Some(0.0));
        assert_eq!(share(1, 4), Some(0.25));
        assert_eq!(share(u64::MAX, 4), Some(1.0));
    }
}
