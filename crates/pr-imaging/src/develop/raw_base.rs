//! The 8-bit base of a RAW photo developed from its sensor data (Rust-only: no C# counterpart). [`make_base`] turns a
//! [`LinearImage`] into an ordinary `Bgr32` [`PixelBuffer`], which the later stages of the module work on unchanged.
//!
//! For each sample: `l = sample / 65535 * scale` is the linear light (1 = display white, more = highlight data), multiplied
//! by `2^exposure` and by the white balance gain of the channel (the gains of [`super::lut`]); then encoded with the curve
//! of the normal 8-bit RAW decode (BT.709: `4.5 l` below 0.018, else `1.099 l^0.45 - 0.099`), so a neutral recipe looks
//! like that decode; then recovery, which is the highlights slider of [`super::lut`] moved down by it, told how far above
//! white this photo and exposure can reach.
//!
//! With [`RawRecipe::rendering`] 1 the light is also multiplied by `2^base_exposure` (the camera match of the photo), and
//! the encoded value goes through a shoulder before the recovery: unchanged up to [`SHOULDER_KNEE`], then compressed so
//! that the light that was display white before the camera match is display white after it. A match not measured yet
//! renders as 0.
//!
//! Every channel is developed on its own, so highlights clipped in all three colours stay grey only at neutral white
//! balance (temperature and tint 0). Otherwise they take on its cast, and recovery, which pulls the channels with the
//! smaller gains further down, makes that cast stronger.
//!
//! The three steps are one table per channel, 4096 entries spread evenly over `sqrt(sample)` so that the dark end, where
//! the curve is steep, gets the most of them. A reduced base averages the samples, that is in linear light.
//!
//! With a camera profile ([`make_profiled_base`]) the samples are in the colours of the camera: the same three steps give
//! linear camera values, which the profile then turns into the picture.
//!
//! [`make_base16`] is the same development with 16 bits a channel, for an export of a look that holds nothing else than
//! sensor values, a crop and quarter turns ([`sensor_values_only`]): it has one entry for every sample value.

use std::fmt;

use pr_core::camera_profile::{CameraMismatch, CameraProfile, matches_camera};

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};
use crate::raw_linear::{CAMERA_PROFILE_OTHER, CameraTag, LinearImage};

use super::Look;
use super::camera_profile::{ProfileError, ProfileTransform};
use super::geometry::{pixel_steps, turned_size};
use super::lut::{Shape, white_balance_stops};
use super::render::worker_count;

pub use pr_core::edit::recipe::{RAW_EXPOSURE_LIMIT, RAW_RECOVERY_LIMIT, RawRecipe};

use pr_core::edit::recipe::CropRect;

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// Samples of one pixel of a [`LinearImage`].
const SAMPLES: usize = 3;

const ENTRIES: usize = 4096;

/// Encoded value up to which a camera match renders exactly as the plain curve.
pub const SHOULDER_KNEE: f64 = 0.5;

/// The highlight shoulder of a camera match: `knee + x / (1 + bend x)` for `x` above the knee, which leaves the knee
/// with slope 1 and takes `encode(gain)` to 1.
#[derive(Debug, Clone, Copy)]
pub(super) struct Shoulder {
    bend: f64,
}

impl Shoulder {
    /// The shoulder `recipe` renders through; `None` without a camera match.
    pub(super) fn of_recipe(recipe: &RawRecipe) -> Option<Self> {
        Self::of(base_stops(recipe).exp2())
    }

    /// `None` for a gain that brightens nothing.
    fn of(gain: f64) -> Option<Self> {
        let top = encode(gain) - SHOULDER_KNEE;
        let room = 1.0 - SHOULDER_KNEE;
        (gain > 1.0).then(|| Self {
            bend: 1.0 / room - 1.0 / top,
        })
    }

    pub(super) fn apply(self, encoded: f64) -> f64 {
        if encoded <= SHOULDER_KNEE {
            return encoded;
        }
        let above = encoded - SHOULDER_KNEE;
        SHOULDER_KNEE + above / (1.0 + self.bend * above)
    }

