//! Rust-only, no C# counterpart: the enlargement of an export over the AI worker. The tiles are `pr_ai::upscale`. The
//! exporter has an engine of its own: its worker lives for one picture.
//!
//! The graphics card is chosen as `pr_app::coordinators::ai::run_ai` chooses it: only a known adapter that
//! `ai-state.json` does not name. A picture that fails there is made again, whole, on the processor. `ai-state.json` is
//! never written here: it names a card and driver, not a model, so it would turn noise reduction off the card too. A
//! card that was lost is remembered for this run of the program only.

use std::path::PathBuf;
use std::sync::{Arc, Mutex, PoisonError};

use pr_ai::upscale::{self, EnlargeError, INPUT_SIDE, OUTPUT_SIDE, Source};
use pr_app::coordinators::ai::{AI_STATE_FILE, AiAdapter, AiDevice, AiEngine, AiError, AiFeature, AiStateStore};
use pr_app::coordinators::export::{ExportFailure, Upscale, UpscaleFailure};
use pr_app::misc::app_log::AppLog;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::sync::CancelToken;
use pr_imaging::pixels::{PixelBuffer, PixelBufferError, PixelLayout};

use super::{Question, WorkerAiEngine, floats, output};
use crate::composition::exporter::Upscaler;

/// The input name of the listed model file.
const MODEL_INPUT: &str = "input";
/// Left free beyond what the enlargement takes.
const MEMORY_RESERVE: u64 = 512 * 1024 * 1024;

/// The cards lost while enlarging since the program started, each with the model folder of its engine.
static LOST_CARDS: Mutex<Vec<(PathBuf, AiAdapter)>> = Mutex::new(Vec::new());

/// What an enlargement to `width` x `height` takes: the picture, an encoder that holds as much again, and the worker.
#[must_use]
pub fn memory_needed(width: u32, height: u32) -> u64 {
    u64::from(width)
        .saturating_mul(u64::from(height))
        .saturating_mul(2 * 4)
        .saturating_add(AiFeature::Upscale.peak_bytes())
        .saturating_add(MEMORY_RESERVE)
}

/// The upscaler of the app: the worker beside the executable, the models under `data_folder`.
pub(crate) fn production_upscaler(app_folder: PathBuf, data_folder: PathBuf) -> Option<Arc<dyn Upscaler>> {
    match WorkerAiEngine::production(app_folder, data_folder) {
        Ok(engine) => Some(Arc::new(engine)),
        Err(error) => {
            AppLog::global().error("Exports cannot be enlarged", Some(&error));
            None
        }
    }
}

fn refused(failure: UpscaleFailure) -> ExportFailure {
    ExportFailure::Upscale(failure)
}

fn model_failure(detail: impl std::fmt::Debug) -> ExportFailure {
    refused(UpscaleFailure::Model(format!("{detail:?}")))
}

/// Whether the processor is tried after `error` on the card, and if so whether the card is left alone from now on: the
/// same errors as in `run_ai`. `None`: the error stands.
fn after_the_card(error: &EnlargeError<AiError>) -> Option<bool> {
    match error {
        EnlargeError::NotFinite
        | EnlargeError::Model(AiError::DeviceLost | AiError::Crashed | AiError::TimedOut | AiError::NotFinite) => {
            Some(true)
        }
        EnlargeError::Canceled
        | EnlargeError::Size
        | EnlargeError::Model(AiError::Canceled | AiError::ModelDamaged | AiError::Storage(_)) => None,
        EnlargeError::Answer | EnlargeError::Model(_) => Some(false),
    }
}

