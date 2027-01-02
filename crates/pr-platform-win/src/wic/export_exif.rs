//! Rust-only EXIF block of an exported JPEG (docs/LIGHTROOM-PLAN.md, E6). Pure: no WIC, no I/O.
//!
//! The block is BUILT from a whitelist of capture-date and camera tags rather than copied, so GPS, the maker note, the
//! embedded thumbnail and serial numbers cannot get through. Only when the user asks to keep the location is a GPS IFD
//! built, from the three numbers of the position alone ([`ExportExif::with_location`]). Orientation is always 1: the
//! exported pixels are upright.
//! The source EXIF is untrusted: every offset is bounds-checked and a damaged block only gives fewer tags.
//!
//! An export of a photo (not of a merged picture) also keeps its title, caption, creator, copyright and usage terms in
//! an XMP packet ([`ExportExif::with_texts`]), and when asked its rating, label and keywords
//! ([`ExportExif::with_metadata`]).

use std::collections::BTreeMap;
use std::sync::Arc;

use pr_core::metadata::gps::GeoPoint;
use pr_core::metadata::{TextField, TextValues, XmpError, XmpMetadata, export_packet_with};
use pr_imaging::exif_parser::{self, MAX_IFD_ENTRIES};
use pr_imaging::tiff;

pub(crate) const BYTE: u16 = 1;
const ASCII: u16 = 2;
pub(crate) const SHORT: u16 = 3;
pub(crate) const LONG: u16 = 4;
pub(crate) const RATIONAL: u16 = 5;
pub(crate) const UNDEFINED: u16 = 7;
const SRATIONAL: u16 = 10;
const IFD: u16 = 13;

const TAG_ORIENTATION: u16 = 0x0112;
const TAG_ARTIST: u16 = 0x013B;
const TAG_COPYRIGHT: u16 = 0x8298;
const EXIF_HEADER: &[u8] = b"Exif\0\0";
const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
pub(crate) const TAG_EXIF_IFD: u16 = 0x8769;
pub(crate) const TAG_GPS_IFD: u16 = 0x8825;
const TAG_EXIF_VERSION: u16 = 0x9000;
const TAG_COLOR_SPACE: u16 = 0xA001;
const TAG_PIXEL_WIDTH: u16 = 0xA002;
const TAG_PIXEL_HEIGHT: u16 = 0xA003;

/// Camera tags copied from IFD0, with the field types accepted for each.
const IFD0_TAGS: &[(u16, &[u16])] = &[
    (0x010F, &[ASCII]), // Make
    (0x0110, &[ASCII]), // Model
    (0x0132, &[ASCII]), // DateTime
    // Read here, written only through `with_texts`.
    (TAG_ARTIST, &[ASCII]),
    (TAG_COPYRIGHT, &[ASCII]),
];

/// Capture tags copied from the Exif IFD, with the field types accepted for each.
const EXIF_TAGS: &[(u16, &[u16])] = &[
    (0x829A, &[RATIONAL]),    // ExposureTime
    (0x829D, &[RATIONAL]),    // FNumber
    (0x8822, &[SHORT]),       // ExposureProgram
    (0x8827, &[SHORT, LONG]), // ISOSpeedRatings
    (0x9003, &[ASCII]),       // DateTimeOriginal
    (0x9004, &[ASCII]),       // DateTimeDigitized
    (0x9010, &[ASCII]),       // OffsetTime
    (0x9011, &[ASCII]),       // OffsetTimeOriginal
    (0x9012, &[ASCII]),       // OffsetTimeDigitized
    (0x9204, &[SRATIONAL]),   // ExposureBiasValue
    (0x9207, &[SHORT]),       // MeteringMode
    (0x9209, &[SHORT]),       // Flash
    (0x920A, &[RATIONAL]),    // FocalLength
    (0x9290, &[ASCII]),       // SubSecTime
    (0x9291, &[ASCII]),       // SubSecTimeOriginal
    (0x9292, &[ASCII]),       // SubSecTimeDigitized
    (0xA402, &[SHORT]),       // ExposureMode
    (0xA403, &[SHORT]),       // WhiteBalance
    (0xA405, &[SHORT]),       // FocalLengthIn35mmFilm
    (0xA433, &[ASCII]),       // LensMake
    (0xA434, &[ASCII]),       // LensModel
];

