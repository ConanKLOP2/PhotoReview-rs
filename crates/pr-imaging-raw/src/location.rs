//! Rust-only (no C# counterpart): the position stored in a RAW file.
//!
//! TIFF-based RAW and DNG: the GPS IFD is read by range, wherever it lies (the pinned EXIF blocks do not cover it).
//! CR3: the `CMT4` box. RAF, and RW2 without a position in IFD0: the Exif block of the embedded JPEG.

use std::fmt;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;

use pr_core::abstractions::{SourceReadPriority, SourceReader};
use pr_core::sync::CancelToken;
use pr_imaging::gps::{self, LocationRead, LocationReader, RangedRead};

use crate::header_source::SourceRawHeaderSource;
use crate::readers::cr3;
use crate::readers::raf::RafContainerReader;
use crate::readers::rw2::Rw2ContainerReader;
use crate::{RawContainerReader, RawHeaderError, RawHeaderSource};

/// The magic bytes read to tell the containers apart.
const PROBE_BYTES: i64 = 12;

/// `length` bytes of the source from `start`, as a TIFF structure of its own.
struct Window<'a> {
    source: &'a mut dyn RawHeaderSource,
    start: i64,
    length: i64,
}

impl RangedRead for Window<'_> {
    fn read_into(&mut self, offset: u64, out: &mut [u8]) -> bool {
        let (Ok(offset), Ok(count)) = (i64::try_from(offset), i32::try_from(out.len())) else {
            return false;
        };
        if offset.checked_add(i64::from(count)).is_none_or(|end| end > self.length) {
            return false;
        }
        match self.source.read(self.start.saturating_add(offset), count) {
            Ok(bytes) if bytes.len() == out.len() => {
                out.copy_from_slice(bytes);
                true
            }
            _ => false,
        }
    }
}

/// The source from `position` to its end as a stream.
struct Tail<'a> {
    source: &'a mut dyn RawHeaderSource,
    position: i64,
}

impl Read for Tail<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let left = self.source.length().saturating_sub(self.position).max(0);
        let wanted = usize::try_from(left).unwrap_or(usize::MAX).min(buf.len());
        let count = i32::try_from(wanted).unwrap_or(i32::MAX);
        let bytes = self.source.read(self.position, count).map_err(io::Error::other)?;
        let read = bytes.len().min(buf.len());
        buf[..read].copy_from_slice(&bytes[..read]);
        self.position = self.position.saturating_add(i64::try_from(read).unwrap_or(0));
        Ok(read)
    }
}

/// The position stored in the RAW container behind `source`.
pub fn read_raw_location(source: &mut dyn RawHeaderSource) -> LocationRead {
    locate(source).unwrap_or(LocationRead::Failed("damaged or unreadable RAW container"))
}

fn locate(source: &mut dyn RawHeaderSource) -> Result<LocationRead, RawHeaderError> {
    let length = source.length();
    let probed = i32::try_from(length.clamp(0, PROBE_BYTES)).unwrap_or(0);
    let probe = source.read(0, probed)?.to_vec();
    if probe.get(4..12) == Some(b"ftypcrx ".as_slice()) {
        return Ok(match cr3::find_gps_block(source)? {
            Some((start, length)) => gps::from_gps_ifd(&mut Window { source, start, length }),
            None => LocationRead::Absent,
        });
    }
    if probe.starts_with(b"FUJIFILM") {
        return embedded_jpeg(source, &RafContainerReader, LocationRead::Failed("no embedded JPEG"));
    }
    let read = gps::from_tiff(&mut Window {
        source: &mut *source,
        start: 0,
        length,
    });
    // A Panasonic RW2 keeps its EXIF in the embedded JPEG: without it the position was not read.
    if read == LocationRead::Absent && probe.starts_with(&[b'I', b'I', 0x55, 0]) {
        return embedded_jpeg(source, &Rw2ContainerReader, LocationRead::Failed("no embedded JPEG"));
    }
    Ok(read)
}

/// The position of the JPEG the container keeps its EXIF in; `none` when it has no such JPEG.
fn embedded_jpeg(
    source: &mut dyn RawHeaderSource,
    reader: &dyn RawContainerReader,
    none: LocationRead,
) -> Result<LocationRead, RawHeaderError> {
    let info = reader.read(source, &CancelToken::none())?;
    let Some(block) = info.exif_blocks.iter().find(|block| !block.is_tiff_header) else {
        return Ok(none);
    };
    Ok(gps::read_jpeg(&mut Tail {
        source,
        position: block.offset,
    }))
}

/// The location reader of RAW files.
pub struct RawLocationReader {
    source_reader: Arc<dyn SourceReader>,
}

impl fmt::Debug for RawLocationReader {
    /// `dyn SourceReader` has no `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RawLocationReader").finish_non_exhaustive()
    }
}

impl RawLocationReader {
    #[must_use]
    pub fn new(source_reader: Arc<dyn SourceReader>) -> Self {
        Self { source_reader }
    }
}

impl LocationReader for RawLocationReader {
    fn read_location(&self, path: &str, priority: SourceReadPriority) -> LocationRead {
        match SourceRawHeaderSource::open(Path::new(path), self.source_reader.as_ref(), priority) {
            Ok(mut source) => read_raw_location(&mut source),
            Err(_) => LocationRead::Failed("open error"),
        }
    }
}
