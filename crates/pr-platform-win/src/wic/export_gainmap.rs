//! Rust-only (no C# counterpart): an HDR JPEG (Ultra HDR 1.1,
//! <https://developer.android.com/media/platform/hdr-image-format>) of a normal JPEG and its gain map. Pure: no WIC,
//! no I/O of its own. A viewer that does not know the format shows the normal picture.
//! See docs/adr/ADR-D-2026-12-28-dng-and-hdr.md.
//!
//! The file is the primary JPEG (XMP `GContainer` directory, sRGB ICC, CIPA DC-007 MPF index) followed by the gain map
//! JPEG with its `hdrgm` XMP. The MPF layout is the one libultrahdr writes (`lib/src/multipictureformat.cpp`,
//! Apache-2.0 / MIT, <https://github.com/google/libultrahdr>); no code is copied. ISO 21496-1 is not written.
//!
//! This product includes Gain Map technology under license by Adobe.

use std::io::{self, Write};

use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::srgb_icc::srgb_icc;
use pr_core::metadata::MAX_JPEG_XMP_BYTES;

use crate::wic::export::{ExportContent, ExportError};
use crate::wic::export_tiff::too_large;

const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXIF_HEADER: &[u8] = b"Exif\0\0";
const ICC_HEADER: &[u8] = b"ICC_PROFILE\0";
const MPF_HEADER: &[u8] = b"MPF\0";
const APP0: u8 = 0xE0;
const APP1: u8 = 0xE1;
const APP2: u8 = 0xE2;
const START_OF_SCAN: u8 = 0xDA;
/// The whole MPF segment: marker, length, `MPF\0`, the endian header, a directory of three tags and two entries.
const MPF_SEGMENT: usize = 90;
/// From the start of the MPF segment to its endian header, from which the offsets count.
const MPF_ENDIAN_AT: usize = 8;
/// The attribute of the first entry: the primary image of the file, a JPEG.
const MPF_PRIMARY: u32 = 0x0003_0000;
/// The most stops a gain map stands for.
const MAX_LOG2: f32 = 16.0;

const RDF_END: &str = "</rdf:RDF>";
const PACKET_START: &str = "<x:xmpmeta xmlns:x=\"adobe:ns:meta/\">\
<rdf:RDF xmlns:rdf=\"http://www.w3.org/1999/02/22-rdf-syntax-ns#\">";
const PACKET_END: &str = "</rdf:RDF></x:xmpmeta>";

/// A JPEG cut at its scan.
struct Parts<'a> {
    /// APP0 and Exif, which stay in front.
    lead: Vec<&'a [u8]>,
    xmp: Option<&'a [u8]>,
    icc: Vec<&'a [u8]>,
    others: Vec<&'a [u8]>,
    /// From the start of the scan to the end of the image.
    scan: &'a [u8],
}

/// `None` when `jpeg` is not a whole JPEG, or already has an MPF index or two XMP packets.
fn parts(jpeg: &[u8]) -> Option<Parts<'_>> {
    if !is_whole_jpeg(jpeg) {
        return None;
    }
    let mut lead = Vec::new();
    let mut xmp = None;
    let mut icc = Vec::new();
    let mut others = Vec::new();
    let mut at = 2;
    loop {
        let &[0xFF, marker] = jpeg.get(at..at + 2)? else {
            return None;
        };
        if marker == START_OF_SCAN {
            break;
        }
        // No marker without a length belongs in a header.
        if matches!(marker, 0x00..=0x01 | 0xD0..=0xD9 | 0xFF) {
            return None;
        }
        let length = usize::from(u16::from_be_bytes(jpeg.get(at + 2..at + 4)?.try_into().ok()?));
        if length < 2 {
            return None;
        }
        let segment = jpeg.get(at..at + 2 + length)?;
        let payload = segment.get(4..)?;
        if marker == APP0 || (marker == APP1 && payload.starts_with(EXIF_HEADER)) {
            lead.push(segment);
        } else if marker == APP1 && payload.starts_with(XMP_HEADER) {
            if xmp.replace(payload.get(XMP_HEADER.len()..)?).is_some() {
                return None;
            }
        } else if marker == APP2 && payload.starts_with(ICC_HEADER) {
            icc.push(segment);
        } else if marker == APP2 && payload.starts_with(MPF_HEADER) {
            return None;
        } else {
            others.push(segment);
        }
        at += segment.len();
    }
    Some(Parts {
        lead,
        xmp,
        icc,
        others,
        scan: jpeg.get(at..)?,
    })
}

