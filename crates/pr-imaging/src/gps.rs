//! Rust-only (no C# counterpart): the position in the EXIF data of a photo.
//!
//! The GPS IFD is found through tag 0x8825 of IFD0 and read by range ([`RangedRead`]), so it may lie anywhere in the
//! file. It is one level deep: no pointer in it is followed to another IFD, so there is nothing to loop on. Every
//! offset and count is untrusted. [`ExifSummary`](crate::exif_summary::ExifSummary) is a cache format shared with C#
//! and does not carry the position.

use std::fmt;
use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use pr_core::abstractions::{SourceReadPriority, SourceReader};
use pr_core::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension, is_raw_path};
use pr_core::metadata::gps::{GeoPoint, location_from_xmp};

use crate::exif_parser::{ExifScan, scan_exif};
use crate::metadata_reader::{JPEG_HEADER_CHUNK, JPEG_HEADER_LIMIT};

const GPS_POINTER_TAG: u16 = 0x8825;
/// An IFD that claims more entries is refused: real ones have a few dozen.
const MAX_ENTRIES: u16 = 4096;

/// What reading a position found.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum LocationRead {
    Found(GeoPoint),
    /// The metadata was read and names no position.
    Absent,
    /// The position could not be read; the reason never holds a coordinate or a path.
    Failed(&'static str),
}

/// Random access to the bytes of one TIFF structure; offset 0 is its header.
pub trait RangedRead {
    /// Fills `out` from `offset`; `false` when the whole range cannot be read.
    fn read_into(&mut self, offset: u64, out: &mut [u8]) -> bool;
}

impl RangedRead for &[u8] {
    fn read_into(&mut self, offset: u64, out: &mut [u8]) -> bool {
        let (data, length): (&[u8], usize) = (self, out.len());
        usize::try_from(offset)
            .ok()
            .and_then(|start| data.get(start..start.checked_add(length)?))
            .is_some_and(|bytes| {
                out.copy_from_slice(bytes);
                true
            })
    }
}

/// The values of the GPS IFD tags 1 to 6 as a reader found them; `None` = the tag is missing.
///
/// A present tag of the wrong shape is a reference letter 0, an altitude reference 255 or an empty list of rationals.
/// The rationals are `(numerator, denominator)`.
#[derive(Debug, Clone, Default)]
pub struct GpsTags {
    pub latitude_ref: Option<u8>,
    pub latitude: Option<Vec<(u32, u32)>>,
    pub longitude_ref: Option<u8>,
    pub longitude: Option<Vec<(u32, u32)>>,
    pub altitude_ref: Option<u8>,
    pub altitude: Option<Vec<(u32, u32)>>,
}

impl GpsTags {
    /// The position these tags name. An unusable altitude is left out; (0, 0) is [`LocationRead::Absent`].
    #[must_use]
    pub fn location(&self) -> LocationRead {
        let (latitude, longitude) = match (&self.latitude, &self.longitude) {
            (None, None) => return LocationRead::Absent,
            (Some(latitude), Some(longitude)) => (latitude, longitude),
            _ => return LocationRead::Failed("only one coordinate"),
        };
        let (Some(north), Some(east)) = (
            hemisphere(self.latitude_ref, b'N', b'S'),
            hemisphere(self.longitude_ref, b'E', b'W'),
        ) else {
            return LocationRead::Failed("bad hemisphere reference");
        };
        let (Some(latitude), Some(longitude)) = (degrees(latitude), degrees(longitude)) else {
            return LocationRead::Failed("bad coordinate");
        };
        let altitude = match self.altitude.as_deref() {
            Some([value]) => quotient(*value),
            _ => None,
        }
        .and_then(|metres| match self.altitude_ref {
            None | Some(0) => Some(metres),
            Some(1) => Some(-metres),
            Some(_) => None,
        });
        let (latitude, longitude) = (north * latitude, east * longitude);
        if latitude == 0.0 && longitude == 0.0 {
            return LocationRead::Absent;
        }
        GeoPoint::new(latitude, longitude, altitude)
            .map_or(LocationRead::Failed("coordinate out of range"), LocationRead::Found)
    }
}

fn hemisphere(letter: Option<u8>, positive: u8, negative: u8) -> Option<f64> {
    match letter {
        Some(letter) if letter == positive => Some(1.0),
        Some(letter) if letter == negative => Some(-1.0),
        _ => None,
    }
}

fn quotient((numerator, denominator): (u32, u32)) -> Option<f64> {
    (denominator != 0).then(|| f64::from(numerator) / f64::from(denominator))
}

/// Degrees, minutes and seconds as decimal degrees.
fn degrees(values: &[(u32, u32)]) -> Option<f64> {
    let [degrees, minutes, seconds] = values else {
        return None;
    };
    Some(quotient(*degrees)? + quotient(*minutes)? / 60.0 + quotient(*seconds)? / 3600.0)
}

