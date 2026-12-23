//! XMP photo metadata: rating, pick flag and colour label.
//!
//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R1). Reading and patching are pure: bytes in,
//! values or new bytes out. [`SidecarWriter`] (R2) puts them on disk. A change never re-serialises the document, so data written by other
//! programs (`crs:` settings, history, padding, BOM, line endings) stays byte for byte.
//! Nothing was checked against a real Lightroom Classic.

mod model;
mod sidecar;
mod target;
mod writer;
mod xmp_patch;
mod xmp_read;

pub use model::{Flag, Label, LabelNames, Rating, XmpChange, XmpError, XmpMetadata};
pub use sidecar::{BackupStore, is_sidecar_path};
pub use target::{SidecarTarget, TargetRefusal, metadata_key, read_photo_sidecar, read_photo_xmp, sidecar_target};
pub use writer::{Replaced, SidecarError, SidecarWriter, WriteOutcome};
pub use xmp_patch::patch;
pub use xmp_read::{MAX_XMP_BYTES, read};