/// The Exif IFD tags that still hold for a picture merged from several shots: the dates and the lens.
const DATE_AND_LENS_TAGS: &[u16] = &[
    0x9003, // DateTimeOriginal
    0x9004, // DateTimeDigitized
    0x9010, // OffsetTime
    0x9011, // OffsetTimeOriginal
    0x9012, // OffsetTimeDigitized
    0x9290, // SubSecTime
    0x9291, // SubSecTimeOriginal
    0x9292, // SubSecTimeDigitized
    0xA433, // LensMake
    0xA434, // LensModel
];

/// One output tag, its bytes already little-endian.
#[derive(Debug, Clone)]
pub(crate) struct Field {
    pub(crate) field_type: u16,
    pub(crate) count: u32,
    pub(crate) bytes: Vec<u8>,
}

impl Field {
    pub(crate) fn short(value: u16) -> Self {
        Self {
            field_type: SHORT,
            count: 1,
            bytes: value.to_le_bytes().to_vec(),
        }
    }

    pub(crate) fn long(value: u32) -> Self {
        Self {
            field_type: LONG,
            count: 1,
            bytes: value.to_le_bytes().to_vec(),
        }
    }
}

/// Tags in ascending order, as TIFF requires.
pub(crate) type Fields = BTreeMap<u16, Field>;

fn is_tiff_magic(magic: u16) -> bool {
    // TIFF, Olympus ORF (two spellings) and Panasonic RW2.
    matches!(magic, 42 | 0x4F52 | 0x5352 | 0x55)
}

/// The TIFF block of a source photo: the Exif block of a JPEG, the whole file of a TIFF-structured one (TIFF and most
/// RAW formats), otherwise empty.
#[must_use]
pub fn source_exif_block(source: &[u8]) -> &[u8] {
    if source.starts_with(&[0xFF, 0xD8]) {
        return exif_parser::find_exif_tiff_block(source);
    }
    match tiff::try_read_header(source) {
        Some(header) if is_tiff_magic(header.magic) => source,
        _ => &[],
    }
}

/// The value of one source entry as it is written out: a text cut at its first NUL, or the first element of a number.
fn copy_field(block: &[u8], entry: i32, tag: u16, field_type: u16, count: u32, little: bool) -> Option<Field> {
    // The reader shortens a long ASCII value; an Artist or Copyright is taken whole or not at all.
    let whole = matches!(tag, TAG_ARTIST | TAG_COPYRIGHT);
    if whole && usize::try_from(count).is_ok_and(|count| count > tiff::MAX_VALUE_BYTES) {
        return None;
    }
    let read_as = if whole { UNDEFINED } else { field_type };
    let value = tiff::try_get_value_span(block, entry, read_as, count, little)?;
    if field_type == ASCII {
        let text = value.split(|&byte| byte == 0).next().filter(|text| !text.is_empty())?;
        let mut bytes = text.to_vec();
        bytes.push(0);
        return Some(Field {
            field_type,
            count: u32::try_from(bytes.len()).ok()?,
            bytes,
        });
    }
    // `unit` is the width of one byte-swapped word; a rational is two words.
    let (unit, size) = match field_type {
        SHORT => (2, 2),
        LONG => (4, 4),
        RATIONAL | SRATIONAL => (4, 8),
        _ => return None,
    };
    let mut bytes = value.get(..size)?.to_vec();
    if !little {
        bytes.chunks_exact_mut(unit).for_each(<[u8]>::reverse);
    }
    Some(Field {
        field_type,
        count: 1,
        bytes,
    })
}

