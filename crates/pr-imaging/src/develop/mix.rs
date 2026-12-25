//! The colour mixer (hue, saturation and luminance per colour range), between the tone tables and the saturation
//! (Rust-only). Integers per pixel and one small table over the hue.
//!
//! Eight ranges have their centres on the hue circle; between two neighbouring centres their values are blended with
//! weights that sum to 1, so at most two ranges act on a pixel. A grey pixel has no hue and never changes.
//!
//! - Brightness may change when a hue is turned: pure red at hue +100 goes from a grey of 54 to 111.
//! - Two neighbouring ranges pulled hard against each other can fold hues into each other, but stay continuous.
//! - The mix runs before vibrance and saturation, so saturation -100 with luminance values is a black and white mixer.

use super::{COLOR_BANDS, ColorMix};

/// One turn of the hue circle: 256 units for 60 degrees.
const TURN: i32 = 1536;

/// The hue of each range, in the order of the arrays of [`ColorMix`].
const CENTRES: [i32; COLOR_BANDS] = [0, 128, 256, 512, 768, 1024, 1152, 1280];

/// The saturation factor that changes nothing, in 1/65536.
const ONE: i32 = 1 << 16;

/// The furthest a hue value of 100 turns a hue, in hue units (18.75 degrees).
const HUE_REACH: f64 = 80.0;

/// A luminance value of 100 in 1/32768: half the way to white or black.
const LUMINANCE_REACH: f64 = 16384.0;

/// The spread `max - min` from which the luminance acts in full.
const GATE_SPREAD: u8 = 64;

/// What [`MixTable::apply`] needs of a [`ColorMix`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MixTable {
    /// One entry per hue unit, [`TURN`] in all.
    by_hue: Box<[HueEntry]>,
    /// The share of the luminance change by the spread of a pixel, in 1/32768: it lets nearly grey pixels rise from 0.
    gate: [i32; 256],
}

/// What happens to the pixels of one hue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct HueEntry {
    /// In hue units.
    shift: i32,
    /// In 1/65536.
    saturation: i32,
    /// In 1/32768.
    luminance: i32,
}

impl HueEntry {
    const NEUTRAL: Self = Self {
        shift: 0,
        saturation: ONE,
        luminance: 0,
    };
}

impl MixTable {
    /// `None` when `mix` changes nothing.
    pub fn of(mix: &ColorMix) -> Option<Self> {
        let mix = mix.clamped();
        if mix.is_neutral() {
            return None;
        }
        let ends = CENTRES.into_iter().skip(1).chain([TURN]);
        let by_hue = CENTRES
            .into_iter()
            .zip(ends)
            .enumerate()
            .flat_map(|(range, (start, end))| {
                let next = (range + 1) % COLOR_BANDS;
                (start..end).map(move |hue| {
                    let u = f64::from(hue - start) / f64::from(end - start);
                    let weight = u * u * (3.0 - 2.0 * u);
                    let blend = |values: &[i8; COLOR_BANDS]| {
                        let (from, to) = (f64::from(values[range]), f64::from(values[next]));
                        from + (to - from) * weight
                    };
                    // Every value is far inside `i32`: rounded once, nothing is cut off.
                    HueEntry {
                        shift: (HUE_REACH * blend(&mix.hue) / 100.0).round() as i32,
                        saturation: (f64::from(ONE) * (100.0 + blend(&mix.saturation)) / 100.0).round() as i32,
                        luminance: (LUMINANCE_REACH * blend(&mix.luminance) / 100.0).round() as i32,
                    }
                })
            })
            .collect();
        let mut gate = [0; 256];
        for (slot, spread) in gate.iter_mut().zip(0..=u8::MAX) {
            let t = f64::from(spread.min(GATE_SPREAD)) / f64::from(GATE_SPREAD);
            // At most 32768.
            *slot = (32768.0 * t * t * (3.0 - 2.0 * t)).round() as i32;
        }
        Some(Self { by_hue, gate })
    }

