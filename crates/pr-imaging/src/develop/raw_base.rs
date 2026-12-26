//! The 8-bit base of a RAW photo developed from its sensor data (Rust-only: no C# counterpart). [`make_base`] turns a
//! [`LinearImage`] into an ordinary `Bgr32` [`PixelBuffer`], which the later stages of the module work on unchanged.
//!
//! For each sample: `l = sample / 65535 * scale` is the linear light (1 = display white, more = highlight data), multiplied
//! by `2^exposure` and by the white balance gain of the channel (the gains of [`super::lut`]); then encoded with the curve
//! of the normal 8-bit RAW decode (BT.709: `4.5 l` below 0.018, else `1.099 l^0.45 - 0.099`), so a neutral recipe looks
//! like that decode; then recovery, which is the highlights slider of [`super::lut`] moved down by it, told how far above
//! white this photo and exposure can reach.
//!
//! Every channel is developed on its own, so highlights clipped in all three colours stay grey only at neutral white
//! balance (temperature and tint 0). Otherwise they take on its cast, and recovery, which pulls the channels with the
//! smaller gains further down, makes that cast stronger.
//!
//! The three steps are one table per channel, 4096 entries spread evenly over `sqrt(sample)` so that the dark end, where
//! the curve is steep, gets the most of them. A reduced base averages the samples, that is in linear light.

use std::fmt;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};
use crate::raw_linear::LinearImage;

use super::lut::{Shape, white_balance_stops};
use super::render::worker_count;

pub use pr_core::edit::recipe::{RAW_EXPOSURE_LIMIT, RAW_RECOVERY_LIMIT, RawRecipe};

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// Samples of one pixel of a [`LinearImage`].
const SAMPLES: usize = 3;

const ENTRIES: usize = 4096;

/// Why [`make_base`] gave no picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawBaseError {
    /// A side below 1, a sample count that is not `width x height x 3`, or a scale that is not a positive number.
    InvalidImage,
    Pixels(PixelBufferError),
}

impl fmt::Display for RawBaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidImage => f.write_str("the sensor data is not a valid image"),
            Self::Pixels(error) => fmt::Display::fmt(error, f),
        }
    }
}

impl std::error::Error for RawBaseError {}

impl From<PixelBufferError> for RawBaseError {
    fn from(error: PixelBufferError) -> Self {
        Self::Pixels(error)
    }
}

/// An opaque `Bgr32` picture of `image` developed by `recipe`, of at most `max_pixels` pixels (at least one): a larger
/// image is reduced by the smallest whole factor that gets there, the blocks of the last column and row being smaller if
/// needed. A recipe with `source` 0 gives the neutral picture. The only large allocation is the result.
pub fn make_base(image: &LinearImage, recipe: &RawRecipe, max_pixels: i64) -> Result<PixelBuffer, RawBaseError> {
    let (width, height) = checked_sides(image)?;
    let pixels = (width as u64) * (height as u64);
    let factor = reduction_factor(width, height, max_pixels);
    // Neither side is longer than the image's, so both fit an `i32`.
    let side = |length: usize| i32::try_from(length.div_ceil(factor)).unwrap_or(i32::MAX);
    let mut base = PixelBuffer::allocate(side(width), side(height), PixelLayout::Bgr32)?;
    let stride = usize::try_from(base.stride()).unwrap_or(0);
    let rows = usize::try_from(base.height()).unwrap_or(1);
    let tables = Tables::new(image.scale, recipe.clamped());
    let painter = Painter {
        rgb: &image.rgb,
        width,
        factor,
        tables: &tables,
    };
    let target = base.bytes_mut()?;
    let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    // The work is in the source pixels.
    let threads = worker_count(i64::try_from(pixels).unwrap_or(i64::MAX), stride, available);
    if threads <= 1 {
        painter.paint(0, target, stride);
    } else {
        let band_rows = rows.div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            for (index, band) in target.chunks_mut(stride.saturating_mul(band_rows)).enumerate() {
                let painter = &painter;
                scope.spawn(move || painter.paint(index.saturating_mul(band_rows), band, stride));
            }
        });
    }
    Ok(base)
}

