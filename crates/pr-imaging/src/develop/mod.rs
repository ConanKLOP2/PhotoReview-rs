//! Quick tone adjustment of an 8-bit sRGB image on the CPU (Rust-only: no C# counterpart, `docs/LIGHTROOM-PLAN.md` E2).
//!
//! [`ToneRecipe`] holds only the four numbers the tone needs. [`CropRecipe`], the five of the crop (E7), is the one the edit
//! store keeps (`pr_core::edit::recipe`) and is re-exported here. [`lut::ToneLut`] turns a [`ToneRecipe`] into one 256-entry
//! table per channel. [`Look`] is everything that changes the picture and [`render::render_look`] applies it to a
//! [`crate::pixels::PixelBuffer`], for the screen and for the export alike: [`geometry`] shapes, the tables of [`lut`] and
//! [`color`] paint; [`grade`], [`mix`], [`detail`], [`vignette`] and `grain` are further stages, and `lens` corrects
//! what a lens did, `perspective` what a tilted camera did, inside the shaping. [`RenderScale`] says how large the
//! rendered buffer is compared with the photo. While a slider is dragged a large image is first reduced by [`proxy`].
//!
//! [`wide`] is the tone stage for pixels that also change by their place: haze removal, local contrast and surface detail
//! ([`presence`], from the planes of [`analysis`], which [`plane_cache`] keeps for the screen), the corner light of the
//! lens, and masks ([`mask`]: weights, tables and brush raster). The patches of removed objects (`patch`) are drawn and
//! [`spot`] then removes round spots, both before every other stage ([`blemish`] proposes places for them).
//! [`raw_base`] makes the 8-bit base of a RAW photo from its linear sensor data. [`neutral`] finds the white balance that makes a spot of the base grey, [`auto`] light,
//! colour and white balance for the whole photo. [`range`] is what a mask limited by brightness or colour takes from
//! the photo. [`upright`] finds the perspective from lines drawn on the photo, [`auto_upright`] from the straight edges
//! it finds in it.

pub mod analysis;
pub mod auto;
pub mod auto_upright;
pub mod blemish;
pub mod calibrate;
pub mod camera_match;
pub mod camera_profile;
pub mod color;
pub mod detail;
pub mod geometry;
pub mod grade;
mod grain;
mod lens;
mod lines;
pub mod lut;
pub mod mask;
pub mod mix;
pub mod neutral;
mod patch;
mod perspective;
pub mod plane_cache;
pub mod presence;
pub mod proxy;
pub mod range;
pub mod raw_base;
pub mod render;
pub mod spot;
pub mod upright;
pub mod vignette;
pub mod wide;

use std::sync::Arc;

use pr_core::edit::local::{Locals, Mask, MaskTone, Removal, Spot};
use pr_core::edit::recipe::EditRecipe;

use crate::raw_linear::Denoise;

pub use lens::{DatabaseProfile, LensProfile, PROFILE_REACH, ProfileRefusal, ProfileState};
pub use patch::Healing;
pub use pr_core::edit::recipe::{
    COLOR_BANDS, CROP_OFFSET_LIMIT, CROP_RATIO_LIMIT, CROP_SIZE_FULL, CURVE_MIN_GAP, CURVE_POINTS_MAX, CURVE_UNIT,
    ColorMix, CropRecipe, CropRect, Curves, Detail, DevelopTone, GRADING_BLENDING_LIMIT, GRADING_RANGES,
    GRAIN_ROUGHNESS_DEFAULT, GRAIN_SIZE_DEFAULT, Geometry, Grading, Grain, LENS_MIDPOINT_LIMIT, LensRecipe,
    Perspective, PointCurve, Presence, RawRecipe, STRAIGHTEN_LIMIT, Vignette,
};

/// Exposure limit in hundredths of an EV (`+-2 EV`).
pub const EXPOSURE_LIMIT: i32 = 200;

/// Limit of temperature, tint and contrast (`-100..=100`).
pub const SLIDER_LIMIT: i32 = 100;

/// How large a buffer is compared with the full photo, in 1/65536. Sizes in pixels of the full photo are multiplied by it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RenderScale(u32);

impl RenderScale {
    pub const FULL: Self = Self(1 << 16);

