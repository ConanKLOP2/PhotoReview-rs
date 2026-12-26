//! Colour grading (Rust-only): a tint and a lightness for shadows, midtones, highlights and the whole picture, applied
//! after vibrance and saturation, on un-premultiplied values. The offsets depend on the grey of a pixel alone, so the
//! screen and the export agree at every size.
//!
//! With `L` the grey in `0..=1` and `q = L^(2^(-balance / 100))`, shadows weigh `(1 - q)^p`, highlights `q^p` and
//! midtones what is left, where `p` runs from 6 at blending 0 to 2 at blending 100. A tint is the colour of its hue less
//! its own grey, so it moves no brightness; the offsets fade to nothing towards black and white, which never change.
//!
//! The constants are part of what a stored recipe looks like: changing one after its release needs a new process number.

use super::{GRADING_RANGES, Grading};

/// How far a saturation of 100 takes a channel from its grey, as a share of the difference between the two.
const CHROMA_REACH: f64 = 0.25;

/// How far a luminance of 100 moves a middle grey, as a share of the range.
const LIGHT_REACH: f64 = 0.2;

/// What is added to the channels of a pixel, blue first, by its grey.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GradeTable {
    offset: [[i16; 3]; 256],
}

impl GradeTable {
    /// The table of `grading` (clamped first), or `None` without a saturation and a luminance.
    pub fn of(grading: &Grading) -> Option<Self> {
        let grading = grading.clamped();
        if !grading.changes_pixels() {
            return None;
        }
        // Red, green and blue of the tint of each range.
        let tints: [[f64; 3]; GRADING_RANGES] =
            std::array::from_fn(|range| tint(grading.hue[range], grading.saturation[range]));
        let mut offset = [[0; 3]; 256];
        for (slot, level) in offset.iter_mut().zip(0..=u8::MAX) {
            let [shadows, midtones, highlights] = range_weights(&grading, level);
            let weights = [shadows, midtones, highlights, 1.0];
            let light: f64 = weights
                .iter()
                .zip(grading.luminance)
                .map(|(weight, luminance)| weight * f64::from(luminance) / 100.0)
                .sum();
            let light = light.clamp(-1.0, 1.0) * LIGHT_REACH;
            let l = f64::from(level) / 255.0;
            let gate = 4.0 * l * (1.0 - l);
            let [red, green, blue] = std::array::from_fn(|channel| {
                let colour: f64 = weights
                    .iter()
                    .zip(&tints)
                    .map(|(weight, tint)| weight * tint[channel])
                    .sum();
                // Far inside `i16`: the gate, the tints and the light together stay below 1.
                (255.0 * gate * (colour + light)).round() as i16
            });
            *slot = [blue, green, red];
        }
        Some(Self { offset })
    }

    /// One opaque (or un-premultiplied) pixel, blue first.
    pub fn apply(&self, bgr: [u8; 3]) -> [u8; 3] {
        let [blue, green, red] = bgr.map(u32::from);
        // Rec. 709 weights in 1/256, as the saturation: at most 255.
        let grey = (54 * red + 183 * green + 19 * blue + 128) >> 8;
        let offset = self.offset[(grey & 255) as usize];
        std::array::from_fn(|channel| {
            let moved = (i16::from(bgr[channel]) + offset[channel]).clamp(0, 255);
            u8::try_from(moved).unwrap_or(u8::MAX)
        })
    }
}

/// The weights of shadows, midtones and highlights at the grey `level`; they sum to 1.
pub fn range_weights(grading: &Grading, level: u8) -> [f64; 3] {
    let grading = grading.clamped();
    let exponent = (-f64::from(grading.balance) / 100.0).exp2();
    let blending = f64::from(grading.blending) + 50.0;
    let power = 2.0 + 4.0 * (1.0 - blending / 100.0);
    let q = (f64::from(level) / 255.0).powf(exponent);
    let shadows = (1.0 - q).powf(power);
    let highlights = q.powf(power);
    [shadows, 1.0 - shadows - highlights, highlights]
}

/// Red, green and blue that the tint of `hue` (`0..360`) at `saturation` (`0..=100`) adds; their grey is 0.
fn tint(hue: i16, saturation: i8) -> [f64; 3] {
    let sector = f64::from(hue) / 60.0;
    let x = 1.0 - (sector % 2.0 - 1.0).abs();
    // The colour of the hue at full saturation and value.
    let colour = match hue / 60 {
        0 => [1.0, x, 0.0],
        1 => [x, 1.0, 0.0],
        2 => [0.0, 1.0, x],
        3 => [0.0, x, 1.0],
        4 => [x, 0.0, 1.0],
        _ => [1.0, 0.0, x],
    };
    let [red, green, blue] = colour;
    let grey = (54.0 * red + 183.0 * green + 19.0 * blue) / 256.0;
    let amount = f64::from(saturation) / 100.0 * CHROMA_REACH;
    colour.map(|channel| (channel - grey) * amount)
}
