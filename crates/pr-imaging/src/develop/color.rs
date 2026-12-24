//! Saturation and vibrance (Rust-only): applied after the tone tables, on un-premultiplied values. Both act on the distance
//! of a pixel from its grey, so they cannot be one table per channel.

use super::DevelopTone;

/// The factor of the distance from grey, in 1/65536, by the spread `max - min` of a pixel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorTable {
    factor: [i32; 256],
}

/// A factor that changes nothing.
const ONE: i64 = 1 << 16;

impl ColorTable {
    /// The table of the saturation and vibrance of `develop` (clamped first), or `None` when colour stays as it is.
    ///
    /// Saturation scales every pixel alike; vibrance adds to it by how pale the pixel is, so strong colours move little.
    pub fn of(develop: &DevelopTone) -> Option<Self> {
        let develop = develop.clamped();
        if develop.saturation == 0 && develop.vibrance == 0 {
            return None;
        }
        let saturation = i64::from(develop.saturation);
        let vibrance = i64::from(develop.vibrance);
        // `scaled` is the factor in 1/25500: at most 3 * 25500 with both values at their limits.
        let unit = 100 * 255;
        let mut factor = [0; 256];
        for (slot, spread) in factor.iter_mut().zip(0..=u8::MAX) {
            let scaled = ((100 + saturation) * 255 + vibrance * (255 - i64::from(spread))).max(0);
            let fixed = (scaled * ONE + unit / 2) / unit;
            *slot = i32::try_from(fixed).unwrap_or(i32::MAX);
        }
        Some(Self { factor })
    }

    /// One opaque (or un-premultiplied) pixel, blue first. A grey pixel stays as it is.
    pub fn apply(&self, bgr: [u8; 3]) -> [u8; 3] {
        let [blue, green, red] = bgr;
        // Rec. 709 weights in 1/256; they sum to 256, so the grey of a grey pixel is itself.
        let grey = (54 * i32::from(red) + 183 * i32::from(green) + 19 * i32::from(blue) + 128) >> 8;
        let spread = blue.max(green).max(red) - blue.min(green).min(red);
        let factor = self.factor[usize::from(spread)];
        bgr.map(|channel| {
            // At most 255 * 3 * 65536, far inside `i32`.
            let moved = grey + (((i32::from(channel) - grey) * factor + (1 << 15)) >> 16);
            u8::try_from(moved.clamp(0, 255)).unwrap_or(u8::MAX)
        })
    }
}