impl WorkerAiEngine {
    /// The card to enlarge on, with the key it is remembered by.
    fn upscale_card(&self, cancel: &CancelToken) -> Option<(PathBuf, AiAdapter)> {
        let models = self.store.folder();
        let card = (models.to_path_buf(), AiEngine::adapter(self, cancel)?);
        if LOST_CARDS
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&card)
        {
            return None;
        }
        // The state file lies beside the model folder, in the data folder. Read only.
        let noted = models.parent().is_some_and(|data| {
            AiStateStore::new(Arc::new(PhysicalFileSystem), data.join(AI_STATE_FILE)).is_unusable(&card.1)
        });
        (!noted).then_some(card)
    }

    /// The whole picture once on `device`.
    fn enlarge_on(
        &self,
        source: &Source<'_>,
        factor: u32,
        pixels: &mut [u8],
        device: AiDevice,
        cancel: &CancelToken,
        told: &mut dyn FnMut(usize, usize),
    ) -> Result<(), EnlargeError<AiError>> {
        let model = self.model(AiFeature::Upscale).map_err(EnlargeError::Model)?;
        // Constants of a few hundred.
        let (side, answered) = (INPUT_SIDE as u32, OUTPUT_SIDE as u32);
        let mut opening = true;
        let mut run = |input: Vec<f32>| -> Result<Vec<f32>, AiError> {
            let question = Question {
                model,
                tensors: vec![(MODEL_INPUT, floats([1, 3, side, side], input))],
                ones: Vec::new(),
                optimized: false,
                lean: false,
                opening,
            };
            opening = false;
            let reply = self.ask(question, device, cancel)?;
            let (_, answer) = output(&reply, |shape| shape == [1, 3, answered, answered])?;
            Ok(answer.to_vec())
        };
        upscale::enlarge(source, factor, pixels, cancel, &mut run, told)
    }

    fn enlarge_tiles(
        &self,
        picture: &PixelBuffer,
        factor: u32,
        cancel: &CancelToken,
        progress: &dyn Fn(u8),
    ) -> Result<PixelBuffer, ExportFailure> {
        if AiEngine::availability(self, AiFeature::Upscale, cancel).is_err() {
            return Err(refused(UpscaleFailure::NotInstalled));
        }
        self.model(AiFeature::Upscale)
            .map_err(|_| refused(UpscaleFailure::NotInstalled))?;
        let too_large = || refused(UpscaleFailure::TooLarge);
        let width = u32::try_from(picture.width()).map_err(|_| too_large())?;
        let height = u32::try_from(picture.height()).map_err(|_| too_large())?;
        let (wide, high) = upscale::target_size(width, height, factor).ok_or_else(too_large)?;
        let needed = memory_needed(wide, high);
        if self
            .memory()
            .is_some_and(|memory| memory.free_ram.min(memory.free_commit) < needed)
        {
            return Err(refused(UpscaleFailure::Memory));
        }
        let mut target = PixelBuffer::allocate(
            i32::try_from(wide).map_err(|_| too_large())?,
            i32::try_from(high).map_err(|_| too_large())?,
            picture.layout(),
        )
        .map_err(|error| match error {
            PixelBufferError::OutOfMemory { .. } => refused(UpscaleFailure::Memory),
            _ => too_large(),
        })?;
        let source = Source {
            pixels: picture.bytes().map_err(model_failure)?,
            width,
            height,
            premultiplied: picture.layout() == PixelLayout::Pbgra32,
        };
        let mut shown = 0;
        let mut told = |done: usize, total: usize| {
            let percent = u8::try_from(done.saturating_mul(100) / total.max(1)).unwrap_or(100);
            if percent != shown {
                shown = percent;
                progress(percent);
            }
        };
        let pixels = target.bytes_mut().map_err(model_failure)?;
        let card = self.upscale_card(cancel);
        if cancel.is_canceled() {
            return Err(ExportFailure::Canceled);
        }
        let device = if card.is_some() { AiDevice::Gpu } else { AiDevice::Cpu };
        let mut result = self.enlarge_on(&source, factor, pixels, device, cancel, &mut told);
        if let (Some(card), Err(error)) = (card, &result)
            && !cancel.is_canceled()
            && let Some(lost) = after_the_card(error)
        {
            AppLog::global().error(
                &format!("Enlarging on the graphics card failed ({error:?}); the processor takes over"),
                None,
            );
            if lost {
                LOST_CARDS.lock().unwrap_or_else(PoisonError::into_inner).push(card);
            }
            // A worker that answered with nonsense still holds the card.
            self.end_worker();
            result = self.enlarge_on(&source, factor, pixels, AiDevice::Cpu, cancel, &mut told);
        }
        // A cancel wins over what the model said meanwhile.
        if cancel.is_canceled() {
            return Err(ExportFailure::Canceled);
        }
        result.map_err(|error| match error {
            EnlargeError::Canceled | EnlargeError::Model(AiError::Canceled) => ExportFailure::Canceled,
            EnlargeError::Model(AiError::OutOfMemory) => refused(UpscaleFailure::Memory),
            other => model_failure(other),
        })?;
        Ok(target)
    }
}

impl Upscaler for WorkerAiEngine {
    fn is_installed(&self) -> bool {
        AiEngine::availability(self, AiFeature::Upscale, &CancelToken::new()).is_ok()
    }

    fn enlarge(
        &self,
        picture: &PixelBuffer,
        upscale: Upscale,
        cancel: &CancelToken,
        progress: &dyn Fn(u8),
    ) -> Result<PixelBuffer, ExportFailure> {
        let enlarged = self.enlarge_tiles(picture, upscale.factor(), cancel, progress);
        self.end_worker();
        enlarged
    }
}
