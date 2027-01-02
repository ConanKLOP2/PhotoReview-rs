//! Rust-only (no C# counterpart): a linear DNG from demosaiced sensor data. Pure: no WIC, no I/O of its own.
//! See docs/adr/ADR-D-2026-12-28-dng-and-hdr.md.
//!
//! Little-endian TIFF structure: IFD0 is the JPEG preview with the DNG and camera tags, its `SubIFD` the raw picture
//! (`LinearRaw`, 3 x 16 bit, uncompressed). The directories and the preview come first and are built in memory; the
//! samples follow and are converted a band at a time while the file is written.

use std::io::{self, Write};

use crate::wic::export::{ExportContent, ExportError};
use crate::wic::export_exif::{
    BYTE, ExportExif, Field, Fields, RATIONAL, SHORT, TAG_EXIF_IFD, TAG_GPS_IFD, ifd_size, write_ifd,
};
use crate::wic::export_tiff::{STRIP_BYTES, longs, too_large, write_samples};

/// The `Software` tag of every file written here: how a reader knows the app's own DNG.
pub const DNG_SOFTWARE: &str = "PhotoReviewRs";

const ASCII: u16 = 2;
const SRATIONAL: u16 = 10;

const TAG_NEW_SUBFILE_TYPE: u16 = 254;
const TAG_IMAGE_WIDTH: u16 = 256;
const TAG_IMAGE_LENGTH: u16 = 257;
const TAG_BITS_PER_SAMPLE: u16 = 258;
const TAG_COMPRESSION: u16 = 259;
const TAG_PHOTOMETRIC: u16 = 262;
const TAG_MODEL: u16 = 272;
const TAG_STRIP_OFFSETS: u16 = 273;
const TAG_ORIENTATION: u16 = 274;
const TAG_SAMPLES_PER_PIXEL: u16 = 277;
const TAG_ROWS_PER_STRIP: u16 = 278;
const TAG_STRIP_BYTE_COUNTS: u16 = 279;
const TAG_PLANAR_CONFIGURATION: u16 = 284;
const TAG_SOFTWARE: u16 = 305;
const TAG_SUB_IFDS: u16 = 330;
const TAG_XMP: u16 = 700;
const TAG_DNG_VERSION: u16 = 50706;
const TAG_DNG_BACKWARD_VERSION: u16 = 50707;
const TAG_UNIQUE_CAMERA_MODEL: u16 = 50708;
const TAG_BLACK_LEVEL: u16 = 50714;
const TAG_WHITE_LEVEL: u16 = 50717;
const TAG_DEFAULT_CROP_ORIGIN: u16 = 50719;
const TAG_DEFAULT_CROP_SIZE: u16 = 50720;
const TAG_COLOR_MATRIX_1: u16 = 50721;
const TAG_AS_SHOT_NEUTRAL: u16 = 50728;
const TAG_BASELINE_EXPOSURE: u16 = 50730;
const TAG_CALIBRATION_ILLUMINANT_1: u16 = 50778;

/// `LinearRaw`.
const PHOTOMETRIC_LINEAR_RAW: u16 = 34892;
const PHOTOMETRIC_YCBCR: u16 = 6;
/// The EXIF light source code of D65.
const ILLUMINANT_D65: u16 = 21;
/// XYZ to linear sRGB (D65), row by row, in units of 1 / [`MATRIX_DENOMINATOR`].
const XYZ_TO_SRGB: [i32; 9] = [
    32_404_542,
    -15_371_385,
    -4_985_314,
    -9_692_660,
    18_760_108,
    415_560,
    556_434,
    -2_040_259,
    10_572_252,
];
const MATRIX_DENOMINATOR: i32 = 10_000_000;
/// Denominator of the neutral and of the baseline exposure.
const MILLION: u32 = 1_000_000;

const MAX_XMP_BYTES: usize = 16 * 1024 * 1024;
const MAX_CAMERA_MODEL_BYTES: usize = 256;