    /// The inverse of [`Self::apply`] for a value up to 1.
    pub(super) fn remove(self, shaped: f64) -> f64 {
        if shaped <= SHOULDER_KNEE {
            return shaped;
        }
        // `bend` is below `1 / (1 - knee)`, so the divisor stays positive.
        let above = shaped - SHOULDER_KNEE;
        SHOULDER_KNEE + above / (1.0 - self.bend * above)
    }
}

/// The camera match of a clamped recipe in stops.
fn base_stops(recipe: &RawRecipe) -> f64 {
    f64::from(recipe.base_exposure.unwrap_or(0)) / 100.0
}

/// Why [`make_base`] gave no picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawBaseError {
    /// A side below 1, a sample count that is not `width x height x 3`, or a scale that is not a positive number.
    InvalidImage,
    Pixels(PixelBufferError),
    /// The camera profile is of another camera than the photo.
    Camera(CameraMismatch),
    /// The camera profile cannot be applied to this photo.
    Profile(ProfileError),
}

impl fmt::Display for RawBaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidImage => f.write_str("the sensor data is not a valid image"),
            Self::Pixels(error) => fmt::Display::fmt(error, f),
            Self::Camera(mismatch) => write!(
                f,
                "{CAMERA_PROFILE_OTHER}{} / {}",
                mismatch.profile_camera, mismatch.photo_camera
            ),
            Self::Profile(error) => fmt::Display::fmt(error, f),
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
    let tables = Tables::new(image.scale, recipe.clamped());
    paint_base(image, max_pixels, |samples| tables.pixel(samples))
}

/// [`make_base`] of sensor data in the colours of the camera, developed with its camera profile. Refused for a profile
/// of another camera: it would give other colours.
pub fn make_profiled_base(
    image: &LinearImage,
    camera: &CameraTag,
    recipe: &RawRecipe,
    profile: &CameraProfile,
    max_pixels: i64,
) -> Result<PixelBuffer, RawBaseError> {
    let transform = camera_transform(camera, profile)?;
    let development = Development::new(image.scale, recipe.clamped());
    let last = (ENTRIES - 1) as f64;
    let channels = development.gains.map(|gain| {
        let mut table = [0u16; ENTRIES];
        for (index, slot) in table.iter_mut().enumerate() {
            let root = index as f64 / last;
            *slot = camera_value(&development, root * root, gain);
        }
        table
    });
    let per_root = (ENTRIES - 1) as f32 / f32::from(u16::MAX).sqrt();
    paint_base(image, max_pixels, |[red, green, blue]| {
        let [blues, greens, reds] = &channels;
        let at = |table: &[u16; ENTRIES], sample: u16| {
            table[((f32::from(sample).sqrt() * per_root + 0.5) as usize).min(ENTRIES - 1)]
        };
        transform.bgrx([at(reds, red), at(greens, green), at(blues, blue)], 1.0)
    })
}

/// The profile prepared for the white balance of `camera`. The exposure is applied before it, with the other values.
fn camera_transform(camera: &CameraTag, profile: &CameraProfile) -> Result<ProfileTransform, RawBaseError> {
    matches_camera(profile, &camera.make, &camera.model).map_err(RawBaseError::Camera)?;
    let neutral = camera.multipliers.map(|multiplier| 1.0 / f64::from(multiplier));
    ProfileTransform::new(profile, neutral, 0.0).map_err(RawBaseError::Profile)
}

/// The linear camera value, in 65535ths, of the sample `share` of 65535 in a channel of `gain`, developed.
fn camera_value(development: &Development, share: f64, gain: f64) -> u16 {
    // The developed value is in 0..=1, so the conversion cannot truncate.
    (decode(development.value(share, gain)).clamp(0.0, 1.0) * 65_535.0).round() as u16
}

