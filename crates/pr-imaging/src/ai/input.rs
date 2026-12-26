//! An upright picture as the planar RGB tensor a model reads, and the way back from the tensor to the picture.

use pr_core::sync::CancelToken;

use super::{Rect, StepError, pixels};
use crate::pixels::PixelBuffer;

/// Largest width or height of a tensor.
pub const MAX_TENSOR_SIDE: u32 = 4096;

/// How a picture is placed in the tensor of a model.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fit {
    /// The whole tensor, whatever the shape of the picture.
    Stretch { width: u32, height: u32 },
    /// Keeps the shape, centred; the rest of the tensor is zero.
    Letterbox { width: u32, height: u32 },
    /// The tensor follows the picture: the short side becomes `short` unless the long side would pass `long`, then each
    /// side goes to the nearest multiple of `multiple` that does not pass `long`.
    Aspect { short: u32, long: u32, multiple: u32 },
}

/// Input value = (pixel * `scale` - `mean`) / `std`, per channel in the order R, G, B.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Normalisation {
    pub scale: f32,
    pub mean: [f32; 3],
    pub std: [f32; 3],
}

/// Where the picture lies in the tensor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Mapping {
    pub source_width: u32,
    pub source_height: u32,
    pub width: u32,
    pub height: u32,
    /// The part of the tensor that holds the picture.
    pub content: Rect,
}

impl Mapping {
    /// From a point of the picture to a point of the tensor, both in continuous pixel coordinates.
    pub fn to_tensor(&self, x: f64, y: f64) -> (f64, f64) {
        let c = self.content;
        (
            c.x as f64 + x * c.width as f64 / f64::from(self.source_width),
            c.y as f64 + y * c.height as f64 / f64::from(self.source_height),
        )
    }

    /// The inverse of [`Mapping::to_tensor`].
    pub fn to_source(&self, x: f64, y: f64) -> (f64, f64) {
        let c = self.content;
        (
            (x - c.x as f64) * f64::from(self.source_width) / c.width as f64,
            (y - c.y as f64) * f64::from(self.source_height) / c.height as f64,
        )
    }

