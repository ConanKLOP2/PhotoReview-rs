//! Rust-only: the engine of the AI tools with a fake worker. No model, runtime or process.
#![cfg(windows)]

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::Duration;

use pr_ai::protocol::{Frame, Kind, RunRequest, Tensor, TensorData};
use pr_app::coordinators::ai::{AiDevice, AiEngine, AiError, AiFeature, AiNoiseRequest, AiStage, AiUnavailable};
use pr_core::ai::models::{FOLDER_NAME, ModelFile, ModelStore};
use pr_core::edit::blob_store::{BlobKey, BlobStore};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::sync::CancelToken;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::raw_linear::{HighlightMode, LinearImage};
use pr_platform_win::ai_process::{Outcome, WORKER_EXE};
use pr_platform_win::wic::base_picture::apply_denoised;
use pr_shell::composition::ai::{
    AiSystem, AiWorker, CPU_LIMIT, GPU_LIMIT, RUNTIME_FILES, WorkerAiEngine, first_adapter,
};
use pr_test_support::TempRoot;

type Answer = Arc<dyn Fn(&Frame) -> Outcome + Send + Sync>;

type Kill = Arc<dyn Fn() + Send + Sync>;

struct Worker {
    answer: Answer,
    kill: Kill,
    alive: Arc<AtomicBool>,
    seen: Arc<Mutex<Vec<(RunRequest, Duration)>>>,
}

impl AiWorker for Worker {
    fn run(&mut self, request: &Frame, limit: Duration) -> Outcome {
        let asked = serde_json::from_str(&request.text).expect("a run request");
        self.seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push((asked, limit));
        (self.answer)(request)
    }

    fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    fn canceller(&self) -> Box<dyn Fn() + Send> {
        let kill = self.kill.clone();
        Box::new(move || kill())
    }
}

struct Rig {
    engine: WorkerAiEngine,
    seen: Arc<Mutex<Vec<(RunRequest, Duration)>>>,
    started: Arc<AtomicUsize>,
    /// Shared by every started worker.
    alive: Arc<AtomicBool>,
    /// Free bytes of the disk; unknown when `None`.
    free: Arc<Mutex<Option<u64>>>,
    // Removed last.
    root: TempRoot,
}

/// Id and feature of the listed models; only `noise` is installed by [`Rig::install`].
const MODELS: [(&str, &str); 4] = [
    ("noise", "raw-denoise"),
    ("subject", "subject-mask"),
    ("sky", "segmentation"),
    ("fill", "erase"),
];

fn rig(build: u32, answer: Answer) -> Rig {
    rig_killed_by(build, answer, Arc::new(|| {}))
}

fn rig_killed_by(build: u32, answer: Answer, kill: Kill) -> Rig {
    let root = TempRoot::new("ai-engine");
    let models = MODELS.map(|(id, feature)| ModelFile {
        id: id.to_owned(),
        feature: feature.to_owned(),
        version: "1".to_owned(),
        file: format!("{id}.onnx"),
        bytes: 5,
        sha256: "0".repeat(64),
        url: Some("https://github.com/x/y".to_owned()),
        licence: "l".to_owned(),
        attribution: "a".to_owned(),
    });
    let store = ModelStore::new(root.path(), models.to_vec()).expect("list");
    let seen = Arc::new(Mutex::new(Vec::new()));
    let started = Arc::new(AtomicUsize::new(0));
    let alive = Arc::new(AtomicBool::new(true));
    let (log, count, living) = (seen.clone(), started.clone(), alive.clone());
    let free = Arc::new(Mutex::new(None));
    let space = free.clone();
    let system = AiSystem {
        build,
        memory: Box::new(|| None),
        disk: Box::new(move |_| *space.lock().unwrap_or_else(PoisonError::into_inner)),
        adapter: Box::new(|_: &CancelToken| None),
        start: Box::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
            living.store(true, Ordering::SeqCst);
            Ok(Box::new(Worker {
                answer: answer.clone(),
                kill: kill.clone(),
                alive: living.clone(),
                seen: log.clone(),
            }) as Box<dyn AiWorker>)
        }),
        threads: 3,
    };
    let engine = WorkerAiEngine::new(root.path().to_path_buf(), store, system);
    Rig {
        engine,
        seen,
        started,
        alive,
        free,
        root,
    }
}