/// `image` reduced to at most `max_pixels` pixels, each mean sample made a pixel by `pixel`.
fn paint_base(
    image: &LinearImage,
    max_pixels: i64,
    pixel: impl Fn([u16; SAMPLES]) -> [u8; PIXEL] + Sync,
) -> Result<PixelBuffer, RawBaseError> {
    let (width, height) = checked_sides(image)?;
    let pixels = (width as u64) * (height as u64);
    let factor = reduction_factor(width, height, max_pixels);
    // Neither side is longer than the image's, so both fit an `i32`.
    let side = |length: usize| i32::try_from(length.div_ceil(factor)).unwrap_or(i32::MAX);
    let mut base = PixelBuffer::allocate(side(width), side(height), PixelLayout::Bgr32)?;
    let stride = usize::try_from(base.stride()).unwrap_or(0);
    let rows = usize::try_from(base.height()).unwrap_or(1);
    let painter = Painter {
        rgb: &image.rgb,
        width,
        factor,
        pixel,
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

/// `plain` moved towards `mixed` by `strength` percent (above 100 counts as 100). With `mixed` the sensor data holding
/// its denoised picture at full strength, this is `plain` holding it at `strength`, to within rounding.
pub fn blend_linear(plain: &LinearImage, mixed: &LinearImage, strength: u8) -> Result<LinearImage, RawBaseError> {
    checked_sides(plain)?;
    checked_sides(mixed)?;
    if (plain.width, plain.height) != (mixed.width, mixed.height) {
        return Err(RawBaseError::InvalidImage);
    }
    let share = u32::from(strength.min(100));
    let mut rgb = reserved(plain.rgb.len())?;
    rgb.extend(plain.rgb.iter().zip(&mixed.rgb).map(|(&from, &to)| {
        // At most 100 x 65535 + 50.
        let value = (u32::from(from) * (100 - share) + u32::from(to) * share + 50) / 100;
        u16::try_from(value).unwrap_or(u16::MAX)
    }));
    Ok(LinearImage {
        width: plain.width,
        height: plain.height,
        rgb,
        scale: plain.scale,
    })
}

/// The linear factors `recipe` applies to sensor data, as [`make_base`] does, without the scale of the image.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SensorGains {
    /// The exposure as a factor, `2^stops`.
    pub exposure: f64,
    /// The white balance gains in the order red, green, blue.
    pub rgb: [f64; 3],
}

/// The [`SensorGains`] of `raw`; all ones when its `source` is 0.
#[must_use]
pub fn sensor_gains(raw: &RawRecipe) -> SensorGains {
    let raw = raw.clamped();
    let [blue, green, red] = white_balance_stops(raw.temperature, raw.tint).map(f64::exp2);
    SensorGains {
        exposure: (f64::from(raw.exposure) / 100.0 + base_stops(&raw)).exp2(),
        rgb: [red, green, blue],
    }
}

/// The development of one recipe, the same for a table of any width.
struct Development {
    shape: Shape,
    /// The linear gain of each channel in the order blue, green, red.
    gains: [f64; 3],
    shoulder: Option<Shoulder>,
}

impl Development {
    /// `recipe` is clamped already.
    fn new(scale: f32, recipe: RawRecipe) -> Self {
        let scale = f64::from(scale);
        let exposure = f64::from(recipe.exposure) / 100.0;
        let stops = white_balance_stops(recipe.temperature, recipe.tint);
        let largest = stops.into_iter().fold(f64::NEG_INFINITY, f64::max);
        let base = base_stops(&recipe);
        let shoulder = Shoulder::of(base.exp2());
        let brightest = encode(scale * (exposure + base + largest).exp2());
        let white = shoulder
            .map_or(brightest, |shoulder| shoulder.apply(brightest))
            .max(1.0);
        Self {
            shape: Shape::highlights_only(white, -recipe.recovery),
            gains: stops.map(|stop| scale * (exposure + base + stop).exp2()),
            shoulder,
        }
    }

    /// The encoded value, `0..=1`, of the sample `share` of 65535 in a channel of `gain`.
    fn value(&self, share: f64, gain: f64) -> f64 {
        let encoded = encode(share * gain);
        self.shape
            .tone(self.shoulder.map_or(encoded, |shoulder| shoulder.apply(encoded)))
    }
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
        let development = Development::new(scale, recipe);
        let last = (ENTRIES - 1) as f64;
        let channels = development.gains.map(|gain| {
            let mut table = [0u8; ENTRIES];
            for (index, slot) in table.iter_mut().enumerate() {
                let root = index as f64 / last;
                // The toned value is in 0..=1, so the conversion cannot truncate.
                *slot = (development.value(root * root, gain) * 255.0).round() as u8;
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
struct Painter<'a, F> {
    rgb: &'a [u16],
    width: usize,
    factor: usize,
    pixel: F,
}

impl<F: Fn([u16; SAMPLES]) -> [u8; PIXEL]> Painter<'_, F> {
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
                    to.copy_from_slice(&(self.pixel)([pixel[0], pixel[1], pixel[2]]));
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
                to.copy_from_slice(&(self.pixel)(mean));
            }
        }
    }
}

