//! Local contrast, "clarity" (Rust-only: no C# counterpart). A pixel moves away from the base [`Analysis`] gives for its
//! place, or towards it: `delta = k * w * (Y - (a * Y + b))`, with `w = 4 Y (1 - Y)` sparing black and white and
//! `k = 1.2 s` for a positive strength `s` in -1..1, `0.8 s` for a negative one. The same `delta` goes to all three
//! channels.
//!
//! [`Clarity::correction`] gives it unrounded; as a [`LocalStage`] a [`Clarity`] adds it in the wide range, which is how
//! [`super::render`] draws a look, and [`apply_clarity`] adds it to an 8-bit picture.

use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelLayout};

use super::SLIDER_LIMIT;
use super::analysis::{Analysis, AnalysisError, luma, pixel_luma};
use super::render::{for_each_band, premultiply, unpremultiply};
use super::wide::{LocalStage, WIDE_MAX, wide_of};

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// One strength of local contrast over one analysed picture.
#[derive(Debug, Clone, Copy)]
pub struct Clarity<'a> {
    analysis: &'a Analysis,
    gain: f32,
}

impl<'a> Clarity<'a> {
    /// `value` is the slider, clamped to `-100..=100`. `None` at 0: nothing changes.
    pub fn new(analysis: &'a Analysis, value: i32) -> Option<Self> {
        let value = value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT);
        if value == 0 {
            return None;
        }
        let strength = value as f32 / SLIDER_LIMIT as f32;
        let factor = if value > 0 { 1.2 } else { 0.8 };
        Some(Self {
            analysis,
            gain: factor * strength,
        })
    }

    /// What to add, in 8-bit levels, to each channel of the pixel at `(x, y)` of the analysed picture (`(0.0, 0.0)` is its
    /// first pixel, also for a picture that is cropped or turned afterwards) whose [`super::analysis::luma`] is `luma`.
    pub fn correction(&self, x: f32, y: f32, luma: u8) -> f32 {
        let (a, b) = self.analysis.coefficients(x, y);
        let level = f32::from(luma);
        let unit = level / 255.0;
        self.gain * 4.0 * unit * (1.0 - unit) * (level - (a * level + b))
    }
}

impl LocalStage for Clarity<'_> {
    fn apply(&self, x: f64, y: f64, bgr: [u16; 3]) -> [u16; 3] {
        let level = wide_of(1);
        // `bgr` comes from `wide_of`, so the division gives the pixel's own values back.
        let [blue, green, red] = bgr.map(|value| u8::try_from(value / level).unwrap_or(u8::MAX));
        let delta = self.correction(x as f32, y as f32, luma(blue, green, red)) * f32::from(level);
        // The cast is of `0..=WIDE_MAX`.
        bgr.map(|value| (f32::from(value) + delta).round().clamp(0.0, f32::from(WIDE_MAX)) as u16)
    }
}

/// A new picture with clarity `value` added to `src`, rounded once and clamped, or `None` at 0. `analysis` must be that
/// of `src`. The colour of a `Pbgra32` pixel is changed un-premultiplied; a fully transparent one is copied.
pub fn apply_clarity(
    src: &PixelBuffer,
    analysis: &Analysis,
    value: i32,
    cancel: &CancelToken,
) -> Result<Option<PixelBuffer>, AnalysisError> {
    let Some(clarity) = Clarity::new(analysis, value) else {
        return Ok(None);
    };
    let source = src.bytes().map_err(|_| AnalysisError::Disposed)?;
    let layout = src.layout();
    // The only failure left for the size of an existing picture is memory.
    let mut dst = PixelBuffer::allocate(src.width(), src.height(), layout).map_err(|_| AnalysisError::Memory)?;
    let stride = usize::try_from(dst.stride()).unwrap_or(0);
    let pixels = i64::from(src.width()) * i64::from(src.height());
    let target = dst.bytes_mut().map_err(|_| AnalysisError::Disposed)?;
    for_each_band(target, stride, pixels, cancel, |first_row, band| {
        // `chunks_exact(0)` panics.
        if stride == 0 {
            return;
        }
        let from = source.get(first_row.saturating_mul(stride)..).unwrap_or(&[]);
        let rows = from.chunks_exact(stride).zip(band.chunks_exact_mut(stride));
        for (row, (from, to)) in rows.enumerate() {
            let y = (first_row + row) as f32;
            let pairs = from.chunks_exact(PIXEL).zip(to.chunks_exact_mut(PIXEL));
            for (x, (from, to)) in pairs.enumerate() {
                let delta = clarity.correction(x as f32, y, pixel_luma(layout, from));
                shift_pixel(layout, from, to, delta);
            }
        }
    });
    if cancel.is_canceled() {
        return Err(AnalysisError::Canceled);
    }
    Ok(Some(dst))
}

fn shift_pixel(layout: PixelLayout, from: &[u8], to: &mut [u8], delta: f32) {
    let shift = |colour: u8| (f32::from(colour) + delta).round().clamp(0.0, 255.0) as u8;
    let alpha = from[3];
    to.copy_from_slice(from);
    match (layout, alpha) {
        (PixelLayout::Bgr32, _) | (PixelLayout::Pbgra32, 255) => {
            for colour in &mut to[..3] {
                *colour = shift(*colour);
            }
        }
        (PixelLayout::Pbgra32, 0) => {}
        (PixelLayout::Pbgra32, _) => {
            for colour in &mut to[..3] {
                *colour = premultiply(shift(unpremultiply(*colour, alpha)), alpha);
            }
        }
    }
}
