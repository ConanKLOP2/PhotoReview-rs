//! XMP embedded in a JPEG: change one field by rewriting only the XMP APP1 segment.
//!
//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R7; ADR-D-2026-12-22). Patching is pure: bytes in, new
//! bytes out; `jpeg_writer.rs` puts them on disk. Nothing was checked against a real Lightroom Classic.

use std::io::{self, Read};
use std::ops::Range;

use crate::abstractions::ReadSeek;

use super::model::{LabelNames, XmpChange, XmpError};
use super::sidecar::TEMPLATE;
use super::xmp_patch::patch;
use super::xmp_read;

/// The largest XMP packet (without the APP1 header) that is read or written.
pub const MAX_JPEG_XMP_BYTES: usize = 65_502;

const XMP_HEADER: &[u8] = b"http://ns.adobe.com/xap/1.0/\0";
const EXTENSION_HEADER: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
/// The property that says the packet continues in extension segments.
const EXTENDED_PROPERTY: &[u8] = b"HasExtendedXMP";
/// Namespace of `dcterms:provenance`, which points to a C2PA manifest stored outside the file.
const NS_DCTERMS: &str = "http://purl.org/dc/terms/";
/// Room for later changes in a packet this module creates.
const NEW_PADDING: usize = 2048;
/// Marker, length field and namespace of the XMP segment.
const SEGMENT_OVERHEAD: usize = 4 + XMP_HEADER.len();
/// Segments (and fill bytes) looked at when only the head of a file is read.
const MAX_HEAD_SEGMENTS: u32 = 1024;
const MAX_HEAD_FILL_BYTES: u32 = 65_536;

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
    /// A JUMBF segment (APP11), which is where C2PA signatures are, or an XMP link to an outside manifest.
    Signed,
    /// The old or new packet is above [`MAX_JPEG_XMP_BYTES`].
    SegmentTooLarge,
    /// The XMP segment would change length and the multi-picture index (MPF) cannot be proven to stay right.
    MultiPicture,
    /// The XMP segment would change length, data follows the image, and the camera data (Exif) may point there.
    MakerNote,
    /// The file is larger than the writer reads.
    FileTooLarge,
    /// The new bytes, in memory or read back from disk, are not the expected ones.
    Unverified,
    /// The change would move image data that an edit of the photo is recognised by.
    WouldChangePicture,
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
            JpegXmpError::MultiPicture => f.write_str("JPEG holds several pictures and its index cannot be kept right"),
            JpegXmpError::MakerNote => f.write_str("JPEG camera data may point to what follows the image"),
            JpegXmpError::FileTooLarge => f.write_str("JPEG is too large to rewrite"),
            JpegXmpError::Unverified => f.write_str("the new JPEG did not pass verification"),
            JpegXmpError::WouldChangePicture => f.write_str("JPEG keeps its XMP inside the image data"),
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

/// Whether the packet has `dcterms:provenance` anywhere: the signature it links to covers the bytes of this file.
fn links_a_manifest(packet: &[u8]) -> Result<bool, XmpError> {
    let document = xmp_read::parse(packet)?;
    Ok(document.descendants().any(|node| {
        node.has_tag_name((NS_DCTERMS, "provenance"))
            || node
                .attributes()
                .any(|attribute| attribute.namespace() == Some(NS_DCTERMS) && attribute.name() == "provenance")
    }))
}