    /// One opaque, straight pixel, blue first. A grey pixel stays as it is.
    pub fn apply(&self, bgr: [u8; 3]) -> [u8; 3] {
        let [blue, green, red] = bgr.map(i32::from);
        let max = red.max(green).max(blue);
        let min = red.min(green).min(blue);
        let spread = max - min;
        if spread == 0 {
            return bgr;
        }
        let hue = hue_of([red, green, blue], max, spread);
        // `hue` is in `0..TURN` and `spread` in `1..=255`, so both look-ups hit.
        let entry = self.by_hue[usize::try_from(hue).unwrap_or(0)];
        if entry == HueEntry::NEUTRAL {
            return bgr;
        }
        let mut rgb = [red, green, blue];
        if entry.shift != 0 {
            rgb = rebuild((hue + entry.shift).rem_euclid(TURN), max, min);
        }
        // The largest product here and below is 255 * 2 * 65536, inside `i32`.
        if entry.saturation != ONE {
            let [r, g, b] = rgb;
            let grey = (54 * r + 183 * g + 19 * b + 128) >> 8;
            rgb = rgb.map(|channel| (grey + (((channel - grey) * entry.saturation + (1 << 15)) >> 16)).clamp(0, 255));
        }
        if entry.luminance != 0 {
            // The spread of the input pixel.
            let gate = self.gate[usize::try_from(spread).unwrap_or(0)];
            let k = (entry.luminance * gate + (1 << 14)) >> 15;
            rgb = rgb.map(|channel| {
                if k >= 0 {
                    channel + (((255 - channel) * k + (1 << 14)) >> 15)
                } else {
                    channel - ((channel * -k + (1 << 14)) >> 15)
                }
            });
        }
        let [r, g, b] = rgb;
        [b, g, r].map(|channel| u8::try_from(channel).unwrap_or(u8::MAX))
    }
}

/// The hue, `0..TURN`, of a pixel whose largest channel is `max` and whose `spread` (`max - min`) is above 0.
fn hue_of([red, green, blue]: [i32; 3], max: i32, spread: i32) -> i32 {
    let (start, difference) = if max == red {
        (0, green - blue)
    } else if max == green {
        (512, blue - red)
    } else {
        (1024, red - green)
    };
    (start + (512 * difference + spread).div_euclid(2 * spread)).rem_euclid(TURN)
}

/// Red, green and blue of the colour of `hue` (`0..TURN`) with these largest and smallest channels.
fn rebuild(hue: i32, max: i32, min: i32) -> [i32; 3] {
    let x = ((max - min) * (hue & 255) + 128) >> 8;
    match hue >> 8 {
        0 => [max, min + x, min],
        1 => [max - x, max, min],
        2 => [min, max, min + x],
        3 => [min, max - x, max],
        4 => [min + x, min, max],
        _ => [max, min, max - x],
    }
}

#[cfg(test)]
mod tests {
    use super::{hue_of, rebuild};

    #[test]
    fn a_colour_split_into_hue_and_extremes_is_rebuilt_as_it_was() {
        for red in (0..=255).step_by(5) {
            for green in (0..=255).step_by(5) {
                for blue in (0..=255).step_by(5) {
                    let rgb: [i32; 3] = [red, green, blue];
                    let max = red.max(green).max(blue);
                    let min = red.min(green).min(blue);
                    if max > min {
                        assert_eq!(rebuild(hue_of(rgb, max, max - min), max, min), rgb);
                    }
                }
            }
        }
    }

    #[test]
    fn one_range_at_its_limit_never_turns_hues_backwards() {
        use super::{ColorMix, MixTable, TURN};
        for range in 0..super::COLOR_BANDS {
            for value in [100, -100] {
                let mut mix = ColorMix::default();
                mix.hue[range] = value;
                let table = MixTable::of(&mix).expect("table");
                let turned: Vec<i32> = (0..TURN)
                    .zip(table.by_hue.iter())
                    .map(|(hue, entry)| hue + entry.shift)
                    .collect();
                assert_eq!(turned.len(), table.by_hue.len());
                assert!(turned.windows(2).all(|pair| pair[0] <= pair[1]), "{range} {value}");
                // Round the end.
                assert!(turned[turned.len() - 1] <= turned[0] + TURN, "{range} {value}");
            }
        }
    }
}
