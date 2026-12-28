//! Rust-only, no C# counterpart: the production `AiEngine`. It prepares the pictures (`pr_imaging::ai`), asks the
//! worker process (`pr_platform_win::ai_process`) with the frames of `pr_ai` and finds the models in the model folder
//! (`pr_core::ai::models`). The worker checks the SHA-256 of a model before it opens it, so the files are not hashed
//! here as well.

mod faces;
mod upscale;

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, TryLockError};
use std::time::{Duration, Instant};

use pr_ai::manifest::ModelInput;
use pr_ai::protocol::{Frame, Kind, RunRequest, Tensor, TensorData, WorkerTimes};
use pr_app::coordinators::ai::{
    AiAdapter, AiDevice, AiEngine, AiError, AiFeature, AiMemory, AiNoiseRequest, AiStage, AiUnavailable, MIN_AI_BUILD,
};
use pr_app::misc::app_log::AppLog;
use pr_core::ai::models::{self, DiskSpace, ListError, ModelFile, ModelStore};
use pr_core::edit::blob_store::{BlobKey, BlobStore};
use pr_core::io::physical::{PhysicalFileSystem, new_guid_n};
use pr_core::sync::CancelToken;
use pr_imaging::ai::StepError;
use pr_imaging::ai::base_file::{BaseInfo, SourceMark};
use pr_imaging::ai::holes::{self, MODEL_SIDE};
use pr_imaging::ai::input::{Fit, Normalisation, TensorInput, prepare};
use pr_imaging::ai::noise::{self, DenoiseError, DenoiseTimes};
use pr_imaging::ai::refine::{Mask, ProbMap, SKY, SKY_CLASS, SUBJECT, refine, sky_map};
use pr_imaging::pixels::PixelBuffer;
use pr_platform_win::ai_process::{AiProcess, Outcome, WORKER_EXE};
use pr_platform_win::dark_title_bar::windows_build;
use pr_platform_win::http::WindowsDiskSpace;
use pr_platform_win::physical_memory::free_ram_and_commit;
use pr_platform_win::wic::base_picture::{BaseWriter, needed_bytes};

pub use upscale::memory_needed;
pub(crate) use upscale::production_upscaler;

/// What the runtime needs beside the worker.
pub const RUNTIME_FILES: [&str; 2] = ["DirectML.dll", "onnxruntime.dll"];
/// One tile on the graphics card; a longer one is taken for a hang.
pub const GPU_LIMIT: Duration = Duration::from_secs(30);
/// One tile on the processor.
pub const CPU_LIMIT: Duration = Duration::from_secs(120);
const SUBJECT_SIDE: u32 = 1024;
/// How fast a cancel reaches the worker.
const CANCEL_POLL: Duration = Duration::from_millis(50);
/// The list of adapters comes from Windows queries, which the worker itself gives up after 30 s.
const ADAPTER_LIMIT: Duration = Duration::from_secs(40);

const IMAGENET: Normalisation = Normalisation {
    scale: 1.0 / 255.0,
    mean: [0.485, 0.456, 0.406],
    std: [0.229, 0.224, 0.225],
};

/// One worker process.
pub trait AiWorker: Send {
    fn run(&mut self, request: &Frame, limit: Duration) -> Outcome;
    /// Whether an idle worker can still be asked.
    fn is_alive(&self) -> bool;
    /// Ends a running request from another thread.
    fn canceller(&self) -> Box<dyn Fn() + Send>;
    /// What it said last, without file paths, for the log.
    fn last_words(&self) -> String {
        String::new()
    }
}

impl AiWorker for AiProcess {
    fn run(&mut self, request: &Frame, limit: Duration) -> Outcome {
        AiProcess::run(self, request, limit)
    }

    fn is_alive(&self) -> bool {
        !self.wait_exit(Duration::ZERO)
    }

    fn canceller(&self) -> Box<dyn Fn() + Send> {
        let canceller = AiProcess::canceller(self);
        Box::new(move || canceller.cancel())
    }

    fn last_words(&self) -> String {
        self.stderr_tail()
    }
}

pub type WorkerStart = Box<dyn Fn() -> io::Result<Box<dyn AiWorker>> + Send + Sync>;
pub type MemorySource = Box<dyn Fn() -> Option<AiMemory> + Send + Sync>;
pub type AdapterSource = Box<dyn Fn(&CancelToken) -> Option<AiAdapter> + Send + Sync>;
/// Free bytes on the disk of an existing folder.
pub type DiskSource = Box<dyn Fn(&Path) -> Option<u64> + Send + Sync>;