/// Apply `change` to the XMP of the JPEG in `jpeg`.
///
/// Returns `None` when the file already says so (or it has no XMP and the change only removes).
/// Otherwise only the XMP APP1 segment differs from the input, or is new. The segment keeps its
/// length when the packet has enough padding. One exception: in a file with a multi-picture index
/// whose XMP segment changes length, the size of the first picture in that index changes too.
pub fn patch_jpeg(
    jpeg: &[u8],
    change: &XmpChange,
    names: &LabelNames,
    metadata_date: &str,
) -> Result<Option<Vec<u8>>, JpegXmpError> {
    // Refusals of the file come first, also for a change that would do nothing.
    let layout = scan(jpeg)?;
    let (range, packet) = match layout.xmp.clone() {
        Some(range) => {
            let old = &jpeg[range.start + SEGMENT_OVERHEAD..range.end];
            if old.len() > MAX_JPEG_XMP_BYTES {
                return Err(JpegXmpError::SegmentTooLarge);
            }
            if old.windows(EXTENDED_PROPERTY.len()).any(|w| w == EXTENDED_PROPERTY) {
                return Err(JpegXmpError::ExtendedXmp);
            }
            if links_a_manifest(old)? {
                return Err(JpegXmpError::Signed);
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
    if segment != range.len() && !offsets_stay_right(jpeg, &layout) {
        return Err(JpegXmpError::MakerNote);
    }
    // The MPF index says where the pictures are and how long they are. Nothing moves when the length stays.
    let fix = match &layout.mpf {
        Some(_) if segment != range.len() => {
            Some(mpf_fix(jpeg, &layout, &range, segment).ok_or(JpegXmpError::MultiPicture)?)
        }
        _ => None,
    };
    // The length field counts itself but not the marker.
    let length = u16::try_from(segment - 2).map_err(|_| JpegXmpError::SegmentTooLarge)?;
    let mut out = Vec::with_capacity(jpeg.len() - range.len() + segment);
    out.extend_from_slice(&jpeg[..range.start]);
    out.extend_from_slice(&[0xFF, 0xE1]);
    out.extend_from_slice(&length.to_be_bytes());
    out.extend_from_slice(XMP_HEADER);
    out.extend_from_slice(&packet);
    out.extend_from_slice(&jpeg[range.end..]);
    if let Some(fix) = fix {
        // The index lies behind the XMP segment, so its field moved with the change of length.
        let at = fix.size_at - range.len() + segment;
        out.get_mut(at..at + 4)
            .ok_or(JpegXmpError::MultiPicture)?
            .copy_from_slice(&fix.size);
    }
    Ok(Some(out))
}

/// Whether `new` is `old` with nothing but its XMP segment replaced or inserted (and, where the multi-picture index
/// makes it necessary, the size of the first picture). Looks at both files itself instead of trusting how `new` was
/// built.
pub fn verify_jpeg_patch(old: &[u8], new: &[u8]) -> Result<(), JpegXmpError> {
    let before = scan(old)?;
    let after = scan(new).map_err(|_| JpegXmpError::Unverified)?;
    let removed = before.xmp.clone().unwrap_or(before.insert_at..before.insert_at);
    let added = after.xmp.ok_or(JpegXmpError::Unverified)?;
    if removed.start != added.start || old.get(..removed.start) != new.get(..added.start) {
        return Err(JpegXmpError::Unverified);
    }
    if added.len() != removed.len() && !offsets_stay_right(old, &before) {
        return Err(JpegXmpError::Unverified);
    }
    let (old_rest, new_rest) = (&old[removed.end..], &new[added.end..]);
    let same = if before.mpf.is_some() && added.len() != removed.len() {
        let fix = mpf_fix(old, &before, &removed, added.len()).ok_or(JpegXmpError::Unverified)?;
        let at = fix.size_at - removed.end;
        old_rest.len() == new_rest.len()
            && new_rest.get(at..at + 4) == Some(&fix.size[..])
            && old_rest.get(..at) == new_rest.get(..at)
            && old_rest.get(at + 4..) == new_rest.get(at + 4..)
    } else {
        old_rest == new_rest
    };
    if same { Ok(()) } else { Err(JpegXmpError::Unverified) }
}

/// The XMP packet of a JPEG whose whole bytes are in `jpeg`, after every refusal of the file structure.
pub(super) fn jpeg_packet(jpeg: &[u8]) -> Result<Option<&[u8]>, JpegXmpError> {
    let Some(range) = scan(jpeg)?.xmp else {
        return Ok(None);
    };
    let packet = &jpeg[range.start + SEGMENT_OVERHEAD..range.end];
    if packet.len() > MAX_JPEG_XMP_BYTES {
        return Err(JpegXmpError::SegmentTooLarge);
    }
    Ok(Some(packet))
}

/// The first XMP packet in the head of a JPEG, reading in sequence and no further than that segment (or the first
/// scan). `None` when there is none or the structure ends or breaks before it.
pub(super) fn head_packet(stream: &mut dyn ReadSeek) -> io::Result<Option<Vec<u8>>> {
    let mut start = [0; 2];
    if !fill(stream, &mut start)? || start != [0xFF, 0xD8] {
        return Ok(None);
    }
    let mut fill_bytes = 0;
    for _ in 0..MAX_HEAD_SEGMENTS {
        let mut marker = [0; 2];
        if !fill(stream, &mut marker)? || marker[0] != 0xFF {
            return Ok(None);
        }
        let mut code = [marker[1]];
        while code[0] == 0xFF {
            fill_bytes += 1;
            if fill_bytes > MAX_HEAD_FILL_BYTES || !fill(stream, &mut code)? {
                return Ok(None);
            }
        }
        match code[0] {
            // TEM has no length.
            0x01 => continue,
            // No length either, or the image data starts: XMP does not come after it.
            0x00 | 0xD0..=0xDA => return Ok(None),
            _ => {}
        }
        let mut length = [0; 2];
        if !fill(stream, &mut length)? {
            return Ok(None);
        }
        let Some(mut payload) = usize::from(u16::from_be_bytes(length)).checked_sub(2) else {
            return Ok(None);
        };
        if code[0] == 0xE1 && payload >= XMP_HEADER.len() {
            let mut header = [0; XMP_HEADER.len()];
            if !fill(stream, &mut header)? {
                return Ok(None);
            }
            payload -= header.len();
            if header[..] == *XMP_HEADER {
                let mut packet = vec![0; payload];
                return Ok(fill(stream, &mut packet)?.then_some(packet));
            }
        }
        // Read, not sought, so that the reads stay in sequence.
        io::copy(&mut (&mut *stream).take(payload as u64), &mut io::sink())?;
    }
    Ok(None)
}

/// Fill `buffer`; `false` when the stream ends first.
fn fill(stream: &mut dyn ReadSeek, buffer: &mut [u8]) -> io::Result<bool> {
    match stream.read_exact(buffer) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error),
    }
}

/// The one field of a multi-picture index that a change of length before it makes stale.
struct MpfFix {
    /// Where the size of the first picture is in the old file.
    size_at: usize,
    /// Its new value, in the byte order of the index.
    size: [u8; 4],
}

/// The new size of the first picture when the XMP segment `xmp` becomes `segment` bytes long, or `None` when the
/// index cannot be proven to stay right with that one change.
///
/// Layout (CIPA DC-007): `FF E2`, segment length, `MPF\0`, then the MP header: byte order (`II*\0` or `MM\0*`) and
/// the offset of the MP index IFD. The IFD has the number of pictures (tag B001) and points to the MP entries (tag
/// B002), 16 bytes per picture: attribute, size, data offset and two dependent entry numbers. Every offset counts
/// from the byte order field, except that the first picture has data offset 0 and its size counts from the start of
/// the file. So a change of length before the MP header moves the header and the other pictures together: their
/// offsets stay right and only the first size is stale. That the other pictures really start where header-relative
/// offsets say is checked by looking for their start marker.
fn mpf_fix(jpeg: &[u8], layout: &Layout, xmp: &Range<usize>, segment: usize) -> Option<MpfFix> {
    let mpf = layout.mpf.clone()?;
    if layout.mpf_unsure || xmp.end > mpf.start {
        return None;
    }
    // Marker, length and `MPF\0`. Nothing of the index is read beyond its segment.
    let base = mpf.start.checked_add(8)?;
    let index = jpeg.get(..mpf.end)?;
    let little = match index.get(base..base.checked_add(4)?)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let short = |at: usize| -> Option<u16> {
        let bytes: [u8; 2] = index.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let long = |at: usize| -> Option<u32> {
        let bytes: [u8; 4] = index.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        })
    };
    let wide = |value: u32| usize::try_from(value).ok();
    // An offset from the header, behind the header itself.
    let from_base = |value: u32| -> Option<usize> { base.checked_add(wide(value).filter(|offset| *offset >= 8)?) };

    let ifd = from_base(long(base.checked_add(4)?)?)?;
    let (mut pictures, mut table) = (None, None);
    for entry in 0..usize::from(short(ifd)?) {
        let at = ifd.checked_add(2 + entry * 12)?;
        let (tag, kind) = (short(at)?, short(at.checked_add(2)?)?);
        let count = long(at.checked_add(4)?)?;
        let value = long(at.checked_add(8)?)?;
        match tag {
            0xB001 if pictures.is_none() && kind == 4 && count == 1 => pictures = Some(wide(value)?),
            0xB002 if table.is_none() && kind == 7 => table = Some((wide(count)?, from_base(value)?)),
            0xB001 | 0xB002 => return None,
            _ => {}
        }
    }
    let (pictures, (length, table)) = (pictures?, table?);
    if pictures == 0 || pictures.checked_mul(16)? != length {
        return None;
    }
    // The whole table lies in the segment, which also bounds the number of pictures.
    index.get(table..table.checked_add(length)?)?;
    if long(table.checked_add(8)?)? != 0 {
        return None;
    }
    let mut lowest = jpeg.len();
    for picture in 1..pictures {
        let at = table.checked_add(picture * 16)?;
        let size = wide(long(at.checked_add(4)?)?)?;
        let offset = wide(long(at.checked_add(8)?)?)?;
        let start = base.checked_add(offset)?;
        if offset == 0
            || size < 4
            || start < layout.end
            || start.checked_add(size)? > jpeg.len()
            || jpeg.get(start..start.checked_add(2)?)? != [0xFF, 0xD8]
        {
            return None;
        }
        lowest = lowest.min(start);
    }
    let size_at = table.checked_add(4)?;
    let size = wide(long(size_at)?)?;
    if size < layout.end || size > lowest {
        return None;
    }
    let new = u32::try_from(size.checked_add(segment)?.checked_sub(xmp.len())?).ok()?;
    Some(MpfFix {
        size_at,
        size: if little { new.to_le_bytes() } else { new.to_be_bytes() },
    })
}