impl Rig {
    fn install(&self) {
        let folder = self.root.path();
        for name in RUNTIME_FILES.iter().chain([&WORKER_EXE]) {
            std::fs::write(folder.join(name), b"x").expect("write");
        }
        self.install_model("noise");
    }

    fn install_model(&self, id: &str) {
        let folder = self.root.path().join(FOLDER_NAME);
        std::fs::create_dir_all(&folder).expect("folder");
        std::fs::write(folder.join(format!("{id}.onnx")), b"model").expect("write");
    }

    fn blobs(&self) -> PathBuf {
        self.root.path().join("edit-blobs")
    }

    fn request(&self, image: &Arc<LinearImage>) -> AiNoiseRequest {
        AiNoiseRequest {
            image: image.clone(),
            highlight: HighlightMode::Clip,
            folder: self.blobs(),
        }
    }

    fn noise(&self, image: &Arc<LinearImage>, device: AiDevice) -> Result<BlobKey, AiError> {
        self.engine
            .noise(&self.request(image), device, &CancelToken::new(), &|_: AiStage| {})
    }

    /// The files in the blob folder; none when there is no folder.
    fn stored(&self) -> usize {
        std::fs::read_dir(self.blobs()).map_or(0, Iterator::count)
    }
}

/// The input on the scale the noise model answers in.
fn scaled(factor: f32) -> Answer {
    Arc::new(move |request: &Frame| {
        let TensorData::F32(data) = &request.tensors[0].data else {
            return Outcome::Failed("not floats".to_owned());
        };
        Outcome::Done(Frame {
            kind: Kind::Output,
            text: "out".to_owned(),
            tensors: vec![Tensor {
                shape: request.tensors[0].shape.clone(),
                data: TensorData::F32(data.iter().map(|v| v * factor).collect()),
            }],
        })
    })
}

fn gradient() -> Arc<LinearImage> {
    let (width, height) = (600, 512);
    let rgb = (0..3 * width * height).map(|i| (i % 97) as u16 * 500).collect();
    Arc::new(LinearImage {
        width,
        height,
        rgb,
        scale: 1.0,
    })
}

#[test]
fn noise_tiles_are_joined_and_brought_back_by_one_gain() {
    let rig = rig(19_045, scaled(160_000.0));
    rig.install();
    let image = gradient();
    let key = rig.noise(&image, AiDevice::Gpu).expect("answer");
    // The blob alone: the picture it was encoded into is gone.
    assert_eq!(rig.stored(), 1);
    let blobs = BlobStore::new(Arc::new(PhysicalFileSystem), rig.blobs());
    // At full strength the stored samples replace these, which only have to pass for the data it was made from.
    let mut out = LinearImage {
        rgb: image.rgb.iter().map(|&value| value.saturating_add(8)).collect(),
        ..LinearImage::clone(&image)
    };
    apply_denoised(&blobs, key, &mut out, HighlightMode::Clip, 100, &CancelToken::new()).expect("read");
    let worst = out.rgb.iter().zip(&image.rgb).map(|(a, b)| a.abs_diff(*b)).max();
    assert!(worst <= Some(1), "{worst:?}");
    let seen = rig.seen.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(seen.len(), 2);
    let (request, limit) = &seen[0];
    assert_eq!(*limit, GPU_LIMIT);
    assert!(!request.cpu);
    assert_eq!(request.inputs, ["lin_rec2020"]);
    assert_eq!(request.threads, Some(3));
    // One worker for both tiles.
    assert_eq!(rig.started.load(Ordering::SeqCst), 1);
}

#[test]
fn an_answer_that_is_not_finite_ends_the_worker() {
    let rig = rig(19_045, scaled(f32::NAN));
    rig.install();
    let image = gradient();
    assert_eq!(rig.noise(&image, AiDevice::Cpu), Err(AiError::NotFinite));
    assert_eq!(rig.noise(&image, AiDevice::Cpu), Err(AiError::NotFinite));
    assert_eq!(rig.started.load(Ordering::SeqCst), 2);
    assert_eq!(rig.stored(), 0);
    let seen = rig.seen.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(seen[0].1, CPU_LIMIT);
}

