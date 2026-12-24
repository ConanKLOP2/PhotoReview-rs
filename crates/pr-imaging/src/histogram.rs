//! Rust-only, no C# counterpart (workspace plan W13): the RGB and luminance histogram of a decoded preview. Pure CPU work
//! for a worker thread: at most [`MAX_SAMPLES`] pixels of an evenly spaced grid are read, and the cancel token is looked
//! at between rows.

use std::fmt;

use pr_core::sync::CancelToken;

use crate::pixels::{PixelBuffer, PixelBufferError, PixelLayout};

/// Most pixels one histogram counts.
pub const MAX_SAMPLES: u64 = 1_000_000;

/// Bins per channel: one per 8-bit value.
pub const BINS: usize = 256;

/// Counts per 8-bit value of the sampled pixels.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Histogram {
    pub red: [u32; BINS],
    pub green: [u32; BINS],
    pub blue: [u32; BINS],
    /// Rec. 709 luminance in integers.
    pub luma: [u32; BINS],
    /// Pixels counted (fully transparent ones are not).
    pub samples: u32,
}

/// Why [`compute_histogram`] gave nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HistogramError {
    Pixels(PixelBufferError),
    Canceled,
}

impl fmt::Display for HistogramError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pixels(error) => error.fmt(f),
            Self::Canceled => f.write_str("The histogram was canceled."),
        }
    }
}

impl std::error::Error for HistogramError {}

impl From<PixelBufferError> for HistogramError {
    fn from(error: PixelBufferError) -> Self {
        Self::Pixels(error)
    }
}

/// The smallest step `s >= 1` (used for columns and rows) with `ceil(width / s) * ceil(height / s) <= MAX_SAMPLES`.
#[must_use]
pub fn sample_step(width: i32, height: i32) -> usize {
    let w = u64::try_from(width).unwrap_or(0).max(1);
    let h = u64::try_from(height).unwrap_or(0).max(1);
    // `floor(sqrt(w * h / MAX))` is never above the answer, so the search only goes up.
    let mut step = (w.saturating_mul(h) / MAX_SAMPLES).isqrt().max(1);
    while w.div_ceil(step).saturating_mul(h.div_ceil(step)) > MAX_SAMPLES {
        step = step.saturating_add(1);
    }
    usize::try_from(step).unwrap_or(usize::MAX)
}

/// Counts the sampled pixels of `pixels`. A premultiplied pixel is counted with its straight colour; a fully transparent
/// one is skipped. The fourth byte of `Bgr32` is ignored.
pub fn compute_histogram(pixels: &PixelBuffer, cancel: &CancelToken) -> Result<Histogram, HistogramError> {
    if cancel.is_canceled() {
        return Err(HistogramError::Canceled);
    }
    if pixels.is_disposed() {
        return Err(PixelBufferError::Disposed.into());
    }
    let step = sample_step(pixels.width(), pixels.height());
    let premultiplied = pixels.layout() == PixelLayout::Pbgra32;
    let mut histogram = Histogram {
        red: [0; BINS],
        green: [0; BINS],
        blue: [0; BINS],
        luma: [0; BINS],
        samples: 0,
    };
    for y in (0..pixels.height()).step_by(step) {
        if cancel.is_canceled() {
            return Err(HistogramError::Canceled);
        }
        for pixel in pixels.get_row(y)?.chunks_exact(4).step_by(step) {
            let &[b, g, r, a] = pixel else { continue };
            let (mut b, mut g, mut r) = (b, g, r);
            if premultiplied {
                if a == 0 {
                    continue;
                }
                if a != 255 {
                    (b, g, r) = (straight(b, a), straight(g, a), straight(r, a));
                }
            }
            count(&mut histogram.red, r);
            count(&mut histogram.green, g);
            count(&mut histogram.blue, b);
            count(&mut histogram.luma, luma(r, g, b));
            histogram.samples = histogram.samples.saturating_add(1);
        }
    }
    Ok(histogram)
}

fn count(bins: &mut [u32; BINS], value: u8) {
    let bin = &mut bins[usize::from(value)];
    *bin = bin.saturating_add(1);
}

/// The colour before premultiplication by `alpha` (not 0), clamped: a channel above its alpha is not a valid pixel.
fn straight(channel: u8, alpha: u8) -> u8 {
    let value = u32::from(channel).saturating_mul(255) / u32::from(alpha.max(1));
    u8::try_from(value).unwrap_or(u8::MAX)
}

/// Rec. 709 weights scaled to a sum of 256, rounded.
fn luma(r: u8, g: u8, b: u8) -> u8 {
    let sum = 54_u32
        .saturating_mul(u32::from(r))
        .saturating_add(183_u32.saturating_mul(u32::from(g)))
        .saturating_add(19_u32.saturating_mul(u32::from(b)))
        .saturating_add(128);
    u8::try_from(sum >> 8).unwrap_or(u8::MAX)
}
