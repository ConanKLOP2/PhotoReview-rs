//! Rust-only TIFF export. Pure: no WIC, no I/O of its own.
//!
//! Classic little-endian TIFF, uncompressed, chunky RGB in strips, with the sRGB profile and the EXIF an export keeps
//! ([`ExportExif`]). The header and both directories come first and are built in memory; the pixels follow and are
//! converted a band at a time while the file is written, so there is no second full-size buffer. A 16-bit file holds
//! either the 8-bit levels of a [`PixelBuffer`] or the samples of an [`RgbU16`].

use std::io::{self, Write};
use std::sync::Arc;

use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::srgb_icc::srgb_icc;
use pr_imaging::develop::raw_base::RgbU16;
use pr_imaging::pixels::PixelBuffer;

use crate::wic::cache_image::EncodeError;
use crate::wic::export::{ExportContent, ExportError};
use crate::wic::export_exif::{
    BYTE, ExportExif, Field, Fields, LONG, RATIONAL, SHORT, TAG_EXIF_IFD, TAG_GPS_IFD, UNDEFINED, ifd_size, write_ifd,
};

/// A strip holds whole rows, about this many bytes of them (one row when a row is longer).
pub(crate) const STRIP_BYTES: u64 = 64 * 1024;
/// The buffer the pixels are converted in.
const BAND_BYTES: usize = 256 * 1024;

const TAG_IMAGE_WIDTH: u16 = 256;
const TAG_IMAGE_LENGTH: u16 = 257;
const TAG_BITS_PER_SAMPLE: u16 = 258;
const TAG_COMPRESSION: u16 = 259;
const TAG_PHOTOMETRIC: u16 = 262;
const TAG_STRIP_OFFSETS: u16 = 273;
const TAG_SAMPLES_PER_PIXEL: u16 = 277;
const TAG_ROWS_PER_STRIP: u16 = 278;
const TAG_STRIP_BYTE_COUNTS: u16 = 279;
const TAG_X_RESOLUTION: u16 = 282;
const TAG_Y_RESOLUTION: u16 = 283;
const TAG_PLANAR_CONFIGURATION: u16 = 284;
const TAG_RESOLUTION_UNIT: u16 = 296;
const TAG_XMP: u16 = 700;
const TAG_ICC_PROFILE: u16 = 34675;

/// Dots per inch of the file, as the JPEG export writes.
const DPI: u32 = 96;

pub(crate) fn too_large(bytes: u64) -> ExportError {
    ExportError::Encode(EncodeError::TooLarge {
        byte_count: i64::try_from(bytes).unwrap_or(i64::MAX),
    })
}

pub(crate) fn longs(values: &[u32]) -> Field {
    Field {
        field_type: LONG,
        // At most one value for each row of a file below 4 GiB.
        count: values.len() as u32,
        bytes: values.iter().flat_map(|value| value.to_le_bytes()).collect(),
    }
}

fn resolution() -> Field {
    Field {
        field_type: RATIONAL,
        count: 1,
        bytes: [DPI, 1].into_iter().flat_map(u32::to_le_bytes).collect(),
    }
}

/// The pixels a TIFF is made from.
#[derive(Debug)]
enum TiffPixels {
    /// BGRX.
    Eight(Arc<PixelBuffer>),
    /// Red, green, blue of 16 bits.
    Sixteen(RgbU16),
}

/// A TIFF file over upright sRGB pixels, which it keeps until it is dropped.
#[derive(Debug)]
pub struct TiffContent {
    /// The header and the directories.
    head: Vec<u8>,
    pixels: TiffPixels,
    sixteen: bool,
    /// Bytes of all strips.
    image_bytes: u64,
    /// Where the last strip ends.
    strips_end: u64,
}