/// An upright picture of 16 bits a channel: red, green, blue, row by row.
pub struct RgbU16 {
    width: i32,
    height: i32,
    data: Vec<u16>,
}

impl RgbU16 {
    /// `None` unless both sides are positive and `data` holds three samples for each pixel.
    pub fn new(width: i32, height: i32, data: Vec<u16>) -> Option<Self> {
        let pixels = usize::try_from(width)
            .ok()?
            .checked_mul(usize::try_from(height).ok()?)?;
        (pixels > 0 && pixels.checked_mul(SAMPLES) == Some(data.len())).then_some(Self { width, height, data })
    }

    pub fn width(&self) -> i32 {
        self.width
    }

    pub fn height(&self) -> i32 {
        self.height
    }

    pub fn data(&self) -> &[u16] {
        &self.data
    }

    pub fn data_mut(&mut self) -> &mut [u16] {
        &mut self.data
    }
}

impl fmt::Debug for RgbU16 {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RgbU16({} x {})", self.width, self.height)
    }
}

/// `look` changes nothing but what [`make_base16`] does: the sensor values, the crop and quarter turns. No lens
/// correction, neither of the file nor of the database, is asked for or given.
pub fn sensor_values_only(look: &Look) -> bool {
    let mut rest = look.clone();
    rest.raw = RawRecipe::default();
    // Mixed into the sensor data itself, so it keeps its 16 bits.
    rest.noise = None;
    rest.crop = None;
    rest.geometry.turns = 0;
    look.raw.is_on() && look.raw.profile == 0 && look.profile.is_none() && look.database.is_none() && rest.is_neutral()
}

/// The picture of `image` developed by the sensor values of `look`, cropped and turned as `look` says, at full size and
/// with 16 bits a channel. Every other value of `look` is ignored: ask [`sensor_values_only`] first. The samples of
/// `image` are reused; only a quarter turn takes a second buffer.
pub fn make_base16(image: LinearImage, look: &Look) -> Result<RgbU16, RawBaseError> {
    let (width, height) = checked_sides(&image)?;
    let sides = (image.width, image.height);
    let development = Development::new(image.scale, look.raw.clamped());
    // Every value is in 0..=1, so the conversion cannot truncate.
    let channels = development.gains.map(|gain| {
        (0..=u16::MAX)
            .map(|sample| (development.value(f64::from(sample) / 65_535.0, gain) * 65_535.0).round() as u16)
            .collect::<Vec<u16>>()
    });
    let mut data = image.rgb;
    let [blues, greens, reds] = &channels;
    for_rows(&mut data, width * SAMPLES, width * height, |_, band| {
        for pixel in band.chunks_exact_mut(SAMPLES) {
            pixel[0] = reds[usize::from(pixel[0])];
            pixel[1] = greens[usize::from(pixel[1])];
            pixel[2] = blues[usize::from(pixel[2])];
        }
    });
    crop_turn16(data, sides, look)
}

/// [`make_base16`] of sensor data in the colours of the camera, developed with its camera profile.
pub fn make_profiled_base16(
    image: LinearImage,
    camera: &CameraTag,
    look: &Look,
    profile: &CameraProfile,
) -> Result<RgbU16, RawBaseError> {
    let (width, height) = checked_sides(&image)?;
    let sides = (image.width, image.height);
    let transform = camera_transform(camera, profile)?;
    let development = Development::new(image.scale, look.raw.clamped());
    let channels = development.gains.map(|gain| {
        (0..=u16::MAX)
            .map(|sample| camera_value(&development, f64::from(sample) / 65_535.0, gain))
            .collect::<Vec<u16>>()
    });
    let mut data = image.rgb;
    let [blues, greens, reds] = &channels;
    for_rows(&mut data, width * SAMPLES, width * height, |_, band| {
        for pixel in band.chunks_exact_mut(SAMPLES) {
            let developed = [
                reds[usize::from(pixel[0])],
                greens[usize::from(pixel[1])],
                blues[usize::from(pixel[2])],
            ];
            pixel.copy_from_slice(&transform.rgb16(developed, 1.0));
        }
    });
    crop_turn16(data, sides, look)
}