/// The sides of a sound image.
fn checked_sides(image: &LinearImage) -> Result<(usize, usize), RawBaseError> {
    let width = usize::try_from(image.width).map_err(|_| RawBaseError::InvalidImage)?;
    let height = usize::try_from(image.height).map_err(|_| RawBaseError::InvalidImage)?;
    let samples = width.checked_mul(height).and_then(|pixels| pixels.checked_mul(SAMPLES));
    let scale_is_valid = image.scale.is_finite() && image.scale > 0.0;
    if width == 0 || height == 0 || samples != Some(image.rgb.len()) || !scale_is_valid {
        return Err(RawBaseError::InvalidImage);
    }
    Ok((width, height))
}

/// The smallest whole factor by which a `width` x `height` image has at most `max_pixels` pixels (at least one).
fn reduction_factor(width: usize, height: usize, max_pixels: i64) -> usize {
    let limit = u64::try_from(max_pixels).unwrap_or(0).max(1);
    let count = |factor: usize| (width.div_ceil(factor) as u64) * (height.div_ceil(factor) as u64);
    // The square root never overshoots the factor; the blocks at the edges may ask for one or two more.
    let mut factor = usize::try_from((count(1) / limit).isqrt()).unwrap_or(1).max(1);
    while count(factor) > limit {
        factor += 1;
    }
    factor
}

/// `image` reduced to at most `max_pixels` pixels, averaged in linear light as [`make_base`] does; `None` when it
/// fits as it is. The sensor data kept for a photo is held in this form when the full size is too large to keep.
pub fn reduce_linear(image: &LinearImage, max_pixels: i64) -> Result<Option<LinearImage>, RawBaseError> {
    let (width, height) = checked_sides(image)?;
    let factor = reduction_factor(width, height, max_pixels);
    if factor == 1 {
        return Ok(None);
    }
    let (across, down) = (width.div_ceil(factor), height.div_ceil(factor));
    // Both are below the sides of the image.
    let length = across * down * SAMPLES;
    let mut rgb: Vec<u16> = Vec::new();
    rgb.try_reserve_exact(length).map_err(|_| {
        RawBaseError::Pixels(PixelBufferError::OutOfMemory {
            byte_count: i64::try_from(length.saturating_mul(2)).unwrap_or(i64::MAX),
        })
    })?;
    let mut sums = vec![[0u64; SAMPLES]; across];
    for top in (0..height).step_by(factor) {
        sums.fill([0; SAMPLES]);
        let mut rows = 0u64;
        for line in image.rgb.chunks_exact(width * SAMPLES).skip(top).take(factor) {
            rows += 1;
            for (sum, block) in sums.iter_mut().zip(line.chunks(factor * SAMPLES)) {
                for pixel in block.chunks_exact(SAMPLES) {
                    for (total, &sample) in sum.iter_mut().zip(pixel) {
                        *total += u64::from(sample);
                    }
                }
            }
        }
        for (column, sum) in sums.iter().enumerate() {
            let columns = width.saturating_sub(column * factor).min(factor) as u64;
            let count = (rows * columns).max(1);
            // The mean of `u16` samples fits a `u16`.
            rgb.extend(sum.map(|total| u16::try_from((total + count / 2) / count).unwrap_or(u16::MAX)));
        }
    }
    Ok(Some(LinearImage {
        width: i32::try_from(across).unwrap_or(i32::MAX),
        height: i32::try_from(down).unwrap_or(i32::MAX),
        rgb,
        scale: image.scale,
    }))
}

/// One table per channel in the order blue, green, red, indexed by the square root of a sample.
struct Tables {
    channels: [[u8; ENTRIES]; 3],
    /// Entries per unit of `sqrt(sample)`.
    per_root: f32,
}

