//! Luma planes of the alignment: the reduced, equalised analysis image and the full-resolution reads of the refinement.

use super::{AlignError, filled};
use crate::pixels::{PixelBuffer, PixelBufferError};

/// Most pixels of the analysis image.
pub const MAX_ANALYSIS_PIXELS: usize = 1_500_000;

/// Luma of a [`PixelBuffer`] read in place, so that the full-resolution step holds no second copy of a frame.
#[derive(Debug, Clone, Copy)]
pub(super) struct LumaView<'a> {
    bytes: &'a [u8],
    pub(super) width: usize,
    pub(super) height: usize,
}

impl<'a> LumaView<'a> {
    pub(super) fn new(pixels: &'a PixelBuffer) -> Result<Self, AlignError> {
        let bytes = pixels.bytes()?;
        let width = usize::try_from(pixels.width()).unwrap_or(0);
        let height = usize::try_from(pixels.height()).unwrap_or(0);
        // A buffer without its memory (disposed, or the test double) has nothing to read.
        if bytes.len() < width.saturating_mul(height).saturating_mul(4) {
            return Err(AlignError::Pixels(PixelBufferError::Disposed));
        }
        Ok(Self { bytes, width, height })
    }

    /// Rec. 709 luma in integers; `x < width` and `y < height`.
    pub(super) fn at(&self, x: usize, y: usize) -> u8 {
        let start = (y * self.width + x) * 4;
        let pixel = &self.bytes[start..start + 3];
        let sum = 19 * u32::from(pixel[0]) + 183 * u32::from(pixel[1]) + 54 * u32::from(pixel[2]) + 128;
        // The weights add up to 256, so the shifted sum is at most 255.
        (sum >> 8) as u8
    }

    /// Bilinear value at a point; `None` outside the frame.
    pub(super) fn sample(&self, x: f64, y: f64) -> Option<f64> {
        if x.is_nan() || y.is_nan() || x < 0.0 || y < 0.0 {
            return None;
        }
        // Truncation is the floor of a non-negative number.
        let (left, top) = (x as usize, y as usize);
        if left + 1 >= self.width || top + 1 >= self.height {
            return None;
        }
        let (fx, fy) = (x - left as f64, y - top as f64);
        let mix = |row: usize| f64::from(self.at(left, row)) * (1.0 - fx) + f64::from(self.at(left + 1, row)) * fx;
        Some(mix(top) * (1.0 - fy) + mix(top + 1) * fy)
    }
}

/// An 8-bit luma image, `width * height` bytes row by row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GrayImage {
    width: usize,
    height: usize,
    data: Vec<u8>,
}

impl GrayImage {
    /// `None` when `data` is not `width * height` bytes.
    pub fn new(width: usize, height: usize, data: Vec<u8>) -> Option<Self> {
        (width.checked_mul(height) == Some(data.len())).then_some(Self { width, height, data })
    }

    /// The luma of `pixels`, area-averaged down to at most [`MAX_ANALYSIS_PIXELS`].
    pub fn from_pixels(pixels: &PixelBuffer) -> Result<Self, AlignError> {
        let view = LumaView::new(pixels)?;
        let (width, height) = analysis_size(view.width, view.height);
        let mut data = filled(width * height, 0_u8)?;
        let mut sums = filled(width, 0_u64)?;
        for (y, row) in data.chunks_exact_mut(width.max(1)).enumerate() {
            let rows = y * view.height / height..(y + 1) * view.height / height;
            sums.fill(0);
            for source_y in rows.clone() {
                for (x, sum) in sums.iter_mut().enumerate() {
                    for source_x in x * view.width / width..(x + 1) * view.width / width {
                        *sum += u64::from(view.at(source_x, source_y));
                    }
                }
            }
            for (x, (value, &sum)) in row.iter_mut().zip(&sums).enumerate() {
                let columns = (x + 1) * view.width / width - x * view.width / width;
                let count = (columns * rows.len()).max(1) as u64;
                // A rounded mean of bytes is a byte.
                *value = ((sum + count / 2) / count) as u8;
            }
        }
        Ok(Self { width, height, data })
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Histogram equalisation over the whole image, which takes most of an exposure difference out. A single value
    /// becomes 0.
    pub fn equalise(&mut self) {
        let mut counts = [0_u64; 256];
        for &value in &self.data {
            counts[usize::from(value)] += 1;
        }
        let total = self.data.len() as u64;
        let lowest = counts.iter().copied().find(|&count| count > 0).unwrap_or(0);
        let range = total.saturating_sub(lowest);
        let mut table = [0_u8; 256];
        let mut below = 0_u64;
        for (entry, &count) in table.iter_mut().zip(&counts) {
            below += count;
            // `below - lowest <= range`, so the quotient is at most 255; a single value has the range 0.
            *entry = (below.saturating_sub(lowest) * 255 + range / 2)
                .checked_div(range)
                .unwrap_or(0) as u8;
        }
        for value in &mut self.data {
            *value = table[usize::from(*value)];
        }
    }
}

/// The size itself, or the largest size of the same shape within [`MAX_ANALYSIS_PIXELS`].
fn analysis_size(width: usize, height: usize) -> (usize, usize) {
    let pixels = width.saturating_mul(height);
    if pixels <= MAX_ANALYSIS_PIXELS {
        return (width, height);
    }
    let factor = (MAX_ANALYSIS_PIXELS as f64 / pixels as f64).sqrt();
    let reduced = |side: usize| ((side as f64 * factor) as usize).max(1);
    (reduced(width), reduced(height))
}
