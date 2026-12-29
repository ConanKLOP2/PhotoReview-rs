//! Straighten, perspective and quarter turns (Rust-only). One inverse map from each pixel of the result to the source,
//! over the kept part only, into one new buffer. Without an angle the pixels are copied as they are; with one they are
//! sampled with a Catmull-Rom cubic. Positions are fixed-point numbers that depend only on the pixel of the straightened
//! photo, so neither the number of threads, nor the crop, nor the turns can change a byte. The weights of the cubic come
//! from a table over 1024 fractions of a pixel, which moves a channel by at most one level from the cubic at the exact
//! position.
//!
//! With a perspective the angle is inside its homography (`perspective`): a pixel of the whole corrected picture goes
//! through it, and its position is rounded on its own.
//!
//! A lens correction is part of the same map, so that the photo is sampled once: the position that these give is
//! bent before it is sampled. With colour edges red and blue are sampled at their own positions.

use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::lens::Warp;
use super::perspective::{self, Projective};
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

/// Half a phase, added to a position so that cutting the fraction off rounds it to the nearest phase.
const HALF_PHASE: i64 = 1 << (FRACTION - PHASE_BITS - 1);

/// Bytes of the four taps of one source row.
const TAPS: usize = 4 * PIXEL;

/// One source pixel in the fixed-point positions.
const ONE_PIXEL: f64 = (1_u64 << FRACTION) as f64;

/// Where the pixels of a run of the result lie in the whole upright source. A whole number is the centre of a source
/// pixel.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SourceRun {
    x: i64,
    y: i64,
    dx: i64,
    dy: i64,
    last_x: i64,
    last_y: i64,
    /// Takes the position, a pixel of the corrected picture, to the photo.
    projective: Option<Projective>,
    warp: Option<Warp>,
}

impl SourceRun {
    /// The position `(x, y)` of the pixel `index` of the run, inside the source: a position outside is moved to its edge.
    pub fn at(&self, index: usize) -> (f64, f64) {
        let index = i64::try_from(index).unwrap_or(i64::MAX);
        let along = |start: i64, step: i64| start.saturating_add(step.saturating_mul(index)) as f64 / ONE_PIXEL;
        let (mut x, mut y) = (along(self.x, self.dx), along(self.y, self.dy));
        if let Some(projective) = &self.projective {
            (x, y) = projective.apply(x, y);
        }
        if let Some(warp) = &self.warp {
            (x, y) = warp.green(x, y);
        }
        let inside = |value: f64, last: i64| value.clamp(0.0, last as f64 / ONE_PIXEL);
        (inside(x, self.last_x), inside(y, self.last_y))
    }

    /// [`SourceRun::at`] of the pixels from `first` on, as many as `x` and `y` hold.
    pub(super) fn fill(&self, first: usize, x: &mut [f64], y: &mut [f64]) {
        if self.dy == 0 && self.projective.is_none() && self.warp.is_none() {
            y.fill(self.at(first).1);
            for (x, index) in x.iter_mut().zip(first..) {
                *x = self.at(index).0;
            }
        } else {
            for ((x, y), index) in x.iter_mut().zip(y).zip(first..) {
                (*x, *y) = self.at(index);
            }
        }
    }
}

/// The inverse map of a shape: where each pixel of the result lies in the source.
#[derive(Debug, Clone, Copy)]
pub(super) struct Positions {
    steps: Steps,
    /// The last pixel of the source, across and down.
    last: (i64, i64),
    /// With a perspective the steps give pixels of the corrected picture, and this takes them to the photo.
    projective: Option<Projective>,
    /// Bends what the steps and the perspective give.
    warp: Option<Warp>,
}

