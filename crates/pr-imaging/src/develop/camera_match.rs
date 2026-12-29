//! The camera match of a RAW developed from its sensor data (Rust-only): how much brighter the JPEG the camera embedded
//! in the file is than the neutral base of the sensor data ([`super::raw_base::make_base`]).
//!
//! Both pictures are read as sRGB and averaged in linear light over a grid of cells, after the base is cut at the centre
//! to the shape of the JPEG, so that a border or a lens correction of a few pixels does not decide the result. The match
//! is the median over the cells of `log2(luminance of the JPEG / luminance of the base)`; cells near black or white in
//! either picture are left out.

use pr_core::edit::recipe::{RAW_BASE_LIMIT, RawRecipe};

use crate::pixels::{PixelBuffer, PixelLayout};
use crate::raw_linear::LinearImage;

use super::raw_base::make_base;

/// Cells along the longer side of the compared area.
const GRID: usize = 96;
/// Cells outside this range of relative luminance, in either picture, say nothing about exposure.
const RANGE: std::ops::RangeInclusive<f64> = 0.005..=0.9;
/// Most pixels of the base that is measured.
const BASE_PIXELS: i64 = 1_000_000;

/// The camera match in EV, not clamped; `None` when the two pictures give none.
#[must_use]
pub fn camera_match_stops(image: &LinearImage, jpeg: &PixelBuffer) -> Option<f64> {
    let neutral = RawRecipe {
        source: 1,
        ..RawRecipe::default()
    };
    let base = make_base(image, &neutral, BASE_PIXELS).ok()?;
    let aspect = f64::from(jpeg.width()) / f64::from(jpeg.height());
    let short = |ratio: f64| ((GRID as f64 * ratio).round() as usize).clamp(1, GRID);
    let (across, down) = if aspect >= 1.0 {
        (GRID, short(1.0 / aspect))
    } else {
        (short(aspect), GRID)
    };
    let from = cells(&base, aspect, across, down)?;
    let to = cells(jpeg, aspect, across, down)?;
    let mut stops: Vec<f64> = from
        .into_iter()
        .zip(to)
        .filter_map(|(from, to)| {
            let (from, to) = (from?, to?);
            (RANGE.contains(&from) && RANGE.contains(&to)).then(|| (to / from).log2())
        })
        .collect();
    stops.sort_by(f64::total_cmp);
    // Nearest rank.
    stops.get(stops.len() / 2).copied()
}

/// [`camera_match_stops`] as [`RawRecipe::base_exposure`] holds it: hundredths of an EV, never darkening, at most
/// [`RAW_BASE_LIMIT`]; 0 without a match.
#[must_use]
pub fn camera_exposure(image: &LinearImage, jpeg: &PixelBuffer) -> i32 {
    camera_match_stops(image, jpeg).map_or(0, |stops| {
        // Clamped to the range first, so the conversion cannot truncate.
        (stops * 100.0).clamp(0.0, f64::from(RAW_BASE_LIMIT)).round() as i32
    })
}

/// The mean linear luminance of the cells of `picture` (`Bgr32`), cut at the centre to the shape `aspect`.
fn cells(picture: &PixelBuffer, aspect: f64, across: usize, down: usize) -> Option<Vec<Option<f64>>> {
    if !matches!(picture.layout(), PixelLayout::Bgr32 | PixelLayout::Pbgra32) {
        return None;
    }
    let width = usize::try_from(picture.width()).ok().filter(|&side| side > 0)?;
    let height = usize::try_from(picture.height()).ok().filter(|&side| side > 0)?;
    let kept_width = ((height as f64 * aspect).round() as usize).clamp(1, width);
    let kept_height = ((width as f64 / aspect).round() as usize).clamp(1, height);
    let (left, top) = ((width - kept_width) / 2, (height - kept_height) / 2);
    let levels: [f64; 256] = std::array::from_fn(|value| {
        let value = value as f64 / 255.0;
        if value <= 0.040_45 {
            value / 12.92
        } else {
            ((value + 0.055) / 1.055).powf(2.4)
        }
    });
    let mut sums = vec![(0.0f64, 0u64); across * down];
    for y in 0..kept_height {
        let row = picture.get_row(i32::try_from(top + y).ok()?).ok()?;
        let line = y * down / kept_height;
        for (x, pixel) in row.chunks_exact(4).skip(left).take(kept_width).enumerate() {
            let (sum, count) = &mut sums[line * across + x * across / kept_width];
            *sum += 0.072_175 * levels[usize::from(pixel[0])]
                + 0.715_152_2 * levels[usize::from(pixel[1])]
                + 0.212_672_9 * levels[usize::from(pixel[2])];
            *count += 1;
        }
    }
    Some(
        sums.into_iter()
            .map(|(sum, count)| (count > 0).then(|| sum / count as f64))
            .collect(),
    )
}
