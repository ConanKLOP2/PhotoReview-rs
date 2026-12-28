//! Rust-only (no C# counterpart): colour calibration of the three primaries and the tint of the shadows, an own
//! approximation. It is the first colour step of a pixel, on un-premultiplied values.
//!
//! In linear light a 3x3 matrix says what each primary becomes. A hue value mixes up to 0.3 of a neighbouring primary
//! into its column (positive: red towards yellow, green towards cyan, blue towards magenta), a saturation value moves
//! the column away from or towards its luminance by up to a half. Each diagonal entry then takes up what its row lacks
//! of 1, so a grey stays the same grey. Dividing a row by its sum would do that too, but that sum reaches 0 within the
//! range of the values.
//!
//! The shadow tint then scales green by the 8-bit luma of the pixel; from luma 128 up it changes nothing.
//!
//! All tables hold integers, so the bytes do not depend on how the rows are split between threads.

use std::sync::LazyLock;

use pr_core::edit::recipe::Calibration;

use super::lut::{linear_to_srgb, srgb_to_linear};

/// A matrix entry of 1.
const ONE: i32 = 1 << 14;

/// The share of a neighbouring primary that a hue value of 100 mixes in.
const HUE_MIX: f64 = 0.3;

/// What a saturation value of 100 adds to the distance of a primary from its luminance.
const SATURATION_REACH: f64 = 0.5;

/// The share of green that a shadow tint of 100 takes from black.
const TINT_REACH: f64 = 0.15;

/// The luma from which the shadow tint changes nothing.
const TINT_END: f64 = 128.0;

/// Linear light, `0..=65535`, of every sRGB value.
static LINEAR: LazyLock<[u16; 256]> = LazyLock::new(|| {
    // Every value is in 0..=65535 after rounding, so the conversion cannot truncate.
    std::array::from_fn(|value| (srgb_to_linear(value as f64 / 255.0) * 65_535.0).round() as u16)
});

/// The sRGB value of every linear light `0..=65535`: it gives back each value of [`LINEAR`].
static ENCODED: LazyLock<Vec<u8>> = LazyLock::new(|| {
    (0..=u16::MAX)
        // In 0..=255 after rounding.
        .map(|value| (linear_to_srgb(f64::from(value) / 65_535.0) * 255.0).round() as u8)
        .collect()
});

/// What [`CalibrationTable::apply`] needs of a [`Calibration`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CalibrationTable {
    /// Rows and columns are red, green, blue, in 1/16384; every row sums to [`ONE`].
    matrix: [[i32; 3]; 3],
    /// The factor of green by the luma of a pixel, in 1/65536.
    shadow: [i32; 256],
}

impl CalibrationTable {
    /// The table of `calibration` (clamped first), or `None` when it changes nothing.
    pub fn of(calibration: &Calibration) -> Option<Self> {
        let calibration = calibration.clamped();
        if calibration.is_neutral() {
            return None;
        }
        let columns: [[f64; 3]; 3] = [
            primary(0, calibration.red_hue, calibration.red_saturation),
            primary(1, calibration.green_hue, calibration.green_saturation),
            primary(2, calibration.blue_hue, calibration.blue_saturation),
        ];
        let matrix = std::array::from_fn(|row| {
            // Every entry is within a few units of `ONE`.
            let mut entries: [i32; 3] =
                std::array::from_fn(|column| (columns[column][row] * f64::from(ONE)).round() as i32);
            // In integers, so that the rounding of the others cannot move a grey.
            entries[row] = 0;
            entries[row] = ONE - entries.iter().sum::<i32>();
            entries
        });
        let tint = f64::from(calibration.shadow_tint) / 100.0 * TINT_REACH;
        let shadow = std::array::from_fn(|luma| {
            let weight = (1.0 - luma as f64 / TINT_END).max(0.0);
            // Within `65536 * (1 +- TINT_REACH)`.
            ((1.0 - tint * weight * weight) * 65_536.0).round() as i32
        });
        Some(Self { matrix, shadow })
    }

    /// One opaque (or un-premultiplied) pixel, blue first.
    pub fn apply(&self, bgr: [u8; 3]) -> [u8; 3] {
        let linear: &[u16; 256] = &LINEAR;
        let encoded: &[u8] = &ENCODED;
        let [blue, green, red] = bgr.map(|value| i64::from(linear[usize::from(value)]));
        let [red, green, blue] = self.matrix.map(|[from_red, from_green, from_blue]| {
            let sum = i64::from(from_red) * red + i64::from(from_green) * green + i64::from(from_blue) * blue;
            let moved = (sum + i64::from(ONE / 2)) >> 14;
            // Clamped to the indexes of the table, which has one entry for each.
            encoded[moved.clamp(0, i64::from(u16::MAX)) as usize]
        });
        // Rec. 709 weights in 1/256, as the saturation: at most 255.
        let luma = (54 * u32::from(red) + 183 * u32::from(green) + 19 * u32::from(blue) + 128) >> 8;
        let tinted = (i32::from(green) * self.shadow[(luma & 255) as usize] + (1 << 15)) >> 16;
        [blue, u8::try_from(tinted.clamp(0, 255)).unwrap_or(u8::MAX), red]
    }
}

/// What the primary `own` (0 red, 1 green, 2 blue) becomes: its red, green and blue in linear light.
fn primary(own: usize, hue: i8, saturation: i8) -> [f64; 3] {
    let mix = f64::from(hue).abs() / 100.0 * HUE_MIX;
    let neighbour = if hue > 0 { (own + 1) % 3 } else { (own + 2) % 3 };
    let mut colour = [0.0; 3];
    colour[own] = 1.0 - mix;
    colour[neighbour] = mix;
    let grey = 0.2126 * colour[0] + 0.7152 * colour[1] + 0.0722 * colour[2];
    let factor = 1.0 + f64::from(saturation) / 100.0 * SATURATION_REACH;
    colour.map(|channel| grey + (channel - grey) * factor)
}
