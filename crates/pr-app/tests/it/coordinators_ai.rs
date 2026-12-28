//! Rust-only: the AI job (`coordinators::ai`) with a fake engine over an in-memory file system.

use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pr_app::coordinators::ai::{
    AiAdapter, AiDevice, AiEngine, AiError, AiFailure, AiFeature, AiJobs, AiMemory, AiNoiseRequest, AiOutput,
    AiRefusal, AiRequest, AiStage, AiStateStore, AiUnavailable,
};
use pr_app::localization::ai_texts::failure_text;
use pr_core::abstractions::{FileStat, FileSystem};
use pr_core::edit::blob_store::BlobKey;
use pr_core::sync::CancelToken;
use pr_imaging::ai::refine::Mask;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::raw_linear::{HighlightMode, LinearImage};
use pr_test_support::FakeFileSystem;

const PHOTO: &str = r"C:\photos\a.jpg";
const STATE: &str = r"C:\data\ai-state.json";
/// A bound for what must happen; never waited out when the code is right.
const LIMIT: Duration = Duration::from_secs(30);
const HOUR: Duration = Duration::from_secs(3600);

type Hook = Box<dyn Fn() + Send>;

struct Engine {
    unavailable: Mutex<Option<AiUnavailable>>,
    memory: Mutex<VecDeque<AiMemory>>,
    driver: Mutex<Option<String>>,
    /// One answer per call; success when empty.
    answers: Mutex<VecDeque<AiError>>,
    hook: Mutex<Option<Hook>>,
    calls: Mutex<Vec<AiDevice>>,
    ended: Sender<()>,
}

impl Engine {
    fn run(&self, device: AiDevice, stage: &dyn Fn(AiStage)) -> Result<(), AiError> {
        lock(&self.calls).push(device);
        stage(AiStage::Working { done: 0, total: 1 });
        if let Some(hook) = lock(&self.hook).as_ref() {
            hook();
        }
        stage(AiStage::Refining);
        lock(&self.answers).pop_front().map_or(Ok(()), Err)
    }
}

fn lock<T>(value: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    value.lock().unwrap_or_else(PoisonError::into_inner)
}

impl AiEngine for Engine {
    fn availability(&self, _: AiFeature, _: &CancelToken) -> Result<(), AiUnavailable> {
        lock(&self.unavailable).map_or(Ok(()), Err)
    }

    fn memory(&self) -> Option<AiMemory> {
        lock(&self.memory).pop_front()
    }

    fn adapter(&self, _: &CancelToken) -> Option<AiAdapter> {
        lock(&self.driver).clone().map(|driver| AiAdapter {
            name: "card".to_owned(),
            driver,
        })
    }

