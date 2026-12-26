//! Rust-only, no C# counterpart: the AI masks of the workspace Develop ("Select subject", "Select sky") and the model
//! files they need.
//!
//! A click starts a worker that asks the engine whether it can work and makes the picture: the unedited one on screen,
//! or the sensor base of a RAW developed from its sensor data. A missing model offers a download or an installation from
//! a file; nothing is fetched before the click on one of them. The job itself is [`AiJobs`]; its mask is stored by the
//! same worker and added as one history step. Leaving the photo cancels it.
//!
//! The Remove tool (`removal`) asks and runs the same way; its job ends with a patch in place of a mask.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::abstractions::FileSystem;
use pr_core::ai::models::{DiskSpace, DownloadConsent, ModelError, ModelFile, ModelStore, ModelTransport};
use pr_core::edit::blob_store::{Blob, BlobKey, BlobKind, BlobShape, BlobStore};
use pr_core::edit::local::{Locals, MAX_MASKS, Mask, MaskTone, Picture, PictureOrigin, Point, Shape};
use pr_core::sync::CancelToken;
use pr_imaging::ai::{holes, refine};
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::pixels::PixelBuffer;

use super::edit::{Gesture, Held};
use super::masks::with_locals;
use super::removal::{self, FillInput, RemovalAsk};
use super::state::{ChangeSet, MainEvent, MainViewModel};
use crate::coordinators::ai::{
    AI_IDLE_LIMIT, AI_THREAD, AiAnswer, AiEngine, AiError, AiFailure, AiFeature, AiJobs, AiOutput, AiRefusal,
    AiRequest, AiStage, AiStateStore, AiUnavailable,
};
use crate::coordinators::develop::{EditLook, SensorSource};
use crate::coordinators::raw_sensor::BaseValues;
use crate::coordinators::zoom_detail::catch_job;
use crate::localization::ai_texts::{self, AiText};
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::misc::app_log::AppLog;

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
        }
    }

    fn wait_text(&self) -> AiText {
        match self.feature() {
            AiFeature::Subject => AiText::SubjectWait,
            AiFeature::Fill => AiText::RemoveWait,
            AiFeature::Sky | AiFeature::Noise => AiText::SkyWait,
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
        /// The size of the upright photo the picture stands for.
        frame: (u32, u32),
        stage: AiStage,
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
}

/// What a worker made of the photo for a job.
#[derive(Debug)]
pub enum AiPicture {
    Upright(Arc<PixelBuffer>),
    Fill(Box<FillInput>),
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

/// What the Masks panel shows of the AI tools.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AiPanelView {
    pub offer: Option<AiOfferView>,
    pub progress: Option<String>,
    pub note: Option<String>,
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
        self.ai.setup.as_ref()?;
        let code = self.language();
        let offer = self.ai.offer.as_ref().map(|(ask, model)| {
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
            lines.push(ai_texts::text_for(&code, ask.kind.wait_text()));
            AiOfferView {
                lines,
                download: model.url.is_some(),
            }
        });
        let waiting = |ask: &Ask, stage| {
            let stage = ai_texts::stage_text(&code, stage);
            let wait = ai_texts::text_for(&code, ask.kind.wait_text());
            format!("{stage} {wait}")
        };
        let here = |ask: &Ask| Some(ask.photo.as_str()) == self.edit_photo();
        let progress = match &self.ai.busy {
            Some(Busy::Preparing { ask, .. }) if here(ask) => Some(waiting(ask, AiStage::Starting)),
            Some(Busy::Running { ask, stage, .. }) if here(ask) => Some(waiting(ask, *stage)),
            Some(Busy::Fetching { done, total, .. }) => Some(ai_texts::fetch_text(&code, *done, *total)),
            _ => None,
        };
        Some(AiPanelView {
            offer,
            progress,
            note: self.ai.note.clone(),
        })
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
        let refusal = if self.ai.busy.is_some() {
            Some(AiRefusal::Busy)
        } else if self.is_exporting() || self.is_merging() {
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
        let values = BaseValues::of(&look);
        let sensor = self.presenter.sensor_source();
        let feature = ask.kind.feature();
        let fill = match &mut ask.kind {
            Kind::Mask { .. } => None,
            Kind::Removal(removal) => {
                removal.raw = raw.clamped();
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
        if !self.takes_mask_commands(&ask.photo, ask.folder_epoch) {
            return changed;
        }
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
        };
        let app_busy = self.is_exporting() || self.is_merging();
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
            frame,
            stage: AiStage::Starting,
        });
        let inbox = self.inbox.clone();
        self.runner.run(
            AI_THREAD,
            Box::new(move || {
                let progress = inbox.clone();
                let ended = catch_job(
                    || {
                        let answer = job.run(&|stage| progress.send(MainEvent::Ai(AiEvent::Stage { id, stage })));
                        let stored = match &answer.result {
                            Ok(AiOutput::Mask(Some(mask))) => {
                                let stage = AiStage::Storing;
                                progress.send(MainEvent::Ai(AiEvent::Stage { id, stage }));
                                Some(store_mask(&blobs, mask, frame))
                            }
                            Ok(AiOutput::Filled(filled)) => plan.as_ref().map(|plan| {
                                let stage = AiStage::Storing;
                                progress.send(MainEvent::Ai(AiEvent::Stage { id, stage }));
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
            ask, job, model, frame, ..
        }) = self.ai.busy.take()
        else {
            return ChangeSet::default();
        };
        let mut result = self.crop_changed();
        if !self.takes_mask_commands(&ask.photo, ask.folder_epoch) {
            return result;
        }
        let code = self.language();
        // The answer holds the place of the job until the end of this call.
        let Some(answer) = answer else {
            let panicked = AiFailure::Model(AiError::Crashed);
            self.ai.note = ai_texts::failure_text(&code, &panicked);
            return result;
        };
        let stat = self.file_system.get_file_stat(Path::new(&ask.photo));
        if !answer.is_wanted(job, &ask.photo, stat) {
            return result;
        }
        match &answer.result {
            Err(failure) => {
                if matches!(failure, AiFailure::Model(AiError::ModelDamaged)) {
                    self.forget_ai_models();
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
                },
                stored => {
                    if let Some(Err(detail)) = stored {
                        AppLog::global().error(&format!("A picture of a model was not stored: {detail}"), None);
                    }
                    let text = match ask.kind {
                        Kind::Mask { .. } => AiText::NotStored,
                        Kind::Removal(_) => AiText::RemoveNotStored,
                    };
                    result.merge(self.ai_note(text));
                }
            },
            Ok(AiOutput::Denoised(_)) => {}
        }
        result
    }

    /// The mask of `picture`, or that picture in the mask `replace` names, as one step; selected, with the overlay.
    fn add_picture_mask(&mut self, replace: Option<(usize, BlobKey)>, picture: Picture) -> ChangeSet {
        let mut result = self.close_crop();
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
        if self.is_edit_dragging() {
            // What the user holds stays selected.
            result.merge(self.change_beneath_drag(|recipe| with_locals(recipe, &change)));
            return result;
        }
        result.merge(self.change_masks(Gesture::Step, Held::MaskShape, &change));
        if self
            .masks()
            .get(index)
            .is_some_and(|mask| matches!(mask.shape, Shape::Picture(_)))
        {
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
            Some(Busy::Fetching { ask, .. }) => *ask = None,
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
        self.fetch_model(ask, model, move |setup, id, cancel, progress| {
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
        self.fetch_model(ask, model, move |setup, id, cancel, progress| {
            setup
                .0
                .install_from_file(id, &source, setup.2.as_ref(), cancel, progress)
        })
    }

    fn fetch_model(
        &mut self,
        ask: Ask,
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
        let cancel = CancelToken::new();
        let id = self.ai.take_id();
        self.ai.busy = Some(Busy::Fetching {
            id,
            ask: Some(ask),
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
                inbox.send(MainEvent::Ai(AiEvent::Listed { id, installed }));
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
            AiEvent::Stage { id, stage } => match &mut self.ai.busy {
                Some(Busy::Running {
                    id: running,
                    stage: shown,
                    ..
                }) if *running == id => {
                    *shown = stage;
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
            AiEvent::Listed { id, installed } => {
                if self.ai.listing != Some(id) {
                    return ChangeSet::default();
                }
                self.ai.listing = None;
                self.ai.installed = Some(installed);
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
