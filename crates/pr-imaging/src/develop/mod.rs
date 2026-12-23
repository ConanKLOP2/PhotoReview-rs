//! Quick tone adjustment of an 8-bit sRGB image on the CPU (Rust-only: no C# counterpart, `docs/LIGHTROOM-PLAN.md` E2).
//!
//! [`ToneRecipe`] holds only the four numbers the tone needs. [`CropRecipe`], the five of the crop (E7), is the one the edit
//! store keeps (`pr_core::edit::recipe`) and is re-exported here. [`lut::ToneLut`] turns a [`ToneRecipe`] into one 256-entry
//! table per channel and [`render::render_edit`] applies crop and tone to a [`crate::pixels::PixelBuffer`].

pub mod lut;
pub mod render;

pub use pr_core::edit::recipe::{CROP_OFFSET_LIMIT, CROP_RATIO_LIMIT, CROP_SIZE_FULL, CropRecipe, CropRect};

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
