//! XMP photo metadata: rating, pick flag and colour label.
//!
//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R1). Reading and patching are pure: bytes in,
//! values or new bytes out. [`SidecarWriter`] (R2) puts them on disk. A change never re-serialises the document, so data written by other
//! programs (`crs:` settings, history, padding, BOM, line endings) stays byte for byte.
//! [`patch_jpeg`] (R7) changes the XMP inside a JPEG's bytes and [`SidecarWriter::write_jpeg_stamped`] puts it on
//! disk; the app calls it only with its JPEG switch on.
//! Nothing was checked against a real Lightroom Classic.

mod jpeg_writer;
mod jpeg_xmp;
mod model;
mod sidecar;
mod target;
mod writer;
mod xmp_patch;
mod xmp_read;

pub use jpeg_writer::{MAX_JPEG_FILE_BYTES, Restamp};
pub use jpeg_xmp::{JpegXmpError, MAX_JPEG_XMP_BYTES, patch_jpeg, verify_jpeg_patch};
pub use model::{Flag, Label, LabelNames, Rating, XmpChange, XmpError, XmpMetadata};
pub use sidecar::{BackupStore, BackupUsage, is_sidecar_path};
pub use target::{
    MetadataTarget, SidecarTarget, TargetRefusal, metadata_key, metadata_target, read_jpeg_xmp, read_photo_sidecar,
    read_photo_xmp, sidecar_target,
};
pub use writer::{Replaced, SidecarError, SidecarWriter, WriteOutcome};
pub use xmp_patch::patch;
pub use xmp_read::{MAX_XMP_BYTES, read};
