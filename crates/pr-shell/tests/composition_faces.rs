//! Rust-only: the face engine with a fake worker and made-up answers. No model, runtime or process.
#![cfg(windows)]

use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use pr_ai::protocol::{Frame, Kind, RunRequest, Tensor, TensorData};
use pr_app::coordinators::ai::{AiError, AiUnavailable};
use pr_app::coordinators::faces::FaceEngine;
use pr_core::ai::models::{FOLDER_NAME, ModelFile, ModelStore};
use pr_core::sync::CancelToken;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_platform_win::ai_process::{Outcome, WORKER_EXE};
use pr_shell::composition::ai::{AiSystem, AiWorker, RUNTIME_FILES, WorkerAiEngine};
use pr_test_support::TempRoot;

type Answer = Arc<dyn Fn(&Frame) -> Outcome + Send + Sync>;
/// The request of each run with the shape and the first value of each plane of its tensor.
type Seen = Arc<Mutex<Vec<(RunRequest, Vec<u32>, [f32; 3])>>>;

struct Worker {
    answer: Answer,
    seen: Seen,
}

impl AiWorker for Worker {
    fn run(&mut self, request: &Frame, _: Duration) -> Outcome {
        let asked = serde_json::from_str(&request.text).expect("a run request");
        let tensor = &request.tensors[0];
        let TensorData::F32(data) = &tensor.data else {
            panic!("floats");
        };
        let plane = data.len() / 3;
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).push((
            asked,
            tensor.shape.clone(),
            [data[0], data[plane], data[2 * plane]],
        ));
        (self.answer)(request)
    }

    fn is_alive(&self) -> bool {
        true
    }

    fn canceller(&self) -> Box<dyn Fn() + Send> {
        Box::new(|| {})
    }
}

fn engine(root: &TempRoot, seen: Seen, answer: Answer) -> WorkerAiEngine {
    let models = [("yunet", "face-detect"), ("sface", "face-embed")].map(|(id, feature)| ModelFile {
        id: id.to_owned(),
        feature: feature.to_owned(),
        version: "1".to_owned(),
        file: format!("{id}.onnx"),
        bytes: 5,
        sha256: "0".repeat(64),
        url: None,
        licence: "l".to_owned(),
        attribution: "a".to_owned(),
    });
    let store = ModelStore::new(root.path(), models.to_vec()).expect("list");
    let system = AiSystem {
        build: 19_045,
        memory: Box::new(|| None),
        disk: Box::new(|_| None),
        adapter: Box::new(|_: &CancelToken| None),
        start: Box::new(move || {
            Ok(Box::new(Worker {
                answer: answer.clone(),
                seen: seen.clone(),
            }) as Box<dyn AiWorker>)
        }),
        threads: 2,
    };
    WorkerAiEngine::new(root.path().to_path_buf(), store, system)
}

fn install(root: &TempRoot) {
    for name in RUNTIME_FILES.iter().chain([&WORKER_EXE]) {
        std::fs::write(root.path().join(name), b"x").expect("write");
    }
    let folder = root.path().join(FOLDER_NAME);
    std::fs::create_dir_all(&folder).expect("folder");
    for id in ["yunet", "sface"] {
        std::fs::write(folder.join(format!("{id}.onnx")), b"model").expect("write");
    }
}

/// The detector's twelve outputs; with `face`, one face in the cell at column 10, row 8 of stride 16.
fn detections(face: bool) -> Frame {
    let mut names = Vec::new();
    let mut tensors = Vec::new();
    for (kind, width) in [("cls", 1usize), ("obj", 1), ("bbox", 4), ("kps", 10)] {
        for stride in [8usize, 16, 32] {
            let cells = (640 / stride) * (640 / stride);
            let mut data = vec![0.0f32; cells * width];
            if face && stride == 16 {
                let cell = 8 * 40 + 10;
                let values: &[f32] = match kind {
                    "bbox" => &[0.5, 0.25, 5.0, 6.0],
                    "kps" => &[0.0, 0.0, 1.0, 0.0, 0.5, 0.5, 0.0, 1.0, 1.0, 1.0],
                    _ => &[1.0],
                };
                data[cell * width..(cell + 1) * width].copy_from_slice(values);
                if kind == "bbox" {
                    // 80 by 96 pixels of the canvas.
                    data[cell * 4 + 2] = 5.0f32.ln();
                    data[cell * 4 + 3] = 6.0f32.ln();
                }
            }
            names.push(format!("{kind}_{stride}"));
            tensors.push(Tensor {
                shape: vec![1, cells as u32, width as u32],
                data: TensorData::F32(data),
            });
        }
    }
    Frame {
        kind: Kind::Output,
        text: names.join("\n"),
        tensors,
    }
}

