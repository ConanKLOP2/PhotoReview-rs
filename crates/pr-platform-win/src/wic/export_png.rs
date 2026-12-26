//! Rust-only PNG export: RGB with no alpha, 8 or 16 bits a channel, with the sRGB profile and the EXIF an export keeps.
//!
//! WIC compresses the pixels; the file is then put together from its chunks: signature and IHDR, an `iCCP` and an `eXIf`
//! chunk made here, and the chunks of the encoder without those that describe colour or EXIF. The encoded bytes are
//! held in memory while the file is written and are never copied; the pixels are released before that.

use std::io::{self, Write};
use std::ops::Range;
use std::sync::Arc;

use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::srgb_icc::srgb_icc;
use pr_core::sync::CancelToken;
use pr_imaging::develop::raw_base::RgbU16;
use pr_imaging::pixels::PixelBuffer;

use crate::wic::cache_image::{encode_png_rgb, encode_png_rgb16};
use crate::wic::export::{ExportContent, ExportError};
use crate::wic::export_exif::ExportExif;

const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
/// The whole last chunk: no data, and the CRC of its type.
const IEND: [u8; 12] = [0, 0, 0, 0, b'I', b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82];
/// Where the IHDR chunk ends: the signature, then 13 bytes of data in a chunk.
const IHDR_END: usize = 8 + 12 + 13;
/// IHDR colour type of RGB.
const RGB: u8 = 2;
/// Chunks of the encoder that are replaced here or would contradict the profile.
const DROPPED: [[u8; 4]; 5] = [*b"sRGB", *b"gAMA", *b"cHRM", *b"iCCP", *b"eXIf"];

/// A PNG file: `head`, then the ranges `kept` of `encoded`.
#[derive(Debug)]
pub struct PngContent {
    /// Signature, IHDR, iCCP, eXIf and, with texts, iTXt.
    head: Vec<u8>,
    encoded: Vec<u8>,
    kept: Vec<Range<usize>>,
    sixteen: bool,
}

impl PngContent {
    /// The PNG of upright sRGB `pixels`, with 16 bits a channel when `sixteen`. The fourth byte of a pixel is dropped,
    /// as the JPEG export does. A cancel is seen between bands of rows.
    pub fn new(
        pixels: Arc<PixelBuffer>,
        sixteen: bool,
        exif: &ExportExif,
        cancel: &CancelToken,
    ) -> Result<Self, ExportError> {
        let encoded = encode_png_rgb(&pixels, sixteen, &|| cancel.is_canceled())?.ok_or(ExportError::Canceled)?;
        // Not needed while the file is written and read back.
        drop(pixels);
        Self::from_encoded(encoded, sixteen, exif)
    }

    /// [`Self::new`] of the samples of `picture`, at 16 bits a channel.
    pub fn deep(picture: RgbU16, exif: &ExportExif, cancel: &CancelToken) -> Result<Self, ExportError> {
        let encoded = encode_png_rgb16(&picture, &|| cancel.is_canceled())?.ok_or(ExportError::Canceled)?;
        drop(picture);
        Self::from_encoded(encoded, true, exif)
    }

    /// The export of `encoded`, the PNG an encoder made of an RGB picture. Refused when it is not one of that depth or a
    /// chunk does not fit it.
    pub fn from_encoded(encoded: Vec<u8>, sixteen: bool, exif: &ExportExif) -> Result<Self, ExportError> {
        let (width, height) = header_size(&encoded, sixteen).ok_or(ExportError::BadContent)?;
        let kept = kept_ranges(&encoded).ok_or(ExportError::BadContent)?;
        let mut head = encoded.get(..IHDR_END).ok_or(ExportError::BadContent)?.to_vec();
        push_chunk(&mut head, *b"iCCP", &profile_data(&srgb_icc()));
        push_chunk(&mut head, *b"eXIf", &exif.block(width, height));
        if let Some(packet) = exif.xmp() {
            // Keyword, not compressed (flag and method), no language and no translated keyword.
            let mut text = b"XML:com.adobe.xmp\0\0\0\0\0".to_vec();
            text.extend_from_slice(packet);
            push_chunk(&mut head, *b"iTXt", &text);
        }
        Ok(Self {
            head,
            encoded,
            kept,
            sixteen,
        })
    }
}

