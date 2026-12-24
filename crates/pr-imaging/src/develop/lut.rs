//! The per-channel lookup tables of a [`ToneRecipe`] (Rust-only, `docs/LIGHTROOM-PLAN.md` E2).
//!
//! Every adjustment acts on one channel at a time, so a table of 256 entries per channel is exact. For an input value `v`:
//! sRGB to linear; multiply by `2^exposure` and by the white balance gain of the channel; clip to `0..=1`; linear to sRGB;
//! contrast `(s - 0.5) * (1 + contrast / 100) + 0.5`; clip; round. Each step is non-decreasing, so a table is monotonic.
//!
//! White balance gains: red `2^(temperature / 100 * 0.5)`, blue `2^(-temperature / 100 * 0.5)`, green
//! `2^(-tint / 100 * 0.3)`. They are a visual scale for a quick edit, not a colour temperature in Kelvin.

use super::{DevelopTone, ToneRecipe};

/// EV of red (and the opposite of blue) at `temperature = 100`.
const TEMPERATURE_EV: f64 = 0.5;

/// EV of green (negated) at `tint = 100`.
const TINT_EV: f64 = 0.3;

/// One 256-entry table per channel, in memory order of a BGRA pixel: blue, green, red.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToneLut {
    pub blue: [u8; 256],
    pub green: [u8; 256],
    pub red: [u8; 256],
}

impl ToneLut {
    /// The table that changes nothing.
    pub fn identity() -> Self {
        let table = identity_table();
        Self {
            blue: table,
            green: table,
            red: table,
        }
    }

    /// The tables of `recipe` (clamped first).
    pub fn from_recipe(recipe: &ToneRecipe) -> Self {
        let recipe = recipe.clamped();
        if recipe.is_neutral() {
            return Self::identity();
        }
        let exposure = f64::from(recipe.exposure) / 100.0;
        let warm = f64::from(recipe.temperature) / 100.0 * TEMPERATURE_EV;
        let tint = f64::from(recipe.tint) / 100.0 * TINT_EV;
        let slope = 1.0 + f64::from(recipe.contrast) / 100.0;
        Self {
            blue: channel_table(exposure - warm, slope),
            green: channel_table(exposure - tint, slope),
            red: channel_table(exposure + warm, slope),
        }
    }

    /// The tables of a whole tone: `tone` and the light and curve values of `develop`, which change nothing yet.
    pub fn from_look(tone: &ToneRecipe, _develop: &DevelopTone) -> Self {
        Self::from_recipe(tone)
    }

    /// Every table maps each value to itself.
    pub fn is_identity(&self) -> bool {
        let table = identity_table();
        self.blue == table && self.green == table && self.red == table
    }
}

/// The tone curve as the tables and the graph use it: the output, `0..=1`, at the input level of each index. The values
/// of `curve` change nothing yet.
pub fn curve_points(_curve: [i32; 3]) -> [f32; 256] {
    let mut points = [0.0f32; 256];
    for (slot, level) in points.iter_mut().zip(0..=u8::MAX) {
        *slot = f32::from(level) / 255.0;
    }
    points
}

fn identity_table() -> [u8; 256] {
    let mut table = [0u8; 256];
    for (slot, value) in table.iter_mut().zip(0..=u8::MAX) {
        *slot = value;
    }
    table
}

/// `stops` is the total gain in EV for the channel (exposure plus white balance).
fn channel_table(stops: f64, slope: f64) -> [u8; 256] {
    let gain = stops.exp2();
    let mut table = [0u8; 256];
    for (slot, input) in table.iter_mut().zip(0..=u8::MAX) {
        let linear = srgb_to_linear(f64::from(input) / 255.0) * gain;
        let encoded = linear_to_srgb(linear.clamp(0.0, 1.0));
        let contrasted = ((encoded - 0.5) * slope + 0.5).clamp(0.0, 1.0);
        // `contrasted` is in 0..=1, so the rounded value is in 0..=255 and the conversion cannot truncate.
        *slot = (contrasted * 255.0).round() as u8;
    }
    table
}

fn srgb_to_linear(value: f64) -> f64 {
    if value <= 0.040_45 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn linear_to_srgb(value: f64) -> f64 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}
