//! Rust-only (no C# counterpart): the maths around the two face models. The detector (YuNet) runs twice over the
//! upright picture, whose long side the caller scaled to [`PICTURE_SIDE`]; each face found is turned upright and
//! cropped for the recogniser (SFace). Pure: no file, no model.

use pr_core::faces::store::FoundFace;
use pr_core::faces::{Embedding, overlap};

use crate::protocol::{Frame, Tensor, TensorData};

/// Long side of the picture the faces are searched in.
pub const PICTURE_SIDE: u32 = 1600;
/// Larger pictures are refused: the caller did not scale.
const MAX_SIDE: u32 = 8192;
/// Width and height of the detector's input.
pub const CANVAS: u32 = 640;
/// Width and height of the recogniser's input.
pub const ALIGNED: u32 = 112;
pub const SCORE_THRESHOLD: f32 = 0.6;
pub const NMS_OVERLAP: f32 = 0.3;
pub const MAX_FACES: usize = 100;
/// The shorter side of a face box, in pixels of the picture, below which the face is dropped.
pub const MIN_FACE: f32 = 40.0;

const STRIDES: [u32; 3] = [8, 16, 32];

/// Where the five points (eyes, nose, mouth corners) lie in the recogniser's input.
pub const TEMPLATE: [[f32; 2]; 5] = [
    [38.2946, 51.6963],
    [73.5318, 51.5014],
    [56.0252, 71.7366],
    [41.5493, 92.3655],
    [70.7299, 92.2041],
];

/// The detector finds faces of about 10 to 300 pixels of its input, so it sees the picture twice.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pass {
    /// The picture fills the canvas.
    Whole,
    /// The picture is half that size, for faces that fill much of the frame.
    CloseUp,
}

impl Pass {
    fn side(self) -> u32 {
        match self {
            Self::Whole => CANVAS,
            Self::CloseUp => CANVAS / 2,
        }
    }
}

/// An upright picture: rows of RGB bytes without padding.
#[derive(Debug, Clone, Copy)]
pub struct Picture<'a> {
    width: u32,
    height: u32,
    rgb: &'a [u8],
}

impl<'a> Picture<'a> {
    pub fn new(width: u32, height: u32, rgb: &'a [u8]) -> Option<Self> {
        let sides = 1..=MAX_SIDE;
        // Below 2^28 for sides in range.
        let fits = sides.contains(&width) && sides.contains(&height) && rgb.len() == (width * height * 3) as usize;
        fits.then_some(Self { width, height, rgb })
    }

    /// Black outside the picture.
    fn channel(&self, x: i64, y: i64, channel: usize) -> f32 {
        if x < 0 || y < 0 || x >= i64::from(self.width) || y >= i64::from(self.height) {
            return 0.0;
        }
        // Not negative and inside the picture.
        let at = (y as usize * self.width as usize + x as usize) * 3 + channel;
        self.rgb.get(at).map_or(0.0, |&value| f32::from(value))
    }
}

/// Picture pixels per canvas pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Letterbox {
    scale_x: f32,
    scale_y: f32,
}

/// The detector's input of one pass, `1x3x640x640` BGR 0..255: the picture at the top left, zero to its right and
/// below. Each pixel is the mean of the picture pixels it covers.
pub fn detector_input(picture: &Picture<'_>, pass: Pass) -> (Tensor, Letterbox) {
    let side = pass.side();
    let long = picture.width.max(picture.height);
    let scaled = |length: u32| ((length as f32 * side as f32 / long as f32).round() as u32).clamp(1, side);
    let (width, height) = (scaled(picture.width), scaled(picture.height));
    let canvas = CANVAS as usize;
    let mut data = vec![0.0f32; 3 * canvas * canvas];
    // The picture pixels `[from, to)` under pixel `at` of `length`, at least one.
    let span = |at: u32, length: u32, full: u32| {
        let edge = |at: u32| (u64::from(at) * u64::from(full) / u64::from(length)) as i64;
        let from = edge(at);
        (from, edge(at + 1).max(from + 1))
    };
    for y in 0..height {
        let (top, bottom) = span(y, height, picture.height);
        for x in 0..width {
            let (left, right) = span(x, width, picture.width);
            let mut sum = [0.0f32; 3];
            for row in top..bottom {
                for column in left..right {
                    for (channel, total) in sum.iter_mut().enumerate() {
                        *total += picture.channel(column, row, channel);
                    }
                }
            }
            let count = ((bottom - top) * (right - left)) as f32;
            let at = y as usize * canvas + x as usize;
            for (plane, total) in sum.iter().rev().enumerate() {
                if let Some(value) = data.get_mut(plane * canvas * canvas + at) {
                    *value = total / count;
                }
            }
        }
    }
    let tensor = Tensor {
        shape: vec![1, 3, CANVAS, CANVAS],
        data: TensorData::F32(data),
    };
    let letterbox = Letterbox {
        scale_x: picture.width as f32 / width as f32,
        scale_y: picture.height as f32 / height as f32,
    };
    (tensor, letterbox)
}