    /// Sharpening and noise reduction are left out (small thumbnails).
    pub const OFF: Self = Self(0);

    /// Of a `buffer` made from a photo of `original` size (width, height). Only the longer sides count, so a quarter turn does
    /// not matter. An unknown original (a side of 0 or less) counts as the buffer's own size. Never above FULL, never OFF.
    pub fn of(buffer: (i32, i32), original: (i32, i32)) -> Self {
        if original.0 <= 0 || original.1 <= 0 {
            return Self::FULL;
        }
        let long = |(width, height): (i32, i32)| i64::from(width.max(height));
        let full = i64::from(Self::FULL.0);
        let original = long(original);
        // Both sides fit an `i32`, so the product fits an `i64`.
        let raw = (long(buffer) * full + original / 2) / original;
        Self(u32::try_from(raw.clamp(1, full)).unwrap_or(Self::FULL.0))
    }

    /// The share of the full size, `0.0..=1.0`.
    pub fn factor(self) -> f64 {
        f64::from(self.0) / f64::from(Self::FULL.0)
    }

    pub fn is_off(self) -> bool {
        self == Self::OFF
    }
}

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

/// The part of a recipe that changes the picture, in this order: removed objects, spots, noise reduction, haze removal,
/// local contrast and surface detail, corner light of the lens, masks, tone (with the curve of all channels, then the curve of each), colour
/// mix, vibrance and saturation, colour grading, sharpening; lens
/// geometry, perspective with straighten, crop, quarter turn; vignette; film grain.
///
/// A mask with a range is narrowed by a map of the colours of the photo ([`range`]), taken from the upright source with
/// its removals and spots applied, before noise reduction and every other stage, so that none of them moves what the
/// range selects.
///
/// Everything from haze removal to the masks belongs to a place of the whole upright photo as it was captured, so crop,
/// turns and lens geometry do not move it on what the photo shows. Two stages that need the neighbours of a pixel run
/// on the shaped picture: purple fringes are greyed just before sharpening, and noise reduction joins them when there
/// is nothing from haze removal to the masks.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Look {
    pub tone: ToneRecipe,
    pub develop: DevelopTone,
    pub geometry: Geometry,
    pub crop: Option<CropRecipe>,
    pub lens: LensRecipe,
    /// Of a RAW: the base that all of the above is applied to is made from the sensor data with these. The renderer
    /// does not read it: whoever renders gives it that base.
    pub raw: RawRecipe,
    /// Of a RAW developed from its sensor data: the denoised picture mixed into that data before the base is made.
    /// Like `raw`, it is not read by the renderer. Kept at strength 0 too, so that a drag of the strength can start there.
    pub noise: Option<Denoise>,
    pub locals: Option<Arc<Locals>>,
    /// The lens profile of the file. It is data of the file, not of the recipe: [`Look::of`] has none, and whoever
    /// renders sets it from the decode of the sensor data. It counts only while `raw` asks for it.
    pub profile: Option<Arc<LensProfile>>,
    /// What the lens database says about the photo: data of the photo, set by whoever renders, like `profile`. It
    /// counts only while the look asks for it ([`Look::asks_database`]).
    pub database: Option<DatabaseProfile>,
}

impl Look {
    /// Of a recipe, with every value inside its range. A value that changes no pixel is left out: the midpoint and
    /// softness of a vignette without amount, the hue of a grading range without saturation (the whole grading without
    /// any saturation or luminance), the radius and threshold of sharpening without an amount (global or of a
    /// mask), local adjustments without a spot, a removal that is on and a mask that is on and has a value.
    pub fn of(recipe: &EditRecipe) -> Self {
        let EditRecipe {
            exposure,
            temperature,
            tint,
            contrast,
            crop,
            mut develop,
            geometry,
            lens,
            raw,
            ai_noise,
            locals,
        } = recipe.clamped();
        let locals = locals.filter(|locals| {
            !locals.spots.is_empty()
                || locals.removals.iter().any(|removal| removal.on)
                || locals.masks.iter().any(changes)
        });
        develop.curves = develop.curves.and_then(visible_curves);
        develop.grading = visible_grading(develop.grading);
        if develop.vignette.amount == 0 {
            develop.vignette = Vignette::default();
        }
        // A mask that adds sharpening uses the global radius and threshold.
        let sharpens = locals
            .as_ref()
            .is_some_and(|locals| locals.masks.iter().any(|mask| mask.on && mask.tone.sharpness > 0));
        if develop.detail.sharpen == 0 && !sharpens {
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
            lens,
            raw,
            // Without the sensor data there is nothing to mix it into.
            noise: ai_noise.filter(|_| raw.is_on()).map(|noise| Denoise {
                base: noise.base,
                strength: noise.strength,
            }),
            locals,
            profile: None,
            database: None,
        }
    }