    /// Left, top, width and height of the content as shares of the tensor: it also holds for a map that the model
    /// answers at another resolution.
    pub fn region(&self) -> [f64; 4] {
        let c = self.content;
        let (width, height) = (f64::from(self.width), f64::from(self.height));
        [
            c.x as f64 / width,
            c.y as f64 / height,
            c.width as f64 / width,
            c.height as f64 / height,
        ]
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct TensorInput {
    /// 3 x height x width.
    pub data: Vec<f32>,
    pub mapping: Mapping,
}

/// The tensor size and the content rectangle for a picture of `source` pixels.
pub fn layout(source: (u32, u32), fit: Fit) -> Result<Mapping, StepError> {
    let (sw, sh) = source;
    if sw == 0 || sh == 0 {
        return Err(StepError::Shape);
    }
    let side_ok = |s: u32| s > 0 && s <= MAX_TENSOR_SIDE;
    let (width, height, content) = match fit {
        Fit::Stretch { width, height } | Fit::Letterbox { width, height } if !side_ok(width) || !side_ok(height) => {
            return Err(StepError::Shape);
        }
        Fit::Stretch { width, height } => (width, height, (width, height)),
        Fit::Letterbox { width, height } => {
            let scale = (f64::from(width) / f64::from(sw)).min(f64::from(height) / f64::from(sh));
            let side = |s: u32, max: u32| ((f64::from(s) * scale).round() as u32).clamp(1, max);
            (width, height, (side(sw, width), side(sh, height)))
        }
        Fit::Aspect { short, long, multiple } => {
            if !side_ok(short) || !side_ok(long) || multiple == 0 || multiple > long {
                return Err(StepError::Shape);
            }
            let scale = (f64::from(short) / f64::from(sw.min(sh))).min(f64::from(long) / f64::from(sw.max(sh)));
            let side = |s: u32| {
                let steps = (f64::from(s) * scale / f64::from(multiple)).round() as u32;
                steps.clamp(1, long / multiple) * multiple
            };
            (side(sw), side(sh), (side(sw), side(sh)))
        }
    };
    Ok(Mapping {
        source_width: sw,
        source_height: sh,
        width,
        height,
        content: Rect {
            x: ((width - content.0) / 2) as usize,
            y: ((height - content.1) / 2) as usize,
            width: content.0 as usize,
            height: content.1 as usize,
        },
    })
}

pub fn prepare(
    picture: &PixelBuffer,
    fit: Fit,
    normalisation: &Normalisation,
    cancel: &CancelToken,
) -> Result<TensorInput, StepError> {
    let (sw, sh, _) = pixels(picture)?;
    let source = (
        u32::try_from(sw).map_err(|_| StepError::Shape)?,
        u32::try_from(sh).map_err(|_| StepError::Shape)?,
    );
    let mapping = layout(source, fit)?;
    let content = mapping.content;
    let whole = Rect {
        x: 0,
        y: 0,
        width: sw,
        height: sh,
    };
    let reduced = area_rgb(picture, whole, (content.width, content.height), cancel)?;
    let (width, height) = (mapping.width as usize, mapping.height as usize);
    let mut data = vec![0.0f32; 3 * width * height];
    let channels = normalisation.mean.iter().zip(&normalisation.std);
    for ((plane, values), (&mean, &std)) in data
        .chunks_exact_mut(width * height)
        .zip(reduced.chunks_exact(content.width * content.height))
        .zip(channels)
    {
        cancel.check()?;
        let rows = plane.chunks_exact_mut(width).skip(content.y);
        for (row, values) in rows.zip(values.chunks_exact(content.width)) {
            for (out, &value) in row.iter_mut().skip(content.x).zip(values) {
                *out = (value * normalisation.scale - mean) / std;
            }
        }
    }
    Ok(TensorInput { data, mapping })
}

/// For each of `to` cells over `from` pixels: the first pixel it covers and the share of each covered pixel.
fn spans(from: usize, to: usize) -> Vec<(usize, Vec<f32>)> {
    let step = from as f64 / to as f64;
    (0..to)
        .map(|i| {
            let low = i as f64 * step;
            let high = (i + 1) as f64 * step;
            let first = (low as usize).min(from - 1);
            let end = (high.ceil() as usize).clamp(first + 1, from);
            let mut shares: Vec<f32> = (first..end)
                .map(|k| (high.min((k + 1) as f64) - low.max(k as f64)).max(0.0) as f32)
                .collect();
            let sum: f32 = shares.iter().sum();
            for share in &mut shares {
                *share /= sum;
            }
            (first, shares)
        })
        .collect()
}

/// The area average of `rect` at `size`, as planar R, G, B in 0..255. One source row is reduced at a time.
pub(super) fn area_rgb(
    picture: &PixelBuffer,
    rect: Rect,
    size: (usize, usize),
    cancel: &CancelToken,
) -> Result<Vec<f32>, StepError> {
    let (width, height, bytes) = pixels(picture)?;
    let inside = |start: usize, len: usize, end: usize| len > 0 && start.checked_add(len).is_some_and(|e| e <= end);
    if size.0 == 0 || size.1 == 0 || !inside(rect.x, rect.width, width) || !inside(rect.y, rect.height, height) {
        return Err(StepError::Shape);
    }
    let columns = spans(rect.width, size.0);
    let plane = size.0.checked_mul(size.1).ok_or(StepError::Shape)?;
    let mut out = vec![0.0f32; plane.checked_mul(3).ok_or(StepError::Shape)?];
    let mut sums = vec![[0.0f32; 3]; size.0];
    for (y, (first, shares)) in spans(rect.height, size.1).into_iter().enumerate() {
        sums.fill([0.0; 3]);
        for (row, &down) in shares.iter().enumerate() {
            cancel.check()?;
            let start = ((rect.y + first + row) * width + rect.x) * 4;
            let line = &bytes[start..start + rect.width * 4];
            for (sum, (left, across)) in sums.iter_mut().zip(&columns) {
                let covered = line[left * 4..].chunks_exact(4);
                for (pixel, &share) in covered.zip(across) {
                    let weight = down * share;
                    sum[0] += weight * f32::from(pixel[2]);
                    sum[1] += weight * f32::from(pixel[1]);
                    sum[2] += weight * f32::from(pixel[0]);
                }
            }
        }
        for (x, &[r, g, b]) in sums.iter().enumerate() {
            let at = y * size.0 + x;
            out[at] = r;
            out[plane + at] = g;
            out[2 * plane + at] = b;
        }
    }
    Ok(out)
}