/// Whether a change of length cannot make an offset in the camera data stale: nothing follows the image, or every
/// Exif block is proven to point only inside itself. Offsets in Exif count from its TIFF header, which stays while
/// what follows the image moves. A maker note cannot be checked (Sony's preview pointer, tag 2001, points behind the
/// image), so its presence is enough to refuse.
fn offsets_stay_right(jpeg: &[u8], layout: &Layout) -> bool {
    jpeg.len() <= layout.end
        || layout
            .exif
            .iter()
            .all(|tiff| jpeg.get(tiff.clone()).and_then(self_contained).is_some())
}

/// The most image file directories looked at in one Exif block.
const MAX_IFDS: usize = 16;
/// The most numbers read from the tags that say where something else is, over all directories. Entries may share one
/// table, so the size of the block does not bound this; tables that do not overlap hold half as many at most.
const MAX_OFFSET_VALUES: usize = 65_536;

/// `Some` when the TIFF structure `tiff` holds no maker note and every value and image it points to lies inside it.
/// Anything not understood is `None`.
fn self_contained(tiff: &[u8]) -> Option<()> {
    let little = match tiff.get(..4)? {
        b"II*\0" => true,
        b"MM\0*" => false,
        _ => return None,
    };
    let short = |at: usize| -> Option<u16> {
        let bytes: [u8; 2] = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if little {
            u16::from_le_bytes(bytes)
        } else {
            u16::from_be_bytes(bytes)
        })
    };
    let long = |at: usize| -> Option<usize> {
        let bytes: [u8; 4] = tiff.get(at..at.checked_add(4)?)?.try_into().ok()?;
        let value = if little {
            u32::from_le_bytes(bytes)
        } else {
            u32::from_be_bytes(bytes)
        };
        usize::try_from(value).ok()
    };
    let mut waiting = vec![long(4)?];
    let mut seen = Vec::new();
    let mut values = 0_usize;
    while let Some(ifd) = waiting.pop() {
        if seen.contains(&ifd) {
            continue;
        }
        if seen.len() >= MAX_IFDS {
            return None;
        }
        seen.push(ifd);
        let entries = usize::from(short(ifd)?);
        // Where the pictures of this directory (thumbnail or strips) start and how long they are.
        let (mut starts, mut lengths) = (Vec::new(), Vec::new());
        for entry in 0..entries {
            let at = ifd.checked_add(2 + entry * 12)?;
            let (tag, kind) = (short(at)?, short(at.checked_add(2)?)?);
            let count = long(at.checked_add(4)?)?;
            let width: usize = match kind {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 | 13 => 4,
                5 | 10 | 12 => 8,
                _ => return None,
            };
            let size = count.checked_mul(width)?;
            let data = if size > 4 {
                long(at.checked_add(8)?)?
            } else {
                at.checked_add(8)?
            };
            tiff.get(data..data.checked_add(size)?)?;
            // Maker note, and the private data of DNG, which is one too.
            if matches!(tag, 0x927C | 0xC634) {
                return None;
            }
            // The numbers of a tag that says where something else is.
            if matches!(
                tag,
                0x0111 | 0x0117 | 0x014A | 0x0201 | 0x0202 | 0x8769 | 0x8825 | 0xA005
            ) {
                values = values.checked_add(count).filter(|total| *total <= MAX_OFFSET_VALUES)?;
                for index in 0..count {
                    let number = match width {
                        2 => usize::from(short(data.checked_add(index * 2)?)?),
                        4 => long(data.checked_add(index * 4)?)?,
                        _ => return None,
                    };
                    match tag {
                        0x0111 | 0x0201 => starts.push(number),
                        0x0117 | 0x0202 => lengths.push(number),
                        _ => waiting.push(number),
                    }
                }
            }
        }
        if starts.len() != lengths.len() {
            return None;
        }
        for (start, length) in starts.into_iter().zip(lengths) {
            tiff.get(start..start.checked_add(length)?)?;
        }
        // A block that ends with its last entry has no next directory.
        let next = ifd.checked_add(2 + entries * 12)?;
        if next < tiff.len() {
            let next = long(next)?;
            if next != 0 {
                waiting.push(next);
            }
        }
    }
    Some(())
}

