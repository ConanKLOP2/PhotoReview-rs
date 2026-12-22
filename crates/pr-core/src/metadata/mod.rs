//! XMP photo metadata: rating, pick flag and colour label.
//!
//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R1). Everything here is pure: bytes in,
//! values or new bytes out. A change never re-serialises the document, so data written by other
//! programs (`crs:` settings, history, padding, BOM, line endings) stays byte for byte.
//! Nothing was checked against a real Lightroom Classic.

mod model;
mod xmp_patch;
mod xmp_read;

pub use model::{Flag, Label, LabelNames, Rating, XmpChange, XmpError, XmpMetadata};
pub use xmp_patch::patch;
pub use xmp_read::{MAX_XMP_BYTES, read};
