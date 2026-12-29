//! The tone stage with room above white (Rust-only: no C# counterpart). A pixel that changes by its place goes from 8-bit
//! to 16-bit encoded values where [`WIDE_WHITE`] is white and four times that fits, then through a [`LocalStage`], then
//! through the [`WideLut`] of the global tone. What a local change lifts over white is therefore not lost before the
//! global tone has had its say. [`super::render::render_look_local`] does this to a picture.
//!
//! The [`WideLut`] is the curve of [`super::lut::ToneLut`] over the whole wide range, with linear interpolation between
//! nodes. Every 8-bit value lands on a node, so a pixel the local stage leaves alone gets the byte the 8-bit table gives.
//!
//! Pixels are painted in runs of [`RUN_PIXELS`] at most, each step over the whole run before the next one: such loops use
//! the vector units, one pixel through all steps does not.

use super::lut::{curve_value, look_curves};
use super::{DevelopTone, ToneRecipe};

/// Wide levels of one 8-bit level.
const WIDE_PER_LEVEL: u16 = 64;

/// Encoded white.
pub const WIDE_WHITE: u16 = 255 * WIDE_PER_LEVEL;

/// The largest wide value, four times encoded white.
pub const WIDE_MAX: u16 = 4 * WIDE_WHITE;

/// Wide levels from one node to the next.
const NODE_STEP: u16 = 16;

const NODES: u16 = WIDE_MAX / NODE_STEP + 1;

/// The wide value of an 8-bit value.
pub fn wide_of(value: u8) -> u16 {
    u16::from(value) * WIDE_PER_LEVEL
}

/// The most pixels [`LocalStage::apply_run`] gets at once.
pub const RUN_PIXELS: usize = 64;

/// The wide values of a run of pixels: blue, green, red.
pub type WideRun = [[u16; RUN_PIXELS]; 3];

/// A number of `0..65536` plus this is rounded to a whole one, whose lowest 16 bits hold it as an integer.
pub(super) const NO_FRACTION: f32 = 8_388_608.0;

/// `value.round().clamp(0.0, WIDE_MAX) as u16`, for every number. A call of `round` and a cast of a float would both keep
/// a loop from using the vector units.
#[inline]
pub(super) fn to_wide(value: f32) -> u16 {
    let value = value.clamp(0.0, f32::from(WIDE_MAX));
    // The nearest whole number, and of two the even one: `round` takes the upper one.
    let raised = value + NO_FRACTION;
    let half_below = value - (raised - NO_FRACTION) == 0.5;
    raised.to_bits() as u16 + u16::from(half_below)
}

/// A change of pixels that depends on where they are.
pub trait LocalStage: Sync {
    /// The new wide values, blue first, of the pixel whose wide values are `bgr` and that lies at `(x, y)` of the upright
    /// source picture (a whole number is the centre of a pixel). The values are encoded, not premultiplied; a result
    /// above [`WIDE_MAX`] counts as [`WIDE_MAX`]. Called from several threads.
    fn apply(&self, x: f64, y: f64, bgr: [u16; 3]) -> [u16; 3];

    /// [`LocalStage::apply`] of the pixels at `(x[i], y[i])`, whose values are the first ones of `bgr`: the same values as
    /// one by one. There are at most [`RUN_PIXELS`]; what follows them in `bgr` has no meaning. A fully transparent pixel
    /// may be among them, its result is not used.
    fn apply_run(&self, x: &[f64], y: &[f64], bgr: &mut WideRun) {
        let mut places = [(0.0, 0.0); RUN_PIXELS];
        for ((place, &x), &y) in places.iter_mut().zip(x).zip(y) {
            *place = (x, y);
        }
        change_each(bgr, &places[..x.len()], |bgr, &(x, y)| self.apply(x, y, bgr));
    }
}

/// Changes one pixel of `run` for each of `values`, by it.
#[inline]
pub(super) fn change_each<T>(run: &mut WideRun, values: &[T], change: impl Fn([u16; 3], &T) -> [u16; 3]) {
    let [blue, green, red] = run;
    for (((blue, green), red), value) in blue.iter_mut().zip(green).zip(red).zip(values) {
        [*blue, *green, *red] = change([*blue, *green, *red], value);
    }
}

/// The global tone over the wide range, one curve per channel.
#[derive(Debug, Clone)]
pub struct WideLut {
    /// Blue, green, red: the byte of every value `0..=WIDE_MAX`.
    channels: [Vec<u8>; 3],
}

impl WideLut {
    /// The curves of `tone` and the per-channel values of `develop` (both clamped first), as
    /// [`super::lut::ToneLut::from_look`].
    pub fn from_look(tone: &ToneRecipe, develop: &DevelopTone) -> Self {
        let (stops, shape) = look_curves(tone, develop);
        let gains = stops.map(f64::exp2);
        let mut channels: [Vec<u8>; 3] = Default::default();
        for channel in 0..3 {
            // A channel that gets what an earlier one got has its table.
            let like = (0..channel).find(|&earlier| {
                gains[earlier].to_bits() == gains[channel].to_bits() && shape.same_channel_curve(earlier, channel)
            });
            channels[channel] = match like {
                Some(earlier) => channels[earlier].clone(),
                None => {
                    let nodes: Vec<f64> = (0..NODES)
                        .map(|node| {
                            let input = f64::from(node * NODE_STEP) / f64::from(WIDE_WHITE);
                            curve_value(&shape, channel, gains[channel], input)
                        })
                        .collect();
                    table_of(&nodes)
                }
            };
        }
        Self { channels }
    }