impl Tables {
    /// `recipe` is clamped already.
    fn new(scale: f32, recipe: RawRecipe) -> Self {
        let scale = f64::from(scale);
        let exposure = f64::from(recipe.exposure) / 100.0;
        let stops = white_balance_stops(recipe.temperature, recipe.tint);
        let largest = stops.into_iter().fold(f64::NEG_INFINITY, f64::max);
        let white = encode(scale * (exposure + largest).exp2()).max(1.0);
        let shape = Shape::highlights_only(white, -recipe.recovery);
        let last = (ENTRIES - 1) as f64;
        let channels = stops.map(|stop| {
            let gain = scale * (exposure + stop).exp2();
            let mut table = [0u8; ENTRIES];
            for (index, slot) in table.iter_mut().enumerate() {
                let root = index as f64 / last;
                // The toned value is in 0..=1, so the conversion cannot truncate.
                *slot = (shape.tone(encode(root * root * gain)) * 255.0).round() as u8;
            }
            table
        });
        Self {
            channels,
            per_root: (ENTRIES - 1) as f32 / f32::from(u16::MAX).sqrt(),
        }
    }

    /// The BGRX pixel of the samples `[red, green, blue]`.
    fn pixel(&self, [red, green, blue]: [u16; SAMPLES]) -> [u8; PIXEL] {
        let [blues, greens, reds] = &self.channels;
        // The nearest entry; the value is not negative and at most `ENTRIES - 1` plus rounding noise.
        let at = |table: &[u8; ENTRIES], sample: u16| {
            table[((f32::from(sample).sqrt() * self.per_root + 0.5) as usize).min(ENTRIES - 1)]
        };
        [at(blues, blue), at(greens, green), at(reds, red), u8::MAX]
    }
}

/// The curve of the 8-bit RAW decode, continued above white.
pub(super) fn encode(linear: f64) -> f64 {
    if linear < 0.018 {
        4.5 * linear
    } else {
        1.099 * linear.powf(0.45) - 0.099
    }
}

/// The inverse of [`encode`].
pub(super) fn decode(encoded: f64) -> f64 {
    if encoded < 4.5 * 0.018 {
        encoded / 4.5
    } else {
        ((encoded + 0.099) / 1.099).powf(1.0 / 0.45)
    }
}

/// The samples cut into squares of `factor` pixels.
struct Painter<'a> {
    rgb: &'a [u16],
    width: usize,
    factor: usize,
    tables: &'a Tables,
}

impl Painter<'_> {
    /// Fills `band`, whole rows of `stride` bytes of the result starting at row `first_row`.
    fn paint(&self, first_row: usize, band: &mut [u8], stride: usize) {
        // `chunks_exact(0)` panics.
        let line_samples = self.width * SAMPLES;
        if stride == 0 || line_samples == 0 || self.factor == 0 {
            return;
        }
        if self.factor == 1 {
            let lines = self.rgb.chunks_exact(line_samples).skip(first_row);
            for (from, line) in lines.zip(band.chunks_exact_mut(stride)) {
                for (pixel, to) in from.chunks_exact(SAMPLES).zip(line.chunks_exact_mut(PIXEL)) {
                    to.copy_from_slice(&self.tables.pixel([pixel[0], pixel[1], pixel[2]]));
                }
            }
            return;
        }
        let mut sums = vec![[0u64; SAMPLES]; stride / PIXEL];
        for (row, line) in band.chunks_exact_mut(stride).enumerate() {
            sums.fill([0; SAMPLES]);
            let top = (first_row + row) * self.factor;
            let mut rows = 0u64;
            for from in self.rgb.chunks_exact(line_samples).skip(top).take(self.factor) {
                rows += 1;
                for (sum, block) in sums.iter_mut().zip(from.chunks(self.factor * SAMPLES)) {
                    for pixel in block.chunks_exact(SAMPLES) {
                        for (total, &sample) in sum.iter_mut().zip(pixel) {
                            *total += u64::from(sample);
                        }
                    }
                }
            }
            for (column, (sum, to)) in sums.iter().zip(line.chunks_exact_mut(PIXEL)).enumerate() {
                let columns = self.width.saturating_sub(column * self.factor).min(self.factor) as u64;
                let count = (rows * columns).max(1);
                // The mean of `u16` samples fits a `u16`.
                let mean = sum.map(|total| u16::try_from((total + count / 2) / count).unwrap_or(u16::MAX));
                to.copy_from_slice(&self.tables.pixel(mean));
            }
        }
    }
}