#[test]
fn a_full_disk_is_said_before_the_model_is_asked() {
    let rig = rig(19_045, scaled(1.0));
    rig.install();
    *rig.free.lock().unwrap_or_else(PoisonError::into_inner) = Some(1024);
    assert_eq!(
        rig.noise(&gradient(), AiDevice::Cpu),
        Err(AiError::Storage("not enough free disk space".to_owned()))
    );
    assert_eq!(rig.started.load(Ordering::SeqCst), 0);
    assert_eq!(rig.stored(), 0);
}

#[test]
fn every_way_a_worker_ends_has_its_error() {
    for (outcome, error) in [
        (Outcome::Canceled, AiError::Canceled),
        (Outcome::DeviceLost, AiError::DeviceLost),
        (Outcome::ModelRefused, AiError::ModelDamaged),
        (Outcome::OutOfMemory, AiError::OutOfMemory),
        (Outcome::Failed("why".to_owned()), AiError::Failed("why".to_owned())),
        (Outcome::Crashed(5), AiError::Crashed),
        (Outcome::TimedOut, AiError::TimedOut),
    ] {
        let rig = rig(19_045, Arc::new(move |_: &Frame| outcome.clone()));
        rig.install();
        assert_eq!(rig.noise(&gradient(), AiDevice::Cpu), Err(error));
    }
}

#[test]
fn availability_names_what_is_missing() {
    let cancel = CancelToken::new();
    let ask = |rig: &Rig| rig.engine.availability(AiFeature::Noise, &cancel);
    let old = rig(18_361, scaled(1.0));
    old.install();
    assert_eq!(ask(&old), Err(AiUnavailable::OldWindows));
    let new = rig(18_362, scaled(1.0));
    assert_eq!(ask(&new), Err(AiUnavailable::FilesMissing));
    new.install();
    assert_eq!(ask(&new), Ok(()));
    assert_eq!(
        new.engine.availability(AiFeature::Sky, &cancel),
        Err(AiUnavailable::NotInstalled)
    );
    std::fs::write(new.root.path().join(FOLDER_NAME).join("noise.onnx"), b"cut").expect("write");
    assert_eq!(ask(&new), Err(AiUnavailable::NotInstalled));
}

#[test]
fn an_idle_worker_that_died_is_replaced_before_the_request() {
    let rig = rig(19_045, scaled(1.0));
    rig.install();
    let image = gradient();
    rig.noise(&image, AiDevice::Gpu).expect("first");
    rig.alive.store(false, Ordering::SeqCst);
    rig.noise(&image, AiDevice::Gpu).expect("second");
    assert_eq!(rig.started.load(Ordering::SeqCst), 2);
}

/// Answers as [`scaled`] by 1, but with `outcome` to the requests numbered in `failing`.
fn failing_at(failing: &'static [usize], outcome: Outcome) -> Answer {
    let good = scaled(1.0);
    let calls = AtomicUsize::new(0);
    Arc::new(move |request: &Frame| {
        if failing.contains(&calls.fetch_add(1, Ordering::SeqCst)) {
            outcome.clone()
        } else {
            good(request)
        }
    })
}

#[test]
fn a_worker_left_by_an_earlier_job_that_lost_its_device_is_replaced_once() {
    for outcome in [Outcome::DeviceLost, Outcome::Crashed(5)] {
        // Two tiles a job: request 2 opens the second job.
        let rig = rig(19_045, failing_at(&[2], outcome));
        rig.install();
        let image = gradient();
        rig.noise(&image, AiDevice::Gpu).expect("first");
        rig.noise(&image, AiDevice::Gpu).expect("second");
        assert_eq!(rig.started.load(Ordering::SeqCst), 2);
        let seen = rig.seen.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(seen.len(), 5);
        assert!(seen.iter().all(|(request, _)| !request.cpu));
    }
}

