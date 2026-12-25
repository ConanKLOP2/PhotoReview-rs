//! The colour mixer (hue, saturation and luminance per colour range), between the tone tables and the saturation
//! (Rust-only). A stub that changes nothing: lane D2 fills it.

use super::ColorMix;

/// What [`MixTable::apply`] needs of a [`ColorMix`].
#[derive(Debug)]
pub struct MixTable(());

impl MixTable {
    /// `None` when `mix` changes nothing.
    pub fn of(_mix: &ColorMix) -> Option<Self> {
        None
    }

    /// One opaque, straight pixel, blue first.
    pub fn apply(&self, bgr: [u8; 3]) -> [u8; 3] {
        bgr
    }
}