/// A face in the first pass only, and an embedding along the first axis.
fn answers() -> Answer {
    let passes = Mutex::new(0);
    Arc::new(move |request: &Frame| {
        if request.tensors[0].shape == [1, 3, 640, 640] {
            let mut passes = passes.lock().unwrap_or_else(PoisonError::into_inner);
            *passes += 1;
            return Outcome::Done(detections(*passes == 1));
        }
        let mut values = vec![0.0f32; 128];
        values[0] = 2.0;
        Outcome::Done(Frame {
            kind: Kind::Output,
            text: "fc1".to_owned(),
            tensors: vec![Tensor {
                shape: vec![1, 128],
                data: TensorData::F32(values),
            }],
        })
    })
}

/// Blue 10, green 20, red 30.
fn picture() -> PixelBuffer {
    let mut picture = PixelBuffer::allocate(640, 640, PixelLayout::Bgr32).expect("picture");
    for pixel in picture.bytes_mut().expect("bytes").chunks_exact_mut(4) {
        pixel.copy_from_slice(&[10, 20, 30, 255]);
    }
    picture
}

#[test]
fn both_models_are_asked_on_the_processor_and_answers_are_read_by_name() {
    let root = TempRoot::new("face-engine");
    let seen = Seen::default();
    let engine = engine(&root, seen.clone(), answers());
    let cancel = CancelToken::new();
    assert_eq!(engine.recogniser(&cancel), Err(AiUnavailable::FilesMissing));
    install(&root);
    assert_eq!(engine.recogniser(&cancel), Ok("sface".to_owned()));

    let faces = engine.detect(&picture(), &cancel).expect("faces");
    assert_eq!(faces.len(), 1);
    assert_eq!(faces[0].rect, [128, 84, 80, 96]);
    let crops = [faces[0].crop.clone(), faces[0].crop.clone()];
    let embeddings = engine.embed(&crops, &cancel).expect("embeddings");
    assert_eq!(embeddings.len(), 2);
    assert_eq!(embeddings[0][0], 2.0);

    let seen = seen.lock().unwrap_or_else(PoisonError::into_inner);
    let asked: Vec<(&str, &[u32], bool)> = seen
        .iter()
        .map(|(request, shape, _)| (request.inputs[0].as_str(), shape.as_slice(), request.cpu))
        .collect();
    let detector: (&str, &[u32], bool) = ("input", &[1, 3, 640, 640], true);
    let recogniser: (&str, &[u32], bool) = ("data", &[1, 3, 112, 112], true);
    assert_eq!(asked, [detector, detector, recogniser, recogniser]);
    // The detector takes blue, green, red.
    assert_eq!(seen[0].2, [10.0, 20.0, 30.0]);
}

#[test]
fn a_model_that_takes_another_input_says_what_it_was_given() {
    let root = TempRoot::new("face-engine-shape");
    let engine = engine(
        &root,
        Seen::default(),
        Arc::new(|_: &Frame| Outcome::Failed("Got invalid dimensions".to_owned())),
    );
    install(&root);

    let error = engine
        .detect(&picture(), &CancelToken::new())
        .expect_err("the model refused");

    let AiError::Failed(message) = error else {
        panic!("{error:?}");
    };
    assert!(message.contains("\"input\" 1x3x640x640"), "{message}");
    assert!(message.contains("Got invalid dimensions"), "{message}");
}
