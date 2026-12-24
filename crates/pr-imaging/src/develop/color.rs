//! Saturation and vibrance (Rust-only): applied after the tone tables, on un-premultiplied values. Both act on the distance
//! of a pixel from its grey, so they cannot be one table per channel.

use super::DevelopTone;

/// The factor of the distance from grey, in 1/65536, by the spread `max - min` of a pixel.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ColorTable {
    factor: [i32; 256],
}

impl ColorTable {
    /// `None` when colour stays as it is: always, until saturation and vibrance are rendered.
    pub fn of(_develop: &DevelopTone) -> Option<Self> {
        None
    }

    /// One pixel, blue first.
    pub fn apply(&self, bgr: [u8; 3]) -> [u8; 3] {
        // No table is built yet, so there is nothing to look up.
        let _ = &self.factor;
        bgr
    }
}