/// What the engine asks of the machine.
pub struct AiSystem {
    /// The Windows build number.
    pub build: u32,
    pub memory: MemorySource,
    pub disk: DiskSource,
    pub adapter: AdapterSource,
    pub start: WorkerStart,
    /// Processor threads of the model.
    pub threads: u16,
}

impl std::fmt::Debug for AiSystem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AiSystem")
            .field("build", &self.build)
            .finish_non_exhaustive()
    }
}

/// See the module documentation.
pub struct WorkerAiEngine {
    app_folder: PathBuf,
    store: ModelStore,
    system: AiSystem,
    /// Held while a request runs.
    worker: Mutex<Option<Box<dyn AiWorker>>>,
    adapter: Mutex<Option<AiAdapter>>,
}

impl std::fmt::Debug for WorkerAiEngine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkerAiEngine").finish_non_exhaustive()
    }
}

/// What one request holds besides its device.
struct Question<'a> {
    model: &'a ModelFile,
    tensors: Vec<(&'static str, Tensor)>,
    ones: Vec<ModelInput>,
    optimized: bool,
    /// See [`RunRequest::lean`].
    lean: bool,
    /// The first request of its job: a worker found running is then left from an earlier job.
    opening: bool,
}

/// What the requests of one job took, for the diagnostic log: numbers only, never a path or a file name.
#[derive(Debug, Default)]
struct AskTimes {
    requests: u32,
    /// Starting worker processes.
    start: Duration,
    /// The whole of the answered requests, the starts included.
    whole: Duration,
    worker: WorkerTimes,
}

impl std::fmt::Display for AskTimes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let (whole, start) = (WorkerTimes::millis(self.whole), WorkerTimes::millis(self.start));
        let WorkerTimes {
            hash,
            runtime,
            session,
            run,
        } = self.worker;
        let told = [start, hash, runtime, session, run]
            .into_iter()
            .fold(0, u64::saturating_add);
        write!(
            f,
            "{} requests {whole} ms (worker start {start} ms, model hash {hash} ms, runtime load {runtime} ms, \
             session {session} ms, model run {run} ms, pipe and rest {} ms)",
            self.requests,
            whole.saturating_sub(told)
        )
    }
}

fn failed(error: impl std::fmt::Display) -> AiError {
    AiError::Failed(error.to_string())
}

fn storage(error: impl std::fmt::Display) -> AiError {
    AiError::Storage(error.to_string())
}

fn step(error: StepError) -> AiError {
    match error {
        StepError::Canceled => AiError::Canceled,
        StepError::NotFinite => AiError::NotFinite,
        other => failed(other),
    }
}

fn check(cancel: &CancelToken) -> Result<(), AiError> {
    if cancel.is_canceled() {
        Err(AiError::Canceled)
    } else {
        Ok(())
    }
}

fn floats(shape: [u32; 4], data: Vec<f32>) -> Tensor {
    Tensor {
        shape: shape.to_vec(),
        data: TensorData::F32(data),
    }
}

fn picture_tensor(input: TensorInput) -> Tensor {
    floats([1, 3, input.mapping.height, input.mapping.width], input.data)
}

/// The first float tensor of the answer with a shape that `fits`; every value of it is finite.
fn output(frame: &Frame, fits: impl Fn(&[u32]) -> bool) -> Result<(&[u32], &[f32]), AiError> {
    let found = frame.tensors.iter().find_map(|tensor| match &tensor.data {
        TensorData::F32(data) if fits(&tensor.shape) => Some((tensor.shape.as_slice(), data.as_slice())),
        _ => None,
    });
    let (shape, data) = found.ok_or_else(|| failed("the model did not answer as expected"))?;
    if data.iter().any(|v| !v.is_finite()) {
        return Err(AiError::NotFinite);
    }
    Ok((shape, data))
}

/// The first adapter of the worker's list, which has the most dedicated memory first.
pub fn first_adapter(json: &str) -> Option<AiAdapter> {
    let list: serde_json::Value = serde_json::from_str(json).ok()?;
    let first = list.get("adapters")?.as_array()?.first()?;
    let text = |key: &str| first.get(key)?.as_str().map(str::to_owned);
    Some(AiAdapter {
        name: text("name")?,
        driver: text("driver_version")?,
    })
}