    /// The 8-bit pixel of the wide values `bgr`, blue first.
    #[inline]
    pub fn apply(&self, bgr: [u16; 3]) -> [u8; 3] {
        let [blue, green, red] = &self.channels;
        let level = |table: &[u8], value: u16| table[usize::from(value.min(WIDE_MAX))];
        [level(blue, bgr[0]), level(green, bgr[1]), level(red, bgr[2])]
    }

    /// [`WideLut::apply`] of the first values of `run`, as many as `out` holds.
    pub(super) fn apply_run(&self, run: &WideRun, out: &mut [[u8; 3]]) {
        let [blue, green, red] = run;
        for (((out, &blue), &green), &red) in out.iter_mut().zip(blue).zip(green).zip(red) {
            *out = self.apply([blue, green, red]);
        }
    }
}

/// The byte of every wide value, linear between `nodes`, which has [`NODES`] entries of `0..=1`.
fn table_of(nodes: &[f64]) -> Vec<u8> {
    let mut table = vec![0; usize::from(WIDE_MAX) + 1];
    let last = nodes.len() - 1;
    // The last node has no value after it.
    table[last * usize::from(NODE_STEP)] = to_byte(nodes[last]);
    let steps = table.chunks_exact_mut(usize::from(NODE_STEP));
    for (step, pair) in steps.zip(nodes.windows(2)) {
        for (byte, rest) in step.iter_mut().zip(0..NODE_STEP) {
            *byte = to_byte(pair[0] + (pair[1] - pair[0]) * f64::from(rest) / f64::from(NODE_STEP));
        }
    }
    table
}

/// `(toned * 255.0).round() as u8` for `toned` in `0..=1`, as [`to_wide`] does it.
#[inline]
fn to_byte(toned: f64) -> u8 {
    const NO_FRACTION: f64 = 4_503_599_627_370_496.0;
    let level = toned * 255.0;
    let raised = level + NO_FRACTION;
    let half_below = level - (raised - NO_FRACTION) == 0.5;
    raised.to_bits() as u8 + u8::from(half_below)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_value_is_rounded_to_the_wide_range_as_round_does_it() {
        let rounded = |value: f32| value.round().clamp(0.0, f32::from(WIDE_MAX)) as u16;
        for whole in 0..=WIDE_MAX {
            let half = f32::from(whole) + 0.5;
            for value in [half - 0.5, half.next_down(), half, half.next_up(), -half] {
                assert_eq!(to_wide(value), rounded(value), "{value:?}");
            }
        }
        for value in [f32::MIN, f32::NEG_INFINITY, 1e6, f32::MAX, f32::INFINITY] {
            assert_eq!(to_wide(value), rounded(value), "{value:?}");
        }
    }

    #[test]
    fn a_shared_channel_table_is_the_one_the_channel_would_get_alone() {
        use pr_core::edit::recipe::{Curves, PointCurve};

        let plain = DevelopTone {
            highlights: -40,
            shadows: 30,
            curve: [-10, 0, 10],
            ..DevelopTone::default()
        };
        let point = |y| PointCurve(vec![(0, 0), (128, y), (255, 255)]);
        let curved = DevelopTone {
            curves: Some(std::sync::Arc::new(Curves {
                blue: point(90),
                green: point(150),
                red: point(90),
                ..Curves::default()
            })),
            ..plain.clone()
        };
        for develop in [plain, curved] {
            for (temperature, tint) in [(0, 0), (20, 0), (0, -30), (20, -30)] {
                let tone = ToneRecipe {
                    exposure: 70,
                    temperature,
                    tint,
                    contrast: 15,
                };
                let (stops, shape) = look_curves(&tone, &develop);
                let table = WideLut::from_look(&tone, &develop);
                for (channel, found) in table.channels.iter().enumerate() {
                    let nodes: Vec<f64> = (0..NODES)
                        .map(|node| {
                            let input = f64::from(node * NODE_STEP) / f64::from(WIDE_WHITE);
                            curve_value(&shape, channel, stops[channel].exp2(), input)
                        })
                        .collect();
                    assert!(*found == table_of(&nodes), "{temperature} {tint} channel {channel}");
                }
            }
        }
    }

    #[test]
    fn the_table_is_linear_between_the_nodes_and_rounded() {
        let mut nodes: Vec<f64> = (0..NODES).map(|node| f64::from(node % 97) / 96.0).collect();
        // 76.5 levels: `round` goes up, to an even number it would be down.
        nodes[5] = 0.3;

        let table = table_of(&nodes);

        assert_eq!((table.len(), table[80]), (65_281, 77));
        for (value, &byte) in table.iter().enumerate() {
            let (node, rest) = (value / 16, value % 16);
            let next = nodes.get(node + 1).unwrap_or(&nodes[node]);
            let toned = nodes[node] + (next - nodes[node]) * rest as f64 / 16.0;
            assert_eq!(byte, (toned * 255.0).round() as u8, "{value}");
        }
    }
}
