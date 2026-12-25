//! Darkening or brightening towards the corners of the cropped and turned frame, the last stage (Rust-only). A stub that
//! changes nothing: lane D3 fills it.

use super::Vignette;

/// What [`VignetteMap::apply`] needs of a [`Vignette`] on a frame of one size.
#[derive(Debug)]
pub struct VignetteMap(());

impl VignetteMap {
    /// Of a `width` x `height` result; `None` when `vignette` changes nothing.
    pub fn of(_vignette: &Vignette, _width: i32, _height: i32) -> Option<Self> {
        None
    }

    /// The opaque, straight pixel at `(x, y)` of the result, blue first.
    pub fn apply(&self, _x: usize, _y: usize, bgr: [u8; 3]) -> [u8; 3] {
        bgr
    }
}