/// Copies the whitelisted entries of the IFD at `ifd_offset` into `fields` (first readable entry of a tag wins) and
/// returns the Exif IFD pointer found in it, if any.
fn read_ifd(
    block: &[u8],
    ifd_offset: u32,
    little: bool,
    allowed: &[(u16, &[u16])],
    fields: &mut Fields,
) -> Option<u32> {
    let start = usize::try_from(ifd_offset).ok()?;
    if start < 8 {
        return None;
    }
    let available = block.len().checked_sub(start)?.checked_sub(2)? / 12;
    let declared = usize::from(tiff::read_u16(block, i32::try_from(start).ok()?, little));
    let mut exif_pointer = None;
    for index in 0..declared.min(available).min(MAX_IFD_ENTRIES) {
        // In range: `index < available`, so the entry lies inside the block.
        let Ok(entry) = i32::try_from(start + 2 + index * 12) else {
            break;
        };
        let tag = tiff::read_u16(block, entry, little);
        let field_type = tiff::read_u16(block, entry.saturating_add(2), little);
        let count = tiff::read_u32(block, entry.saturating_add(4), little);
        if tag == TAG_EXIF_IFD && exif_pointer.is_none() && matches!(field_type, SHORT | LONG | IFD) {
            exif_pointer = tiff::try_get_value_span(block, entry, field_type, count, little)
                .and_then(|value| tiff::read_unsigned(value, field_type, little))
                .and_then(|value| u32::try_from(value).ok());
        } else if allowed
            .iter()
            .any(|(wanted, types)| *wanted == tag && types.contains(&field_type))
            && !fields.contains_key(&tag)
            && let Some(field) = copy_field(block, entry, tag, field_type, count, little)
        {
            fields.insert(tag, field);
        }
    }
    exif_pointer
}

/// Bytes of an IFD with its out-of-line values (each padded to an even length).
pub(crate) fn ifd_size(fields: &Fields) -> usize {
    let values: usize = fields
        .values()
        .filter(|field| field.bytes.len() > 4)
        .map(|field| field.bytes.len().next_multiple_of(2))
        .sum();
    2 + fields.len() * 12 + 4 + values
}

/// Appends an IFD to the TIFF block `out` (offsets are relative to its start). The next-IFD pointer is always 0.
pub(crate) fn write_ifd(out: &mut Vec<u8>, fields: &Fields) {
    let data_start = out.len() + 2 + fields.len() * 12 + 4;
    let mut data = Vec::new();
    // At most the whitelist plus the fixed tags of a writer: far below u16::MAX.
    out.extend_from_slice(&(fields.len() as u16).to_le_bytes());
    for (tag, field) in fields {
        out.extend_from_slice(&tag.to_le_bytes());
        out.extend_from_slice(&field.field_type.to_le_bytes());
        out.extend_from_slice(&field.count.to_le_bytes());
        if field.bytes.len() <= 4 {
            let mut inline = [0u8; 4];
            inline.iter_mut().zip(&field.bytes).for_each(|(to, from)| *to = *from);
            out.extend_from_slice(&inline);
        } else {
            // The values of a header are a few KiB (a TIFF adds its strip tables, far below 4 GiB), so the offset fits.
            out.extend_from_slice(&((data_start + data.len()) as u32).to_le_bytes());
            data.extend_from_slice(&field.bytes);
            if data.len() % 2 != 0 {
                data.push(0);
            }
        }
    }
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&data);
}

/// What an export keeps of the EXIF of its source. It owns its values, so the source file can be released before the
/// picture is rendered.
#[derive(Debug)]
pub struct ExportExif {
    main: Fields,
    exif: Fields,
    /// Artist and Copyright of the source, not written as they are.
    artist: Option<Field>,
    copyright: Option<Field>,
    /// The XMP packet of the texts.
    xmp: Option<Arc<[u8]>>,
    /// The GPS IFD, only when the location is kept.
    gps: Option<Fields>,
}

fn rationals(values: &[(u32, u32)]) -> Field {
    Field {
        field_type: RATIONAL,
        // One or three values.
        count: values.len() as u32,
        bytes: values
            .iter()
            .flat_map(|&(numerator, denominator)| [numerator.to_le_bytes(), denominator.to_le_bytes()])
            .flatten()
            .collect(),
    }
}

