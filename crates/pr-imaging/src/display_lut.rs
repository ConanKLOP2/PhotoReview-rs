//! Rust-only (no C# counterpart): the lookup table from photo colours to a display or proof profile.
//!
//! A cube of `size` points per axis, four bytes per point in B, G, R, A order (the texel order of a BGRA 3D
//! texture, A always 255). Red changes fastest: the point `(r, g, b)` is at `((b * size + g) * size + r) * 4`, so
//! a 3D texture takes red as x, green as y and blue as z. Point `i` of an axis stands for the input `i / (size - 1)`.

use std::sync::Arc;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DisplayLut {
    size: usize,
    bgra: Arc<[u8]>,
}

impl DisplayLut {
    /// The largest cube accepted.
    pub const MAX_SIZE: usize = 256;

    /// The table of `rgb` outputs, listed with red changing fastest. `None` unless `size` is 2 to
    /// [`Self::MAX_SIZE`] and there are `size`³ entries.
    pub fn from_rgb(size: usize, rgb: &[[u8; 3]]) -> Option<Self> {
        if !(2..=Self::MAX_SIZE).contains(&size) || size.checked_pow(3) != Some(rgb.len()) {
            return None;
        }
        let bgra = rgb.iter().flat_map(|&[r, g, b]| [b, g, r, 255]).collect();
        Some(Self { size, bgra })
    }

    /// Points per axis.
    pub fn size(&self) -> usize {
        self.size
    }

    /// The texture data.
    pub fn bgra(&self) -> &Arc<[u8]> {
        &self.bgra
    }

    /// The output of the point `(r, g, b)`, each below [`Self::size`], as R, G, B.
    fn node(&self, r: usize, g: usize, b: usize) -> [u8; 3] {
        let at = ((b * self.size + g) * self.size + r) * 4;
        [self.bgra[at + 2], self.bgra[at + 1], self.bgra[at]]
    }

    /// `rgb` through the table with trilinear interpolation: the CPU reference of what the GPU draws.
    pub fn apply(&self, rgb: [u8; 3]) -> [u8; 3] {
        let last = self.size - 1;
        let axis = rgb.map(|value| {
            let position = f32::from(value) * last as f32 / 255.0;
            let low = (position as usize).min(last - 1);
            (low, position - low as f32)
        });
        let mut sum = [0.0_f32; 3];
        for corner in 0..8_usize {
            let step = [corner & 1, (corner >> 1) & 1, (corner >> 2) & 1];
            let weight: f32 = axis
                .iter()
                .zip(step)
                .map(|(&(_, part), upper)| if upper == 1 { part } else { 1.0 - part })
                .product();
            let node = self.node(axis[0].0 + step[0], axis[1].0 + step[1], axis[2].0 + step[2]);
            for (total, value) in sum.iter_mut().zip(node) {
                *total += weight * f32::from(value);
            }
        }
        sum.map(|total| total.round().clamp(0.0, 255.0) as u8)
    }
}
