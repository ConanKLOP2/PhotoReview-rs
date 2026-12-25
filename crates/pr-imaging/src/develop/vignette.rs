//! Darkening or brightening towards the corners of the cropped and turned frame (Rust-only). It is the last stage, after
//! sharpening, and works on un-premultiplied values.
//!
//! The distance `r` from the middle is 0 there and 1 in a corner, and equal `r` is an ellipse of the frame's shape. The
//! change rises smoothly from `rm - hw` to `rm + hw`: the midpoint moves `rm`, the softness (`feather`) widens `hw`.
//! `rm - hw` is never below 0, so the middle never changes. `rm + hw` is not limited to 1: with midpoint and softness
//! high the corner gets less than the full amount.

use super::Vignette;

/// Entries of the strength table, over the squared distance from the middle.
const STEPS: usize = 4096;

/// The squared distance of one axis at the edge of the frame.
const AXIS_ONE: u16 = 32767;

/// What [`VignetteMap::apply`] needs of a [`Vignette`] on a frame of one size.
#[derive(Debug)]
pub struct VignetteMap {
    /// The squared distance from the middle of each column, up to [`AXIS_ONE`].
    across: Vec<u16>,
    /// The same of each row.
    down: Vec<u16>,
    /// The share of the change in 1/65536, by the sum of both distances.
    strength: Box<[i32]>,
    lighten: bool,
}

impl VignetteMap {
    /// Of a `width` x `height` result; `None` when `vignette` changes nothing.
    pub fn of(vignette: &Vignette, width: i32, height: i32) -> Option<Self> {
        let vignette = vignette.clamped();
        let side = |length: i32| u32::try_from(length).ok().filter(|&length| length > 0);
        let (width, height) = (side(width)?, side(height)?);
        if vignette.amount == 0 {
            return None;
        }
        let axis = |length: u32| -> Vec<u16> { (0..length).map(|index| squared_distance(index, length)).collect() };
        Some(Self {
            across: axis(width),
            down: axis(height),
            strength: strengths(vignette),
            lighten: vignette.amount > 0,
        })
    }

    /// The opaque, straight pixel at `(x, y)` of the result, blue first. A position outside the frame is left as it is.
    pub fn apply(&self, x: usize, y: usize, bgr: [u8; 3]) -> [u8; 3] {
        let (Some(&across), Some(&down)) = (self.across.get(x), self.down.get(y)) else {
            return bgr;
        };
        // Two distances of at most `AXIS_ONE` give an index below `STEPS`.
        let Some(&strength) = self.strength.get((usize::from(across) + usize::from(down)) >> 4) else {
            return bgr;
        };
        bgr.map(|colour| {
            // `strength` is at most 65536, so the product fits and the result stays in `0..=255`.
            let value = i32::from(colour);
            let changed = if self.lighten {
                value + (((255 - value) * strength + 32768) >> 16)
            } else {
                value - ((value * strength + 32768) >> 16)
            };
            u8::try_from(changed).unwrap_or(colour)
        })
    }
}

/// The squared distance of the middle of pixel `index` of `length` from the middle of the side, in `0..=AXIS_ONE`.
fn squared_distance(index: u32, length: u32) -> u16 {
    // The square of a long side times `AXIS_ONE` does not fit 64 bits.
    let from_middle = (2 * u128::from(index) + 1).abs_diff(u128::from(length));
    let length = u128::from(length.max(1));
    let squared = from_middle * from_middle * u128::from(AXIS_ONE) / (length * length);
    u16::try_from(squared).map_or(AXIS_ONE, |squared| squared.min(AXIS_ONE))
}

/// The table of a clamped `vignette`.
fn strengths(vignette: Vignette) -> Box<[i32]> {
    let middle = 0.65 + 0.25 * f64::from(vignette.midpoint) / 100.0;
    let half_width = 0.25 + 0.15 * f64::from(vignette.feather) / 100.0;
    let full = f64::from(vignette.amount.abs()) / 100.0 * 65536.0;
    (0..STEPS)
        .map(|index| {
            let r = ((index as f64 + 0.5) / STEPS as f64).sqrt();
            let t = ((r - (middle - half_width)) / (2.0 * half_width)).clamp(0.0, 1.0);
            // In `0..=65536`.
            (t * t * (3.0 - 2.0 * t) * full).round() as i32
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::squared_distance;

    #[test]
    fn the_distance_of_a_very_long_side_does_not_overflow() {
        let width = u32::try_from(i32::MAX / 4).expect("width");
        assert_eq!(squared_distance(0, width), 32766);
        assert_eq!(squared_distance(width - 1, width), 32766);
        assert_eq!(squared_distance(width / 2, width), 0);
        assert_eq!(squared_distance(0, 1), 0);
    }
}
