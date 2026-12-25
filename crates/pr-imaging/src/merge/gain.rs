//! Rust-only, no C# counterpart: one brightness gain per photo of a panorama, by least squares over the overlaps in
//! linear light (Brown and Lowe), so that exposure differences do not show at the seams.

use super::AlignError;
use super::pano_geometry::{MAX_PHOTOS, PanoError, PanoLayout};
use crate::pixels::{PixelBuffer, PixelBufferError};

/// Expected difference of two photos where they overlap, on the 0..=255 linear scale.
pub const SIGMA_INTENSITY: f64 = 10.0;
/// Expected distance of a gain from 1.
pub const SIGMA_GAIN: f64 = 0.1;
/// Samples along the long side of a photo when measuring an overlap.
const SAMPLES: usize = 256;
/// A pixel with a channel from this value on is burnt out: its brightness says nothing about the exposure.
const CLIPPED: u8 = 250;

/// What two photos show where they overlap.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Overlap {
    pub first: usize,
    pub second: usize,
    /// Pixels (or samples) both cover and neither burns out.
    pub pixels: u64,
    /// Mean linear luminance, 0..=255, of `first` in the overlap.
    pub mean_first: f64,
    /// The same area seen by `second`.
    pub mean_second: f64,
}

/// The linear-light gain of each of `count` photos: the minimum over all overlaps of
/// `N ((g1 I1 - g2 I2)^2 / 10^2 + ((1 - g1)^2 + (1 - g2)^2) / 0.1^2)`. A photo without overlaps keeps 1. `None` for
/// more than [`MAX_PHOTOS`] photos or an overlap that names no two of them.
pub fn solve_gains(count: usize, overlaps: &[Overlap]) -> Option<Vec<f64>> {
    if count > MAX_PHOTOS {
        return None;
    }
    let weight = (SIGMA_GAIN / SIGMA_INTENSITY).powi(2);
    // The augmented system, one row per photo.
    let mut system = vec![vec![0.0_f64; count + 1]; count];
    for overlap in overlaps {
        let &Overlap {
            first,
            second,
            pixels,
            mean_first,
            mean_second,
        } = overlap;
        if first >= count || second >= count || first == second {
            return None;
        }
        let n = pixels as f64;
        system[first][first] += n * (weight * mean_first * mean_first + 1.0);
        system[second][second] += n * (weight * mean_second * mean_second + 1.0);
        system[first][second] -= n * weight * mean_first * mean_second;
        system[second][first] -= n * weight * mean_first * mean_second;
        system[first][count] += n;
        system[second][count] += n;
    }
    for (index, row) in system.iter_mut().enumerate() {
        if row[index] <= 0.0 {
            row[index] = 1.0;
            row[count] = 1.0;
        }
    }
    // The matrix is symmetric and positive definite, so elimination needs no pivoting.
    for column in 0..count {
        let lead = system[column].clone();
        for (index, row) in system.iter_mut().enumerate() {
            if index != column {
                let factor = row[column] / lead[column];
                for (value, &above) in row.iter_mut().zip(&lead) {
                    *value -= factor * above;
                }
            }
        }
    }
    Some(
        system
            .iter()
            .enumerate()
            .map(|(index, row)| row[count] / row[index])
            .collect(),
    )
}

/// The overlaps of the photos of `layout`, sampled on a grid. `frames` are the pictures the layout was made from, in the
/// same order.
///
/// # Errors
/// [`PanoError::FrameMismatch`], [`PanoError::Analysis`] for a disposed picture.
pub fn measure_overlaps(layout: &PanoLayout, frames: &[&PixelBuffer]) -> Result<Vec<Overlap>, PanoError> {
    if frames.len() != layout.sizes().len() {
        return Err(PanoError::FrameMismatch);
    }
    let mut pictures = Vec::with_capacity(frames.len());
    for (frame, &(width, height)) in frames.iter().zip(layout.sizes()) {
        let bytes = frame.bytes().map_err(AlignError::from)?;
        if usize::try_from(frame.width()) != Ok(width) || usize::try_from(frame.height()) != Ok(height) {
            return Err(PanoError::FrameMismatch);
        }
        if bytes.len() < width.saturating_mul(height).saturating_mul(4) {
            return Err(AlignError::from(PixelBufferError::Disposed).into());
        }
        pictures.push((bytes, width, height));
    }
    let linear = linear_table();
    let luminance = |(bytes, width, _): (&[u8], usize, usize), x: usize, y: usize| {
        let at = (y * width + x) * 4;
        // Byte order B, G, R.
        let bgr = [bytes[at], bytes[at + 1], bytes[at + 2]];
        bgr.iter().all(|&channel| channel < CLIPPED).then(|| {
            0.0722 * linear[usize::from(bgr[0])]
                + 0.7152 * linear[usize::from(bgr[1])]
                + 0.2126 * linear[usize::from(bgr[2])]
        })
    };
    let mut overlaps = Vec::new();
    for (first, &picture) in pictures.iter().enumerate() {
        for (second, &other) in pictures.iter().enumerate().skip(first + 1) {
            let step = (picture.1.max(picture.2) / SAMPLES).max(1);
            let (mut pixels, mut sum_first, mut sum_second) = (0_u64, 0.0, 0.0);
            for y in (0..picture.2).step_by(step) {
                for x in (0..picture.1).step_by(step) {
                    let Some((u, v)) = layout
                        .to_canvas(first, x as f64, y as f64)
                        .and_then(|(cx, cy)| layout.to_frame(second, cx, cy))
                    else {
                        continue;
                    };
                    let (u, v) = (u.round(), v.round());
                    if u < 0.0 || v < 0.0 || u >= other.1 as f64 || v >= other.2 as f64 {
                        continue;
                    }
                    // Integral and inside the frame.
                    let seen = (luminance(picture, x, y), luminance(other, u as usize, v as usize));
                    let (Some(one), Some(two)) = seen else {
                        continue;
                    };
                    pixels += 1;
                    sum_first += one;
                    sum_second += two;
                }
            }
            if pixels > 0 {
                overlaps.push(Overlap {
                    first,
                    second,
                    pixels,
                    mean_first: sum_first / pixels as f64,
                    mean_second: sum_second / pixels as f64,
                });
            }
        }
    }
    Ok(overlaps)
}

/// sRGB byte to linear light on the 0..=255 scale.
pub(super) fn linear_table() -> [f64; 256] {
    let mut table = [0.0_f64; 256];
    for (slot, value) in table.iter_mut().zip(0..=u8::MAX) {
        let encoded = f64::from(value) / 255.0;
        *slot = 255.0
            * if encoded <= 0.040_45 {
                encoded / 12.92
            } else {
                ((encoded + 0.055) / 1.055).powf(2.4)
            };
    }
    table
}