    /// The photo is to be corrected by the lens database: its switch is on, and the profile inside the file, which
    /// goes before it, is not asked for.
    pub fn asks_database(&self) -> bool {
        self.lens.database > 0 && !(self.raw.is_on() && self.raw.profile > 0)
    }

    /// The database profile this look applies.
    pub fn database_profile(&self) -> Option<&pr_core::lens::LensProfile> {
        self.database
            .as_ref()
            .filter(|_| self.asks_database())
            .map(|database| &database.0)
    }

    /// The profile this look applies.
    pub fn lens_profile(&self) -> Option<&LensProfile> {
        self.profile
            .as_deref()
            .filter(|_| self.raw.is_on() && self.raw.profile > 0)
    }

    /// The spots, as stored.
    pub fn spots(&self) -> &[Spot] {
        self.locals.as_deref().map_or(&[][..], |locals| locals.spots.as_slice())
    }

    /// The removed objects, as stored.
    pub fn removals(&self) -> &[Arc<Removal>] {
        self.locals
            .as_deref()
            .map_or(&[][..], |locals| locals.removals.as_slice())
    }

    /// What the healed picture of this look is made of ([`render::healed_base`]).
    pub fn healing(&self) -> Healing {
        Healing::of(self)
    }

    /// This look for a picture whose removals and spots are applied already.
    #[must_use]
    pub fn without_spots(&self) -> Self {
        let locals = self
            .locals
            .as_deref()
            .filter(|locals| locals.masks.iter().any(changes))
            .map(|locals| {
                Arc::new(Locals {
                    masks: locals.masks.clone(),
                    spots: Vec::new(),
                    removals: Vec::new(),
                })
            });
        Self { locals, ..self.clone() }
    }

    /// The photo is shown as it is.
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }

    /// The pixels are not only repainted: the photo is cropped, turned, straightened, corrected for perspective or bent by
    /// the lens correction.
    pub fn reshapes(&self) -> bool {
        self.crop.is_some()
            || !self.geometry.is_neutral()
            || self.lens.warps()
            || self.lens_profile().is_some_and(|profile| profile.warp.is_some())
            || self
                .database_profile()
                .is_some_and(|profile| profile.has_distortion() || profile.has_colour_edges())
    }

    /// The original size of a `width` x `height` photo shown with this look. An unknown size stays unknown.
    pub fn size(&self, width: i32, height: i32) -> (i32, i32) {
        if width <= 0 || height <= 0 {
            return (width, height);
        }
        let (_, rect) = self.kept(width, height);
        geometry::turned_size(rect.width, rect.height, self.geometry.clamped().turns)
    }

    /// The position in the upright `width` x `height` photo shown at the position `(x, y)` of its rendered picture. A whole
    /// number is the centre of a pixel. A position outside either picture is not moved into it; an unknown size gives
    /// `(x, y)` back.
    pub fn source_point(&self, x: f64, y: f64, width: i32, height: i32) -> (f64, f64) {
        self.point_map(width, height).source(x, y)
    }

    /// The inverse of [`Look::source_point`]: where the position `(x, y)` of the photo appears in the rendered picture.
    pub fn shown_point(&self, x: f64, y: f64, width: i32, height: i32) -> (f64, f64) {
        self.point_map(width, height).shown(x, y)
    }

    /// [`Look::source_point`] and [`Look::shown_point`] of a `width` x `height` photo, for many positions: the lens
    /// correction is set up once, which is costly with a profile of the lens database.
    pub fn point_map(&self, width: i32, height: i32) -> PointMap {
        PointMap(self.positions(width, height))
    }

    /// [`Look::source_point`] without the lens correction: the position in the upright photo as the lens correction
    /// leaves it.
    pub fn upright_point(&self, x: f64, y: f64, width: i32, height: i32) -> (f64, f64) {
        self.positions(width, height)
            .map_or((x, y), |positions| positions.upright(x, y))
    }

    fn positions(&self, width: i32, height: i32) -> Option<geometry::Positions> {
        if width <= 0 || height <= 0 {
            return None;
        }
        let (_, rect) = self.kept(width, height);
        let warp = lens::Warp::of(&self.lens, self.lens_profile(), self.database_profile(), width, height);
        Some(geometry::Positions::of(width, height, rect, self.geometry).warped(warp))
    }

    /// The whole straightened and corrected picture of a `width` x `height` photo, and the part of it that the crop
    /// keeps.
    fn kept(&self, width: i32, height: i32) -> (CropRect, CropRect) {
        let geometry = self.geometry.clamped();
        let (width, height) = perspective::frame(width, height, geometry).map_or_else(
            || geometry::straightened_size(width, height, geometry.straighten),
            |frame| frame.size,
        );
        let full = CropRect {
            x: 0,
            y: 0,
            width,
            height,
        };
        (full, self.crop.map_or(full, |crop| crop.rect(width, height)))
    }
}

