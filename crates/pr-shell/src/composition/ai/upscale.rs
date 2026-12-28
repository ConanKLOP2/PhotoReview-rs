//! Rust-only, no C# counterpart: the enlargement of an export over the AI worker, always on the processor. The tiles are
//! `pr_ai::upscale`. The exporter has an engine of its own: its worker lives for one picture.

use std::path::PathBuf;
use std::sync::Arc;

use pr_ai::upscale::{self, EnlargeError, INPUT_SIDE, OUTPUT_SIDE, Source};
use pr_app::coordinators::ai::{AiDevice, AiEngine, AiError, AiFeature};
use pr_app::coordinators::export::{ExportFailure, Upscale, UpscaleFailure};
use pr_app::misc::app_log::AppLog;
use pr_core::sync::CancelToken;
use pr_imaging::pixels::{PixelBuffer, PixelBufferError, PixelLayout};

use super::{Question, WorkerAiEngine, floats, output};
use crate::composition::exporter::Upscaler;

/// The input name of the listed model file.
const MODEL_INPUT: &str = "input";
/// Left free beyond what the enlargement takes.
const MEMORY_RESERVE: u64 = 512 * 1024 * 1024;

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

impl WorkerAiEngine {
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
        let model = self
            .model(AiFeature::Upscale)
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
            let reply = self.ask(question, AiDevice::Cpu, cancel)?;
            let (_, answer) = output(&reply, |shape| shape == [1, 3, answered, answered])?;
            Ok(answer.to_vec())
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
        upscale::enlarge(&source, factor, pixels, cancel, &mut run, &mut told).map_err(|error| match error {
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