/// Degrees, minutes and seconds (to 1/10000) of the size of `value`. The total is rounded first, so that no part
/// reaches 60.
fn angle(value: f64) -> Field {
    // At most 180 * 36 000 000; `as` saturates and reads a NaN as 0.
    let total = (value.abs() * 36_000_000.0).round() as u64;
    let degrees = u32::try_from(total / 36_000_000).unwrap_or(u32::MAX);
    let minutes = u32::try_from(total / 600_000 % 60).unwrap_or(0);
    let seconds = u32::try_from(total % 600_000).unwrap_or(0);
    rationals(&[(degrees, 1), (minutes, 1), (seconds, 10_000)])
}

fn reference(letter: u8) -> Field {
    Field {
        field_type: ASCII,
        count: 2,
        bytes: vec![letter, 0],
    }
}

/// The GPS IFD of `point`: latitude, longitude and, when known, altitude. Nothing else of a source is taken.
fn gps_fields(point: GeoPoint) -> Fields {
    let mut fields = Fields::new();
    fields.insert(
        0,
        Field {
            field_type: BYTE,
            count: 4,
            bytes: vec![2, 3, 0, 0],
        },
    );
    fields.insert(1, reference(if point.latitude < 0.0 { b'S' } else { b'N' }));
    fields.insert(2, angle(point.latitude));
    fields.insert(3, reference(if point.longitude < 0.0 { b'W' } else { b'E' }));
    fields.insert(4, angle(point.longitude));
    if let Some(altitude) = point.altitude {
        fields.insert(
            5,
            Field {
                field_type: BYTE,
                count: 1,
                bytes: vec![u8::from(altitude < 0.0)],
            },
        );
        // Centimetres; `as` saturates.
        fields.insert(6, rationals(&[((altitude.abs() * 100.0).round() as u32, 100)]));
    }
    fields
}

/// The trimmed text of an ASCII field of the source (read as Latin-1 when it is not UTF-8, as a lone copyright sign
/// often is) and the field with those bytes. `None` when blank or holding a control character.
fn source_text(field: &Field) -> Option<(String, Field)> {
    let value = field.bytes.strip_suffix(&[0]).unwrap_or(&field.bytes).trim_ascii();
    let text = match std::str::from_utf8(value) {
        Ok(text) => text.to_owned(),
        Err(_) => value.iter().map(|&byte| char::from(byte)).collect(),
    };
    let text = text.trim();
    let unwritable =
        |c: char| (c.is_control() && !matches!(c, '\t' | '\n' | '\r')) || matches!(c, '\u{fffe}' | '\u{ffff}');
    if text.is_empty() || text.chars().any(unwritable) {
        return None;
    }
    let mut bytes = value.to_vec();
    bytes.push(0);
    let field = Field {
        field_type: ASCII,
        count: u32::try_from(bytes.len()).ok()?,
        bytes,
    };
    Some((text.to_owned(), field))
}

impl ExportExif {
    /// Reads the whitelisted tags of `source`. Never fails: a damaged or absent source EXIF only gives fewer tags.
    #[must_use]
    pub fn of(source: &[u8]) -> Self {
        let mut main = Fields::new();
        let mut exif = Fields::new();
        let block = source_exif_block(source);
        if let Some(header) = tiff::try_read_header(block)
            && is_tiff_magic(header.magic)
        {
            let little = header.little_endian;
            // One level only, so a pointer back to IFD0 cannot loop.
            if let Some(pointer) = read_ifd(block, header.ifd0_offset, little, IFD0_TAGS, &mut main) {
                read_ifd(block, pointer, little, EXIF_TAGS, &mut exif);
            }
        }
        let artist = main.remove(&TAG_ARTIST);
        let copyright = main.remove(&TAG_COPYRIGHT);
        Self {
            main,
            exif,
            artist,
            copyright,
            xmp: None,
            gps: None,
        }
    }

    /// Keeps the position `point` in a GPS IFD.
    #[must_use]
    pub fn with_location(mut self, point: GeoPoint) -> Self {
        self.gps = Some(gps_fields(point));
        self
    }

    /// The GPS IFD a writer puts behind the Exif IFD, with [`TAG_GPS_IFD`] of IFD0 naming it.
    pub(crate) fn gps(&self) -> Option<&Fields> {
        self.gps.as_ref()
    }