    fn subject(
        &self,
        _: &PixelBuffer,
        device: AiDevice,
        _: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<Option<Mask>, AiError> {
        self.run(device, stage).map(|()| None)
    }

    fn sky(
        &self,
        _: &PixelBuffer,
        device: AiDevice,
        _: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<Option<Mask>, AiError> {
        self.run(device, stage).map(|()| None)
    }

    fn fill(
        &self,
        _: &PixelBuffer,
        _: &[u8],
        device: AiDevice,
        _: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<PixelBuffer, AiError> {
        self.run(device, stage)?;
        PixelBuffer::allocate(1, 1, PixelLayout::Bgr32).map_err(|e| AiError::Failed(e.to_string()))
    }

    fn noise(
        &self,
        _: &AiNoiseRequest,
        device: AiDevice,
        _: &CancelToken,
        stage: &dyn Fn(AiStage),
    ) -> Result<BlobKey, AiError> {
        self.run(device, stage)?;
        BlobKey::parse(&"0".repeat(64)).ok_or(AiError::Crashed)
    }

    fn end_worker(&self) {
        // The test may be over.
        let _ = self.ended.send(());
    }
}

struct Rig {
    engine: Arc<Engine>,
    files: Arc<FakeFileSystem>,
    jobs: AiJobs,
    ended: Receiver<()>,
    stat: FileStat,
}

fn rig_with_idle(idle: Duration) -> Rig {
    let (send, ended) = mpsc::channel();
    let engine = Arc::new(Engine {
        unavailable: Mutex::new(None),
        memory: Mutex::default(),
        driver: Mutex::new(Some("1.0".to_owned())),
        answers: Mutex::default(),
        hook: Mutex::new(None),
        calls: Mutex::default(),
        ended: send,
    });
    let files = Arc::new(FakeFileSystem::new());
    files.add_file(PHOTO, b"photo");
    let stat = files.get_file_stat(Path::new(PHOTO)).expect("stat");
    let file_system: Arc<dyn FileSystem> = files.clone();
    let state = AiStateStore::new(file_system, PathBuf::from(STATE));
    let jobs = AiJobs::new(engine.clone(), state, idle);
    Rig {
        engine,
        files,
        jobs,
        ended,
        stat,
    }
}

fn rig() -> Rig {
    rig_with_idle(HOUR)
}

fn noise() -> AiRequest {
    AiRequest::Noise(AiNoiseRequest {
        image: Arc::new(LinearImage {
            width: 1,
            height: 1,
            rgb: vec![32_768; 3],
            scale: 1.0,
        }),
        highlight: HighlightMode::Clip,
        folder: PathBuf::from(r"C:\data\edit-blobs"),
    })
}

fn subject() -> AiRequest {
    let picture = PixelBuffer::allocate(2, 2, PixelLayout::Bgr32).expect("picture");
    AiRequest::Subject(Arc::new(picture))
}

impl Rig {
    fn run(&self, request: AiRequest) -> Result<AiOutput, AiFailure> {
        self.run_staged(request, &|_| {})
    }

    fn run_staged(&self, request: AiRequest, stage: &dyn Fn(AiStage)) -> Result<AiOutput, AiFailure> {
        let job = self
            .jobs
            .start(PHOTO.to_owned(), self.stat, request, false)
            .expect("the place is free");
        job.run(stage).result
    }

    fn calls(&self) -> Vec<AiDevice> {
        std::mem::take(&mut *lock(&self.engine.calls))
    }

    fn fail(&self, errors: &[AiError]) {
        lock(&self.engine.answers).extend(errors.iter().cloned());
    }
}

#[test]
fn only_noise_reduction_uses_the_graphics_card() {
    let rig = rig();
    assert!(matches!(rig.run(noise()), Ok(AiOutput::Denoised(_))));
    assert!(matches!(rig.run(subject()), Ok(AiOutput::Mask(None))));
    assert_eq!(rig.calls(), [AiDevice::Gpu, AiDevice::Cpu]);
    // An adapter that cannot be named cannot be noted.
    *lock(&rig.engine.driver) = None;
    assert!(rig.run(noise()).is_ok());
    assert_eq!(rig.calls(), [AiDevice::Cpu]);
}

#[test]
fn a_failure_on_the_card_is_retried_once_and_noted_until_the_driver_changes() {
    for error in [
        AiError::DeviceLost,
        AiError::Crashed,
        AiError::TimedOut,
        AiError::NotFinite,
    ] {
        let rig = rig();
        rig.fail(std::slice::from_ref(&error));
        assert!(rig.run(noise()).is_ok(), "{error:?}");
        assert_eq!(rig.calls(), [AiDevice::Gpu, AiDevice::Cpu], "{error:?}");
        assert!(rig.run(noise()).is_ok());
        assert_eq!(rig.calls(), [AiDevice::Cpu], "{error:?} is noted");
        *lock(&rig.engine.driver) = Some("2.0".to_owned());
        assert!(rig.run(noise()).is_ok());
        assert_eq!(rig.calls(), [AiDevice::Gpu], "a new driver is tried");
    }
}

#[test]
fn a_second_failure_ends_the_job() {
    let rig = rig();
    rig.fail(&[AiError::DeviceLost, AiError::Crashed, AiError::Crashed]);
    assert_eq!(rig.run(noise()).err(), Some(AiFailure::Model(AiError::Crashed)));
    assert_eq!(rig.calls(), [AiDevice::Gpu, AiDevice::Cpu]);
}

#[test]
fn a_result_that_cannot_be_written_is_not_computed_again_on_the_processor() {
    let rig = rig();
    let error = AiError::Storage("disk".to_owned());
    rig.fail(std::slice::from_ref(&error));
    assert_eq!(rig.run(noise()).err(), Some(AiFailure::Model(error)));
    assert_eq!(rig.calls(), [AiDevice::Gpu]);
    assert!(!rig.files.file_exists(Path::new(STATE)));
}

#[test]
fn full_memory_of_the_card_is_retried_but_not_noted() {
    let rig = rig();
    rig.fail(&[AiError::OutOfMemory]);
    assert!(rig.run(noise()).is_ok());
    assert!(!rig.files.file_exists(Path::new(STATE)));
    assert_eq!(rig.calls(), [AiDevice::Gpu, AiDevice::Cpu]);
}

#[test]
fn a_damaged_model_and_a_failure_on_the_processor_are_not_retried() {
    let rig = rig();
    rig.fail(&[AiError::ModelDamaged]);
    assert_eq!(rig.run(noise()).err(), Some(AiFailure::Model(AiError::ModelDamaged)));
    assert_eq!(rig.calls(), [AiDevice::Gpu]);
    rig.fail(&[AiError::Crashed]);
    assert_eq!(rig.run(subject()).err(), Some(AiFailure::Model(AiError::Crashed)));
    assert_eq!(rig.calls(), [AiDevice::Cpu]);
}

#[test]
fn what_is_missing_is_said_before_the_start() {
    let rig = rig();
    for reason in [
        AiUnavailable::OldWindows,
        AiUnavailable::FilesMissing,
        AiUnavailable::NotInstalled,
    ] {
        *lock(&rig.engine.unavailable) = Some(reason);
        assert_eq!(rig.run(noise()).err(), Some(AiFailure::Unavailable(reason)));
    }
    assert!(rig.calls().is_empty());
}

#[test]
fn a_build_without_the_ai_files_does_not_ask_for_a_new_install() {
    let missing = AiFailure::Unavailable(AiUnavailable::FilesMissing);
    assert_eq!(
        failure_text("en", &missing).as_deref(),
        Some("This build of the app has no AI tools")
    );
    assert_eq!(
        failure_text("vi", &missing).as_deref(),
        Some("Bản này của ứng dụng không có công cụ AI")
    );
}

#[test]
fn memory_is_checked_after_the_idle_worker_has_ended() {
    let rig = rig();
    // The model, the reserve and the three floats of the one row held.
    let needed = AiFeature::Noise.peak_bytes() + 512 * 1024 * 1024 + 12;
    let little = AiMemory {
        free_ram: u64::MAX,
        free_commit: needed - 1,
    };
    let enough = AiMemory {
        free_ram: needed,
        free_commit: needed,
    };
    lock(&rig.engine.memory).extend([little, little]);
    assert_eq!(
        rig.run(noise()).err(),
        Some(AiFailure::NotEnoughMemory {
            needed,
            free: needed - 1
        })
    );
    assert!(rig.calls().is_empty());
    assert!(rig.ended.try_recv().is_ok());
    lock(&rig.engine.memory).extend([little, enough]);
    assert!(rig.run(noise()).is_ok());
}

#[test]
fn one_job_at_a_time_and_none_while_the_app_is_busy() {
    let rig = rig();
    let start = |busy| rig.jobs.start(PHOTO.to_owned(), rig.stat, noise(), busy);
    assert_eq!(start(true).err(), Some(AiRefusal::AppBusy));
    let first = start(false).expect("free");
    assert!(rig.jobs.is_running());
    assert_eq!(start(false).err(), Some(AiRefusal::Busy));
    drop(first);
    assert!(!rig.jobs.is_running());
    let second = start(false).expect("free again");
    assert_eq!(second.ticket().job, 2);
}

#[test]
fn a_cancel_in_any_stage_drops_the_answer() {
    for at in [
        AiStage::Starting,
        AiStage::Working { done: 0, total: 1 },
        AiStage::Refining,
    ] {
        let rig = rig();
        // The card fails after the cancel: no retry may follow.
        rig.fail(&[AiError::DeviceLost]);
        let jobs = rig.jobs.clone();
        let result = rig.run_staged(noise(), &|stage| {
            if stage == at {
                jobs.cancel();
            }
        });
        assert_eq!(result.err(), Some(AiFailure::Model(AiError::Canceled)), "{at:?}");
        assert!(rig.calls().len() <= 1, "{at:?}");
        assert!(!rig.files.file_exists(Path::new(STATE)), "{at:?}");
        assert!(!rig.jobs.is_running());
    }
}

#[test]
fn the_answer_keeps_the_place_and_can_still_be_canceled() {
    let rig = rig();
    let start = || rig.jobs.start(PHOTO.to_owned(), rig.stat, noise(), false);
    let answer = start().expect("free").run(&|_| {});
    assert!(answer.result.is_ok());
    assert!(answer.is_wanted(1, PHOTO, Some(rig.stat)));
    assert!(!answer.is_wanted(2, PHOTO, Some(rig.stat)));
    // While it is stored.
    assert!(rig.jobs.is_running());
    assert_eq!(start().err(), Some(AiRefusal::Busy));
    assert!(rig.jobs.cancel());
    assert!(!answer.is_wanted(1, PHOTO, Some(rig.stat)));
    drop(answer);
    assert!(!rig.jobs.is_running());
    assert!(start().is_ok());
}

#[test]
fn closing_the_window_cancels_the_job_and_ends_the_worker() {
    let rig = rig();
    let jobs = rig.jobs.clone();
    *lock(&rig.engine.hook) = Some(Box::new(move || jobs.close()));
    assert_eq!(rig.run(noise()).err(), Some(AiFailure::Model(AiError::Canceled)));
    assert!(rig.ended.try_recv().is_ok());
    let again = rig.jobs.start(PHOTO.to_owned(), rig.stat, noise(), false);
    assert_eq!(again.err(), Some(AiRefusal::Closed));
}

#[test]
fn an_answer_for_another_photo_or_a_changed_file_is_dropped() {
    let rig = rig();
    let job = rig
        .jobs
        .start(PHOTO.to_owned(), rig.stat, noise(), false)
        .expect("free");
    let ticket = job.run(&|_| {}).ticket;
    let same = Some(rig.stat);
    assert!(ticket.matches(1, r"c:\PHOTOS\A.JPG", same));
    assert!(!ticket.matches(2, PHOTO, same));
    assert!(!ticket.matches(1, r"C:\photos\b.jpg", same));
    assert!(!ticket.matches(1, PHOTO, None));
    rig.files.add_file(PHOTO, b"another photo");
    let changed = rig.files.get_file_stat(Path::new(PHOTO));
    assert!(!ticket.matches(1, PHOTO, changed));
}

#[test]
fn the_idle_worker_ends() {
    let rig = rig_with_idle(Duration::ZERO);
    assert!(rig.run(noise()).is_ok());
    assert!(rig.ended.recv_timeout(LIMIT).is_ok());
}

#[test]
fn in_low_resource_mode_the_worker_ends_with_the_job() {
    let rig = rig();
    assert!(rig.run(noise()).is_ok());
    assert!(rig.ended.try_recv().is_err());
    rig.jobs.set_low_resource(true);
    assert!(rig.ended.try_recv().is_ok());
    assert!(rig.run(noise()).is_ok());
    assert!(rig.ended.try_recv().is_ok());
}

#[test]
fn a_reservation_holds_the_one_place_until_it_is_dropped() {
    let rig = rig();
    let start = || rig.jobs.start(PHOTO.to_owned(), rig.stat, noise(), false);
    let job = start().expect("free");
    assert!(rig.jobs.reserve(AiFeature::Upscale).is_none());
    drop(job);
    let held = rig.jobs.reserve(AiFeature::Upscale).expect("free");
    assert_eq!(held.feature(), AiFeature::Upscale);
    assert!(rig.jobs.is_running());
    assert_eq!(start().err(), Some(AiRefusal::Busy));
    assert!(rig.jobs.reserve(AiFeature::FaceDetect).is_none());
    drop(held);
    assert!(!rig.jobs.is_running());
    assert!(start().is_ok());
}

#[test]
fn a_reservation_is_freed_by_a_panic() {
    let rig = rig();
    let jobs = rig.jobs.clone();
    let worker: std::thread::JoinHandle<()> = std::thread::spawn(move || {
        let _held = jobs.reserve(AiFeature::FaceEmbed).expect("free");
        panic!("the scan failed");
    });
    assert!(worker.join().is_err());
    assert!(!rig.jobs.is_running());
    assert!(rig.jobs.reserve(AiFeature::FaceEmbed).is_some());
}

#[test]
fn the_worker_is_left_alone_while_a_reservation_is_held() {
    let rig = rig_with_idle(Duration::ZERO);
    let held = rig.jobs.reserve(AiFeature::Upscale).expect("free");
    rig.jobs.end_worker();
    rig.jobs.set_low_resource(true);
    assert!(rig.ended.try_recv().is_err());
    drop(held);
    // In low resource mode the worker ends with its holder.
    assert!(rig.ended.try_recv().is_ok());
    rig.jobs.set_low_resource(false);
    let _ = rig.ended.try_recv();
    drop(rig.jobs.reserve(AiFeature::Upscale).expect("free"));
    assert!(rig.ended.recv_timeout(LIMIT).is_ok(), "the idle timer");
}

#[test]
fn closing_the_window_cancels_a_reservation_and_refuses_the_next() {
    let rig = rig();
    let held = rig.jobs.reserve(AiFeature::Upscale).expect("free");
    assert!(!held.cancel_token().is_canceled());
    rig.jobs.close();
    assert!(held.cancel_token().is_canceled());
    drop(held);
    assert!(rig.jobs.reserve(AiFeature::Upscale).is_none());
}