fn is_whole_jpeg(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes.starts_with(&[0xFF, 0xD8]) && bytes.ends_with(&[0xFF, 0xD9])
}

/// The segment `marker` of `header` and `payload`; `None` when they do not fit one.
fn segment(marker: u8, header: &[u8], payload: &[u8]) -> Option<Vec<u8>> {
    let length = u16::try_from(header.len().checked_add(payload.len())?.checked_add(2)?).ok()?;
    let mut out = vec![0xFF, marker];
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(header);
    out.extend_from_slice(payload);
    Some(out)
}

/// The APP1 of `packet`, which may be at most [`MAX_JPEG_XMP_BYTES`] long.
fn xmp_segment(packet: &str) -> Result<Vec<u8>, ExportError> {
    if packet.len() > MAX_JPEG_XMP_BYTES {
        return Err(ExportError::BadContent);
    }
    segment(APP1, XMP_HEADER, packet.as_bytes()).ok_or(ExportError::BadContent)
}

/// The XMP of the primary image: the directory of the two images, the gain map `gain_length` bytes long, added to
/// `existing` when the picture has a packet already.
fn primary_packet(existing: Option<&[u8]>, gain_length: usize) -> Result<String, ExportError> {
    let description = format!(
        "<rdf:Description rdf:about=\"\" \
xmlns:Container=\"http://ns.google.com/photos/1.0/container/\" \
xmlns:Item=\"http://ns.google.com/photos/1.0/container/item/\" \
xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\" hdrgm:Version=\"1.0\">\
<Container:Directory><rdf:Seq>\
<rdf:li rdf:parseType=\"Resource\"><Container:Item Item:Semantic=\"Primary\" Item:Mime=\"image/jpeg\"/></rdf:li>\
<rdf:li rdf:parseType=\"Resource\"><Container:Item Item:Semantic=\"GainMap\" Item:Mime=\"image/jpeg\" \
Item:Length=\"{gain_length}\"/></rdf:li>\
</rdf:Seq></Container:Directory></rdf:Description>"
    );
    let Some(existing) = existing else {
        return Ok(format!("{PACKET_START}{description}{PACKET_END}"));
    };
    let existing = std::str::from_utf8(existing).map_err(|_| ExportError::BadContent)?;
    let end = existing.rfind(RDF_END).ok_or(ExportError::BadContent)?;
    let (head, tail) = existing.split_at(end);
    Ok(format!("{head}{description}{tail}"))
}

/// The XMP of the gain map: how to read its bytes.
fn gain_packet(max_log2: f32) -> String {
    format!(
        "{PACKET_START}<rdf:Description rdf:about=\"\" xmlns:hdrgm=\"http://ns.adobe.com/hdr-gain-map/1.0/\" \
hdrgm:Version=\"1.0\" hdrgm:GainMapMin=\"0\" hdrgm:GainMapMax=\"{max_log2}\" hdrgm:Gamma=\"1\" \
hdrgm:OffsetSDR=\"0.015625\" hdrgm:OffsetHDR=\"0.015625\" hdrgm:HDRCapacityMin=\"0\" \
hdrgm:HDRCapacityMax=\"{max_log2}\" hdrgm:BaseRenditionIsHDR=\"False\"/>{PACKET_END}"
    )
}

/// The MPF segment of a primary image of `primary` bytes and a gain map of `gain` bytes, `gain_offset` bytes after the
/// endian header. Big-endian.
fn mpf_segment(primary: u32, gain: u32, gain_offset: u32) -> Vec<u8> {
    let mut out = vec![0xFF, APP2];
    out.extend_from_slice(&(MPF_SEGMENT as u16 - 2).to_be_bytes());
    out.extend_from_slice(MPF_HEADER);
    out.extend_from_slice(b"MM\0*");
    out.extend_from_slice(&8u32.to_be_bytes()); // the directory follows
    out.extend_from_slice(&3u16.to_be_bytes());
    let mut tag = |id: u16, field_type: u16, count: u32, value: [u8; 4]| {
        out.extend_from_slice(&id.to_be_bytes());
        out.extend_from_slice(&field_type.to_be_bytes());
        out.extend_from_slice(&count.to_be_bytes());
        out.extend_from_slice(&value);
    };
    tag(0xB000, 7, 4, *b"0100"); // MPF version
    tag(0xB001, 4, 1, 2u32.to_be_bytes()); // number of images
    tag(0xB002, 7, 32, 50u32.to_be_bytes()); // the entries, after this directory
    out.extend_from_slice(&0u32.to_be_bytes()); // no further directory
    for (attribute, size, offset) in [(MPF_PRIMARY, primary, 0), (0, gain, gain_offset)] {
        out.extend_from_slice(&attribute.to_be_bytes());
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(&offset.to_be_bytes());
        out.extend_from_slice(&[0; 4]); // no dependent images
    }
    out
}

