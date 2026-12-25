//! Straighten and quarter turns (Rust-only). One inverse map from each pixel of the result to the source, over the kept part
//! only, into one new buffer. Without an angle the pixels are copied as they are; with one they are sampled with a
//! Catmull-Rom cubic. Positions are fixed-point numbers that depend only on the pixel of the straightened photo, so neither
//! the number of threads, nor the crop, nor the turns can change a byte. The weights of the cubic come from a table over
//! 1024 fractions of a pixel, which moves a channel by at most one level from the cubic at the exact position.

use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::render::for_each_band;
use super::{CropRect, Geometry, STRAIGHTEN_LIMIT};

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// Side of the square block of pixels written at once: after a quarter turn a row of the result is a column of the source.
const TILE: usize = 32;

/// Bits of a source position below one pixel.
const FRACTION: u32 = 32;

/// Bits of the fraction that pick the weights of the cubic.
const PHASE_BITS: u32 = 10;

/// Fractions of a pixel that have weights of their own.
const PHASES: usize = 1 << PHASE_BITS;

/// Bytes of the four taps of one source row.
const TAPS: usize = 4 * PIXEL;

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

/// A new buffer of the pixels of `rect` (inside the straightened photo), turned. `finish` gets every run of pixels of the
/// result once, with the column and row of its first pixel, after it is filled, on the thread that filled it. After
/// `cancel` the buffer is incomplete.
pub(super) fn reshape(
    src: &PixelBuffer,
    rect: CropRect,
    geometry: Geometry,
    finish: &(impl Fn(usize, usize, &mut [u8]) + Sync),
    cancel: &CancelToken,
) -> Result<PixelBuffer, PixelBufferError> {
    let geometry = geometry.clamped();
    let (width, height) = turned_size(rect.width, rect.height, geometry.turns);
    let (rect_width, rect_height) = (i64::from(rect.width), i64::from(rect.height));
    let (left, top) = (i64::from(rect.x), i64::from(rect.y));
    // The pixel of the straightened photo under the pixel `(x, y)` of the result: `origin + x * right + y * down`.
    let (origin, right, down) = match geometry.turns {
        1 => ((left, top + rect_height - 1), (0, -1), (1, 0)),
        2 => ((left + rect_width - 1, top + rect_height - 1), (-1, 0), (0, -1)),
        3 => ((left + rect_width - 1, top), (0, 1), (-1, 0)),
        _ => ((left, top), (1, 0), (0, 1)),
    };
    let source = src.bytes()?;
    let stride = usize::try_from(src.stride()).unwrap_or(0);
    let from = if geometry.straighten == 0 {
        let bytes = |(x, y): (i64, i64)| x * i64::from(BYTES_PER_PIXEL) + y * i64::from(src.stride());
        Origin::Copy(Steps {
            origin: (bytes(origin), 0),
            right: (bytes(right), 0),
            down: (bytes(down), 0),
        })
    } else {
        let (across, deep) = straightened_size(src.width(), src.height(), geometry.straighten);
        let (sin, cos) = (f64::from(geometry.straighten) / 100.0).to_radians().sin_cos();
        // Turned back by the angle, about the middle of the source; the straightened pixel (0, 0) first.
        let first_across = 0.5 - f64::from(across) / 2.0;
        let first_down = 0.5 - f64::from(deep) / 2.0;
        let x = first_across * cos + first_down * sin + f64::from(src.width()) / 2.0 - 0.5;
        let y = first_down * cos - first_across * sin + f64::from(src.height()) / 2.0 - 0.5;
        // A position is within a few pixels of the source, so it fits an `i64` with its fraction.
        let fixed = |value: f64| (value * (1_u64 << FRACTION) as f64).round() as i64;
        let (sin, cos) = (fixed(sin), fixed(cos));
        // Half a phase more, so that cutting the fraction off rounds it to the nearest phase.
        let half = 1_i64 << (FRACTION - PHASE_BITS - 1);
        let turned = |(x, y): (i64, i64)| (x * cos + y * sin, y * cos - x * sin);
        let (from_x, from_y) = turned(origin);
        Origin::Sample(
            Steps {
                origin: (fixed(x) + half + from_x, fixed(y) + half + from_y),
                right: turned(right),
                down: turned(down),
            },
            weights(),
        )
    };
    let map = Map {
        source,
        layout: src.layout(),
        stride,
        width: src.width(),
        height: src.height(),
        from,
    };
    let mut dst = PixelBuffer::allocate(width, height, src.layout())?;
    let stride = usize::try_from(dst.stride()).unwrap_or(0);
    let pixels = i64::from(width) * i64::from(height);
    let target = dst.bytes_mut()?;
    for_each_band(target, stride, pixels, cancel, |first_row, band| {
        map.fill(first_row, band, stride, finish, cancel);
    });
    Ok(dst)
}