#[test]
fn a_new_worker_that_loses_the_device_too_ends_the_job() {
    let rig = rig(19_045, failing_at(&[2, 3], Outcome::DeviceLost));
    rig.install();
    let image = gradient();
    rig.noise(&image, AiDevice::Gpu).expect("first");
    assert_eq!(rig.noise(&image, AiDevice::Gpu), Err(AiError::DeviceLost));
    assert_eq!(rig.started.load(Ordering::SeqCst), 2);
    assert_eq!(rig.seen.lock().unwrap_or_else(PoisonError::into_inner).len(), 4);
}

#[test]
fn a_tile_that_loses_the_device_or_times_out_is_asked_once_more_in_a_new_worker() {
    for outcome in [Outcome::DeviceLost, Outcome::TimedOut] {
        // The second of two tiles.
        let rig = rig(19_045, failing_at(&[1], outcome));
        rig.install();
        rig.noise(&gradient(), AiDevice::Gpu).expect("answer");
        assert_eq!(rig.started.load(Ordering::SeqCst), 2);
        let seen = rig.seen.lock().unwrap_or_else(PoisonError::into_inner);
        assert_eq!(seen.len(), 3);
        assert!(seen.iter().all(|(request, _)| !request.cpu));
    }
}

#[test]
fn a_tile_that_fails_twice_ends_the_job() {
    let rig = rig(19_045, failing_at(&[1, 2], Outcome::TimedOut));
    rig.install();
    assert_eq!(rig.noise(&gradient(), AiDevice::Gpu), Err(AiError::TimedOut));
    assert_eq!(rig.started.load(Ordering::SeqCst), 2);
}

#[test]
fn a_cancel_ends_the_running_request() {
    let cancel = CancelToken::new();
    let (kill, killed) = mpsc::channel::<()>();
    let killed = Mutex::new(killed);
    let reached = Arc::new(AtomicBool::new(false));
    let (token, arrived) = (cancel.clone(), reached.clone());
    let answer: Answer = Arc::new(move |_: &Frame| {
        token.cancel();
        // Returns as soon as the canceller is called; the limit only ends a failing test.
        let signal = killed
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .recv_timeout(Duration::from_secs(30));
        arrived.store(signal.is_ok(), Ordering::SeqCst);
        Outcome::Canceled
    });
    let on_kill: Kill = Arc::new(move || {
        let _ = kill.send(());
    });
    let rig = rig_killed_by(19_045, answer, on_kill);
    rig.install();
    let request = rig.request(&gradient());
    let out = rig.engine.noise(&request, AiDevice::Cpu, &cancel, &|_| {});
    assert_eq!(out, Err(AiError::Canceled));
    assert_eq!(rig.stored(), 0);
    assert!(reached.load(Ordering::SeqCst), "the canceller was not called");
}

fn picture(side: i32) -> PixelBuffer {
    PixelBuffer::allocate(side, side, PixelLayout::Bgr32).expect("picture")
}

fn floats(shape: &[u32], data: Vec<f32>) -> Tensor {
    Tensor {
        shape: shape.to_vec(),
        data: TensorData::F32(data),
    }
}

fn output(tensors: Vec<Tensor>) -> Outcome {
    Outcome::Done(Frame {
        kind: Kind::Output,
        text: "out".to_owned(),
        tensors,
    })
}

/// A subject answer of `value` everywhere but in one corner.
fn subject_answer(value: f32, corner: f32) -> Answer {
    Arc::new(move |_: &Frame| {
        let mut data = vec![value; 16];
        data[0] = corner;
        output(vec![floats(&[1, 1, 4, 4], data)])
    })
}

#[test]
fn a_subject_answer_is_taken_as_logits_only_when_it_leaves_0_to_1() {
    let find = |answer| {
        let rig = rig(19_045, answer);
        rig.install_model("subject");
        rig.engine
            .subject(&picture(64), AiDevice::Cpu, &CancelToken::new(), &|_| {})
            .expect("answer")
    };
    // The sigmoid of 0.25 is 0.56: found. As a probability 0.25 is not.
    let mask = find(subject_answer(0.25, -1.0)).expect("found");
    assert!(mask.data.iter().any(|&v| v > 128));
    assert_eq!(find(subject_answer(0.25, 0.0)), None);
}

