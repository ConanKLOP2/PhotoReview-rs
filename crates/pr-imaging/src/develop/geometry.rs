//! Straighten and quarter turns (Rust-only). One inverse map from each pixel of the result to the source, over the kept part
//! only, into one new buffer. Without an angle the pixels are copied as they are; with one they are sampled with a
//! Catmull-Rom cubic. Every position is computed from the index of the pixel, so the number of threads cannot change a byte.

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::render::worker_count;
use super::{CropRect, Geometry, STRAIGHTEN_LIMIT};

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// Side of the square block of pixels written at once: after a quarter turn a row of the result is a column of the source.
const TILE: usize = 32;

/// The size of the largest upright rectangle of the photo's own ratio inside a `width` x `height` photo turned by
/// `hundredths` of a degree, at least 1x1. An unknown size (`<= 0`) is returned as it is.
pub fn straightened_size(width: i32, height: i32, hundredths: i32) -> (i32, i32) {
    let hundredths = hundredths.clamp(-STRAIGHTEN_LIMIT, STRAIGHTEN_LIMIT).unsigned_abs();
    if hundredths == 0 || width <= 0 || height <= 0 {
        return (width, height);
    }
    let (sin, cos) = (f64::from(hundredths) / 100.0).to_radians().sin_cos();
    let (w, h) = (f64::from(width), f64::from(height));
    let factor = (w / (w * cos + h * sin)).min(h / (w * sin + h * cos));
    // The factor is below 1, so the floor fits an `i32`.
    let side = |length: f64| ((length * factor).floor() as i32).max(1);
    (side(w), side(h))
}

/// The size after `turns` quarter turns.
pub(super) fn turned_size(width: i32, height: i32, turns: i32) -> (i32, i32) {
    if turns.rem_euclid(2) == 1 {
        (height, width)
    } else {
        (width, height)
    }
}

/// A new buffer of the pixels of `rect` (inside the straightened photo), turned.
pub(super) fn reshape(src: &PixelBuffer, rect: CropRect, geometry: Geometry) -> Result<PixelBuffer, PixelBufferError> {
    let geometry = geometry.clamped();
    let (width, height) = turned_size(rect.width, rect.height, geometry.turns);
    let rotation = (geometry.straighten != 0).then(|| {
        let (across, down) = straightened_size(src.width(), src.height(), geometry.straighten);
        let (sin, cos) = (f64::from(geometry.straighten) / 100.0).to_radians().sin_cos();
        Rotation {
            sin,
            cos,
            middle_x: f64::from(across) / 2.0,
            middle_y: f64::from(down) / 2.0,
        }
    });
    let map = Map {
        source: src.bytes()?,
        layout: src.layout(),
        stride: usize::try_from(src.stride()).unwrap_or(0),
        width: src.width(),
        height: src.height(),
        rect,
        turns: geometry.turns,
        rotation,
    };
    let mut dst = PixelBuffer::allocate(width, height, src.layout())?;
    let stride = usize::try_from(dst.stride()).unwrap_or(0);
    let rows = usize::try_from(height).unwrap_or(1);
    let pixels = i64::from(width) * i64::from(height);
    let target = dst.bytes_mut()?;
    let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let threads = worker_count(pixels, stride, available);
    if threads <= 1 {
        map.fill(0, target, stride);
    } else {
        let band_rows = rows.div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            for (index, band) in target.chunks_mut(stride.saturating_mul(band_rows)).enumerate() {
                let map = &map;
                scope.spawn(move || map.fill(index.saturating_mul(band_rows), band, stride));
            }
        });
    }
    Ok(dst)
}

/// The angle and the middle of the straightened photo.
struct Rotation {
    sin: f64,
    cos: f64,
    middle_x: f64,
    middle_y: f64,
}

/// Where each pixel of the result comes from.
struct Map<'a> {
    source: &'a [u8],
    layout: PixelLayout,
    stride: usize,
    width: i32,
    height: i32,
    /// The kept part of the straightened photo, before the turns.
    rect: CropRect,
    turns: i32,
    rotation: Option<Rotation>,
}