/// The developed samples of a `sides` picture, cropped and turned as `look` says.
fn crop_turn16(mut data: Vec<u16>, sides: (i32, i32), look: &Look) -> Result<RgbU16, RawBaseError> {
    let width = usize::try_from(sides.0).map_err(|_| RawBaseError::InvalidImage)?;
    let rect = look.crop.map_or(
        CropRect {
            x: 0,
            y: 0,
            width: sides.0,
            height: sides.1,
        },
        |crop| crop.rect(sides.0, sides.1),
    );
    let turns = look.geometry.clamped().turns;
    let (out_width, out_height) = turned_size(rect.width, rect.height, turns);
    // The rectangle lies inside the image.
    let index = |value: i32| usize::try_from(value).unwrap_or(0);
    if turns == 0 {
        if !rect.is_full(sides.0, sides.1) {
            let row = index(rect.width) * SAMPLES;
            // Each row moves towards the start, past none that is still to be read.
            for y in 0..index(rect.height) {
                let from = ((index(rect.y) + y) * width + index(rect.x)) * SAMPLES;
                data.copy_within(from..from + row, y * row);
            }
            data.truncate(row * index(rect.height));
            // The rest of the sensor picture is not needed while the file is written.
            data.shrink_to_fit();
        }
    } else {
        let (origin, right, down) = pixel_steps(rect, turns);
        let length = index(out_width) * index(out_height) * SAMPLES;
        let mut turned = reserved(length)?;
        turned.resize(length, 0);
        // A step of one column and of one row of the result, in pixels of the source.
        let stride = i64::try_from(width).unwrap_or(i64::MAX);
        let across = right.1 * stride + right.0;
        let first = origin.1 * stride + origin.0;
        let next_row = down.1 * stride + down.0;
        let row = index(out_width) * SAMPLES;
        for_rows(
            &mut turned,
            row,
            index(out_width) * index(out_height),
            |first_row, band| {
                for (y, line) in band.chunks_exact_mut(row).enumerate() {
                    let mut at = first + i64::try_from(first_row + y).unwrap_or(0) * next_row;
                    for to in line.chunks_exact_mut(SAMPLES) {
                        let start = usize::try_from(at).unwrap_or(0) * SAMPLES;
                        to.copy_from_slice(&data[start..start + SAMPLES]);
                        at += across;
                    }
                }
            },
        );
        data = turned;
    }
    Ok(RgbU16 {
        width: out_width,
        height: out_height,
        data,
    })
}

/// An empty vector with room for `length` samples.
fn reserved(length: usize) -> Result<Vec<u16>, RawBaseError> {
    let mut samples: Vec<u16> = Vec::new();
    samples.try_reserve_exact(length).map_err(|_| {
        RawBaseError::Pixels(PixelBufferError::OutOfMemory {
            byte_count: i64::try_from(length.saturating_mul(2)).unwrap_or(i64::MAX),
        })
    })?;
    Ok(samples)
}