impl TiffContent {
    /// The TIFF of `pixels`, with 16 bits a channel when `sixteen`. The fourth byte of a pixel is dropped, as the JPEG
    /// export does. A file above `u32::MAX` bytes is refused.
    pub fn new(pixels: Arc<PixelBuffer>, sixteen: bool, exif: &ExportExif) -> Result<Self, ExportError> {
        if pixels.is_disposed() {
            return Err(ExportError::Encode(EncodeError::Disposed));
        }
        let size = (pixels.width(), pixels.height());
        Self::build(TiffPixels::Eight(pixels), size, sixteen, exif)
    }

    /// The 16-bit TIFF of the samples of `picture`, refused like [`Self::new`] above `u32::MAX` bytes.
    pub fn deep(picture: RgbU16, exif: &ExportExif) -> Result<Self, ExportError> {
        let size = (picture.width(), picture.height());
        Self::build(TiffPixels::Sixteen(picture), size, true, exif)
    }

    fn build(pixels: TiffPixels, size: (i32, i32), sixteen: bool, exif: &ExportExif) -> Result<Self, ExportError> {
        let width = u32::try_from(size.0).map_err(|_| ExportError::BadContent)?;
        let height = u32::try_from(size.1).map_err(|_| ExportError::BadContent)?;
        let (bits, pixel_bytes) = if sixteen { (16u16, 6u64) } else { (8u16, 3u64) };
        let row_bytes = u64::from(width).saturating_mul(pixel_bytes);
        let image_bytes = row_bytes.saturating_mul(u64::from(height));
        // Before the strip tables are built.
        if row_bytes == 0 || image_bytes > u64::from(u32::MAX) {
            return Err(too_large(image_bytes));
        }
        // Both fit: a row is not longer than the image.
        let rows_per_strip = (STRIP_BYTES / row_bytes).max(1) as u32;
        let strips = height.div_ceil(rows_per_strip);
        let counts: Vec<u32> = (0..strips)
            .map(|strip| {
                let rows = rows_per_strip.min(height - strip * rows_per_strip);
                (u64::from(rows) * row_bytes) as u32
            })
            .collect();

        let xmp = exif.xmp();
        let gps = exif.gps();
        let (mut main, exif) = exif.fields(width, height);
        if let Some(packet) = xmp {
            main.insert(
                TAG_XMP,
                Field {
                    field_type: BYTE,
                    // At most one JPEG segment.
                    count: packet.len() as u32,
                    bytes: packet.to_vec(),
                },
            );
        }
        main.insert(TAG_IMAGE_WIDTH, Field::long(width));
        main.insert(TAG_IMAGE_LENGTH, Field::long(height));
        main.insert(
            TAG_BITS_PER_SAMPLE,
            Field {
                field_type: SHORT,
                count: 3,
                bytes: [bits; 3].into_iter().flat_map(u16::to_le_bytes).collect(),
            },
        );
        main.insert(TAG_COMPRESSION, Field::short(1)); // none
        main.insert(TAG_PHOTOMETRIC, Field::short(2)); // RGB
        // The offsets and the Exif pointer are filled in once the size of the directory is known; that changes neither.
        main.insert(TAG_STRIP_OFFSETS, longs(&vec![0; counts.len()]));
        main.insert(TAG_SAMPLES_PER_PIXEL, Field::short(3));
        main.insert(TAG_ROWS_PER_STRIP, Field::long(rows_per_strip));
        main.insert(TAG_STRIP_BYTE_COUNTS, longs(&counts));
        main.insert(TAG_X_RESOLUTION, resolution());
        main.insert(TAG_Y_RESOLUTION, resolution());
        main.insert(TAG_PLANAR_CONFIGURATION, Field::short(1)); // chunky
        main.insert(TAG_RESOLUTION_UNIT, Field::short(2)); // inch
        main.insert(TAG_EXIF_IFD, Field::long(0));
        if gps.is_some() {
            main.insert(TAG_GPS_IFD, Field::long(0));
        }
        let profile = srgb_icc();
        main.insert(
            TAG_ICC_PROFILE,
            Field {
                field_type: UNDEFINED,
                count: profile.len() as u32,
                bytes: profile,
            },
        );
        let (head, strips_end) = header(main, &exif, gps, &counts, image_bytes)?;
        Ok(Self {
            head,
            pixels,
            sixteen,
            image_bytes,
            strips_end,
        })
    }
}