/// What a DNG is made of.
#[derive(Debug)]
pub struct DngSpec<'a> {
    pub width: u32,
    pub height: u32,
    /// Red, green, blue of each pixel, row by row: linear, black at 0, white at 65535, sRGB primaries (D65), each
    /// channel multiplied by its `neutral`.
    pub samples: Vec<u16>,
    /// The values, in the order R, G, B, that a D65 white has in `samples`, each above 0 and at most 1;
    /// `[1.0; 3]` when already white balanced.
    pub neutral: [f64; 3],
    /// Stops a reader adds to show the picture.
    pub baseline_exposure: f64,
    /// `(x, y, width, height)` of the part to show; the whole picture when `None`.
    pub crop: Option<(u32, u32, u32, u32)>,
    /// EXIF orientation, 1 to 8.
    pub orientation: u16,
    /// A colour (`YCbCr`) JPEG. It must be stored in the same orientation as `samples`: readers turn it by
    /// `orientation` too.
    pub preview_jpeg: Vec<u8>,
    pub preview_width: u32,
    pub preview_height: u32,
    pub exif: &'a ExportExif,
    /// The XMP packet; that of `exif` when `None`.
    pub xmp: Option<Vec<u8>>,
    /// Printable ASCII. Also the `Model` when `exif` has none.
    pub camera_model: String,
}

/// A linear DNG, which keeps its samples until it is dropped.
#[derive(Debug)]
pub struct DngContent {
    /// The header, the directories and the preview.
    head: Vec<u8>,
    samples: Vec<u16>,
    /// Where the last strip ends.
    strips_end: u64,
}

fn shorts(values: &[u16]) -> Field {
    Field {
        field_type: SHORT,
        // A few values.
        count: values.len() as u32,
        bytes: values.iter().flat_map(|value| value.to_le_bytes()).collect(),
    }
}

fn bytes(field_type: u16, value: Vec<u8>) -> Field {
    Field {
        field_type,
        // Every caller's value is bounded far below `u32::MAX`.
        count: value.len() as u32,
        bytes: value,
    }
}

fn ascii(text: &str) -> Field {
    let mut value = text.as_bytes().to_vec();
    value.push(0);
    bytes(ASCII, value)
}

fn rationals(field_type: u16, values: &[[[u8; 4]; 2]]) -> Field {
    Field {
        field_type,
        // A few values.
        count: values.len() as u32,
        bytes: values.iter().flatten().flatten().copied().collect(),
    }
}

/// `AsShotNeutral` and `ColorMatrix1`. The matrix leads from XYZ to the colours of the samples, so each of its rows
/// is scaled by the neutral of that channel: a reader then finds the white of a neutral at D65.
fn colour(white: [f64; 3]) -> Result<(Field, Field), ExportError> {
    // False for a NaN.
    if !white.iter().all(|value| (0.000_001..=1.0).contains(value)) {
        return Err(ExportError::BadContent);
    }
    // In 1 ..= MILLION by the check above.
    let millionths = white.map(|value| (value * f64::from(MILLION)).round() as u32);
    let neutral = millionths.map(|numerator| [numerator.to_le_bytes(), MILLION.to_le_bytes()]);
    let matrix: [_; 9] = std::array::from_fn(|index| {
        let product = i64::from(XYZ_TO_SRGB[index]) * i64::from(millionths[index / 3]);
        // To the nearest; no larger than the unscaled numerator, so it fits.
        let numerator = ((product + product.signum() * i64::from(MILLION / 2)) / i64::from(MILLION)) as i32;
        [numerator.to_le_bytes(), MATRIX_DENOMINATOR.to_le_bytes()]
    });
    Ok((rationals(RATIONAL, &neutral), rationals(SRATIONAL, &matrix)))
}

fn baseline_exposure(stops: f64) -> Result<Field, ExportError> {
    if !(-100.0..=100.0).contains(&stops) {
        return Err(ExportError::BadContent);
    }
    // Within +-1e8 by the check above.
    let numerator = (stops * f64::from(MILLION)).round() as i32;
    Ok(rationals(
        SRATIONAL,
        &[[numerator.to_le_bytes(), MILLION.to_le_bytes()]],
    ))
}

