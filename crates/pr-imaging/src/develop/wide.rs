//! The tone stage with room above white (Rust-only: no C# counterpart). A pixel that changes by its place goes from 8-bit
//! to 16-bit encoded values where [`WIDE_WHITE`] is white and four times that fits, then through a [`LocalStage`], then
//! through the [`WideLut`] of the global tone. What a local change lifts over white is therefore not lost before the
//! global tone has had its say. [`super::render::render_look_local`] does this to a picture.
//!
//! The [`WideLut`] is the curve of [`super::lut::ToneLut`] over the whole wide range, with linear interpolation between
//! nodes. Every 8-bit value lands on a node, so a pixel the local stage leaves alone gets the byte the 8-bit table gives.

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

/// A change of pixels that depends on where they are.
pub trait LocalStage: Sync {
    /// The new wide values, blue first, of the pixel whose wide values are `bgr` and that lies at `(x, y)` of the upright
    /// source picture (a whole number is the centre of a pixel). The values are encoded, not premultiplied; a result
    /// above [`WIDE_MAX`] counts as [`WIDE_MAX`]. Called from several threads.
    fn apply(&self, x: f64, y: f64, bgr: [u16; 3]) -> [u16; 3];
}

/// The global tone over the wide range, one curve per channel.
#[derive(Debug, Clone)]
pub struct WideLut {
    /// Blue, green, red: the toned value, `0..=1`, at every node.
    channels: [Vec<f64>; 3],
}

impl WideLut {
    /// The curves of `tone` and the per-channel values of `develop` (both clamped first), as
    /// [`super::lut::ToneLut::from_look`].
    pub fn from_look(tone: &ToneRecipe, develop: &DevelopTone) -> Self {
        let (stops, shape) = look_curves(tone, develop);
        let channels = stops.map(|stop| {
            let gain = stop.exp2();
            (0..NODES)
                .map(|node| {
                    let input = f64::from(node * NODE_STEP) / f64::from(WIDE_WHITE);
                    curve_value(&shape, gain, input)
                })
                .collect::<Vec<f64>>()
        });
        Self { channels }
    }

    /// The 8-bit pixel of the wide values `bgr`, blue first.
    pub fn apply(&self, bgr: [u16; 3]) -> [u8; 3] {
        let [blue, green, red] = &self.channels;
        [level(blue, bgr[0]), level(green, bgr[1]), level(red, bgr[2])]
    }
}

/// `nodes` has [`NODES`] entries.
fn level(nodes: &[f64], value: u16) -> u8 {
    let value = value.min(WIDE_MAX);
    let node = usize::from(value / NODE_STEP);
    let rest = value % NODE_STEP;
    let mut toned = nodes[node];
    // The last node has no rest.
    if rest != 0 {
        toned += (nodes[node + 1] - toned) * f64::from(rest) / f64::from(NODE_STEP);
    }
    // The toned value is in 0..=1, so the conversion cannot truncate.
    (toned * 255.0).round() as u8
}