/// A position that moves by a fixed step with each pixel of the result.
struct Steps {
    origin: (i64, i64),
    right: (i64, i64),
    down: (i64, i64),
}

impl Steps {
    fn at(&self, x: usize, y: usize) -> (i64, i64) {
        // A position inside the result fits an `i64`, as its sides fit an `i32`.
        let (x, y) = (x as i64, y as i64);
        (
            self.origin.0 + x * self.right.0 + y * self.down.0,
            self.origin.1 + x * self.right.1 + y * self.down.1,
        )
    }
}

/// Where the pixels of the result come from.
enum Origin {
    /// The byte of the source (first of the two numbers; the second is unused).
    Copy(Steps),
    /// The position in the source, across and down, with [`FRACTION`] bits below a pixel, and the weights by phase.
    Sample(Steps, Box<[[f32; 4]; PHASES]>),
}

/// The source and the way to it.
struct Map<'a> {
    source: &'a [u8],
    layout: PixelLayout,
    stride: usize,
    width: i32,
    height: i32,
    from: Origin,
}

impl Map<'_> {
    /// Fills `band`, whole rows of `stride` bytes of the result starting at row `first_row`.
    fn fill(
        &self,
        first_row: usize,
        band: &mut [u8],
        stride: usize,
        finish: &impl Fn(usize, usize, &mut [u8]),
        cancel: &CancelToken,
    ) {
        if stride == 0 {
            return;
        }
        let (width, rows) = (stride / PIXEL, band.len() / stride);
        for top in (0..rows).step_by(TILE) {
            if cancel.is_canceled() {
                return;
            }
            for left in (0..width).step_by(TILE) {
                let right = left.saturating_add(TILE).min(width);
                for y in top..top.saturating_add(TILE).min(rows) {
                    let row = y * stride;
                    let Some(run) = band.get_mut(row + left * PIXEL..row + right * PIXEL) else {
                        return;
                    };
                    match &self.from {
                        Origin::Copy(steps) => self.copy(steps, left, first_row + y, run),
                        Origin::Sample(steps, weights) => self.sample(steps, weights, left, first_row + y, run),
                    }
                    finish(left, first_row + y, run);
                }
            }
        }
    }

    /// The pixels `(left.., y)` of the result, copied.
    fn copy(&self, steps: &Steps, left: usize, y: usize, run: &mut [u8]) {
        let mut at = steps.at(left, y).0;
        for to in run.chunks_exact_mut(PIXEL) {
            let start = usize::try_from(at).unwrap_or(usize::MAX);
            if let Some(from) = self.source.get(start..).and_then(|rest| rest.first_chunk::<PIXEL>()) {
                to.copy_from_slice(from);
            }
            at += steps.right.0;
        }
    }

    /// The pixels `(left.., y)` of the result, sampled.
    fn sample(&self, steps: &Steps, weights: &[[f32; 4]; PHASES], left: usize, y: usize, run: &mut [u8]) {
        let (mut x, mut y) = steps.at(left, y);
        // The last first tap, across and down, that leaves all four inside the source.
        let inner_x = u64::try_from(i64::from(self.width) - 4).ok();
        let inner_y = u64::try_from(i64::from(self.height) - 4).ok();
        let premultiplied = self.layout == PixelLayout::Pbgra32;
        for to in run.chunks_exact_mut(PIXEL) {
            let column = (x >> FRACTION) - 1;
            let row = (y >> FRACTION) - 1;
            let phase = |at: i64| (at >> (FRACTION - PHASE_BITS)) as usize % PHASES;
            // A negative first tap is a huge `u64`, so one comparison checks both ends.
            let inside =
                inner_x.is_some_and(|last| column as u64 <= last) && inner_y.is_some_and(|last| row as u64 <= last);
            let taps = if inside {
                self.inner(column as usize, row as usize)
            } else {
                self.edge(column, row)
            };
            let mut pixel = cubic(&taps, &weights[phase(x)], &weights[phase(y)]);
            if premultiplied {
                let alpha = pixel[3];
                for colour in &mut pixel[..3] {
                    *colour = (*colour).min(alpha);
                }
            }
            to.copy_from_slice(&pixel);
            x += steps.right.0;
            y += steps.right.1;
        }
    }

    /// The 4 x 4 pixels from `(column, row)` on, all inside the source.
    #[inline]
    fn inner(&self, column: usize, row: usize) -> [[u8; TAPS]; 4] {
        let mut taps = [[0u8; TAPS]; 4];
        let mut at = row * self.stride + column * PIXEL;
        for line in &mut taps {
            if let Some(from) = self.source.get(at..).and_then(|rest| rest.first_chunk::<TAPS>()) {
                *line = *from;
            }
            at += self.stride;
        }
        taps
    }

    /// The same, where taps outside the source repeat its edge.
    #[cold]
    fn edge(&self, column: i64, row: i64) -> [[u8; TAPS]; 4] {
        let clamped = |at: i64, length: i32| usize::try_from(at.clamp(0, i64::from(length.max(1)) - 1)).unwrap_or(0);
        let mut taps = [[0u8; TAPS]; 4];
        for (line, row) in taps.iter_mut().zip(row..) {
            let start = clamped(row, self.height) * self.stride;
            for (tap, column) in line.chunks_exact_mut(PIXEL).zip(column..) {
                let at = start + clamped(column, self.width) * PIXEL;
                if let Some(from) = self.source.get(at..at + PIXEL) {
                    tap.copy_from_slice(from);
                }
            }
        }
        taps
    }
}