impl Positions {
    /// Of the pixels of `rect` (inside the straightened photo), turned, of a `width` x `height` source.
    pub(super) fn of(width: i32, height: i32, rect: CropRect, geometry: Geometry) -> Self {
        let geometry = geometry.clamped();
        let (origin, right, down) = pixel_steps(rect, geometry.turns);
        let projective = perspective::frame(width, height, geometry).map(|frame| frame.map);
        let steps = if projective.is_some() {
            let whole = |(x, y): (i64, i64)| (x << FRACTION, y << FRACTION);
            Steps {
                origin: whole(origin),
                right: whole(right),
                down: whole(down),
            }
        } else {
            straightened_steps(width, height, geometry.straighten, (origin, right, down))
        };
        let last = |length: i32| i64::from(length.max(1) - 1) << FRACTION;
        Self {
            steps,
            last: (last(width), last(height)),
            projective,
            warp: None,
        }
    }

    /// These positions, then bent by `warp`.
    pub(super) fn warped(self, warp: Option<Warp>) -> Self {
        Self { warp, ..self }
    }

    /// The pixels of one column of the result lie at one `x` of the source, in every row.
    pub(super) fn columns_fixed(&self) -> bool {
        self.steps.down.0 == 0 && self.steps.right.1 == 0 && self.projective.is_none() && self.warp.is_none()
    }

    /// The run that starts at the pixel `(left, y)` of the result.
    pub(super) fn run(&self, left: usize, y: usize) -> SourceRun {
        let (x, y) = self.steps.at(left, y);
        SourceRun {
            x,
            y,
            dx: self.steps.right.0,
            dy: self.steps.right.1,
            last_x: self.last.0,
            last_y: self.last.1,
            projective: self.projective,
            warp: self.warp,
        }
    }

    /// The position in the source under the position `(x, y)` of the result, not limited to either picture.
    pub(super) fn source(&self, x: f64, y: f64) -> (f64, f64) {
        let (x, y) = self.upright(x, y);
        self.warp.map_or((x, y), |warp| warp.green(x, y))
    }

    /// [`Positions::source`] without the lens warp.
    pub(super) fn upright(&self, x: f64, y: f64) -> (f64, f64) {
        let ((left, top), (right_x, right_y), (down_x, down_y)) = self.pixels();
        let (x, y) = (left + x * right_x + y * down_x, top + x * right_y + y * down_y);
        self.projective.map_or((x, y), |projective| projective.apply(x, y))
    }

    /// The inverse of [`Positions::source`].
    pub(super) fn shown(&self, x: f64, y: f64) -> (f64, f64) {
        let ((left, top), (right_x, right_y), (down_x, down_y)) = self.pixels();
        // A turned and perhaps straightened unit square: the determinant is 1 or -1 but for rounding.
        let determinant = right_x * down_y - down_x * right_y;
        let (x, y) = self.warp.map_or((x, y), |warp| warp.corrected(x, y));
        let (x, y) = self
            .projective
            .and_then(|projective| projective.inverse())
            .map_or((x, y), |inverse| inverse.apply(x, y));
        let (across, down) = (x - left, y - top);
        (
            (across * down_y - down_x * down) / determinant,
            (right_x * down - across * right_y) / determinant,
        )
    }

    /// Origin, step to the right and step down, in source pixels.
    fn pixels(&self) -> ((f64, f64), (f64, f64), (f64, f64)) {
        let pixels = |(x, y): (i64, i64)| (x as f64 / ONE_PIXEL, y as f64 / ONE_PIXEL);
        (
            pixels(self.steps.origin),
            pixels(self.steps.right),
            pixels(self.steps.down),
        )
    }
}