    /// Keeps `texts` ([`pr_core::metadata::export_text`]) as XMP. Where they name no creator or copyright, the Artist
    /// and Copyright of the source EXIF are taken, into the XMP and into IFD0; with a value from elsewhere IFD0 gets
    /// none, so the two never disagree. Without any text nothing changes. `Err` when the texts do not fit a JPEG.
    pub fn with_texts(self, texts: TextValues) -> Result<Self, XmpError> {
        self.with_metadata(texts, &XmpMetadata::default())
    }

    /// [`Self::with_texts`] with the rating, label and keywords of `marks` in the XMP ([`export_packet_with`]).
    pub fn with_metadata(mut self, mut texts: TextValues, marks: &XmpMetadata) -> Result<Self, XmpError> {
        for (tag, field, own) in [
            (TAG_ARTIST, TextField::Creator, self.artist.take()),
            (TAG_COPYRIGHT, TextField::Copyright, self.copyright.take()),
        ] {
            if !texts.get(field).is_empty() {
                continue;
            }
            if let Some((text, value)) = own.as_ref().and_then(source_text) {
                texts.values[field.index()] = vec![text];
                self.main.insert(tag, value);
            }
        }
        self.xmp = export_packet_with(&texts, marks)?.map(Arc::from);
        Ok(self)
    }

    /// The day the photo was taken (`YYYY-MM-DD`), from DateTimeOriginal, else DateTimeDigitized; `None` when neither
    /// holds a date.
    #[must_use]
    pub fn capture_date(&self) -> Option<String> {
        [0x9003_u16, 0x9004].iter().find_map(|tag| {
            let text = self.exif.get(tag)?.bytes.get(..10)?;
            let digits = |at: std::ops::Range<usize>| text.get(at).filter(|part| part.iter().all(u8::is_ascii_digit));
            let (year, month, day) = (digits(0..4)?, digits(5..7)?, digits(8..10)?);
            // A camera without a clock writes zeros.
            if year == b"0000" || month == b"00" || day == b"00" {
                return None;
            }
            let text = |part| std::str::from_utf8(part).ok();
            Some(format!("{}-{}-{}", text(year)?, text(month)?, text(day)?))
        })
    }

    /// The XMP packet of the texts, when there are any.
    pub(crate) fn xmp(&self) -> Option<&[u8]> {
        self.xmp.as_deref()
    }

    /// `jpeg` with the EXIF of an export of `width` x `height` pixels and, right after it, the XMP ([`insert_exif`]).
    #[must_use]
    pub fn insert_into(&self, jpeg: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
        let block = self.block(width, height);
        let mut segments = vec![(EXIF_HEADER, block.as_slice())];
        if let Some(xmp) = self.xmp() {
            segments.push((XMP_HEADER, xmp));
        }
        insert_segments(jpeg, &segments)
    }

    /// For a picture merged from several shots, where the settings of one of them would be wrong: drops exposure time,
    /// ISO, F-number, focal length and the other per-shot values, and keeps the dates, make, model and lens.
    #[must_use]
    pub fn without_shot_values(mut self) -> Self {
        self.exif.retain(|tag, _| DATE_AND_LENS_TAGS.contains(tag));
        self
    }

    /// What is written of IFD0 (without the Exif pointer) and of the Exif IFD for an export of `width` x `height` pixels.
    pub(crate) fn fields(&self, width: u32, height: u32) -> (Fields, Fields) {
        let mut main = self.main.clone();
        let mut exif = self.exif.clone();
        exif.insert(
            TAG_EXIF_VERSION,
            Field {
                field_type: UNDEFINED,
                count: 4,
                bytes: b"0232".to_vec(),
            },
        );
        exif.insert(TAG_COLOR_SPACE, Field::short(1)); // sRGB
        exif.insert(TAG_PIXEL_WIDTH, Field::long(width));
        exif.insert(TAG_PIXEL_HEIGHT, Field::long(height));
        main.insert(TAG_ORIENTATION, Field::short(1));
        (main, exif)
    }

