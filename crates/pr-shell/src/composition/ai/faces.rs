//! Rust-only, no C# counterpart: the two face models over the AI worker, always on the processor. The maths around
//! them is `pr_ai::faces`.

use pr_ai::faces::{ALIGNED, CANVAS, Pass, Picture, aligned_input, decode, detector_input, merge};
use pr_ai::protocol::{Tensor, TensorData};
use pr_app::coordinators::ai::{AiDevice, AiEngine, AiError, AiFeature, AiUnavailable};
use pr_app::coordinators::faces::{Face, FaceCrop, FaceEngine};
use pr_core::faces::EMBEDDING_LEN;
use pr_core::sync::CancelToken;
use pr_imaging::pixels::PixelBuffer;

use super::{Question, WorkerAiEngine, failed, output};

/// The input names of the listed model files.
const DETECTOR_INPUT: &str = "input";
const RECOGNISER_INPUT: &str = "data";

/// The rows of a BGRA picture as RGB without padding.
fn rgb_of(picture: &PixelBuffer) -> Result<Vec<u8>, AiError> {
    let width = usize::try_from(picture.width()).map_err(failed)?;
    let mut rgb = Vec::new();
    for y in 0..picture.height() {
        let row = picture.get_row(y).map_err(failed)?;
        for pixel in row.chunks_exact(4).take(width) {
            if let &[blue, green, red, _] = pixel {
                rgb.extend_from_slice(&[red, green, blue]);
            }
        }
    }
    Ok(rgb)
}

/// Says what the app gave the model: a file that takes another input then names itself in the error.
fn expecting<T>(result: Result<T, AiError>, input: &str, side: u32) -> Result<T, AiError> {
    result.map_err(|error| match error {
        AiError::Failed(message) => AiError::Failed(format!(
            "the face model did not run on input \"{input}\" 1x3x{side}x{side}: {message}"
        )),
        other => other,
    })
}

impl WorkerAiEngine {
    fn find_faces(&self, picture: &PixelBuffer, cancel: &CancelToken) -> Result<Vec<Face>, AiError> {
        let rgb = rgb_of(picture)?;
        let picture = u32::try_from(picture.width())
            .ok()
            .zip(u32::try_from(picture.height()).ok())
            .and_then(|(width, height)| Picture::new(width, height, &rgb))
            .ok_or_else(|| failed("the picture for the face models has an unusable size"))?;
        let model = self.model(AiFeature::FaceDetect)?;
        let mut candidates = Vec::new();
        for pass in [Pass::Whole, Pass::CloseUp] {
            let (tensor, letterbox) = detector_input(&picture, pass);
            let question = Question {
                model,
                tensors: vec![(DETECTOR_INPUT, tensor)],
                ones: Vec::new(),
                optimized: false,
                lean: false,
                opening: false,
            };
            let reply = self.ask(question, AiDevice::Cpu, cancel)?;
            candidates.extend(decode(&reply, &letterbox).map_err(failed)?);
        }
        // Not negative and far inside `i32`: the picture is at most 8192 wide.
        let whole = |value: f32| value.round() as i32;
        Ok(merge(candidates)
            .into_iter()
            .filter_map(|face| {
                // Points that do not span a face give no crop, and the face is left out.
                let Tensor {
                    data: TensorData::F32(crop),
                    ..
                } = aligned_input(&picture, &face.points)?
                else {
                    return None;
                };
                Some(Face {
                    rect: face.rect.map(whole),
                    points: face.points.map(|point| point.map(whole)),
                    crop: FaceCrop(crop),
                })
            })
            .collect())
    }

    fn recognise(&self, crops: &[FaceCrop], cancel: &CancelToken) -> Result<Vec<[f32; EMBEDDING_LEN]>, AiError> {
        let model = self.model(AiFeature::FaceEmbed)?;
        crops
            .iter()
            .map(|crop| {
                let tensor = Tensor {
                    shape: vec![1, 3, ALIGNED, ALIGNED],
                    data: TensorData::F32(crop.0.clone()),
                };
                let question = Question {
                    model,
                    tensors: vec![(RECOGNISER_INPUT, tensor)],
                    ones: Vec::new(),
                    optimized: false,
                    lean: false,
                    opening: false,
                };
                let reply = self.ask(question, AiDevice::Cpu, cancel)?;
                let (_, values) = output(&reply, |shape| shape == [1, 128])?;
                <[f32; EMBEDDING_LEN]>::try_from(values).map_err(failed)
            })
            .collect()
    }
}

impl FaceEngine for WorkerAiEngine {
    fn recogniser(&self, cancel: &CancelToken) -> Result<String, AiUnavailable> {
        AiEngine::availability(self, AiFeature::FaceDetect, cancel)?;
        AiEngine::availability(self, AiFeature::FaceEmbed, cancel)?;
        self.installed(AiFeature::FaceEmbed)
            .map(|model| model.id.clone())
            .ok_or(AiUnavailable::NotInstalled)
    }

    fn detect(&self, picture: &PixelBuffer, cancel: &CancelToken) -> Result<Vec<Face>, AiError> {
        let found = expecting(self.find_faces(picture, cancel), DETECTOR_INPUT, CANVAS);
        self.ending_on_error(found)
    }

    fn embed(&self, crops: &[FaceCrop], cancel: &CancelToken) -> Result<Vec<[f32; EMBEDDING_LEN]>, AiError> {
        let found = expecting(self.recognise(crops, cancel), RECOGNISER_INPUT, ALIGNED);
        self.ending_on_error(found)
    }
}