/// The steps in the source of the pixel steps `(origin, right, down)` in the straightened photo.
fn straightened_steps(
    width: i32,
    height: i32,
    straighten: i32,
    (origin, right, down): ((i64, i64), (i64, i64), (i64, i64)),
) -> Steps {
    let (across, deep) = straightened_size(width, height, straighten);
    // Without an angle these are exactly 0 and 1, and every position is a whole pixel.
    let (sin, cos) = (f64::from(straighten) / 100.0).to_radians().sin_cos();
    // Turned back by the angle, about the middle of the source; the straightened pixel (0, 0) first.
    let first_across = 0.5 - f64::from(across) / 2.0;
    let first_down = 0.5 - f64::from(deep) / 2.0;
    let x = first_across * cos + first_down * sin + f64::from(width) / 2.0 - 0.5;
    let y = first_down * cos - first_across * sin + f64::from(height) / 2.0 - 0.5;
    // A position is within a few pixels of the source, so it fits an `i64` with its fraction.
    let fixed = |value: f64| (value * ONE_PIXEL).round() as i64;
    let (sin, cos) = (fixed(sin), fixed(cos));
    let turned = |(x, y): (i64, i64)| (x * cos + y * sin, y * cos - x * sin);
    let (from_x, from_y) = turned(origin);
    Steps {
        origin: (fixed(x) + from_x, fixed(y) + from_y),
        right: turned(right),
        down: turned(down),
    }
}

/// The pixel of the straightened photo under the pixel `(x, y)` of the result: `origin + x * right + y * down`, given as
/// `(origin, right, down)`.
pub(super) fn pixel_steps(rect: CropRect, turns: i32) -> ((i64, i64), (i64, i64), (i64, i64)) {
    let (width, height) = (i64::from(rect.width), i64::from(rect.height));
    let (left, top) = (i64::from(rect.x), i64::from(rect.y));
    match turns {
        1 => ((left, top + height - 1), (0, -1), (1, 0)),
        2 => ((left + width - 1, top + height - 1), (-1, 0), (0, -1)),
        3 => ((left + width - 1, top), (0, 1), (-1, 0)),
        _ => ((left, top), (1, 0), (0, 1)),
    }
}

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