struct Layout {
    /// The whole XMP segment, from its marker (after any fill bytes) to its end.
    xmp: Option<Range<usize>>,
    /// Where a new XMP segment goes: after the leading APP0 and Exif segments.
    insert_at: usize,
    /// The first multi-picture index segment (APP2 `MPF`).
    mpf: Option<Range<usize>>,
    /// A second such segment, or one behind image data: the index is not understood.
    mpf_unsure: bool,
    /// Just past the end-of-image marker of the first picture.
    end: usize,
    /// The TIFF structure of every Exif segment of the first picture.
    exif: Vec<Range<usize>>,
}

/// Walk every segment and scan up to the end of the image. Bytes after it are not looked at.
fn scan(jpeg: &[u8]) -> Result<Layout, JpegXmpError> {
    if !jpeg.starts_with(&[0xFF, 0xD8]) {
        return Err(JpegXmpError::NotJpeg);
    }
    let mut layout = Layout {
        xmp: None,
        insert_at: 2,
        mpf: None,
        mpf_unsure: false,
        end: 0,
        exif: Vec::new(),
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
            0xD9 if seen_scan => {
                layout.end = pos + 2;
                return Ok(layout);
            }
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
            0xE1 if payload.starts_with(b"Exif\0\0") => layout.exif.push(pos + 10..end),
            // Any JUMBF: the continuation packets of a C2PA manifest do not all name it.
            0xEB if payload.starts_with(b"JP") => return Err(JpegXmpError::Signed),
            0xE2 if payload.starts_with(b"MPF\0") => {
                layout.mpf_unsure |= seen_scan || layout.mpf.is_some();
                layout.mpf.get_or_insert(pos..end);
            }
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