/// One face, in pixels of the picture.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Detection {
    pub score: f32,
    /// x, y, width, height.
    pub rect: [f32; 4],
    pub points: [[f32; 2]; 5],
}

impl Detection {
    /// The face as it is stored.
    pub fn found(&self, embedding: Embedding) -> FoundFace {
        let whole = |value: f32| value.round() as i32;
        FoundFace {
            rect: self.rect.map(whole),
            points: self.points.map(|point| point.map(whole)),
            embedding,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FaceError {
    /// The detector's answer lacks an output, or one has another type or size.
    BadOutput,
}

impl std::fmt::Display for FaceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the face detector gave an unusable answer")
    }
}

impl std::error::Error for FaceError {}

/// The output `kind_stride` of the worker's answer, whose text names the tensors one a line.
fn values<'a>(answer: &'a Frame, kind: &str, stride: u32, expected: usize) -> Result<&'a [f32], FaceError> {
    let name = format!("{kind}_{stride}");
    let tensor = answer
        .text
        .split('\n')
        .position(|line| line == name)
        .and_then(|at| answer.tensors.get(at));
    match tensor.map(|tensor| &tensor.data) {
        Some(TensorData::F32(values)) if values.len() == expected => Ok(values),
        _ => Err(FaceError::BadOutput),
    }
}

/// The faces of one pass at [`SCORE_THRESHOLD`] or above and not smaller than [`MIN_FACE`]; those with a value that
/// is not finite are left out. The same face may be there several times: see [`merge`].
pub fn decode(answer: &Frame, letterbox: &Letterbox) -> Result<Vec<Detection>, FaceError> {
    let mut found = Vec::new();
    for stride in STRIDES {
        let columns = (CANVAS / stride) as usize;
        let cells = columns * columns;
        let class = values(answer, "cls", stride, cells)?;
        let object = values(answer, "obj", stride, cells)?;
        let boxes = values(answer, "bbox", stride, cells * 4)?;
        let points = values(answer, "kps", stride, cells * 10)?;
        let step = stride as f32;
        let cells = class
            .iter()
            .zip(object)
            .zip(boxes.chunks_exact(4))
            .zip(points.chunks_exact(10));
        for (index, (((&class, &object), shape), points)) in cells.enumerate() {
            let score = (class.clamp(0.0, 1.0) * object.clamp(0.0, 1.0)).sqrt();
            if !score.is_finite() || score < SCORE_THRESHOLD {
                continue;
            }
            let (column, row) = ((index % columns) as f32, (index / columns) as f32);
            let &[dx, dy, dw, dh] = shape else {
                continue;
            };
            let width = dw.exp() * step * letterbox.scale_x;
            let height = dh.exp() * step * letterbox.scale_y;
            let centre_x = (column + dx) * step * letterbox.scale_x;
            let centre_y = (row + dy) * step * letterbox.scale_y;
            let rect = [centre_x - width / 2.0, centre_y - height / 2.0, width, height];
            let mut marks = [[0.0f32; 2]; 5];
            for (mark, pair) in marks.iter_mut().zip(points.chunks_exact(2)) {
                if let &[x, y] = pair {
                    *mark = [
                        (x + column) * step * letterbox.scale_x,
                        (y + row) * step * letterbox.scale_y,
                    ];
                }
            }
            let finite = rect.iter().chain(marks.iter().flatten()).all(|value| value.is_finite());
            if finite && width.min(height) >= MIN_FACE {
                found.push(Detection {
                    score,
                    rect,
                    points: marks,
                });
            }
        }
    }
    Ok(found)
}