/// Runs `PhotoReviewAi.exe adapters`, which writes a file.
fn query_adapter(app_folder: &Path, data_folder: &Path, cancel: &CancelToken) -> Option<AiAdapter> {
    let out = data_folder.join("ai-adapters.json");
    std::fs::create_dir_all(data_folder).ok()?;
    let query = AiProcess::list_adapters(app_folder, &out).ok()?;
    let started = Instant::now();
    let succeeded = loop {
        if let Some(code) = query.exit_code(Duration::ZERO) {
            break code == 0;
        }
        if started.elapsed() >= ADAPTER_LIMIT || cancel.wait_timeout(CANCEL_POLL) {
            break false;
        }
    };
    // Ends the worker and what it started, should they still run.
    drop(query);
    let found = if succeeded {
        std::fs::read_to_string(&out).ok().and_then(|text| first_adapter(&text))
    } else {
        None
    };
    // Usually there; a left one is written again next time.
    let _ = std::fs::remove_file(&out);
    found
}

impl WorkerAiEngine {
    pub fn new(app_folder: PathBuf, store: ModelStore, system: AiSystem) -> Self {
        Self {
            app_folder,
            store,
            system,
            worker: Mutex::new(None),
            adapter: Mutex::new(None),
        }
    }

    /// The engine of the app: the worker beside the executable, the models under `data_folder`.
    pub fn production(app_folder: PathBuf, data_folder: PathBuf) -> Result<Self, ListError> {
        let store = ModelStore::new(&data_folder, models::builtin()?)?;
        let worker_folder = app_folder.clone();
        let query_folder = app_folder.clone();
        // Half of the physical cores, taken as a quarter of the logical ones, and at least two.
        let logical = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let system = AiSystem {
            build: windows_build(),
            memory: Box::new(|| {
                free_ram_and_commit().map(|(free_ram, free_commit)| AiMemory { free_ram, free_commit })
            }),
            disk: Box::new(|folder| WindowsDiskSpace.available_bytes(folder).ok()),
            adapter: Box::new(move |cancel: &CancelToken| query_adapter(&query_folder, &data_folder, cancel)),
            start: Box::new(move || {
                AiProcess::start(&worker_folder).map(|process| Box::new(process) as Box<dyn AiWorker>)
            }),
            threads: u16::try_from((logical / 4).max(2)).unwrap_or(2),
        };
        Ok(Self::new(app_folder, store, system))
    }

    pub fn store(&self) -> &ModelStore {
        &self.store
    }

    fn installed(&self, feature: AiFeature) -> Option<&ModelFile> {
        let wanted = feature.model_feature();
        self.store
            .models()
            .iter()
            .filter(|model| model.feature == wanted)
            .find(|model| {
                std::fs::metadata(self.store.folder().join(&model.file))
                    .is_ok_and(|found| found.is_file() && found.len() == model.bytes)
            })
    }

    fn model(&self, feature: AiFeature) -> Result<&ModelFile, AiError> {
        self.installed(feature)
            .ok_or_else(|| failed("the model is not installed"))
    }

    fn slot(&self) -> MutexGuard<'_, Option<Box<dyn AiWorker>>> {
        self.worker.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// One request to the worker, which is started when none runs.
    fn ask(&self, question: Question<'_>, device: AiDevice, cancel: &CancelToken) -> Result<Frame, AiError> {
        self.ask_timed(question, device, cancel, &mut AskTimes::default())
    }