/// The gain map image: `jpeg` with the XMP of `max_log2`.
fn gain_image(jpeg: &[u8], max_log2: f32) -> Result<Vec<u8>, ExportError> {
    let parts = parts(jpeg)
        .filter(|parts| parts.xmp.is_none())
        .ok_or(ExportError::BadContent)?;
    let mut out = vec![0xFF, 0xD8];
    out.extend(parts.lead.concat());
    out.extend(xmp_segment(&gain_packet(max_log2))?);
    out.extend(parts.icc.concat());
    out.extend(parts.others.concat());
    out.extend_from_slice(parts.scan);
    Ok(out)
}

/// The file and the length of its primary image.
fn build(primary_jpeg: &[u8], gain_jpeg: &[u8], max_log2: f32) -> Result<(Vec<u8>, usize), ExportError> {
    // False for a NaN. Without any gain there is no map to write: export the plain JPEG.
    if !(max_log2 > 0.0 && max_log2 <= MAX_LOG2) {
        return Err(ExportError::BadContent);
    }
    let gain = gain_image(gain_jpeg, max_log2)?;
    let primary = parts(primary_jpeg).ok_or(ExportError::BadContent)?;
    let xmp = xmp_segment(&primary_packet(primary.xmp, gain.len())?)?;
    let icc = if primary.icc.is_empty() {
        // One chunk of one.
        segment(APP2, b"ICC_PROFILE\0\x01\x01", &srgb_icc()).ok_or(ExportError::BadContent)?
    } else {
        primary.icc.concat()
    };

    let mut out = vec![0xFF, 0xD8];
    out.extend(primary.lead.concat());
    out.extend(xmp);
    out.extend(icc);
    let mpf_at = out.len();
    let others = primary.others.concat();
    let primary_length = mpf_at + MPF_SEGMENT + others.len() + primary.scan.len();
    let size = |length: usize| u32::try_from(length).map_err(|_| too_large(u64::MAX));
    out.extend(mpf_segment(
        size(primary_length)?,
        size(gain.len())?,
        size(primary_length - (mpf_at + MPF_ENDIAN_AT))?,
    ));
    out.extend(others);
    out.extend_from_slice(primary.scan);
    out.extend(gain);
    Ok((out, primary_length))
}

/// `primary_jpeg` (sRGB, upright) and `gain_jpeg` (the bytes of [`pr_imaging::hdr::gainmap::GainMap`], stored in the
/// same orientation) as one HDR JPEG; `max_log2` is that of the map and above 0. An XMP packet of the primary image
/// keeps its content; a packet above [`MAX_JPEG_XMP_BYTES`], a picture that is not a whole JPEG and one that already
/// holds further images are [`ExportError::BadContent`].
pub fn assemble(primary_jpeg: &[u8], gain_jpeg: &[u8], max_log2: f32) -> Result<Vec<u8>, ExportError> {
    build(primary_jpeg, gain_jpeg, max_log2).map(|(file, _)| file)
}

/// An HDR JPEG to publish.
#[derive(Debug)]
pub struct GainMapContent {
    file: Vec<u8>,
    primary_length: usize,
}

impl GainMapContent {
    /// [`assemble`].
    pub fn new(primary_jpeg: &[u8], gain_jpeg: &[u8], max_log2: f32) -> Result<Self, ExportError> {
        build(primary_jpeg, gain_jpeg, max_log2).map(|(file, primary_length)| Self { file, primary_length })
    }
}

impl ExportContent for GainMapContent {
    fn byte_len(&self) -> u64 {
        u64::try_from(self.file.len()).unwrap_or(u64::MAX)
    }

    fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        out.write_all(&self.file)
    }

    /// Both pictures are whole.
    fn is_complete(&self) -> bool {
        self.file
            .split_at_checked(self.primary_length)
            .is_some_and(|(primary, gain)| is_whole_jpeg(primary) && is_whole_jpeg(gain))
    }

    fn extension(&self) -> &'static str {
        ExportFormat::Jpeg.extension()
    }
}
