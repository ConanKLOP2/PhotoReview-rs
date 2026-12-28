//! Rust-only (no C# counterpart): colour management with Little CMS. It computes how the sRGB picture must be
//! changed for a monitor profile and for a soft proof, as one [`DisplayLut`](pr_imaging::display_lut::DisplayLut)
//! that the GPU applies while drawing.
//!
//! The source is always the decoded picture, sRGB with 8 bits, so a colour outside sRGB cannot be shown, even when
//! the printer or the monitor has it.
//!
//! Everything here reads files or computes for a while: call it from a worker.

mod build;
pub mod profiles;

use std::error::Error;
use std::fmt;
use std::io;

pub use build::{ProofSpec, WARNING_RGB, build_proof, build_screen};

/// Why a profile cannot be used.
#[derive(Debug)]
pub enum ColourError {
    Unreadable(io::Error),
    /// Above [`profiles::MAX_PROFILE_BYTES`].
    TooLarge,
    /// Not an ICC profile, cut short, or without what a conversion needs.
    Damaged,
    /// Neither a display nor an output profile.
    WrongClass,
    /// Not RGB, CMYK or grey, or not RGB where a monitor profile is wanted.
    WrongSpace,
    /// Little CMS refused a conversion.
    Transform,
}

impl fmt::Display for ColourError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unreadable(error) => write!(f, "the profile cannot be read: {error}"),
            Self::TooLarge => f.write_str("the profile file is too large"),
            Self::Damaged => f.write_str("the profile is damaged"),
            Self::WrongClass => f.write_str("not a display or output profile"),
            Self::WrongSpace => f.write_str("the colour space of the profile is not supported here"),
            Self::Transform => f.write_str("the colour conversion cannot be made"),
        }
    }
}

impl Error for ColourError {}