/// The map of [`Look::point_map`].
#[derive(Debug, Clone, Copy)]
pub struct PointMap(Option<geometry::Positions>);

impl PointMap {
    /// [`Look::source_point`].
    pub fn source(&self, x: f64, y: f64) -> (f64, f64) {
        self.0.map_or((x, y), |positions| positions.source(x, y))
    }

    /// [`Look::shown_point`].
    pub fn shown(&self, x: f64, y: f64) -> (f64, f64) {
        self.0.map_or((x, y), |positions| positions.shown(x, y))
    }
}

/// `grading` without the values that change no pixel.
fn visible_grading(mut grading: Grading) -> Grading {
    if !grading.changes_pixels() {
        return Grading::default();
    }
    for (hue, saturation) in grading.hue.iter_mut().zip(grading.saturation) {
        if saturation == 0 {
            *hue = 0;
        }
    }
    grading
}

/// `curves` without the ones that change no pixel; `None` when that leaves none.
fn visible_curves(curves: Arc<Curves>) -> Option<Arc<Curves>> {
    let visible = |curve: &PointCurve| {
        if curve.is_identity() {
            PointCurve::default()
        } else {
            curve.clone()
        }
    };
    let kept = Curves {
        all: visible(&curves.all),
        red: visible(&curves.red),
        green: visible(&curves.green),
        blue: visible(&curves.blue),
    };
    if kept == *curves {
        Some(curves)
    } else {
        (kept != Curves::default()).then(|| Arc::new(kept))
    }
}

/// `mask` is on and has a value.
fn changes(mask: &Arc<Mask>) -> bool {
    mask.on && mask.tone != MaskTone::default()
}

#[cfg(test)]
mod tests {
    use super::RenderScale;

    #[test]
    fn the_scale_is_the_ratio_of_the_longer_sides() {
        let quarter = RenderScale::of((2064, 1376), (8256, 5504));
        assert_eq!(quarter.factor(), 0.25);
        assert_eq!(RenderScale::of((2064, 1376), (5504, 8256)), quarter);
        assert_eq!(RenderScale::of((1376, 2064), (8256, 5504)), quarter);
    }

    #[test]
    fn an_unknown_original_or_a_larger_buffer_is_full_and_a_tiny_buffer_is_not_off() {
        assert_eq!(RenderScale::of((2064, 1376), (0, 0)), RenderScale::FULL);
        assert_eq!(RenderScale::of((2064, 1376), (8256, 0)), RenderScale::FULL);
        assert_eq!(RenderScale::of((2064, 1376), (-1, 5504)), RenderScale::FULL);
        assert_eq!(RenderScale::of((9000, 6000), (8256, 5504)), RenderScale::FULL);
        let tiny = RenderScale::of((1, 1), (i32::MAX, i32::MAX));
        assert!(!tiny.is_off());
        assert_eq!(tiny.factor(), 1.0 / 65536.0);
        assert!(RenderScale::OFF.is_off());
        assert_eq!(RenderScale::FULL.factor(), 1.0);
    }
}
