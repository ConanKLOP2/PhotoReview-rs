//! XMP embedded in a JPEG: change one field by rewriting only the XMP APP1 segment.
//!
//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R7; ADR-D-2026-12-22). Pure: bytes in, new bytes out.
//! Nothing calls it yet, and nothing was checked against a real Lightroom Classic.

use std::ops::Range;

use super::model::{LabelNames, XmpChange, XmpError};
use super::sidecar::TEMPLATE;
use super::xmp_patch::patch;

/// The largest XMP packet (without the APP1 header) that is read or written.
pub const MAX_JPEG_XMP_BYTES: usize = 65_502;

const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXTENSION_HEADER: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
/// The property that says the packet continues in extension segments.
const EXTENDED_PROPERTY: &[u8] = b"HasExtendedXMP";
/// Room for later changes in a packet this module creates.
const NEW_PADDING: usize = 2048;
/// Marker, length field and namespace of the XMP segment.
const SEGMENT_OVERHEAD: usize = 4 + XMP_HEADER.len();

/// Why a JPEG is refused. A refused file must be left untouched.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JpegXmpError {
    /// The bytes do not start like a JPEG.
    NotJpeg,
    /// Broken segment structure or no end of image.
    Damaged,
    /// The XMP continues in extension segments.
    ExtendedXmp,
    /// More than one XMP segment.
    SeveralXmp,
    /// A JUMBF segment (APP11), which is where C2PA signatures are.
    Signed,
    /// The old or new packet is above [`MAX_JPEG_XMP_BYTES`].
    SegmentTooLarge,
    /// The file has a multi-picture index (MPF) and the XMP segment would change length.
    MultiPicture,
    /// The packet itself is refused.
    Xmp(XmpError),
}

impl std::fmt::Display for JpegXmpError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            JpegXmpError::NotJpeg => f.write_str("file is not a JPEG"),
            JpegXmpError::Damaged => f.write_str("JPEG is damaged"),
            JpegXmpError::ExtendedXmp => f.write_str("JPEG has extended XMP"),
            JpegXmpError::SeveralXmp => f.write_str("JPEG has more than one XMP segment"),
            JpegXmpError::Signed => f.write_str("JPEG is signed"),
            JpegXmpError::SegmentTooLarge => f.write_str("XMP does not fit in one JPEG segment"),
            JpegXmpError::MultiPicture => f.write_str("JPEG holds several pictures and its XMP cannot grow"),
            JpegXmpError::Xmp(error) => std::fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for JpegXmpError {}

impl From<XmpError> for JpegXmpError {
    fn from(error: XmpError) -> Self {
        JpegXmpError::Xmp(error)
    }
}

/// Apply `change` to the XMP of the JPEG in `jpeg`.
///
/// Returns `None` when the file already says so (or it has no XMP and the change only removes).
/// Otherwise only the XMP APP1 segment differs from the input, or is new. The segment keeps its
/// length when the packet has enough padding.
pub fn patch_jpeg(
    jpeg: &[u8],
    change: &XmpChange,
    names: &LabelNames,
    metadata_date: &str,
) -> Result<Option<Vec<u8>>, JpegXmpError> {
    // Refusals of the file come first, also for a change that would do nothing.
    let layout = scan(jpeg)?;
    let (range, packet) = match layout.xmp {
        Some(range) => {
            let old = &jpeg[range.start + SEGMENT_OVERHEAD..range.end];
            if old.len() > MAX_JPEG_XMP_BYTES {
                return Err(JpegXmpError::SegmentTooLarge);
            }
            if old.windows(EXTENDED_PROPERTY.len()).any(|w| w == EXTENDED_PROPERTY) {
                return Err(JpegXmpError::ExtendedXmp);
            }
            let Some(mut new) = patch(old, change, names, metadata_date)? else {
                return Ok(None);
            };
            fit(&mut new, old.len());
            (range, new)
        }
        None => {
            if change.clears() {
                return Ok(None);
            }
            let Some(mut new) = patch(TEMPLATE.as_bytes(), change, names, metadata_date)? else {
                return Ok(None);
            };
            let padded = new.len() + NEW_PADDING;
            fit(&mut new, padded);
            (layout.insert_at..layout.insert_at, new)
        }
    };
    if packet.len() > MAX_JPEG_XMP_BYTES {
        return Err(JpegXmpError::SegmentTooLarge);
    }
    let segment = SEGMENT_OVERHEAD + packet.len();
    // The MPF index holds file offsets of the other pictures.
    if layout.multi_picture && segment != range.len() {
        return Err(JpegXmpError::MultiPicture);
    }
    // The length field counts itself but not the marker.
    let length = u16::try_from(segment - 2).map_err(|_| JpegXmpError::SegmentTooLarge)?;
    let mut out = Vec::with_capacity(jpeg.len() - range.len() + segment);
    out.extend_from_slice(&jpeg[..range.start]);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(XMP_HEADER);
    out.extend_from_slice(&packet);
    out.extend_from_slice(&jpeg[range.end..]);
    Ok(Some(out))
}

struct Layout {
    /// The whole XMP segment, from its marker (after any fill bytes) to its end.
    xmp: Option<Range<usize>>,
    /// Where a new XMP segment goes: after the leading APP0 and Exif segments.
    insert_at: usize,
    multi_picture: bool,
}

