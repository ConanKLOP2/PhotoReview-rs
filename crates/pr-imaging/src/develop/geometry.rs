//! Straighten and quarter turns (Rust-only). Straighten and turns do not change the pixels yet: these are the places the
//! renderer and [`Look::size`](super::Look::size) ask.

use crate::pixels::{PixelBuffer, PixelBufferError};

use super::{CropRect, Geometry};

/// The size of the largest upright rectangle of the photo's own ratio inside a `width` x `height` photo turned by
/// `hundredths` of a degree.
pub fn straightened_size(width: i32, height: i32, _hundredths: i32) -> (i32, i32) {
    (width, height)
}

/// The size after `turns` quarter turns.
pub(super) fn turned_size(width: i32, height: i32, _turns: i32) -> (i32, i32) {
    (width, height)
}

/// A new buffer of the pixels of `rect` (inside the straightened photo), turned.
pub(super) fn reshape(src: &PixelBuffer, rect: CropRect, _geometry: Geometry) -> Result<PixelBuffer, PixelBufferError> {
    super::render::copy_region(src, rect)
}