/// The header and directories of a file whose strips of `counts` bytes follow them, and where the last strip ends.
fn header(
    mut main: Fields,
    exif: &Fields,
    gps: Option<&Fields>,
    counts: &[u32],
    image_bytes: u64,
) -> Result<(Vec<u8>, u64), ExportError> {
    let exif_offset = 8 + ifd_size(&main);
    let gps_offset = exif_offset + ifd_size(exif);
    let start = (gps_offset + gps.map_or(0, ifd_size)) as u64;
    let total = start.saturating_add(image_bytes);
    if total > u64::from(u32::MAX) {
        return Err(too_large(total));
    }
    let mut end = start;
    let offsets: Vec<u32> = counts
        .iter()
        .map(|&count| {
            // Below `total`, which fits.
            let offset = end as u32;
            end += u64::from(count);
            offset
        })
        .collect();
    main.insert(TAG_STRIP_OFFSETS, longs(&offsets));
    main.insert(TAG_EXIF_IFD, Field::long(exif_offset as u32));
    if gps.is_some() {
        main.insert(TAG_GPS_IFD, Field::long(gps_offset as u32));
    }

    let mut head = b"II*\0\x08\0\0\0".to_vec();
    write_ifd(&mut head, &main);
    write_ifd(&mut head, exif);
    if let Some(gps) = gps {
        write_ifd(&mut head, gps);
    }
    Ok((head, end))
}

/// `samples` in the byte order of the file.
pub(crate) fn write_samples(samples: &[u16], out: &mut dyn Write) -> io::Result<()> {
    let mut band = vec![0u8; BAND_BYTES.min(samples.len() * 2)];
    for source in samples.chunks(BAND_BYTES / 2) {
        let target = &mut band[..source.len() * 2];
        for (to, &sample) in target.chunks_exact_mut(2).zip(source) {
            to.copy_from_slice(&sample.to_le_bytes());
        }
        out.write_all(target)?;
    }
    Ok(())
}

impl ExportContent for TiffContent {
    fn byte_len(&self) -> u64 {
        (self.head.len() as u64).saturating_add(self.image_bytes)
    }

    fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        out.write_all(&self.head)?;
        let pixels = match &self.pixels {
            TiffPixels::Eight(pixels) => pixels,
            TiffPixels::Sixteen(picture) => return write_samples(picture.data(), out),
        };
        // Rows have no padding, so the buffer is one run of BGRX pixels.
        let data = pixels.bytes().map_err(io::Error::other)?;
        let size = if self.sixteen { 6 } else { 3 };
        let band_pixels = BAND_BYTES / size;
        let mut band = vec![0u8; band_pixels.min(data.len() / 4) * size];
        for source in data.chunks(band_pixels * 4) {
            let target = &mut band[..source.len() / 4 * size];
            if self.sixteen {
                // v x 257 has the byte v twice.
                for (to, from) in target.chunks_exact_mut(6).zip(source.chunks_exact(4)) {
                    to.copy_from_slice(&[from[2], from[2], from[1], from[1], from[0], from[0]]);
                }
            } else {
                for (to, from) in target.chunks_exact_mut(3).zip(source.chunks_exact(4)) {
                    to.copy_from_slice(&[from[2], from[1], from[0]]);
                }
            }
            out.write_all(target)?;
        }
        Ok(())
    }

    fn is_complete(&self) -> bool {
        let kept = match &self.pixels {
            TiffPixels::Eight(pixels) => !pixels.is_disposed(),
            TiffPixels::Sixteen(_) => true,
        };
        self.head.starts_with(b"II*\0") && kept && self.strips_end == self.byte_len()
    }

    fn extension(&self) -> &'static str {
        let format = if self.sixteen {
            ExportFormat::Tiff16
        } else {
            ExportFormat::Tiff8
        };
        format.extension()
    }
}