#[test]
fn a_sky_answer_takes_the_query_of_the_sky() {
    const CLASSES: usize = 251;
    let answer: Answer = Arc::new(|_: &Frame| {
        let mut logits = vec![0.0f32; 2 * CLASSES];
        // The first query is the sky, the second no object.
        logits[187] = 20.0;
        logits[2 * CLASSES - 1] = 20.0;
        output(vec![floats(&[1, 2, 251], logits), floats(&[1, 2, 4, 4], vec![8.0; 32])])
    });
    let rig = rig(19_045, answer);
    rig.install_model("sky");
    let mask = rig
        .engine
        .sky(&picture(64), AiDevice::Cpu, &CancelToken::new(), &|_| {})
        .expect("answer")
        .expect("sky");
    assert!(mask.data.iter().all(|&v| v == 255));
    let seen = rig.seen.lock().unwrap_or_else(PoisonError::into_inner);
    let request = &seen[0].0;
    assert_eq!(request.inputs, ["pixel_values"]);
    assert!(request.lean, "gigabytes otherwise");
    assert_eq!(request.ones.len(), 1);
    assert_eq!(request.ones[0].name, "pixel_mask");
    assert_eq!(request.ones[0].shape, [1, 64, 64]);
}

#[test]
fn a_fill_changes_only_the_grown_holes_one_request_each() {
    // 200 inside the holes and 0 outside them, so that the colour match adds nothing.
    let answer: Answer = Arc::new(|request: &Frame| {
        let TensorData::F32(mask) = &request.tensors[1].data else {
            return Outcome::Failed("not floats".to_owned());
        };
        let data = mask.iter().map(|&v| v * 200.0).collect::<Vec<_>>().repeat(3);
        output(vec![floats(&[1, 3, 512, 512], data)])
    });
    let rig = rig(19_045, answer);
    rig.install_model("fill");
    let side = 128usize;
    let mut painted = vec![0u8; side * side];
    for start in [16, 96] {
        for y in start..start + 8 {
            painted[y * side + start..y * side + start + 8].fill(255);
        }
    }
    let original = picture(128);
    let parts = Mutex::new(Vec::new());
    let filled = rig
        .engine
        .fill(&original, &painted, AiDevice::Cpu, &CancelToken::new(), &|stage| {
            parts.lock().unwrap_or_else(PoisonError::into_inner).push(stage);
        })
        .expect("filled");
    assert_eq!(
        *parts.lock().unwrap_or_else(PoisonError::into_inner),
        [
            AiStage::Working { done: 0, total: 2 },
            AiStage::Working { done: 1, total: 2 }
        ]
    );
    let (before, after) = (original.bytes().expect("bytes"), filled.bytes().expect("bytes"));
    // 8 painted pixels grown by 8 on each side.
    let grown = |v: usize| (8..32).contains(&v) || (88..112).contains(&v);
    for (at, (old, new)) in before.chunks_exact(4).zip(after.chunks_exact(4)).enumerate() {
        let (x, y) = (at % side, at / side);
        if !(grown(x) && grown(y)) {
            assert_eq!(old, new, "{x},{y}");
        }
    }
    for centre in [20, 100] {
        let at = (centre * side + centre) * 4;
        assert_eq!(after[at..at + 3], [200, 200, 200]);
    }
    let seen = rig.seen.lock().unwrap_or_else(PoisonError::into_inner);
    assert_eq!(seen.len(), 2);
    assert!(seen.iter().all(|(request, _)| request.optimized && !request.lean));
    assert_eq!(seen[0].0.inputs, ["image", "mask"]);
    assert_eq!(rig.started.load(Ordering::SeqCst), 1);
}

#[test]
fn the_first_listed_adapter_is_the_one_noted() {
    let json = r#"{"adapters":[{"name":"big","driver_version":"31.0"},{"name":"small","driver_version":"1"}]}"#;
    let found = first_adapter(json).expect("adapter");
    assert_eq!((found.name.as_str(), found.driver.as_str()), ("big", "31.0"));
    assert_eq!(first_adapter(r#"{"adapters":[]}"#), None);
    assert_eq!(first_adapter("not json"), None);
}