/// The Catmull-Rom weights of the four pixels around a position, by the phase of its fraction.
fn weights() -> Box<[[f32; 4]; PHASES]> {
    let mut table = Box::new([[0.0f32; 4]; PHASES]);
    for (phase, weights) in table.iter_mut().enumerate() {
        let t = phase as f32 / PHASES as f32;
        let (t2, t3) = (t * t, t * t * t);
        *weights = [
            0.5 * (-t3 + 2.0 * t2 - t),
            0.5 * (3.0 * t3 - 5.0 * t2 + 2.0),
            0.5 * (-3.0 * t3 + 4.0 * t2 + t),
            0.5 * (t3 - t2),
        ];
    }
    table
}

/// One pixel from its 4 x 4 taps. The loops have fixed lengths and work on four channels at once, for the vectoriser. Not
/// inlined: inside the loop over a run the compiler takes the channels apart and works on the bytes one by one.
#[inline(never)]
pub(crate) fn cubic(taps: &[[u8; TAPS]; 4], across: &[f32; 4], down: &[f32; 4]) -> [u8; PIXEL] {
    let mut sum = [0.0f32; PIXEL];
    for (line, &down) in taps.iter().zip(down) {
        let mut row = [0.0f32; PIXEL];
        for (tap, &weight) in line.chunks_exact(PIXEL).zip(across) {
            for (total, &value) in row.iter_mut().zip(tap) {
                *total += weight * f32::from(value);
            }
        }
        for (total, value) in sum.iter_mut().zip(row) {
            *total += down * value;
        }
    }
    // The cubic overshoots at an edge; the conversion saturates, so half a level more rounds to the nearest in `0..=255`.
    sum.map(|value| (value + 0.5) as u8)
}
