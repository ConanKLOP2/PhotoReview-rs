//! Quick tone adjustment of an 8-bit sRGB image on the CPU (Rust-only: no C# counterpart, `docs/LIGHTROOM-PLAN.md` E2).
//!
//! [`ToneRecipe`] holds only the four numbers the tone needs. [`CropRecipe`], the five of the crop (E7), is the one the edit
//! store keeps (`pr_core::edit::recipe`) and is re-exported here. [`lut::ToneLut`] turns a [`ToneRecipe`] into one 256-entry
//! table per channel. [`Look`] is everything that changes the picture and [`render::render_look`] applies it to a
//! [`crate::pixels::PixelBuffer`], for the screen and for the export alike: [`geometry`] shapes, the tables of [`lut`] and
//! [`color`] paint. While a slider is dragged a large image is first reduced by [`proxy`].
//! Local contrast ([`presence`], from the planes of [`analysis`]) is not yet part of a [`Look`].
//! Round spots are removed by [`spot`].

pub mod analysis;
pub mod color;
pub mod geometry;
pub mod lut;
pub mod presence;
pub mod proxy;
pub mod render;
pub mod spot;

use pr_core::edit::recipe::EditRecipe;

pub use pr_core::edit::recipe::{
    COLOR_BANDS, CROP_OFFSET_LIMIT, CROP_RATIO_LIMIT, CROP_SIZE_FULL, ColorMix, CropRecipe, CropRect, Detail,
    DevelopTone, Geometry, STRAIGHTEN_LIMIT, Vignette,
};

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

/// The part of a recipe that changes the picture. The order is: straighten, crop, quarter turn, tone tables, colour
/// mix, vibrance and saturation, noise reduction, sharpening, vignette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Look {
    pub tone: ToneRecipe,
    pub develop: DevelopTone,
    pub geometry: Geometry,
    pub crop: Option<CropRecipe>,
}

impl Look {
    /// Of a recipe, with every value inside its range. A value that changes no pixel is left out: the midpoint and
    /// softness of a vignette without amount, the radius and threshold of sharpening without amount.
    pub fn of(recipe: &EditRecipe) -> Self {
        let EditRecipe {
            exposure,
            temperature,
            tint,
            contrast,
            crop,
            mut develop,
            geometry,
        } = recipe.clamped();
        if develop.vignette.amount == 0 {
            develop.vignette = Vignette::default();
        }
        if develop.detail.sharpen == 0 {
            develop.detail.radius = 0;
            develop.detail.threshold = 0;
        }
        Self {
            tone: ToneRecipe {
                exposure,
                temperature,
                tint,
                contrast,
            },
            develop,
            geometry,
            crop,
        }
    }

    /// The photo is shown as it is.
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }

    /// The pixels are not only repainted: the photo is cropped, turned or straightened.
    pub fn reshapes(&self) -> bool {
        self.crop.is_some() || !self.geometry.is_neutral()
    }

    /// The original size of a `width` x `height` photo shown with this look. An unknown size stays unknown.
    pub fn size(&self, width: i32, height: i32) -> (i32, i32) {
        if width <= 0 || height <= 0 {
            return (width, height);
        }
        let shape = self.geometry.clamped();
        let (mut across, mut down) = geometry::straightened_size(width, height, shape.straighten);
        if let Some(crop) = self.crop {
            let rect = crop.rect(across, down);
            (across, down) = (rect.width, rect.height);
        }
        geometry::turned_size(across, down, shape.turns)
    }
}
