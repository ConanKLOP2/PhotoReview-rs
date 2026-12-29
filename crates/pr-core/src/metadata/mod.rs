//! XMP photo metadata: rating, pick flag, colour label and keywords.
//!
//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R1). Reading and patching are pure: bytes in,
//! values or new bytes out. [`SidecarWriter`] (R2) puts them on disk. A change never re-serialises the document, so data written by other
//! programs (`crs:` settings, history, padding, BOM, line endings) stays byte for byte.
//! `crs.rs` writes the develop values of a RAW into its sidecar on command; the app never reads them back as an edit.
//! [`patch_jpeg`] (R7) changes the XMP inside a JPEG's bytes and [`SidecarWriter::write_jpeg_stamped`] puts it on
//! disk; the app calls it only with its JPEG switch on.
//! Nothing was checked against a real Lightroom Classic.

mod crs;
mod crs_place;
pub mod gps;
mod jpeg_writer;
mod jpeg_xmp;
mod keywords;
mod model;
mod sidecar;
mod target;
mod text_fields;
mod writer;
mod xmp_keywords;
mod xmp_patch;
mod xmp_read;
mod xmp_text;

pub use crs::{
    Frame, LeftOut, Placed, RawFrame, SettingsBlock, SettingsState, ToneSettings, needs_frame, patch_settings,
    placed_settings, settings_state, tone_settings,
};
pub use jpeg_writer::{MAX_JPEG_FILE_BYTES, Restamp};
pub use jpeg_xmp::{JpegXmpError, MAX_JPEG_XMP_BYTES, patch_jpeg, verify_jpeg_patch};
pub use keywords::{
    KeywordEdit, KeywordError, KeywordLists, MAX_KEYWORD_CHARS, MAX_KEYWORDS_PER_ENTRY, parse_keywords,
};
pub use model::{Flag, Label, LabelNames, Rating, XmpChange, XmpError, XmpMetadata};
pub use sidecar::{BackupStore, BackupUsage, is_sidecar_path};
pub use target::{
    FolderSidecars, MetadataTarget, SettingsRefusal, SidecarTarget, TargetRefusal, export_marks, export_sidecar,
    export_sidecar_text, export_text, merge_export_text, metadata_key, metadata_target, read_jpeg_xmp,
    read_listed_sidecar, read_photo_sidecar, read_photo_xmp, settings_target, sidecar_target, takes_settings,
    try_read_jpeg_xmp,
};
pub use text_fields::{TextEdit, TextError, TextField, TextValues, parse_text};
pub use writer::{LockedWriter, Replaced, SettingsExpected, SettingsWrite, SidecarError, SidecarWriter, WriteOutcome};
pub use xmp_patch::patch;
pub use xmp_read::{MAX_XMP_BYTES, read};
pub use xmp_text::{export_packet, export_packet_with, patch_text, read_text};