/// Walk every segment and scan up to the end of the image. Bytes after it are not looked at.
fn scan(jpeg: &[u8]) -> Result<Layout, JpegXmpError> {
    if !jpeg.starts_with(&[0xFF, 0xD8]) {
        return Err(JpegXmpError::NotJpeg);
    }
    let mut layout = Layout {
        xmp: None,
        insert_at: 2,
        multi_picture: false,
    };
    let mut pos = 2;
    let mut seen_frame = false;
    let mut seen_scan = false;
    let mut leading = true;
    loop {
        if jpeg.get(pos) != Some(&0xFF) {
            return Err(JpegXmpError::Damaged);
        }
        // Fill bytes.
        while jpeg.get(pos + 1) == Some(&0xFF) {
            pos += 1;
        }
        let code = *jpeg.get(pos + 1).ok_or(JpegXmpError::Damaged)?;
        match code {
            // End of image.
            0xD9 if seen_scan => return Ok(layout),
            // TEM has no length.
            0x01 => {
                pos += 2;
                leading = false;
                continue;
            }
            0x00 | 0xD0..=0xD9 => return Err(JpegXmpError::Damaged),
            _ => {}
        }
        let Some(&[high, low]) = jpeg.get(pos + 2..pos + 4) else {
            return Err(JpegXmpError::Damaged);
        };
        let length = usize::from(u16::from_be_bytes([high, low]));
        let end = pos + 2 + length;
        if length < 2 || end > jpeg.len() {
            return Err(JpegXmpError::Damaged);
        }
        let payload = &jpeg[pos + 4..end];
        match code {
            0xE1 if payload.starts_with(XMP_HEADER) => {
                // XMP does not belong after image data.
                if seen_scan {
                    return Err(JpegXmpError::Damaged);
                }
                if layout.xmp.is_some() {
                    return Err(JpegXmpError::SeveralXmp);
                }
                layout.xmp = Some(pos..end);
            }
            0xE1 if payload.starts_with(EXTENSION_HEADER) => return Err(JpegXmpError::ExtendedXmp),
            // Any JUMBF: the continuation packets of a C2PA manifest do not all name it.
            0xEB if payload.starts_with(b"JP") => return Err(JpegXmpError::Signed),
            0xE2 if payload.starts_with(b"MPF\0") => layout.multi_picture = true,
            // DHT, JPG and DAC share the range of the frame markers.
            0xC4 | 0xC8 | 0xCC => {}
            0xC0..=0xCF => seen_frame = true,
            0xDA if !seen_frame => return Err(JpegXmpError::Damaged),
            _ => {}
        }
        if leading && (code == 0xE0 || (code == 0xE1 && payload.starts_with(b"Exif\0\0"))) {
            layout.insert_at = end;
        } else {
            leading = false;
        }
        pos = end;
        if code == 0xDA {
            seen_scan = true;
            pos = next_marker(jpeg, pos).ok_or(JpegXmpError::Damaged)?;
        }
    }
}

/// The first marker at or after `from`, past entropy-coded data with its stuffed and restart bytes.
fn next_marker(jpeg: &[u8], from: usize) -> Option<usize> {
    jpeg.get(from..)?
        .windows(2)
        .position(|pair| pair[0] == 0xFF && !matches!(pair[1], 0x00 | 0xD0..=0xD7 | 0xFF))
        .map(|offset| from + offset)
}

/// The position of the trailer of a writable packet (`<?xpacket end="w"?>`), where its padding ends.
///
/// Only a processing instruction that ends the packet counts: the same text in a comment, CDATA or
/// another processing instruction is data of the document, which must not be padded.
fn padding_end(packet: &[u8]) -> Option<usize> {
    const TRAILER: &[u8] = b"<?xpacket end=";
    let at = packet.windows(TRAILER.len()).rposition(|w| w == TRAILER)?;
    let (mode, rest) = packet[at + TRAILER.len()..].split_at_checked(3)?;
    let close = rest.windows(2).position(|w| w == b"?>")?;
    if !matches!(mode, b"\"w\"" | b"'w'") || !rest[close + 2..].iter().all(is_space) {
        return None;
    }
    // Behind an unclosed `<?` the trailer would be part of that instruction.
    let before = &packet[..at];
    let opened = before.windows(2).rposition(|w| w == b"<?");
    let closed = before.windows(2).rposition(|w| w == b"?>");
    (opened <= closed).then_some(at)
}

/// White space as XML defines it.
fn is_space(byte: &u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\r' | b'\n')
}

/// Grow or shrink the padding so that the packet is `length` bytes long. A packet without enough
/// padding is left as it is.
fn fit(packet: &mut Vec<u8>, length: usize) {
    let Some(at) = padding_end(packet) else {
        return;
    };
    if packet.len() < length {
        let spaces = length - packet.len();
        packet.splice(at..at, std::iter::repeat_n(b' ', spaces));
    } else {
        let excess = packet.len() - length;
        let run = packet[..at].iter().rev().take_while(|byte| is_space(byte)).count();
        if excess <= run {
            packet.drain(at - excess..at);
        }
    }
}