/// `picture` reduced to `width` x `height`, neither larger than its own: every pixel of the result is the mean of the
/// area of the picture it covers, in the encoded values.
pub fn reduce_rgb16(picture: &RgbU16, width: i32, height: i32) -> Result<RgbU16, RawBaseError> {
    if width <= 0 || height <= 0 || width > picture.width || height > picture.height {
        return Err(RawBaseError::InvalidImage);
    }
    // All sides are positive.
    let side = |value: i32| u64::from(value.unsigned_abs());
    let from = (side(picture.width), side(picture.height));
    let to = (side(width), side(height));
    let row = usize::try_from(width).unwrap_or(0) * SAMPLES;
    let length = row * usize::try_from(height).unwrap_or(0);
    let mut data = reserved(length)?;
    data.resize(length, 0);
    let line = usize::try_from(picture.width).unwrap_or(0) * SAMPLES;
    // In units of one `to`th of a source pixel a source pixel is `to` long and a pixel of the result `from`.
    let covered = |at: u64, from: u64, to: u64| {
        let (start, end) = (at * from, (at + 1) * from);
        (start / to..end.div_ceil(to))
            .map(move |source| (source, ((source + 1) * to).min(end) - (source * to).max(start)))
    };
    let total = from.0 * from.1;
    let pixels = usize::try_from(picture.width).unwrap_or(0) * usize::try_from(picture.height).unwrap_or(0);
    for_rows(&mut data, row, pixels, |first_row, band| {
        let mut sums = vec![0u64; row];
        for (y, target) in band.chunks_exact_mut(row).enumerate() {
            sums.fill(0);
            for (source_row, row_weight) in covered((first_row + y) as u64, from.1, to.1) {
                let start = usize::try_from(source_row).unwrap_or(0) * line;
                let samples = &picture.data[start..start + line];
                for (x, sum) in sums.chunks_exact_mut(SAMPLES).enumerate() {
                    for (column, weight) in covered(x as u64, from.0, to.0) {
                        let at = usize::try_from(column).unwrap_or(0) * SAMPLES;
                        for (total, &sample) in sum.iter_mut().zip(&samples[at..at + SAMPLES]) {
                            *total += u64::from(sample) * weight * row_weight;
                        }
                    }
                }
            }
            for (to, &sum) in target.iter_mut().zip(&sums) {
                // The mean of `u16` samples fits a `u16`.
                *to = u16::try_from((sum + total / 2) / total).unwrap_or(u16::MAX);
            }
        }
    });
    Ok(RgbU16 { width, height, data })
}

/// Runs `work` over bands of whole rows of `row` samples of `data`, with the first row of each, on as many threads as
/// the `pixels` of the work are worth.
fn for_rows(data: &mut [u16], row: usize, pixels: usize, work: impl Fn(usize, &mut [u16]) + Sync) {
    // `chunks_mut(0)` panics.
    if row == 0 || data.is_empty() {
        return;
    }
    let rows = data.len() / row;
    let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let threads = worker_count(i64::try_from(pixels).unwrap_or(i64::MAX), row, available);
    if threads <= 1 {
        work(0, data);
    } else {
        let band_rows = rows.div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            for (index, band) in data.chunks_mut(row * band_rows).enumerate() {
                let work = &work;
                scope.spawn(move || work(index * band_rows, band));
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(got: f64, want: f64) -> bool {
        (got - want).abs() <= want.abs() * 1e-12
    }

    #[test]
    fn sensor_gains_are_the_development_gains_in_red_green_blue_order() {
        let recipe = RawRecipe {
            source: 1,
            exposure: 150,
            temperature: 40,
            tint: -20,
            ..RawRecipe::default()
        };

        let gains = sensor_gains(&recipe);

        // 2^1.5; 2^0.2, 2^0.06, 2^-0.2.
        assert!(close(gains.exposure, 2.828_427_124_746_19), "{gains:?}");
        let rgb = [1.148_698_354_997_035, 1.042_465_760_841_121_4, 0.870_550_563_296_124_1];
        assert!(
            gains.rgb.iter().zip(rgb).all(|(&got, want)| close(got, want)),
            "{gains:?}"
        );

        let development = Development::new(2.0, recipe);
        let [red, green, blue] = gains.rgb;
        for (channel, gain) in development.gains.into_iter().zip([blue, green, red]) {
            assert!(close(channel, 2.0 * gains.exposure * gain), "{channel} {gains:?}");
        }
    }

    #[test]
    fn sensor_gains_are_neutral_without_sensor_development_and_clamp_the_values() {
        let off = RawRecipe {
            exposure: 100,
            temperature: 50,
            ..RawRecipe::default()
        };
        assert_eq!(
            sensor_gains(&off),
            SensorGains {
                exposure: 1.0,
                rgb: [1.0; 3],
            }
        );

        let beyond = RawRecipe {
            source: 1,
            exposure: 10_000,
            ..RawRecipe::default()
        };
        assert_eq!(sensor_gains(&beyond).exposure, 8.0);
    }
}
