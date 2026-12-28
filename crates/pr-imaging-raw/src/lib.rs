//! Port target: `PhotoReview.Imaging.Raw`. Ported parser, not a third-party RAW crate, so output stays identical.
//!
//! RAW container, reader, routing, and decoder implementations are pinned by the C# goldens.

pub mod bmff;
pub mod contracts;
pub mod decoder;
pub mod dng_opcodes;
pub mod formats;
pub mod header_source;
pub mod jpeg_probe;
pub mod location;
pub mod preview_selector;
pub mod raw_exif;
pub mod readers;
pub mod registry;
pub mod routing;
pub mod tiff_nav;

pub use contracts::{
    EmbeddedPreview, EmbeddedPreviewKind, ExifBlock, InMemoryRawHeaderSource, PreviewColorSpace, RAW_HEADER_BLOCK_SIZE,
    RawContainerReader, RawHeaderError, RawHeaderSource, RawPreviewFallback,
};
pub use formats::{RAW_EXTENSIONS, RawContainerInfo, RawFormat, is_raw_extension};
