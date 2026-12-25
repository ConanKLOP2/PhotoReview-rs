//! The neutral point of the white balance (Rust-only): the temperature and tint that make a chosen spot of the photo
//! grey. The spot is read from the unedited base, before any gain, and the gains of [`super::lut`] are inverted, so the
//! result does not depend on the exposure or on the values the photo has already.

use super::SLIDER_LIMIT;
use super::lut::{srgb_to_linear, white_balance_stops};
use super::render::unpremultiply;
use crate::pixels::{PixelBuffer, PixelLayout};

/// Side of the square that is averaged, in pixels of the base.
pub const NEUTRAL_SIDE: i32 = 5;

/// An encoded value from which a channel counts as clipped: what lay above it is not known.
const CLIPPED: u8 = 254;

/// The encoded value below which the average of a channel is too coarse to judge its ratio to the others.
const DARKEST: u8 = 8;

/// The white balance sliders, each within [`SLIDER_LIMIT`] either way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WhiteBalance {
    pub temperature: i32,
    pub tint: i32,
}

/// Why a spot gives no white balance.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NeutralError {
    /// The position is not on the photo.
    Outside,
    /// A channel is close to black.
    TooDark,
    /// A channel of a pixel is at the top of its range.
    Clipped,
    /// There are no pixels to read.
    Unreadable,
}

/// The sliders that give the three channels of `linear` (linear light, blue first, each above 0) the same value. The
/// tint is that of the unclamped temperature: the product of red and blue does not depend on the temperature.
pub fn neutral_balance(linear: [f64; 3]) -> WhiteBalance {
    let [blue, green, red] = linear;
    // EV that the sliders at their limits give red and take from green.
    let warm = white_balance_stops(SLIDER_LIMIT, 0)[2];
    let magenta = -white_balance_stops(0, SLIDER_LIMIT)[1];
    let slider = |share: f64| {
        let limit = f64::from(SLIDER_LIMIT);
        // Within the limit after the clamp, so the cast is exact.
        (share * limit).round().clamp(-limit, limit) as i32
    };
    WhiteBalance {
        temperature: slider((blue / red).log2() / 2.0 / warm),
        tint: slider((green / (red * blue).sqrt()).log2() / magenta),
    }
}

/// The white balance that makes the spot at `at` grey. `at` is a position in the upright photo of size `photo` (width,
/// height), a whole number being the centre of a pixel; `base` is that photo, unedited, at any size. The
/// [`NEUTRAL_SIDE`] square around the position (what of it lies on the picture) is averaged in linear light.
pub fn pick_white_balance(base: &PixelBuffer, at: (f64, f64), photo: (i32, i32)) -> Result<WhiteBalance, NeutralError> {
    let along = |value: f64, of: i32, side: i32| {
        let place = ((value + 0.5) * f64::from(side) / f64::from(of.max(1))).floor();
        // A NaN is in no range. In range the value is whole and below `side`, so the cast is exact.
        (0.0..f64::from(side))
            .contains(&place)
            .then_some(place as i32)
            .ok_or(NeutralError::Outside)
    };
    let column = along(at.0, photo.0, base.width())?;
    let line = along(at.1, photo.1, base.height())?;
    let reach = NEUTRAL_SIDE / 2;
    let around = |centre: i32, side: i32| (centre - reach).max(0)..centre.saturating_add(reach + 1).min(side);
    let mut sum = [0.0f64; 3];
    let mut count = 0u32;
    for y in around(line, base.height()) {
        let row = base.get_row(y).map_err(|_| NeutralError::Unreadable)?;
        for x in around(column, base.width()) {
            // `x` is inside the width, whose four bytes a pixel fit the row.
            let pixel = usize::try_from(x)
                .ok()
                .and_then(|x| row.get(x * 4..x * 4 + 4))
                .ok_or(NeutralError::Unreadable)?;
            let alpha = match base.layout() {
                PixelLayout::Bgr32 => u8::MAX,
                PixelLayout::Pbgra32 => pixel[3],
            };
            // A fully transparent pixel has no colour.
            if alpha == 0 {
                continue;
            }
            for (total, &stored) in sum.iter_mut().zip(pixel) {
                let value = if alpha == u8::MAX {
                    stored
                } else {
                    unpremultiply(stored, alpha)
                };
                if value >= CLIPPED {
                    return Err(NeutralError::Clipped);
                }
                *total += srgb_to_linear(f64::from(value) / 255.0);
            }
            count += 1;
        }
    }
    if count == 0 {
        return Err(NeutralError::Unreadable);
    }
    let mean = sum.map(|total| total / f64::from(count));
    let darkest = srgb_to_linear(f64::from(DARKEST) / 255.0);
    // Summing equal values can fall short of the value itself by a rounding step.
    if mean.iter().any(|&channel| channel < darkest * (1.0 - 1e-9)) {
        return Err(NeutralError::TooDark);
    }
    Ok(neutral_balance(mean))
}