    /// The little-endian TIFF block of an export of `width` x `height` pixels. It always fits one APP1 segment.
    #[must_use]
    pub fn block(&self, width: u32, height: u32) -> Vec<u8> {
        let (mut main, exif) = self.fields(width, height);
        // Inline, so filling in the real offset below does not change the size of IFD0.
        main.insert(TAG_EXIF_IFD, Field::long(0));
        if self.gps.is_some() {
            main.insert(TAG_GPS_IFD, Field::long(0));
        }
        let exif_offset = 8 + ifd_size(&main);
        main.insert(TAG_EXIF_IFD, Field::long(exif_offset as u32)); // a few KiB at most
        if self.gps.is_some() {
            main.insert(TAG_GPS_IFD, Field::long((exif_offset + ifd_size(&exif)) as u32));
        }

        let mut out = b"II*\0\x08\0\0\0".to_vec();
        write_ifd(&mut out, &main);
        write_ifd(&mut out, &exif);
        if let Some(gps) = &self.gps {
            write_ifd(&mut out, gps);
        }
        out
    }
}

/// [`ExportExif::of`] and [`ExportExif::block`] in one step.
#[must_use]
pub fn build_export_exif(source: &[u8], width: u32, height: u32) -> Vec<u8> {
    ExportExif::of(source).block(width, height)
}

/// `jpeg` with `tiff` as its Exif APP1 segment, right after SOI or after a leading APP0 (JFIF). `None` when `jpeg` is
/// not a JPEG, its APP0 is cut short, or the block does not fit one segment.
#[must_use]
pub fn insert_exif(jpeg: &[u8], tiff: &[u8]) -> Option<Vec<u8>> {
    insert_segments(jpeg, &[(EXIF_HEADER, tiff)])
}

/// `jpeg` with one APP1 segment for each header and payload, where [`insert_exif`] puts its one.
fn insert_segments(jpeg: &[u8], segments: &[(&[u8], &[u8])]) -> Option<Vec<u8>> {
    if !jpeg.starts_with(&[0xFF, 0xD8]) {
        return None;
    }
    let mut at = 2;
    if jpeg.get(2..4) == Some(&[0xFF, 0xE0]) {
        let length = usize::from(u16::from_be_bytes(jpeg.get(4..6)?.try_into().ok()?));
        if length < 2 {
            return None;
        }
        at = 4usize.checked_add(length)?;
    }
    let head = jpeg.get(..at)?;
    let tail = jpeg.get(at..)?;
    let added = segments.iter().fold(0usize, |total, (header, payload)| {
        total.saturating_add(header.len() + 4).saturating_add(payload.len())
    });
    let mut out = Vec::with_capacity(jpeg.len().saturating_add(added));
    out.extend_from_slice(head);
    for (header, payload) in segments {
        // The segment length counts itself (2) and the header.
        let length = u16::try_from(payload.len().checked_add(header.len() + 2)?).ok()?;
        out.extend_from_slice(&[0xFF, 0xE1]);
        out.extend_from_slice(&length.to_be_bytes());
        out.extend_from_slice(header);
        out.extend_from_slice(payload);
    }
    out.extend_from_slice(tail);
    Some(out)
}

#[cfg(test)]
mod tests {
    use pr_core::metadata::gps::GeoPoint;
    use pr_imaging::gps::{LocationRead, from_tiff};

    use super::ExportExif;

    // The pure bytes of the block: a position is written only when asked for, and reads back.
    #[test]
    fn a_kept_location_reads_back_and_no_location_is_written_without_it() {
        let plain = ExportExif::of(&[]).block(10, 10);
        assert_eq!(from_tiff(&mut plain.as_slice()), LocationRead::Absent);

        let point = GeoPoint::new(-33.5, 151.25, Some(-12.5)).expect("point");
        let block = ExportExif::of(&[]).with_location(point).block(10, 10);
        let LocationRead::Found(read) = from_tiff(&mut block.as_slice()) else {
            panic!("no position");
        };
        assert!((read.latitude + 33.5).abs() < 1e-6, "{read:?}");
        assert!((read.longitude - 151.25).abs() < 1e-6, "{read:?}");
        assert_eq!(read.altitude, Some(-12.5));
    }
}