impl DngContent {
    /// The DNG of `spec`. A size of 0, samples that do not fill the size, a value out of range and a preview that is
    /// not a whole JPEG are [`ExportError::BadContent`]; a file above `u32::MAX` bytes is refused as too large.
    pub fn new(spec: DngSpec<'_>) -> Result<Self, ExportError> {
        let DngSpec {
            width,
            height,
            samples,
            neutral: white,
            baseline_exposure: stops,
            crop,
            orientation,
            preview_jpeg,
            preview_width,
            preview_height,
            exif,
            xmp,
            camera_model,
        } = spec;
        if width == 0 || height == 0 {
            return Err(ExportError::BadContent);
        }
        let row_bytes = u64::from(width).saturating_mul(6);
        let image_bytes = row_bytes.saturating_mul(u64::from(height));
        // Before the strip tables are built.
        if image_bytes > u64::from(u32::MAX) {
            return Err(too_large(image_bytes));
        }
        let (x, y, crop_width, crop_height) = crop.unwrap_or((0, 0, width, height));
        let inside =
            |start: u32, length: u32, size: u32| length > 0 && start.checked_add(length).is_some_and(|end| end <= size);
        let xmp = xmp.or_else(|| exif.xmp().map(<[u8]>::to_vec));
        if u64::try_from(samples.len()).ok() != Some(image_bytes / 2)
            || !inside(x, crop_width, width)
            || !inside(y, crop_height, height)
            || !(1..=8).contains(&orientation)
            || preview_width == 0
            || preview_height == 0
            || !preview_jpeg.starts_with(&[0xFF, 0xD8])
            || !preview_jpeg.ends_with(&[0xFF, 0xD9])
            || xmp.as_ref().is_some_and(|packet| packet.len() > MAX_XMP_BYTES)
            || camera_model.trim().is_empty()
            || camera_model.len() > MAX_CAMERA_MODEL_BYTES
            || !camera_model.bytes().all(|byte| byte == b' ' || byte.is_ascii_graphic())
        {
            return Err(ExportError::BadContent);
        }
        let preview_bytes = u32::try_from(preview_jpeg.len()).map_err(|_| too_large(u64::MAX))?;

        // Both fit: a row is not longer than the image.
        let rows_per_strip = (STRIP_BYTES / row_bytes).max(1) as u32;
        let counts: Vec<u32> = (0..height.div_ceil(rows_per_strip))
            .map(|strip| {
                let rows = rows_per_strip.min(height - strip * rows_per_strip);
                (u64::from(rows) * row_bytes) as u32
            })
            .collect();

        let gps = exif.gps();
        let (mut main, exif) = exif.fields(crop_width, crop_height);
        main.insert(TAG_NEW_SUBFILE_TYPE, Field::long(1)); // preview
        main.insert(TAG_IMAGE_WIDTH, Field::long(preview_width));
        main.insert(TAG_IMAGE_LENGTH, Field::long(preview_height));
        main.insert(TAG_BITS_PER_SAMPLE, shorts(&[8; 3]));
        main.insert(TAG_COMPRESSION, Field::short(7)); // JPEG
        main.insert(TAG_PHOTOMETRIC, Field::short(PHOTOMETRIC_YCBCR));
        main.entry(TAG_MODEL).or_insert_with(|| ascii(&camera_model));
        // The offsets and pointers are filled in once the sizes are known; that changes no size.
        main.insert(TAG_STRIP_OFFSETS, Field::long(0));
        main.insert(TAG_ORIENTATION, Field::short(orientation));
        main.insert(TAG_SAMPLES_PER_PIXEL, Field::short(3));
        main.insert(TAG_ROWS_PER_STRIP, Field::long(preview_height));
        main.insert(TAG_STRIP_BYTE_COUNTS, Field::long(preview_bytes));
        main.insert(TAG_PLANAR_CONFIGURATION, Field::short(1)); // chunky
        main.insert(TAG_SOFTWARE, ascii(DNG_SOFTWARE));
        main.insert(TAG_SUB_IFDS, Field::long(0));
        if let Some(packet) = xmp {
            main.insert(TAG_XMP, bytes(BYTE, packet));
        }
        main.insert(TAG_EXIF_IFD, Field::long(0));
        if gps.is_some() {
            main.insert(TAG_GPS_IFD, Field::long(0));
        }
        main.insert(TAG_DNG_VERSION, bytes(BYTE, vec![1, 4, 0, 0]));
        main.insert(TAG_DNG_BACKWARD_VERSION, bytes(BYTE, vec![1, 2, 0, 0]));
        main.insert(TAG_UNIQUE_CAMERA_MODEL, ascii(&camera_model));
        let (as_shot_neutral, color_matrix) = colour(white)?;
        main.insert(TAG_COLOR_MATRIX_1, color_matrix);
        main.insert(TAG_AS_SHOT_NEUTRAL, as_shot_neutral);
        main.insert(TAG_BASELINE_EXPOSURE, baseline_exposure(stops)?);
        main.insert(TAG_CALIBRATION_ILLUMINANT_1, Field::short(ILLUMINANT_D65));

        let mut raw = Fields::new();
        raw.insert(TAG_NEW_SUBFILE_TYPE, Field::long(0)); // the main image
        raw.insert(TAG_IMAGE_WIDTH, Field::long(width));
        raw.insert(TAG_IMAGE_LENGTH, Field::long(height));
        raw.insert(TAG_BITS_PER_SAMPLE, shorts(&[16; 3]));
        raw.insert(TAG_COMPRESSION, Field::short(1)); // none
        raw.insert(TAG_PHOTOMETRIC, Field::short(PHOTOMETRIC_LINEAR_RAW));
        raw.insert(TAG_STRIP_OFFSETS, longs(&vec![0; counts.len()]));
        raw.insert(TAG_SAMPLES_PER_PIXEL, Field::short(3));
        raw.insert(TAG_ROWS_PER_STRIP, Field::long(rows_per_strip));
        raw.insert(TAG_STRIP_BYTE_COUNTS, longs(&counts));
        raw.insert(TAG_PLANAR_CONFIGURATION, Field::short(1)); // chunky
        raw.insert(TAG_BLACK_LEVEL, shorts(&[0; 3]));
        raw.insert(TAG_WHITE_LEVEL, shorts(&[u16::MAX; 3]));
        raw.insert(TAG_DEFAULT_CROP_ORIGIN, longs(&[x, y]));
        raw.insert(TAG_DEFAULT_CROP_SIZE, longs(&[crop_width, crop_height]));

        let exif_offset = 8 + ifd_size(&main);
        let gps_offset = exif_offset + ifd_size(&exif);
        let raw_offset = gps_offset + gps.map_or(0, ifd_size);
        let preview_offset = raw_offset + ifd_size(&raw);
        let strips_start = (preview_offset as u64).saturating_add(u64::from(preview_bytes).next_multiple_of(2));
        let total = strips_start.saturating_add(image_bytes);
        if total > u64::from(u32::MAX) {
            return Err(too_large(total));
        }
        // Every offset below is inside the file, whose size fits.
        let mut end = strips_start;
        let offsets: Vec<u32> = counts
            .iter()
            .map(|&count| {
                let offset = end as u32;
                end += u64::from(count);
                offset
            })
            .collect();
        main.insert(TAG_STRIP_OFFSETS, Field::long(preview_offset as u32));
        main.insert(TAG_SUB_IFDS, Field::long(raw_offset as u32));
        main.insert(TAG_EXIF_IFD, Field::long(exif_offset as u32));
        if gps.is_some() {
            main.insert(TAG_GPS_IFD, Field::long(gps_offset as u32));
        }
        raw.insert(TAG_STRIP_OFFSETS, longs(&offsets));

        let mut head = b"II*\0\x08\0\0\0".to_vec();
        write_ifd(&mut head, &main);
        write_ifd(&mut head, &exif);
        if let Some(gps) = gps {
            write_ifd(&mut head, gps);
        }
        write_ifd(&mut head, &raw);
        head.extend_from_slice(&preview_jpeg);
        if head.len() % 2 != 0 {
            head.push(0);
        }
        Ok(Self {
            head,
            samples,
            strips_end: end,
        })
    }
}

impl ExportContent for DngContent {
    fn byte_len(&self) -> u64 {
        (self.head.len() as u64).saturating_add((self.samples.len() as u64).saturating_mul(2))
    }

    fn write_to(&self, out: &mut dyn Write) -> io::Result<()> {
        out.write_all(&self.head)?;
        write_samples(&self.samples, out)
    }

    fn is_complete(&self) -> bool {
        self.head.starts_with(b"II*\0") && self.strips_end == self.byte_len()
    }

    fn extension(&self) -> &'static str {
        "dng"
    }
}
