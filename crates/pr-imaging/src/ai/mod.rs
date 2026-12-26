//! Pure picture steps before and after the local models (Rust-only): the tensor a model reads, its answer turned into a
//! mask, the removal of painted areas and the noise reduction of sensor data. No model, no I/O. Every long loop looks at the [`CancelToken`] it is given.
//!
//! [`CancelToken`]: pr_core::sync::CancelToken

use std::fmt;

use pr_core::sync::Canceled;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError};

pub mod base_file;
pub mod holes;
pub mod input;
pub mod noise;
pub mod refine;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StepError {
    Canceled,
    Picture(PixelBufferError),
    /// A size, a setting or the length of a buffer does not fit.
    Shape,
    /// A model answered NaN or infinity.
    NotFinite,
    /// A removal would leave the model nothing to look at.
    CoversEverything,
    /// The painted area is in more pieces than one removal takes.
    TooManyParts,
}

impl fmt::Display for StepError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canceled => f.write_str("operation canceled"),
            Self::Picture(e) => e.fmt(f),
            Self::Shape => f.write_str("sizes do not fit"),
            Self::NotFinite => f.write_str("the model answered a value that is not a number"),
            Self::CoversEverything => f.write_str("the painted area leaves nothing to fill from"),
            Self::TooManyParts => f.write_str("the painted area has too many pieces"),
        }
    }
}

impl std::error::Error for StepError {}

impl From<Canceled> for StepError {
    fn from(_: Canceled) -> Self {
        Self::Canceled
    }
}

impl From<PixelBufferError> for StepError {
    fn from(error: PixelBufferError) -> Self {
        Self::Picture(error)
    }
}

/// A rectangle of pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rect {
    pub x: usize,
    pub y: usize,
    pub width: usize,
    pub height: usize,
}

/// Width, height and the BGRX bytes of a picture.
fn pixels(picture: &PixelBuffer) -> Result<(usize, usize, &[u8]), StepError> {
    let width = usize::try_from(picture.width()).map_err(|_| StepError::Shape)?;
    let height = usize::try_from(picture.height()).map_err(|_| StepError::Shape)?;
    let bytes = picture.bytes()?;
    let expected = width
        .checked_mul(height)
        .and_then(|n| n.checked_mul(BYTES_PER_PIXEL as usize));
    if expected != Some(bytes.len()) {
        return Err(StepError::Shape);
    }
    Ok((width, height, bytes))
}
