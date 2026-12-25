//! Rust-only, no C# counterpart: the rectangle of the reference frame that every aligned frame covers, and the rows of
//! one frame resampled into it with the Catmull-Rom cubic of the develop renderer.

use super::align::Homography;
use super::fusion::FuseError;
use super::pyramid::Workers;
use crate::develop::geometry::cubic;
use crate::pixels::{PixelBuffer, PixelBufferError};

/// Slack of the coverage test, in pixels: rounding must not cut off the edge of an exact alignment.
const EPSILON: f64 = 1e-6;

/// A rectangle of the reference frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CoveredArea {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// The pixels of one frame.
#[derive(Debug, Clone, Copy)]
pub(super) struct Source<'a> {
    bytes: &'a [u8],
    pub(super) width: usize,
    pub(super) height: usize,
}

impl<'a> Source<'a> {
    pub(super) fn new(pixels: &'a PixelBuffer) -> Result<Self, FuseError> {
        let bytes = pixels.bytes()?;
        let width = usize::try_from(pixels.width()).unwrap_or(0);
        let height = usize::try_from(pixels.height()).unwrap_or(0);
        // A buffer without its memory (the test double) has nothing to read.
        if width == 0 || height == 0 || bytes.len() < width.saturating_mul(height).saturating_mul(4) {
            return Err(FuseError::Pixels(PixelBufferError::Disposed));
        }
        Ok(Self { bytes, width, height })
    }

    /// Fills `target`, whole rows of `area`, from row `top` of the area on. `homography` carries a point of the
    /// reference frame to this one.
    pub(super) fn warp(
        &self,
        homography: &Homography,
        area: CoveredArea,
        top: usize,
        target: &mut [u8],
        workers: &mut Workers,
    ) {
        workers.rows(target, area.width * 4, |row, out, _| {
            // Coordinates are of the reference frame, so no strip changes a byte.
            let y = (area.y + top + row) as f64;
            for (column, pixel) in out.chunks_exact_mut(4).enumerate() {
                let (u, v) = homography.map((area.x + column) as f64, y).unwrap_or((0.0, 0.0));
                pixel.copy_from_slice(&self.sample(u, v));
            }
        });
    }

    /// The pixel at `(u, v)` of this frame; outside it the edge repeats.
    pub(super) fn sample(&self, u: f64, v: f64) -> [u8; 4] {
        let (left, above) = (u.floor(), v.floor());
        // The casts saturate, and the taps are clamped to the frame below.
        let column = (left as i64).saturating_sub(1);
        let row = (above as i64).saturating_sub(1);
        let across = catmull_rom((u - left) as f32);
        let down = catmull_rom((v - above) as f32);
        let clamped = |at: i64, length: usize| usize::try_from(at.max(0)).unwrap_or(0).min(length - 1);
        let mut taps = [[0_u8; 16]; 4];
        for (line, offset) in taps.iter_mut().zip(0_i64..) {
            let start = clamped(row.saturating_add(offset), self.height) * self.width * 4;
            for (tap, step) in line.chunks_exact_mut(4).zip(0_i64..) {
                let at = start + clamped(column.saturating_add(step), self.width) * 4;
                tap.copy_from_slice(&self.bytes[at..at + 4]);
            }
        }
        cubic(&taps, &across, &down)
    }
}

/// The weights of the four pixels around a position `t` past the second one.
fn catmull_rom(t: f32) -> [f32; 4] {
    let (t2, t3) = (t * t, t * t * t);
    [
        0.5 * (-t3 + 2.0 * t2 - t),
        0.5 * (3.0 * t3 - 5.0 * t2 + 2.0),
        0.5 * (-3.0 * t3 + 4.0 * t2 + t),
        0.5 * (t3 - t2),
    ]
}

/// The first and last column of row `y` of the reference frame that lands inside the frame of `frame_width` x
/// `frame_height` pixels, within `range`.
fn row_span(
    homography: &Homography,
    frame_width: usize,
    frame_height: usize,
    y: f64,
    range: (f64, f64),
) -> Option<(f64, f64)> {
    let [a, b, c, d, e, f, g, h, i] = homography.elements();
    let (nx, ny, depth) = (b * y + c, e * y + f, h * y + i);
    let right = frame_width.saturating_sub(1) as f64;
    let bottom = frame_height.saturating_sub(1) as f64;
    // Each is `slope * x + offset >= 0`: inside the four edges, and in front of the camera.
    let limits = [
        (a, nx),
        (right * g - a, right * depth - nx),
        (d, ny),
        (bottom * g - d, bottom * depth - ny),
        (g, depth - EPSILON),
    ];
    let (mut low, mut high) = range;
    for (slope, offset) in limits {
        if slope.abs() < 1e-12 {
            if offset < -EPSILON {
                return None;
            }
        } else if slope > 0.0 {
            low = low.max(-offset / slope);
        } else {
            high = high.min(-offset / slope);
        }
    }
    (low <= high + EPSILON).then_some((low, high))
}

/// The largest rectangle of a `width x height` reference frame whose every pixel lands inside all `frames`, each given
/// as its homography (reference to frame), width and height. The first of equally large ones is taken.
///
/// # Errors
/// [`FuseError::NoOverlap`] when no pixel is covered by all, [`FuseError::OutOfMemory`].
pub fn covered_area(
    width: usize,
    height: usize,
    frames: &[(Homography, usize, usize)],
) -> Result<CoveredArea, FuseError> {
    // Per row the first column and the one past the last; an empty row is `(width, 0)`.
    let mut spans: Vec<(usize, usize)> = Vec::new();
    spans.try_reserve_exact(height).map_err(|_| FuseError::OutOfMemory)?;
    for y in 0..height {
        let mut range = Some((0.0, width.saturating_sub(1) as f64));
        for &(homography, frame_width, frame_height) in frames {
            range = range.and_then(|range| row_span(&homography, frame_width, frame_height, y as f64, range));
        }
        spans.push(range.map_or((width, 0), |(low, high)| {
            // Both are within `0..width`, and the casts saturate.
            let first = (low - EPSILON).ceil().max(0.0) as usize;
            let end = ((high + EPSILON).floor() + 1.0).max(0.0) as usize;
            (first, end.min(width))
        }));
    }
    // The covered region is convex, so every pair of first and last row is tried with its narrowest span.
    let mut best: Option<(usize, CoveredArea)> = None;
    for top in 0..spans.len() {
        let (mut left, mut right) = (0, width);
        for (bottom, &(first, end)) in spans.iter().enumerate().skip(top) {
            left = left.max(first);
            right = right.min(end);
            if right <= left {
                break;
            }
            let area = CoveredArea {
                x: left,
                y: top,
                width: right - left,
                height: bottom - top + 1,
            };
            let pixels = area.width.saturating_mul(area.height);
            if best.is_none_or(|(most, _)| pixels > most) {
                best = Some((pixels, area));
            }
        }
    }
    best.map(|(_, area)| area).ok_or(FuseError::NoOverlap)
}