    /// [`Self::ask`], which adds what an answered request took to `times`.
    fn ask_timed(
        &self,
        question: Question<'_>,
        device: AiDevice,
        cancel: &CancelToken,
        times: &mut AskTimes,
    ) -> Result<Frame, AiError> {
        check(cancel)?;
        let (inputs, tensors): (Vec<_>, Vec<_>) = question
            .tensors
            .into_iter()
            .map(|(name, tensor)| (name.to_owned(), tensor))
            .unzip();
        let model = self.store.folder().join(&question.model.file);
        let request = RunRequest {
            model: model
                .to_str()
                .ok_or_else(|| failed("the model path is not text"))?
                .to_owned(),
            sha256: question.model.sha256.clone(),
            cpu: device == AiDevice::Cpu,
            adapter: None,
            threads: Some(self.system.threads),
            inputs,
            ones: question.ones,
            optimized: question.optimized,
            lean: question.lean,
        };
        let frame = Frame {
            kind: Kind::Run,
            text: serde_json::to_string(&request).map_err(failed)?,
            tensors,
        };
        let limit = match device {
            AiDevice::Gpu => GPU_LIMIT,
            AiDevice::Cpu => CPU_LIMIT,
        };

        let asked = Instant::now();
        let mut slot = self.slot();
        // An idle worker can have died, by a driver reset for one. That is no failure of this request.
        let mut kept = slot.take().filter(|worker| worker.is_alive());
        // A request is asked a second time at most once.
        let mut retried = false;
        loop {
            // One that survived a reset still holds the lost device: ask a new one before the card is blamed.
            let left_over = question.opening && kept.is_some();
            let mut worker = match kept.take() {
                Some(worker) => worker,
                None => {
                    let starting = Instant::now();
                    let worker = (self.system.start)().map_err(failed)?;
                    times.start += starting.elapsed();
                    worker
                }
            };
            let kill = worker.canceller();
            let done = CancelToken::new();
            let outcome = std::thread::scope(|scope| {
                let done_seen = done.clone();
                scope.spawn(move || {
                    while !done_seen.wait_timeout(CANCEL_POLL) {
                        if cancel.is_canceled() {
                            kill();
                            break;
                        }
                    }
                });
                let outcome = worker.run(&frame, limit);
                done.cancel();
                outcome
            });
            check(cancel)?;
            if !matches!(outcome, Outcome::Done(_) | Outcome::Canceled) {
                AppLog::global().error(
                    &format!(
                        "AI worker, model {}: {outcome:?}. {}",
                        question.model.id,
                        worker.last_words()
                    ),
                    None,
                );
            }
            return match outcome {
                Outcome::DeviceLost | Outcome::Crashed(_) if left_over => {
                    retried = true;
                    continue;
                }
                // A sleep or a driver reset during the run looks like a hang or a lost card: a new worker is asked
                // before the card is blamed.
                Outcome::DeviceLost | Outcome::TimedOut if device == AiDevice::Gpu && !retried => {
                    retried = true;
                    continue;
                }
                Outcome::Done(reply) => {
                    *slot = Some(worker);
                    times.requests = times.requests.saturating_add(1);
                    times.whole += asked.elapsed();
                    times.worker.add(WorkerTimes::parse(&reply.text));
                    Ok(reply)
                }
                Outcome::Canceled => Err(AiError::Canceled),
                Outcome::DeviceLost => Err(AiError::DeviceLost),
                Outcome::ModelRefused => Err(AiError::ModelDamaged),
                Outcome::OutOfMemory => Err(AiError::OutOfMemory),
                Outcome::Failed(message) => Err(AiError::Failed(message)),
                Outcome::Crashed(_) => Err(AiError::Crashed),
                Outcome::TimedOut => Err(AiError::TimedOut),
            };
        }
    }

    /// A worker that gave an unusable answer is not asked again.
    fn ending_on_error<T>(&self, result: Result<T, AiError>) -> Result<T, AiError> {
        if result.is_err() {
            drop(self.slot().take());
        }
        result
    }