/// Width and height of the IHDR of an RGB PNG with the depth asked for.
fn header_size(encoded: &[u8], sixteen: bool) -> Option<(u32, u32)> {
    let header = encoded.get(..IHDR_END)?;
    let depth = if sixteen { 16 } else { 8 };
    let start = header.get(..16)?;
    if start[..8] != SIGNATURE || start[8..] != *b"\0\0\0\x0DIHDR" || header[24] != depth || header[25] != RGB {
        return None;
    }
    let width = u32::from_be_bytes(header[16..20].try_into().ok()?);
    let height = u32::from_be_bytes(header[20..24].try_into().ok()?);
    (width > 0 && height > 0).then_some((width, height))
}

/// The bytes of the chunks after IHDR that the export keeps, neighbours joined. `None` unless every chunk fits and IEND
/// ends the file.
fn kept_ranges(encoded: &[u8]) -> Option<Vec<Range<usize>>> {
    let mut kept: Vec<Range<usize>> = Vec::new();
    let mut at = IHDR_END;
    loop {
        let start = encoded.get(at..at.checked_add(8)?)?;
        let length = usize::try_from(u32::from_be_bytes(start[..4].try_into().ok()?)).ok()?;
        let kind: [u8; 4] = start[4..].try_into().ok()?;
        // Length, type and CRC take 12 bytes beside the data.
        let end = at.checked_add(12)?.checked_add(length)?;
        if end > encoded.len() {
            return None;
        }
        if !DROPPED.contains(&kind) {
            match kept.last_mut() {
                Some(last) if last.end == at => last.end = end,
                _ => kept.push(at..end),
            }
        }
        if kind == *b"IEND" {
            return (end == encoded.len()).then_some(kept);
        }
        at = end;
    }
}

/// Appends a chunk. The data made here is at most a few tens of KiB.
fn push_chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let checked = out.len();
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[checked..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

/// The data of an `iCCP` chunk: the name, compression method 0 and the profile as a zlib stream of stored blocks.
fn profile_data(profile: &[u8]) -> Vec<u8> {
    let mut data = b"sRGB\0\0".to_vec();
    data.extend_from_slice(&[0x78, 0x01]);
    let mut blocks = profile.chunks(usize::from(u16::MAX)).peekable();
    while let Some(block) = blocks.next() {
        data.push(u8::from(blocks.peek().is_none()));
        // At most `u16::MAX`.
        let length = block.len() as u16;
        data.extend_from_slice(&length.to_le_bytes());
        data.extend_from_slice(&(!length).to_le_bytes());
        data.extend_from_slice(block);
    }
    data.extend_from_slice(&adler32(profile).to_be_bytes());
    data
}

fn adler32(data: &[u8]) -> u32 {
    let (low, high) = data.iter().fold((1u32, 0u32), |(low, high), &byte| {
        let low = (low + u32::from(byte)) % 65_521;
        (low, (high + low) % 65_521)
    });
    (high << 16) | low
}

/// The CRC of a chunk, over its type and data.
fn crc32(data: &[u8]) -> u32 {
    !data.iter().fold(u32::MAX, |crc, &byte| {
        (0..8).fold(crc ^ u32::from(byte), |crc, _| {
            (crc >> 1) ^ (0xEDB8_8320 & (crc & 1).wrapping_neg())
        })
    })
}

impl ExportContent for PngContent {
    fn byte_len(&self) -> u64 {
        self.kept.iter().fold(self.head.len() as u64, |total, range| {
            total.saturating_add(range.len() as u64)
        })
    }

    fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        out.write_all(&self.head)?;
        for range in &self.kept {
            out.write_all(&self.encoded[range.clone()])?;
        }
        Ok(())
    }

    fn is_complete(&self) -> bool {
        self.head.starts_with(&SIGNATURE)
            && self.head.get(12..16) == Some(b"IHDR".as_slice())
            && self
                .kept
                .last()
                .is_some_and(|range| self.encoded[range.clone()].ends_with(&IEND))
    }

    fn extension(&self) -> &'static str {
        let format = if self.sixteen {
            ExportFormat::Png16
        } else {
            ExportFormat::Png8
        };
        format.extension()
    }
}