#[derive(Clone, Copy)]
struct Entry {
    tag: u16,
    field_type: u16,
    count: u32,
    value: [u8; 4],
}

struct Tiff<'a> {
    source: &'a mut dyn RangedRead,
    little: bool,
}

impl<'a> Tiff<'a> {
    /// The structure and the offset of its IFD0.
    fn open(source: &'a mut dyn RangedRead) -> Result<(Self, u32), &'static str> {
        const NO_HEADER: &str = "no TIFF header";
        let mut header = [0u8; 8];
        if !source.read_into(0, &mut header) {
            return Err(NO_HEADER);
        }
        let little = match [header[0], header[1]] {
            [b'I', b'I'] => true,
            [b'M', b'M'] => false,
            _ => return Err(NO_HEADER),
        };
        let tiff = Self { source, little };
        // 42 is TIFF, 0x4F52 and 0x5352 are Olympus ORF, 0x55 is Panasonic RW2.
        if !matches!(tiff.u16([header[2], header[3]]), 42 | 0x4F52 | 0x5352 | 0x55) {
            return Err(NO_HEADER);
        }
        let first = tiff.u32([header[4], header[5], header[6], header[7]]);
        Ok((tiff, first))
    }

    fn u16(&self, bytes: [u8; 2]) -> u16 {
        if self.little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        }
    }

    fn u32(&self, bytes: [u8; 4]) -> u32 {
        if self.little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        }
    }

    fn read(&mut self, offset: u64, out: &mut [u8]) -> Result<(), &'static str> {
        if self.source.read_into(offset, out) {
            Ok(())
        } else {
            Err("data outside what can be read")
        }
    }

    fn entries(&mut self, offset: u32) -> Result<Vec<Entry>, &'static str> {
        if offset < 8 {
            return Err("bad IFD offset");
        }
        let start = u64::from(offset);
        let mut count = [0u8; 2];
        self.read(start, &mut count)?;
        let count = self.u16(count);
        if count > MAX_ENTRIES {
            return Err("too many IFD entries");
        }
        let mut bytes = vec![0u8; usize::from(count) * 12];
        self.read(start + 2, &mut bytes)?;
        Ok(bytes
            .chunks_exact(12)
            .map(|e| Entry {
                tag: self.u16([e[0], e[1]]),
                field_type: self.u16([e[2], e[3]]),
                count: self.u32([e[4], e[5], e[6], e[7]]),
                value: [e[8], e[9], e[10], e[11]],
            })
            .collect())
    }

    /// Up to three RATIONAL values; empty for another type or count.
    fn rationals(&mut self, entry: Entry) -> Result<Vec<(u32, u32)>, &'static str> {
        let count = match entry.count {
            1..=3 if entry.field_type == 5 => entry.count as usize,
            _ => return Ok(Vec::new()),
        };
        let offset = self.u32(entry.value);
        if offset < 8 {
            return Err("bad value offset");
        }
        let mut bytes = vec![0u8; count * 8];
        self.read(u64::from(offset), &mut bytes)?;
        Ok(bytes
            .chunks_exact(8)
            .map(|r| (self.u32([r[0], r[1], r[2], r[3]]), self.u32([r[4], r[5], r[6], r[7]])))
            .collect())
    }

    fn gps(&mut self, offset: u32) -> Result<LocationRead, &'static str> {
        let entries = self.entries(offset)?;
        let find = |tag: u16| entries.iter().find(|e| e.tag == tag).copied();
        // ASCII and BYTE values this short sit in the entry itself.
        let letter = |e: Entry| match e.count {
            1..=4 if e.field_type == 2 => e.value[0],
            _ => 0,
        };
        let tags = GpsTags {
            latitude_ref: find(1).map(letter),
            latitude: find(2).map(|e| self.rationals(e)).transpose()?,
            longitude_ref: find(3).map(letter),
            longitude: find(4).map(|e| self.rationals(e)).transpose()?,
            altitude_ref: find(5).map(|e| {
                if e.field_type == 1 && e.count == 1 {
                    e.value[0]
                } else {
                    u8::MAX
                }
            }),
            altitude: find(6).map(|e| self.rationals(e)).transpose()?,
        };
        Ok(tags.location())
    }
}

/// The position of a TIFF structure: tag 0x8825 of IFD0 names the GPS IFD.
pub fn from_tiff(source: &mut dyn RangedRead) -> LocationRead {
    tiff_location(source).unwrap_or_else(LocationRead::Failed)
}

