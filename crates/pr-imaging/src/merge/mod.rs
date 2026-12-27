//! Exposure fusion of several shots of one scene (Rust-only: no C# counterpart). It reads the sources only, and the same
//! pixels give the same bytes.
//!
//! Alignment: [`gray`] makes the luma planes, [`features`] finds and matches corners, [`align`] fits the homography that
//! carries a point of the reference frame to the same point of another frame (single-threaded). Blending: [`warp`] finds
//! what all frames cover and resamples them, [`fusion`] blends them, leaving out on request what [`deghost`] finds
//! moving. [`plan`] says how large a result fits the memory.
//!
//! Panorama: [`pano_geometry`] places the photos of one row on a cylinder, [`gain`] matches their brightness,
//! [`compose`] puts them on one canvas and trims it, cutting each against the others along [`seam`].

pub mod align;
pub mod compose;
pub mod deghost;
pub mod features;
pub mod fusion;
pub mod gain;
pub mod gray;
pub mod pano_geometry;
pub mod plan;
mod pyramid;
pub mod radiance;
pub mod seam;
pub mod warp;

use std::fmt;

use crate::pixels::PixelBufferError;

/// Why a frame could not be analysed or aligned.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AlignError {
    Pixels(PixelBufferError),
    /// A working buffer could not be allocated.
    OutOfMemory,
    /// Too few matched points agree on one motion (see [`align::accepts`]), or those that do cover too little of the
    /// frame (see [`align::spreads`]).
    TooFewMatches {
        inliers: usize,
        matches: usize,
    },
    /// The fitted motion is not one a slightly turned camera makes (see [`align::near_rotation`]).
    NotARotation,
}

impl fmt::Display for AlignError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pixels(error) => error.fmt(f),
            Self::OutOfMemory => f.write_str("There is not enough memory to align the photos."),
            Self::TooFewMatches { inliers, matches } => {
                write!(
                    f,
                    "The photos do not overlap enough: {inliers} of {matches} matches agree."
                )
            }
            Self::NotARotation => f.write_str("The photos differ by more than a small camera movement."),
        }
    }
}

impl std::error::Error for AlignError {}

impl From<PixelBufferError> for AlignError {
    fn from(error: PixelBufferError) -> Self {
        Self::Pixels(error)
    }
}

/// `len` copies of `value`; an allocation failure is an error, not an abort.
fn filled<T: Clone>(len: usize, value: T) -> Result<Vec<T>, AlignError> {
    let mut items = Vec::new();
    items.try_reserve_exact(len).map_err(|_| AlignError::OutOfMemory)?;
    items.resize(len, value);
    Ok(items)
}

/// SplitMix64: the fixed generator of the descriptor pattern and of RANSAC.
struct Rng(u64);

impl Rng {
    /// A number below `bound` (0 when `bound` is 0).
    fn below(&mut self, bound: usize) -> usize {
        // Wrapping is the definition of SplitMix64.
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        // The remainder is below `bound`, so it fits `usize`.
        (z % (bound.max(1) as u64)) as usize
    }
}
