//! Rust-only EXIF block of an exported JPEG (docs/LIGHTROOM-PLAN.md, E6). Pure: no WIC, no I/O.
//!
//! The block is BUILT from a whitelist of capture-date and camera tags rather than copied, so GPS, the maker note, the
//! embedded thumbnail and serial numbers cannot get through. Orientation is always 1: the exported pixels are upright.
//! The source EXIF is untrusted: every offset is bounds-checked and a damaged block only gives fewer tags.

use std::collections::BTreeMap;

use pr_imaging::exif_parser::{self, MAX_IFD_ENTRIES};
use pr_imaging::tiff;

const ASCII: u16 = 2;
pub(crate) const SHORT: u16 = 3;
pub(crate) const LONG: u16 = 4;
pub(crate) const RATIONAL: u16 = 5;
pub(crate) const UNDEFINED: u16 = 7;
const SRATIONAL: u16 = 10;
const IFD: u16 = 13;

const TAG_ORIENTATION: u16 = 0x0112;
pub(crate) const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_EXIF_VERSION: u16 = 0x9000;
const TAG_COLOR_SPACE: u16 = 0xA001;
const TAG_PIXEL_WIDTH: u16 = 0xA002;
const TAG_PIXEL_HEIGHT: u16 = 0xA003;

/// Camera tags copied from IFD0, with the field types accepted for each.
const IFD0_TAGS: &[(u16, &[u16])] = &[
    (0x010F, &[ASCII]), // Make
    (0x0110, &[ASCII]), // Model
    (0x0132, &[ASCII]), // DateTime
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
fn copy_field(block: &[u8], entry: i32, field_type: u16, count: u32, little: bool) -> Option<Field> {
    let value = tiff::try_get_value_span(block, entry, field_type, count, little)?;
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
            && let Some(field) = copy_field(block, entry, field_type, count, little)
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
        Self { main, exif }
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
        let exif_offset = 8 + ifd_size(&main);
        main.insert(TAG_EXIF_IFD, Field::long(exif_offset as u32)); // a few KiB at most

        let mut out = b"II*\0\x08\0\0\0".to_vec();
        write_ifd(&mut out, &main);
        write_ifd(&mut out, &exif);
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
    // The segment length counts itself (2) and the "Exif\0\0" header (6).
    let length = u16::try_from(tiff.len().checked_add(8)?).ok()?;
    let mut out = Vec::with_capacity(jpeg.len().saturating_add(tiff.len()).saturating_add(10));
    out.extend_from_slice(head);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(b"Exif\0\0");
    out.extend_from_slice(tiff);
    out.extend_from_slice(tail);
    Some(out)
}