fn tiff_location(source: &mut dyn RangedRead) -> Result<LocationRead, &'static str> {
    let (mut tiff, first) = Tiff::open(source)?;
    let entries = tiff.entries(first)?;
    let Some(pointer) = entries.iter().find(|e| e.tag == GPS_POINTER_TAG) else {
        return Ok(LocationRead::Absent);
    };
    if !matches!(pointer.field_type, 4 | 13) || pointer.count != 1 {
        return Err("bad GPS pointer");
    }
    match tiff.u32(pointer.value) {
        0 => Ok(LocationRead::Absent),
        offset => tiff.gps(offset),
    }
}

/// The position of a TIFF structure whose IFD0 is the GPS IFD (the `CMT4` box of a CR3).
pub fn from_gps_ifd(source: &mut dyn RangedRead) -> LocationRead {
    Tiff::open(source)
        .and_then(|(mut tiff, first)| tiff.gps(first))
        .unwrap_or_else(LocationRead::Failed)
}

/// The position in the Exif APP1 of JPEG bytes (the whole file, or its start).
#[must_use]
pub fn from_jpeg_bytes(jpeg: &[u8]) -> LocationRead {
    match scan_exif(jpeg) {
        ExifScan::Block(mut block) => from_tiff(&mut block),
        ExifScan::Absent => LocationRead::Absent,
        ExifScan::Truncated | ExifScan::Corrupt => LocationRead::Failed("damaged or cut JPEG header"),
    }
}

/// Reads JPEG header chunks from `stream` until the Exif block is there, never past [`JPEG_HEADER_LIMIT`] (the loop
/// of `metadata_reader::read_jpeg_header`).
pub fn read_jpeg<R: Read + ?Sized>(stream: &mut R) -> LocationRead {
    let mut header = Vec::new();
    loop {
        let wanted = JPEG_HEADER_CHUNK.min(JPEG_HEADER_LIMIT.saturating_sub(header.len()));
        let Ok(read) = (&mut *stream).take(wanted as u64).read_to_end(&mut header) else {
            return LocationRead::Failed("read error");
        };
        // A short read is the end of the file: more cannot come.
        let more = read == wanted && header.len() < JPEG_HEADER_LIMIT;
        if more && scan_exif(&header) == ExifScan::Truncated {
            continue;
        }
        return from_jpeg_bytes(&header);
    }
}

/// The position stored in one kind of photo file.
pub trait LocationReader: Send + Sync {
    /// Reads the file now; call it on a worker.
    fn read_location(&self, path: &str, priority: SourceReadPriority) -> LocationRead;
}

/// The header reader of JPEG files.
pub struct JpegHeaderLocationReader {
    source_reader: Arc<dyn SourceReader>,
}

impl fmt::Debug for JpegHeaderLocationReader {
    /// `dyn SourceReader` has no `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JpegHeaderLocationReader").finish_non_exhaustive()
    }
}

impl JpegHeaderLocationReader {
    #[must_use]
    pub fn new(source_reader: Arc<dyn SourceReader>) -> Self {
        Self { source_reader }
    }
}

impl LocationReader for JpegHeaderLocationReader {
    fn read_location(&self, path: &str, priority: SourceReadPriority) -> LocationRead {
        match self
            .source_reader
            .open_source(Path::new(path), priority, JPEG_HEADER_CHUNK)
        {
            Ok(mut stream) => read_jpeg(&mut *stream),
            Err(_) => LocationRead::Failed("open error"),
        }
    }
}

/// The three readers as one, chosen by the file extension.
pub struct LocationReaders {
    pub jpeg: Arc<dyn LocationReader>,
    pub raw: Arc<dyn LocationReader>,
    /// TIFF, HEIC and the other containers.
    pub other: Arc<dyn LocationReader>,
}

impl fmt::Debug for LocationReaders {
    /// `dyn LocationReader` has no `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocationReaders").finish_non_exhaustive()
    }
}

impl LocationReader for LocationReaders {
    fn read_location(&self, path: &str, priority: SourceReadPriority) -> LocationRead {
        let reader = if extension_in(JPEG_EXTENSIONS, get_extension(path)) {
            &self.jpeg
        } else if is_raw_path(path) {
            &self.raw
        } else {
            &self.other
        };
        reader.read_location(path, priority)
    }
}

/// The position of a photo: the sidecar's (`sidecar` is its text) wins, else the file's. A sidecar that cannot be read
/// is [`LocationRead::Failed`]: the file may hold a position the sidecar replaced.
pub fn read_location(
    file: &dyn LocationReader,
    path: &str,
    sidecar: Option<&str>,
    priority: SourceReadPriority,
) -> LocationRead {
    match sidecar.map(|text| location_from_xmp(text.as_bytes())) {
        Some(Ok(Some(point))) => LocationRead::Found(point),
        Some(Err(_)) => LocationRead::Failed("sidecar cannot be read"),
        Some(Ok(None)) | None => file.read_location(path, priority),
    }
}