impl Map<'_> {
    /// Fills `band`, whole rows of `stride` bytes of the result starting at row `first_row`.
    fn fill(&self, first_row: usize, band: &mut [u8], stride: usize) {
        if stride == 0 {
            return;
        }
        let (width, rows) = (stride / PIXEL, band.len() / stride);
        for top in (0..rows).step_by(TILE) {
            for left in (0..width).step_by(TILE) {
                let right = left.saturating_add(TILE).min(width);
                for y in top..top.saturating_add(TILE).min(rows) {
                    let row = y * stride;
                    let Some(run) = band.get_mut(row + left * PIXEL..row + right * PIXEL) else {
                        return;
                    };
                    for (x, to) in (left..right).zip(run.chunks_exact_mut(PIXEL)) {
                        to.copy_from_slice(&self.pixel(x, first_row + y));
                    }
                }
            }
        }
    }

    /// The pixel `(x, y)` of the result, inside it.
    fn pixel(&self, x: usize, y: usize) -> [u8; PIXEL] {
        // A position inside the result fits an `i32`, as its sides do.
        let (x, y) = (i32::try_from(x).unwrap_or(0), i32::try_from(y).unwrap_or(0));
        let rect = self.rect;
        // The same pixel before the turns.
        let (u, v) = match self.turns {
            1 => (y, rect.height - 1 - x),
            2 => (rect.width - 1 - x, rect.height - 1 - y),
            3 => (rect.width - 1 - y, x),
            _ => (x, y),
        };
        let (x, y) = (rect.x + u, rect.y + v);
        match &self.rotation {
            None => self.copied(x, y),
            Some(rotation) => {
                let across = f64::from(x) + 0.5 - rotation.middle_x;
                let down = f64::from(y) + 0.5 - rotation.middle_y;
                // Turned back by the angle, about the middle of the source.
                self.sampled(
                    across * rotation.cos + down * rotation.sin + f64::from(self.width) / 2.0 - 0.5,
                    down * rotation.cos - across * rotation.sin + f64::from(self.height) / 2.0 - 0.5,
                )
            }
        }
    }

    fn copied(&self, x: i32, y: i32) -> [u8; PIXEL] {
        let at = usize::try_from(y).unwrap_or(0) * self.stride + usize::try_from(x).unwrap_or(0) * PIXEL;
        let mut pixel = [0u8; PIXEL];
        if let Some(from) = self.source.get(at..at + PIXEL) {
            pixel.copy_from_slice(from);
        }
        pixel
    }

    /// The source at `(x, y)`, where whole numbers are the middles of its pixels. Taps outside it repeat its edge.
    fn sampled(&self, x: f64, y: f64) -> [u8; PIXEL] {
        let (columns, across_weights) = taps(x, self.width);
        let (rows, down_weights) = taps(y, self.height);
        let mut sum = [0.0f32; PIXEL];
        for (row, down) in rows.into_iter().zip(down_weights) {
            let start = row * self.stride;
            let mut line = [0.0f32; PIXEL];
            for (column, weight) in columns.into_iter().zip(across_weights) {
                let at = start + column * PIXEL;
                if let Some(from) = self.source.get(at..at + PIXEL) {
                    for (total, &value) in line.iter_mut().zip(from) {
                        *total += weight * f32::from(value);
                    }
                }
            }
            for (total, value) in sum.iter_mut().zip(line) {
                *total += down * value;
            }
        }
        // The cubic overshoots at an edge; the value is clamped before the conversion.
        let mut pixel = sum.map(|value| value.round().clamp(0.0, 255.0) as u8);
        if self.layout == PixelLayout::Pbgra32 {
            let alpha = pixel[3];
            for colour in &mut pixel[..3] {
                *colour = (*colour).min(alpha);
            }
        }
        pixel
    }
}

/// The four source indices around `at` on a side of `length` (at least 1) pixels, and their Catmull-Rom weights.
fn taps(at: f64, length: i32) -> ([usize; 4], [f32; 4]) {
    let base = at.floor();
    let t = (at - base) as f32;
    // `at` is within a few pixels of the source, so the conversion does not truncate.
    let base = base as i64;
    let last = i64::from(length.max(1)) - 1;
    let indices = [-1, 0, 1, 2].map(|step| usize::try_from((base + step).clamp(0, last)).unwrap_or(0));
    let (t2, t3) = (t * t, t * t * t);
    let weights = [
        0.5 * (-t3 + 2.0 * t2 - t),
        0.5 * (3.0 * t3 - 5.0 * t2 + 2.0),
        0.5 * (-3.0 * t3 + 4.0 * t2 + t),
        0.5 * (t3 - t2),
    ];
    (indices, weights)
}
