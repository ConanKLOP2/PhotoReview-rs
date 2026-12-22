//! Rust-only: header-only EXIF, read without a decode, for the library filter and sort (plan PR L3). No C# twin.
//!
//! One result shape ([`ExifRead`]) and one trait ([`ExifReader`]) for the three readers: [`JpegHeaderExifReader`] here
//! (at most [`JPEG_HEADER_LIMIT`] bytes of a JPEG), `pr_imaging_raw::decoder::RawDecoder` (the container's EXIF
//! blocks) and `pr_platform_win::wic::decoder::WicDirectDecoder` (the frame metadata of TIFF and the other containers).
//! Each reuses the parser of the decode path, so the values are the ones a decode reports.
//!
//! A library index maps [`ExifRead::summary`] to `ExifMeta`: camera from `camera_make` and `camera_model`, lens from
//! `lens_model`, `iso`, and `captured` from `date_taken` (camera wall-clock time). `Absent` and `Failed` both mean
//! "no usable EXIF" there.

use std::fmt;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use pr_core::abstractions::{SourceReadPriority, SourceReader};

use crate::exif_parser::{self, ExifScan};
use crate::exif_summary::ExifSummary;

/// The most bytes read from a JPEG to find its EXIF block.
pub const JPEG_HEADER_LIMIT: usize = 256 * 1024;

/// One read step: the EXIF block of a camera JPEG sits at the start, so most files need only this much.
pub const JPEG_HEADER_CHUNK: usize = 64 * 1024;

/// What a header read found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ExifRead {
    /// At least one usable field.
    Found(ExifSummary),
    /// The file was read and has no usable EXIF.
    Absent,
    /// The file could not be read, or its header is damaged, cut short or longer than the read bound.
    Failed,
}

impl ExifRead {
    /// `None` becomes [`ExifRead::Absent`].
    #[must_use]
    pub fn from_summary(summary: Option<ExifSummary>) -> Self {
        summary.map_or(Self::Absent, Self::Found)
    }

    #[must_use]
    pub fn summary(&self) -> Option<&ExifSummary> {
        match self {
            Self::Found(summary) => Some(summary),
            Self::Absent | Self::Failed => None,
        }
    }
}

/// Reads the EXIF of one file without decoding it. Never panics, whatever the file holds.
pub trait ExifReader: Send + Sync {
    fn read_exif(&self, path: &str, priority: SourceReadPriority) -> ExifRead;
}

/// The EXIF of JPEG bytes the caller already holds (the whole file, or its start).
#[must_use]
pub fn exif_from_jpeg_bytes(jpeg: &[u8]) -> ExifRead {
    match exif_parser::scan_exif(jpeg) {
        ExifScan::Block(_) => ExifRead::from_summary(exif_parser::try_parse_jpeg(jpeg)),
        ExifScan::Absent => ExifRead::Absent,
        ExifScan::Truncated | ExifScan::Corrupt => ExifRead::Failed,
    }
}

/// Reads JPEG header chunks from `stream` until the EXIF question is answered, never past [`JPEG_HEADER_LIMIT`].
pub fn read_jpeg_header<R: Read + ?Sized>(stream: &mut R) -> ExifRead {
    let mut header = Vec::new();
    loop {
        let wanted = JPEG_HEADER_CHUNK.min(JPEG_HEADER_LIMIT.saturating_sub(header.len()));
        let Ok(read) = (&mut *stream).take(wanted as u64).read_to_end(&mut header) else {
            return ExifRead::Failed;
        };
        // A short read is the end of the file: more cannot come.
        let more = read == wanted && header.len() < JPEG_HEADER_LIMIT;
        if more && exif_parser::scan_exif(&header) == ExifScan::Truncated {
            continue;
        }
        return exif_from_jpeg_bytes(&header);
    }
}

/// The header reader of JPEG files; any other content is [`ExifRead::Failed`].
pub struct JpegHeaderExifReader {
    source_reader: Arc<dyn SourceReader>,
}

impl fmt::Debug for JpegHeaderExifReader {
    /// `dyn SourceReader` has no `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JpegHeaderExifReader").finish_non_exhaustive()
    }
}

impl JpegHeaderExifReader {
    #[must_use]
    pub fn new(source_reader: Arc<dyn SourceReader>) -> Self {
        Self { source_reader }
    }
}

impl ExifReader for JpegHeaderExifReader {
    fn read_exif(&self, path: &str, priority: SourceReadPriority) -> ExifRead {
        match self
            .source_reader
            .open_source(Path::new(path), priority, JPEG_HEADER_CHUNK)
        {
            Ok(mut stream) => read_jpeg_header(&mut *stream),
            Err(_) => ExifRead::Failed,
        }
    }
}