/// A new buffer of the pixels of `rect` (inside the straightened photo), turned and bent by `warp`. `finish` gets every
/// run of pixels of the result once, with the column and row of its first pixel and where the run lies in the source,
/// after it is filled, on the thread that filled it. After `cancel` the buffer is incomplete.
pub(super) fn reshape(
    src: &PixelBuffer,
    rect: CropRect,
    geometry: Geometry,
    warp: Option<Warp>,
    finish: &(impl Fn(usize, usize, &mut [u8], SourceRun) + Sync),
    cancel: &CancelToken,
) -> Result<PixelBuffer, PixelBufferError> {
    let geometry = geometry.clamped();
    let (width, height) = turned_size(rect.width, rect.height, geometry.turns);
    let (origin, right, down) = pixel_steps(rect, geometry.turns);
    let source = src.bytes()?;
    let stride = usize::try_from(src.stride()).unwrap_or(0);
    let positions = Positions::of(src.width(), src.height(), rect, geometry).warped(warp);
    let from = if positions.projective.is_some() || warp.is_some() {
        Origin::Bent(positions.steps, positions.projective, warp.map(Box::new), weights())
    } else if geometry.straighten == 0 {
        let bytes = |(x, y): (i64, i64)| x * i64::from(BYTES_PER_PIXEL) + y * i64::from(src.stride());
        Origin::Copy(Steps {
            origin: (bytes(origin), 0),
            right: (bytes(right), 0),
            down: (bytes(down), 0),
        })
    } else {
        let steps = positions.steps;
        Origin::Sample(
            Steps {
                origin: (steps.origin.0 + HALF_PHASE, steps.origin.1 + HALF_PHASE),
                ..steps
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
        positions,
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
#[derive(Debug, Clone, Copy)]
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
    /// As `Sample`, but the position, without the half phase, goes through the perspective and the lens warp first.
    Bent(Steps, Option<Projective>, Option<Box<Warp>>, Box<[[f32; 4]; PHASES]>),
}

/// The source and the way to it.
struct Map<'a> {
    source: &'a [u8],
    layout: PixelLayout,
    stride: usize,
    width: i32,
    height: i32,
    from: Origin,
    positions: Positions,
}

impl Map<'_> {
    /// Fills `band`, whole rows of `stride` bytes of the result starting at row `first_row`.
    fn fill(
        &self,
        first_row: usize,
        band: &mut [u8],
        stride: usize,
        finish: &impl Fn(usize, usize, &mut [u8], SourceRun),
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
                        Origin::Bent(steps, projective, warp, weights) => {
                            let at = steps.at(left, first_row + y);
                            self.sample_bent(at, steps.right, (projective.as_ref(), warp.as_deref()), weights, run);
                        }
                    }
                    finish(left, first_row + y, run, self.positions.run(left, first_row + y));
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
        let inner = self.inner_limits();
        for to in run.chunks_exact_mut(PIXEL) {
            let pixel = self.sample_at(x, y, inner, weights);
            self.store(pixel, to);
            x += steps.right.0;
            y += steps.right.1;
        }
    }

    /// The pixels of a run from the position `(x, y)` in steps of `right`, each sampled where the perspective and the
    /// warp put it; three times with colour edges.
    fn sample_bent(
        &self,
        (mut x, mut y): (i64, i64),
        right: (i64, i64),
        (projective, warp): (Option<&Projective>, Option<&Warp>),
        weights: &[[f32; 4]; PHASES],
        run: &mut [u8],
    ) {
        let inner = self.inner_limits();
        // A bent position is within a few pictures of the source, so it fits an `i64` with its fraction.
        let fixed = |value: f64| (value * ONE_PIXEL).round() as i64 + HALF_PHASE;
        let sample = |(x, y): (f64, f64)| self.sample_at(fixed(x), fixed(y), inner, weights);
        for to in run.chunks_exact_mut(PIXEL) {
            let mut corrected = (x as f64 / ONE_PIXEL, y as f64 / ONE_PIXEL);
            if let Some(projective) = projective {
                corrected = projective.apply(corrected.0, corrected.1);
            }
            let green = warp.map_or(corrected, |warp| warp.green(corrected.0, corrected.1));
            let mut pixel = sample(green);
            if let Some([red, blue]) = warp.and_then(|warp| warp.edges(corrected, green)) {
                pixel[2] = sample(red)[2];
                pixel[0] = sample(blue)[0];
            }
            self.store(pixel, to);
            x += right.0;
            y += right.1;
        }
    }

    /// The last first tap, across and down, that leaves all four inside the source.
    fn inner_limits(&self) -> (Option<u64>, Option<u64>) {
        (
            u64::try_from(i64::from(self.width) - 4).ok(),
            u64::try_from(i64::from(self.height) - 4).ok(),
        )
    }

    /// The source at the fixed-point position `(x, y)`; `inner` as [`Map::inner_limits`].
    #[inline]
    fn sample_at(
        &self,
        x: i64,
        y: i64,
        inner: (Option<u64>, Option<u64>),
        weights: &[[f32; 4]; PHASES],
    ) -> [u8; PIXEL] {
        let column = (x >> FRACTION) - 1;
        let row = (y >> FRACTION) - 1;
        let phase = |at: i64| (at >> (FRACTION - PHASE_BITS)) as usize % PHASES;
        // A negative first tap is a huge `u64`, so one comparison checks both ends.
        let inside =
            inner.0.is_some_and(|last| column as u64 <= last) && inner.1.is_some_and(|last| row as u64 <= last);
        let taps = if inside {
            self.inner(column as usize, row as usize)
        } else {
            self.edge(column, row)
        };
        cubic(&taps, &weights[phase(x)], &weights[phase(y)])
    }

    /// Writes a sampled pixel.
    #[inline]
    fn store(&self, mut pixel: [u8; PIXEL], to: &mut [u8]) {
        if self.layout == PixelLayout::Pbgra32 {
            let alpha = pixel[3];
            for colour in &mut pixel[..3] {
                *colour = (*colour).min(alpha);
            }
        }
        to.copy_from_slice(&pixel);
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