/// Non-maximum suppression over the candidates of both passes: the best of those that overlap stays. At most
/// [`MAX_FACES`], best first.
pub fn merge(mut candidates: Vec<Detection>) -> Vec<Detection> {
    // Stable: of equal scores the earlier candidate wins.
    candidates.sort_by(|a, b| b.score.total_cmp(&a.score));
    let mut kept: Vec<Detection> = Vec::new();
    for candidate in candidates {
        if kept.len() == MAX_FACES {
            break;
        }
        if kept
            .iter()
            .all(|face| overlap(face.rect, candidate.rect) <= NMS_OVERLAP)
        {
            kept.push(candidate);
        }
    }
    kept
}

/// A turn, one scale and a shift: `[a -b; b a] * p + [tx, ty]`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Similarity {
    a: f32,
    b: f32,
    tx: f32,
    ty: f32,
}

impl Similarity {
    /// The one that brings `points` closest (least squares) to [`TEMPLATE`]; `None` when they do not span a face,
    /// all in one place or not finite.
    pub fn to_template(points: &[[f32; 2]; 5]) -> Option<Self> {
        let mean = |set: &[[f32; 2]; 5]| {
            let [x, y] = set.iter().fold([0.0f64; 2], |[x, y], point| {
                [x + f64::from(point[0]), y + f64::from(point[1])]
            });
            [x / 5.0, y / 5.0]
        };
        let (from, to) = (mean(points), mean(&TEMPLATE));
        let (mut spread, mut along, mut across) = (0.0f64, 0.0f64, 0.0f64);
        for (point, target) in points.iter().zip(&TEMPLATE) {
            let (px, py) = (f64::from(point[0]) - from[0], f64::from(point[1]) - from[1]);
            let (qx, qy) = (f64::from(target[0]) - to[0], f64::from(target[1]) - to[1]);
            spread += px * px + py * py;
            along += px * qx + py * qy;
            across += px * qy - py * qx;
        }
        if !spread.is_finite() || spread < 1e-6 {
            return None;
        }
        let (a, b) = (along / spread, across / spread);
        if !(a * a + b * b).is_finite() || a * a + b * b < 1e-12 {
            return None;
        }
        Some(Self {
            a: a as f32,
            b: b as f32,
            tx: (to[0] - a * from[0] + b * from[1]) as f32,
            ty: (to[1] - b * from[0] - a * from[1]) as f32,
        })
    }

    pub fn apply(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        [self.a * x - self.b * y + self.tx, self.b * x + self.a * y + self.ty]
    }

    /// The point that [`apply`](Self::apply) takes to this one.
    fn invert(&self, [x, y]: [f32; 2]) -> [f32; 2] {
        let size = self.a * self.a + self.b * self.b;
        let (x, y) = (x - self.tx, y - self.ty);
        [(self.a * x + self.b * y) / size, (self.a * y - self.b * x) / size]
    }
}

/// The recogniser's input, `1x3x112x112` RGB 0..255: the face turned and scaled so that its points lie on
/// [`TEMPLATE`], sampled bilinearly.
pub fn aligned_input(picture: &Picture<'_>, points: &[[f32; 2]; 5]) -> Option<Tensor> {
    let similarity = Similarity::to_template(points)?;
    let side = ALIGNED as usize;
    let mut data = vec![0.0f32; 3 * side * side];
    for v in 0..side {
        for u in 0..side {
            let [x, y] = similarity.invert([u as f32, v as f32]);
            let (left, top) = (x.floor(), y.floor());
            let (right_share, bottom_share) = (x - left, y - top);
            let (left, top) = (left as i64, top as i64);
            for channel in 0..3 {
                let row = |y: i64| {
                    picture.channel(left, y, channel) * (1.0 - right_share)
                        + picture.channel(left.saturating_add(1), y, channel) * right_share
                };
                let value = row(top) * (1.0 - bottom_share) + row(top.saturating_add(1)) * bottom_share;
                if let Some(slot) = data.get_mut(channel * side * side + v * side + u) {
                    *slot = value;
                }
            }
        }
    }
    Some(Tensor {
        shape: vec![1, 3, ALIGNED, ALIGNED],
        data: TensorData::F32(data),
    })
}

/// The recogniser's output as an embedding: 128 finite values, not all zero. Its length is not kept, as cosine
/// similarity does not depend on it.
pub fn embedding(output: &Tensor) -> Option<Embedding> {
    match &output.data {
        TensorData::F32(values) => Embedding::from_values(values),
        TensorData::U8(_) => None,
    }
}
