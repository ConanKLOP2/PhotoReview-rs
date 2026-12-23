//! Quick tone adjustment of an 8-bit sRGB image on the CPU (Rust-only: no C# counterpart, `docs/LIGHTROOM-PLAN.md` E2).
//!
//! [`ToneRecipe`] holds only the four numbers the tone needs and [`CropRecipe`] the five of the crop (E7). The recipe store and
//! the photo identity belong to E1 and are not defined here; E1 converts its stored fields to these two. [`lut::ToneLut`] turns a
//! [`ToneRecipe`] into one 256-entry table per channel and [`render::render_edit`] applies crop and tone to a
//! [`crate::pixels::PixelBuffer`].

pub mod lut;
pub mod render;

/// Exposure limit in hundredths of an EV (`+-2 EV`).
pub const EXPOSURE_LIMIT: i32 = 200;

/// Limit of temperature, tint and contrast (`-100..=100`).
pub const SLIDER_LIMIT: i32 = 100;

/// The tone settings of one photo, all integers. A value outside its range is clamped by [`ToneRecipe::clamped`]; the renderer
/// always works on the clamped recipe, so a damaged store cannot make it panic or overflow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ToneRecipe {
    /// Exposure in hundredths of an EV, `-200..=200`; positive is brighter.
    pub exposure: i32,
    /// White balance on the blue-yellow axis, `-100..=100`; positive is warmer (more red, less blue). A visual scale, not Kelvin.
    pub temperature: i32,
    /// White balance on the green-magenta axis, `-100..=100`; positive is more magenta (less green).
    pub tint: i32,
    /// Contrast around mid grey, `-100..=100`; `-100` flattens the image to mid grey, `100` doubles the slope.
    pub contrast: i32,
}

impl ToneRecipe {
    /// Every value brought into its range.
    pub fn clamped(self) -> Self {
        Self {
            exposure: self.exposure.clamp(-EXPOSURE_LIMIT, EXPOSURE_LIMIT),
            temperature: self.temperature.clamp(-SLIDER_LIMIT, SLIDER_LIMIT),
            tint: self.tint.clamp(-SLIDER_LIMIT, SLIDER_LIMIT),
            contrast: self.contrast.clamp(-SLIDER_LIMIT, SLIDER_LIMIT),
        }
    }

    /// All four values are zero (after clamping nothing changes the image).
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }
}

/// Largest crop ratio term.
pub const CROP_RATIO_LIMIT: i32 = 10_000;

/// Crop size that fills the image, in thousandths; the smallest size is 1.
pub const CROP_SIZE_FULL: i32 = 1000;

/// Crop offsets are `-1000..=1000`; 0 is centred.
pub const CROP_OFFSET_LIMIT: i32 = 1000;

/// The crop of one photo, all integers, applied to the upright image (orientation already applied). The values are relative, so a
/// preview, the full-size image and an export keep the same part (to within a pixel of rounding). A value outside its range is
/// clamped by [`CropRecipe::clamped`]. The default keeps the whole image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRecipe {
    /// Width term of the aspect ratio, `0..=10000`. If either term is 0 the image keeps its own ratio.
    pub ratio_width: i32,
    /// Height term of the aspect ratio, `0..=10000`.
    pub ratio_height: i32,
    /// `1..=1000`: thousandths of the largest rectangle of that ratio that fits in the image.
    pub size: i32,
    /// Position in the free horizontal space: `-1000` left edge, 0 centre, `1000` right edge.
    pub offset_x: i32,
    /// Position in the free vertical space: `-1000` top, 0 centre, `1000` bottom.
    pub offset_y: i32,
}

/// A rectangle inside an image, in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropRect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl CropRect {
    /// The rectangle is the whole `width` x `height` image.
    pub fn is_full(&self, width: i32, height: i32) -> bool {
        *self
            == Self {
                x: 0,
                y: 0,
                width,
                height,
            }
    }
}

impl Default for CropRecipe {
    fn default() -> Self {
        Self {
            ratio_width: 0,
            ratio_height: 0,
            size: CROP_SIZE_FULL,
            offset_x: 0,
            offset_y: 0,
        }
    }
}

impl CropRecipe {
    /// Every value brought into its range.
    pub fn clamped(self) -> Self {
        Self {
            ratio_width: self.ratio_width.clamp(0, CROP_RATIO_LIMIT),
            ratio_height: self.ratio_height.clamp(0, CROP_RATIO_LIMIT),
            size: self.size.clamp(1, CROP_SIZE_FULL),
            offset_x: self.offset_x.clamp(-CROP_OFFSET_LIMIT, CROP_OFFSET_LIMIT),
            offset_y: self.offset_y.clamp(-CROP_OFFSET_LIMIT, CROP_OFFSET_LIMIT),
        }
    }

    /// The pixels this crop keeps of a `width` x `height` image (a dimension below 1 counts as 1): at least 1x1 and always inside
    /// the image. The work is done in `i64`, where no product of the clamped values and `i32` dimensions overflows.
    pub fn rect(&self, width: i32, height: i32) -> CropRect {
        let crop = self.clamped();
        let w = i64::from(width.max(1));
        let h = i64::from(height.max(1));
        let (ratio_w, ratio_h) = if crop.ratio_width == 0 || crop.ratio_height == 0 {
            (w, h)
        } else {
            (i64::from(crop.ratio_width), i64::from(crop.ratio_height))
        };
        // The largest rectangle of the ratio: the full width if its height fits, else the full height.
        let (max_w, max_h) = if w * ratio_h <= h * ratio_w {
            (w, ((w * ratio_h + ratio_w / 2) / ratio_w).clamp(1, h))
        } else {
            (((h * ratio_w + ratio_h / 2) / ratio_h).clamp(1, w), h)
        };
        let size = i64::from(crop.size);
        let full = i64::from(CROP_SIZE_FULL);
        let crop_w = ((max_w * size + full / 2) / full).clamp(1, max_w);
        let crop_h = ((max_h * size + full / 2) / full).clamp(1, max_h);
        let limit = i64::from(CROP_OFFSET_LIMIT);
        let x = (w - crop_w) * (i64::from(crop.offset_x) + limit) / (2 * limit);
        let y = (h - crop_h) * (i64::from(crop.offset_y) + limit) / (2 * limit);
        CropRect {
            x: to_i32(x),
            y: to_i32(y),
            width: to_i32(crop_w),
            height: to_i32(crop_h),
        }
    }
}

/// Every value passed here is between 0 and an `i32` dimension, so the fallback is never taken.
fn to_i32(value: i64) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}