    fn find_subject(
        &self,
        picture: &PixelBuffer,
        device: AiDevice,
        cancel: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<Option<Mask>, AiError> {
        let fit = Fit::Stretch {
            width: SUBJECT_SIDE,
            height: SUBJECT_SIDE,
        };
        let input = prepare(picture, fit, &IMAGENET, cancel).map_err(step)?;
        let mapping = input.mapping;
        let model = self.model(AiFeature::Subject)?;
        let question = Question {
            model,
            tensors: vec![("input_image", picture_tensor(input))],
            ones: Vec::new(),
            optimized: false,
            lean: true,
            opening: true,
        };
        stage(AiStage::Working { done: 0, total: 1 });
        let mut times = AskTimes::default();
        let reply = self.ask_timed(question, device, cancel, &mut times)?;
        AppLog::global().info(&format!(
            "AI timing, subject mask, model {}, {device:?}: {times}",
            model.id
        ));
        let (shape, data) = output(&reply, |shape| matches!(shape, [1, 1, _, _]))?;
        // The export answers logits.
        let logits = data.iter().any(|&v| !(0.0..=1.0).contains(&v));
        let values: Vec<f32> = data
            .iter()
            .map(|&v| if logits { 1.0 / (1.0 + (-v).exp()) } else { v })
            .collect();
        let map = ProbMap {
            width: shape[3] as usize,
            height: shape[2] as usize,
            values: &values,
        };
        stage(AiStage::Refining);
        refine(picture, &map, mapping.region(), &SUBJECT, cancel).map_err(step)
    }

    fn find_sky(
        &self,
        picture: &PixelBuffer,
        device: AiDevice,
        cancel: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<Option<Mask>, AiError> {
        let fit = Fit::Aspect {
            short: 800,
            long: 1333,
            multiple: 32,
        };
        let input = prepare(picture, fit, &IMAGENET, cancel).map_err(step)?;
        let mapping = input.mapping;
        let model = self.model(AiFeature::Sky)?;
        let question = Question {
            model,
            tensors: vec![("pixel_values", picture_tensor(input))],
            ones: vec![ModelInput {
                name: "pixel_mask".to_owned(),
                shape: vec![1, 64, 64],
            }],
            optimized: false,
            lean: true,
            opening: true,
        };
        stage(AiStage::Working { done: 0, total: 1 });
        let mut times = AskTimes::default();
        let reply = self.ask_timed(question, device, cancel, &mut times)?;
        AppLog::global().info(&format!("AI timing, sky mask, model {}, {device:?}: {times}", model.id));
        let (logit_shape, logits) = output(
            &reply,
            |shape| matches!(shape, &[1, _, classes] if classes as usize > SKY_CLASS + 1),
        )?;
        let (queries, classes) = (logit_shape[1], logit_shape[2] as usize);
        let (mask_shape, masks) = output(&reply, |shape| matches!(shape, &[1, count, _, _] if count == queries))?;
        let size = (mask_shape[3] as usize, mask_shape[2] as usize);
        stage(AiStage::Refining);
        let values = sky_map(logits, classes, masks, size, cancel).map_err(step)?;
        let map = ProbMap {
            width: size.0,
            height: size.1,
            values: &values,
        };
        refine(picture, &map, mapping.region(), &SKY, cancel).map_err(step)
    }

    fn remove_painted(
        &self,
        picture: &PixelBuffer,
        painted: &[u8],
        device: AiDevice,
        cancel: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<PixelBuffer, AiError> {
        let (width, height) = (picture.width(), picture.height());
        let (w, h) = (
            usize::try_from(width).map_err(failed)?,
            usize::try_from(height).map_err(failed)?,
        );
        let removal = holes::plan(painted, w, h, holes::default_grow(w, h), cancel).map_err(step)?;
        let mut filled = PixelBuffer::allocate(width, height, picture.layout()).map_err(failed)?;
        filled
            .bytes_mut()
            .map_err(failed)?
            .copy_from_slice(picture.bytes().map_err(failed)?);
        let model = self.model(AiFeature::Fill)?;
        let total = removal.holes().len();
        let side = MODEL_SIDE as u32;
        for index in 0..total {
            stage(AiStage::Working { done: index, total });
            let input = removal.input(&filled, index, cancel).map_err(step)?;
            let question = Question {
                model,
                tensors: vec![
                    ("image", floats([1, 3, side, side], input.image)),
                    ("mask", floats([1, 1, side, side], input.mask)),
                ],
                ones: Vec::new(),
                // Loading the model as it is takes 10 to 26 s.
                optimized: true,
                lean: false,
                opening: index == 0,
            };
            let reply = self.ask(question, device, cancel)?;
            let (_, answer) = output(&reply, |shape| shape == [1, 3, side, side])?;
            // The same grain for the same photo and hole.
            let seed =
                (u64::from(width.unsigned_abs()) << 40) ^ (u64::from(height.unsigned_abs()) << 20) ^ index as u64;
            removal.apply(&mut filled, index, answer, seed, cancel).map_err(step)?;
        }
        Ok(filled)
    }

    /// Denoises tile by tile into a PNG file and stores that; no picture of the answers is held whole.
    fn reduce_noise(
        &self,
        request: &AiNoiseRequest,
        device: AiDevice,
        cancel: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<BlobKey, AiError> {
        let began = Instant::now();
        let image = &*request.image;
        let width = u32::try_from(image.width).map_err(failed)?;
        let height = u32::try_from(image.height).map_err(failed)?;
        let model = self.model(AiFeature::Noise)?;
        let folder = &request.folder;
        std::fs::create_dir_all(folder).map_err(storage)?;
        if (self.system.disk)(folder).is_some_and(|free| free < needed_bytes(width, height)) {
            return Err(storage("not enough free disk space"));
        }
        let temp = folder.join(format!("{}.tmp", new_guid_n()));
        let mut writer = BaseWriter::create(temp, width, height).map_err(storage)?;
        let mut done = 0;
        let mut times = AskTimes::default();
        let mut tile_times = DenoiseTimes::default();
        let mut run_tile = |data: Vec<f32>, total: usize| -> Result<Vec<f32>, AiError> {
            stage(AiStage::Working { done, total });
            let side = noise::TILE;
            let question = Question {
                model,
                tensors: vec![("lin_rec2020", floats([1, 3, side, side], data))],
                ones: Vec::new(),
                optimized: false,
                lean: false,
                opening: done == 0,
            };
            let reply = self.ask_timed(question, device, cancel, &mut times)?;
            let (_, answer) = output(&reply, |shape| shape == [1, 3, side, side])?;
            done += 1;
            Ok(answer.to_vec())
        };
        let scale = noise::denoise_timed(
            image,
            cancel,
            &mut run_tile,
            &mut |rows: &[u16]| writer.write_rows(rows).map_err(storage),
            &mut tile_times,
        )
        .map_err(|error| match error {
            DenoiseError::Step(error) => step(error),
            DenoiseError::Outside(error) => error,
        })?;
        stage(AiStage::Refining);
        let blobs = BlobStore::new(Arc::new(PhysicalFileSystem), folder.clone());
        let info = BaseInfo {
            scale,
            highlight: request.highlight,
            source: SourceMark::of(image),
        };
        check(cancel)?;
        let storing = Instant::now();
        let key = writer.finish(&blobs, info).map_err(storage)?;
        AppLog::global().info(&format!(
            "AI timing, noise reduction, model {}, {device:?}, {width}x{height}: {times}; tile prepare {} ms, \
             tile join {} ms, PNG rows {} ms, PNG end and store {} ms, total {} ms",
            model.id,
            tile_times.prepare.as_millis(),
            tile_times.join.as_millis(),
            tile_times.rows.as_millis(),
            storing.elapsed().as_millis(),
            began.elapsed().as_millis()
        ));
        Ok(key)
    }
}

impl AiEngine for WorkerAiEngine {
    fn availability(&self, feature: AiFeature, _cancel: &CancelToken) -> Result<(), AiUnavailable> {
        if self.system.build < MIN_AI_BUILD {
            return Err(AiUnavailable::OldWindows);
        }
        let present = |name: &&str| self.app_folder.join(name).is_file();
        if !present(&WORKER_EXE) || !RUNTIME_FILES.iter().all(present) {
            return Err(AiUnavailable::FilesMissing);
        }
        match self.installed(feature) {
            Some(_) => Ok(()),
            None => Err(AiUnavailable::NotInstalled),
        }
    }

    fn memory(&self) -> Option<AiMemory> {
        (self.system.memory)()
    }

    fn adapter(&self, cancel: &CancelToken) -> Option<AiAdapter> {
        let mut known = self.adapter.lock().unwrap_or_else(PoisonError::into_inner);
        if known.is_none() {
            let asking = Instant::now();
            *known = (self.system.adapter)(cancel);
            AppLog::global().info(&format!(
                "AI timing, graphics card query: {} ms",
                asking.elapsed().as_millis()
            ));
        }
        known.clone()
    }

    fn subject(
        &self,
        picture: &PixelBuffer,
        device: AiDevice,
        cancel: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<Option<Mask>, AiError> {
        self.ending_on_error(self.find_subject(picture, device, cancel, stage))
    }

    fn sky(
        &self,
        picture: &PixelBuffer,
        device: AiDevice,
        cancel: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<Option<Mask>, AiError> {
        self.ending_on_error(self.find_sky(picture, device, cancel, stage))
    }

    fn fill(
        &self,
        picture: &PixelBuffer,
        painted: &[u8],
        device: AiDevice,
        cancel: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<PixelBuffer, AiError> {
        self.ending_on_error(self.remove_painted(picture, painted, device, cancel, stage))
    }

    fn noise(
        &self,
        request: &AiNoiseRequest,
        device: AiDevice,
        cancel: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<BlobKey, AiError> {
        self.ending_on_error(self.reduce_noise(request, device, cancel, stage))
    }

    fn end_worker(&self) {
        // A held lock means a running request: its cancel token ends it.
        match self.worker.try_lock() {
            Ok(mut worker) => *worker = None,
            Err(TryLockError::Poisoned(poisoned)) => *poisoned.into_inner() = None,
            Err(TryLockError::WouldBlock) => {}
        }
    }
}
