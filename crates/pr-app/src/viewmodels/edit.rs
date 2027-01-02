//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E4; ADR-D-2026-12-22): the pure state of edit mode, i.e.
//! which parameter a key changes and by how much, and which recipes still wait to be stored.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use pr_core::edit::recipe::{
    CROP_OFFSET_LIMIT, CROP_SIZE_FULL, CURVE_UNIT, ColorMix, CropRecipe, Curves, DevelopTone, EXPOSURE_LIMIT,
    EditRecipe, GRADING_BLENDING_LIMIT, GRAIN_ROUGHNESS_DEFAULT, GRAIN_SIZE_DEFAULT, LENS_MIDPOINT_LIMIT,
    PERSPECTIVE_ANGLE_LIMIT, Perspective, PointCurve, RAW_EXPOSURE_LIMIT, RAW_RECOVERY_LIMIT, RawRecipe, SHARPEN_LIMIT,
    SHARPEN_RADIUS_MAX, SHARPEN_RADIUS_MIN, SLIDER_LIMIT, STRAIGHTEN_LIMIT, legacy_points,
};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::text::eq_ignore_case;

use crate::coordinators::develop::EditHandle;
use crate::workspace::panels::PanelKind;
use pr_imaging::develop::auto_upright::AutoUprightMode;

/// How long after the last change the recipe is saved.
pub const EDIT_SAVE_DELAY: Duration = Duration::from_millis(500);

/// The crop ratios `[` and `]` walk, width to height; `(0, 0)` is the photo's own.
pub const CROP_RATIOS: [(i32, i32); 10] = [
    (0, 0),
    (1, 1),
    (5, 4),
    (4, 5),
    (4, 3),
    (3, 4),
    (3, 2),
    (2, 3),
    (16, 9),
    (9, 16),
];

/// What an Auto command sets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoKind {
    /// Exposure, contrast, highlights, shadows, whites, blacks, vibrance and saturation.
    Tone,
    /// Temperature and tint.
    Balance,
    /// The straighten angle and the perspective, from the straight edges of the photo.
    Upright(AutoUprightMode),
}

/// What the colour mix changes about one colour range.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum MixAxis {
    #[default]
    Hue,
    Saturation,
    Luminance,
}

impl MixAxis {
    pub const ALL: [Self; 3] = [Self::Hue, Self::Saturation, Self::Luminance];
}

/// A point of a tone curve, `(input, output)` in ten-thousandths.
pub type CurvePoint = (u16, u16);

/// Which tone curve the graph of the workspace shows and changes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CurveChannel {
    #[default]
    All,
    Red,
    Green,
    Blue,
}

impl CurveChannel {
    pub const ALL: [Self; 4] = [Self::All, Self::Red, Self::Green, Self::Blue];

    /// The curve of free points of the channel.
    pub fn stored(self, curves: &Curves) -> &PointCurve {
        match self {
            Self::All => &curves.all,
            Self::Red => &curves.red,
            Self::Green => &curves.green,
            Self::Blue => &curves.blue,
        }
    }

    fn stored_mut(self, curves: &mut Curves) -> &mut PointCurve {
        match self {
            Self::All => &mut curves.all,
            Self::Red => &mut curves.red,
            Self::Green => &mut curves.green,
            Self::Blue => &mut curves.blue,
        }
    }

    /// The points the graph shows: those of the channel, else those of the older curve (all channels only), else the
    /// two ends.
    pub fn points(self, tone: &DevelopTone) -> Vec<CurvePoint> {
        let stored = tone.curves.as_deref().map(|curves| self.stored(curves));
        if let Some(curve) = stored.filter(|curve| !curve.is_empty()) {
            return curve.0.clone();
        }
        if self == Self::All && tone.curve != [0; 3] {
            return legacy_points(tone.curve).0;
        }
        vec![(0, 0), (CURVE_UNIT, CURVE_UNIT)]
    }

    /// The channel has a curve of its own.
    pub fn is_edited(self, tone: &DevelopTone) -> bool {
        tone.curves
            .as_deref()
            .is_some_and(|curves| !self.stored(curves).is_empty())
            || (self == Self::All && tone.curve != [0; 3])
    }

    /// `recipe` with `points` as the curve of the channel; none, or the two ends alone, takes the curve away. For all
    /// channels the older curve goes in the same step.
    #[must_use]
    pub fn with_points(self, mut recipe: EditRecipe, points: Vec<CurvePoint>) -> EditRecipe {
        let mut curves = recipe.develop.curves.as_deref().cloned().unwrap_or_default();
        *self.stored_mut(&mut curves) = PointCurve(points).normalized();
        if self == Self::All {
            recipe.develop.curve = [0; 3];
        }
        recipe.develop.curves = Some(Arc::new(curves));
        // Drops the curves when all are empty.
        recipe.clamped()
    }
}

/// A colour range of the colour mix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MixBand {
    Red,
    Orange,
    Yellow,
    Green,
    Aqua,
    Blue,
    Purple,
    Magenta,
}

impl MixBand {
    pub const ALL: [Self; 8] = [
        Self::Red,
        Self::Orange,
        Self::Yellow,
        Self::Green,
        Self::Aqua,
        Self::Blue,
        Self::Purple,
        Self::Magenta,
    ];

    /// The place of the range in the arrays of [`ColorMix`].
    pub fn index(self) -> usize {
        match self {
            Self::Red => 0,
            Self::Orange => 1,
            Self::Yellow => 2,
            Self::Green => 3,
            Self::Aqua => 4,
            Self::Blue => 5,
            Self::Purple => 6,
            Self::Magenta => 7,
        }
    }
}

/// A value edit mode changes, in the order Up and Down walk them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditParam {
    Exposure,
    Temperature,
    Tint,
    Contrast,
    Highlights,
    Shadows,
    Whites,
    Blacks,
    Vibrance,
    Saturation,
    /// Local contrast.
    Clarity,
    /// Surface detail.
    Texture,
    /// Haze removal.
    Dehaze,
    /// The tone curve at 25, 50 and 75 % of the input.
    CurveLow,
    CurveMiddle,
    CurveHigh,
    Mix(MixAxis, MixBand),
    /// Sharpening amount, percent.
    Sharpen,
    /// Tenths of a pixel above or below 1.0 px.
    SharpenRadius,
    SharpenThreshold,
    NoiseLuminance,
    NoiseColor,
    VignetteAmount,
    VignetteMidpoint,
    VignetteFeather,
    /// Positive corrects barrel distortion. This and the other lens values are offered in the workspace only.
    Distortion,
    /// Against red/cyan edges.
    RedFringe,
    /// Against blue/yellow edges.
    BlueFringe,
    /// Above zero brightens the corners.
    CornerLight,
    /// Stored around 0, shown `0..=100`; nothing to move without corner light.
    CornerMidpoint,
    /// How much of a purple fringe is greyed.
    Defringe,
    /// The value is the index in [`CROP_RATIOS`], -1 for another ratio (only a file edited by hand has one).
    CropRatio,
    /// Thousandths of the largest rectangle of the ratio.
    CropSize,
    /// `-1000` left, `1000` right.
    CropX,
    /// `-1000` top, `1000` bottom.
    CropY,
    /// Hundredths of a degree, positive is clockwise.
    Straighten,
}

impl EditParam {
    /// Every value, in the order of the panel's rows and of Up and Down.
    pub const ALL: [Self; 59] = [
        Self::Exposure,
        Self::Temperature,
        Self::Tint,
        Self::Contrast,
        Self::Highlights,
        Self::Shadows,
        Self::Whites,
        Self::Blacks,
        Self::Vibrance,
        Self::Saturation,
        Self::Clarity,
        Self::Texture,
        Self::Dehaze,
        Self::CurveLow,
        Self::CurveMiddle,
        Self::CurveHigh,
        Self::Mix(MixAxis::Hue, MixBand::Red),
        Self::Mix(MixAxis::Hue, MixBand::Orange),
        Self::Mix(MixAxis::Hue, MixBand::Yellow),
        Self::Mix(MixAxis::Hue, MixBand::Green),
        Self::Mix(MixAxis::Hue, MixBand::Aqua),
        Self::Mix(MixAxis::Hue, MixBand::Blue),
        Self::Mix(MixAxis::Hue, MixBand::Purple),
        Self::Mix(MixAxis::Hue, MixBand::Magenta),
        Self::Mix(MixAxis::Saturation, MixBand::Red),
        Self::Mix(MixAxis::Saturation, MixBand::Orange),
        Self::Mix(MixAxis::Saturation, MixBand::Yellow),
        Self::Mix(MixAxis::Saturation, MixBand::Green),
        Self::Mix(MixAxis::Saturation, MixBand::Aqua),
        Self::Mix(MixAxis::Saturation, MixBand::Blue),
        Self::Mix(MixAxis::Saturation, MixBand::Purple),
        Self::Mix(MixAxis::Saturation, MixBand::Magenta),
        Self::Mix(MixAxis::Luminance, MixBand::Red),
        Self::Mix(MixAxis::Luminance, MixBand::Orange),
        Self::Mix(MixAxis::Luminance, MixBand::Yellow),
        Self::Mix(MixAxis::Luminance, MixBand::Green),
        Self::Mix(MixAxis::Luminance, MixBand::Aqua),
        Self::Mix(MixAxis::Luminance, MixBand::Blue),
        Self::Mix(MixAxis::Luminance, MixBand::Purple),
        Self::Mix(MixAxis::Luminance, MixBand::Magenta),
        Self::Sharpen,
        Self::SharpenRadius,
        Self::SharpenThreshold,
        Self::NoiseLuminance,
        Self::NoiseColor,
        Self::VignetteAmount,
        Self::VignetteMidpoint,
        Self::VignetteFeather,
        Self::Distortion,
        Self::RedFringe,
        Self::BlueFringe,
        Self::CornerLight,
        Self::CornerMidpoint,
        Self::Defringe,
        Self::CropRatio,
        Self::CropSize,
        Self::CropX,
        Self::CropY,
        Self::Straighten,
    ];

    /// The one above (`delta` below zero) or below; the first and the last stay.
    #[must_use]
    pub fn neighbour(self, delta: i32) -> Self {
        let at = Self::ALL.iter().position(|param| *param == self).unwrap_or(0);
        let to = match delta.signum() {
            -1 => at.saturating_sub(1),
            1 => at.saturating_add(1),
            _ => at,
        };
        Self::ALL.get(to).copied().unwrap_or(self)
    }

    /// Whether the Classic layout lists the value: the lens correction is offered in the workspace only.
    pub fn in_classic(self) -> bool {
        !matches!(
            self,
            Self::Distortion
                | Self::RedFringe
                | Self::BlueFringe
                | Self::CornerLight
                | Self::CornerMidpoint
                | Self::Defringe
        )
    }

    /// Whether the layout (`classic` or the workspace) lists the value: the workspace draws the tone curve instead of
    /// offering its three values.
    pub fn listed(self, classic: bool) -> bool {
        if classic {
            self.in_classic()
        } else {
            !matches!(self, Self::CurveLow | Self::CurveMiddle | Self::CurveHigh)
        }
    }

    /// The group Shift+Up and Shift+Down walk: first values, light, colour, presence, curve, the three mix axes,
    /// sharpness and noise, vignette, lens, geometry. Each is a run of [`Self::ALL`].
    fn group(self) -> u8 {
        match self {
            Self::Exposure | Self::Temperature | Self::Tint | Self::Contrast => 0,
            Self::Highlights | Self::Shadows | Self::Whites | Self::Blacks => 1,
            Self::Vibrance | Self::Saturation => 2,
            Self::Clarity | Self::Texture | Self::Dehaze => 3,
            Self::CurveLow | Self::CurveMiddle | Self::CurveHigh => 4,
            Self::Mix(MixAxis::Hue, _) => 5,
            Self::Mix(MixAxis::Saturation, _) => 6,
            Self::Mix(MixAxis::Luminance, _) => 7,
            Self::Sharpen | Self::SharpenRadius | Self::SharpenThreshold | Self::NoiseLuminance | Self::NoiseColor => 8,
            Self::VignetteAmount | Self::VignetteMidpoint | Self::VignetteFeather => 9,
            Self::Distortion
            | Self::RedFringe
            | Self::BlueFringe
            | Self::CornerLight
            | Self::CornerMidpoint
            | Self::Defringe => 10,
            Self::CropRatio | Self::CropSize | Self::CropX | Self::CropY | Self::Straighten => 11,
        }
    }

    /// The first parameter of the group above (`delta` below zero) or below; in the first and the last group, itself.
    #[must_use]
    pub fn neighbour_group(self, delta: i32) -> Self {
        let own = self.group();
        let found = match delta.signum() {
            -1 => Self::ALL
                .into_iter()
                .map(Self::group)
                .filter(|&group| group < own)
                .max()
                .and_then(|above| Self::ALL.into_iter().find(|param| param.group() == above)),
            1 => Self::ALL.into_iter().find(|param| param.group() > own),
            _ => None,
        };
        found.unwrap_or(self)
    }

    /// The value of this parameter in `recipe`.
    pub fn value(self, recipe: &EditRecipe) -> i32 {
        // Ratio and offsets as the turned photo shows them: left and right are those of the screen.
        let crop = recipe.crop.unwrap_or_default().turned(recipe.geometry.turns);
        match self {
            Self::Exposure => recipe.exposure,
            Self::Temperature => recipe.temperature,
            Self::Tint => recipe.tint,
            Self::Contrast => recipe.contrast,
            Self::Highlights => recipe.develop.highlights,
            Self::Shadows => recipe.develop.shadows,
            Self::Whites => recipe.develop.whites,
            Self::Blacks => recipe.develop.blacks,
            Self::Vibrance => recipe.develop.vibrance,
            Self::Saturation => recipe.develop.saturation,
            Self::Clarity => recipe.develop.presence.clarity,
            Self::Texture => recipe.develop.presence.texture,
            Self::Dehaze => recipe.develop.presence.dehaze,
            Self::CurveLow => recipe.develop.curve[0],
            Self::CurveMiddle => recipe.develop.curve[1],
            Self::CurveHigh => recipe.develop.curve[2],
            Self::Mix(axis, band) => {
                let mix = &recipe.develop.mix;
                let bands = match axis {
                    MixAxis::Hue => &mix.hue,
                    MixAxis::Saturation => &mix.saturation,
                    MixAxis::Luminance => &mix.luminance,
                };
                i32::from(bands[band.index()])
            }
            Self::Sharpen => recipe.develop.detail.sharpen,
            Self::SharpenRadius => recipe.develop.detail.radius,
            Self::SharpenThreshold => recipe.develop.detail.threshold,
            Self::NoiseLuminance => recipe.develop.detail.noise_luminance,
            Self::NoiseColor => recipe.develop.detail.noise_color,
            Self::VignetteAmount => recipe.develop.vignette.amount,
            Self::VignetteMidpoint => recipe.develop.vignette.midpoint,
            Self::VignetteFeather => recipe.develop.vignette.feather,
            Self::Distortion => i32::from(recipe.lens.distortion),
            Self::RedFringe => i32::from(recipe.lens.ca_red),
            Self::BlueFringe => i32::from(recipe.lens.ca_blue),
            Self::CornerLight => i32::from(recipe.lens.falloff),
            Self::CornerMidpoint => i32::from(recipe.lens.falloff_mid),
            Self::Defringe => i32::from(recipe.lens.defringe),
            Self::CropRatio => CROP_RATIOS
                .iter()
                .position(|&ratio| ratio == (crop.ratio_width, crop.ratio_height))
                .and_then(|at| i32::try_from(at).ok())
                .unwrap_or(-1),
            Self::CropSize => crop.size,
            Self::CropX => crop.offset_x,
            Self::CropY => crop.offset_y,
            Self::Straighten => recipe.geometry.straighten,
        }
    }

    fn with(self, mut recipe: EditRecipe, value: i32) -> EditRecipe {
        match self {
            Self::Exposure => recipe.exposure = value,
            Self::Temperature => recipe.temperature = value,
            Self::Tint => recipe.tint = value,
            Self::Contrast => recipe.contrast = value,
            Self::Highlights => recipe.develop.highlights = value,
            Self::Shadows => recipe.develop.shadows = value,
            Self::Whites => recipe.develop.whites = value,
            Self::Blacks => recipe.develop.blacks = value,
            Self::Vibrance => recipe.develop.vibrance = value,
            Self::Saturation => recipe.develop.saturation = value,
            Self::Clarity => recipe.develop.presence.clarity = value,
            Self::Texture => recipe.develop.presence.texture = value,
            Self::Dehaze => recipe.develop.presence.dehaze = value,
            Self::CurveLow => recipe.develop.curve[0] = value,
            Self::CurveMiddle => recipe.develop.curve[1] = value,
            Self::CurveHigh => recipe.develop.curve[2] = value,
            Self::Mix(axis, band) => {
                let mix = &mut recipe.develop.mix;
                let bands = match axis {
                    MixAxis::Hue => &mut mix.hue,
                    MixAxis::Saturation => &mut mix.saturation,
                    MixAxis::Luminance => &mut mix.luminance,
                };
                bands[band.index()] = ColorMix::level(value);
            }
            Self::Sharpen => recipe.develop.detail.sharpen = value,
            Self::SharpenRadius => recipe.develop.detail.radius = value,
            Self::SharpenThreshold => recipe.develop.detail.threshold = value,
            Self::NoiseLuminance => recipe.develop.detail.noise_luminance = value,
            Self::NoiseColor => recipe.develop.detail.noise_color = value,
            Self::VignetteAmount => recipe.develop.vignette.amount = value,
            Self::VignetteMidpoint => recipe.develop.vignette.midpoint = value,
            Self::VignetteFeather => recipe.develop.vignette.feather = value,
            Self::Distortion => recipe.lens.distortion = ColorMix::level(value),
            Self::RedFringe => recipe.lens.ca_red = ColorMix::level(value),
            Self::BlueFringe => recipe.lens.ca_blue = ColorMix::level(value),
            Self::CornerLight => recipe.lens.falloff = ColorMix::level(value),
            Self::CornerMidpoint => recipe.lens.falloff_mid = ColorMix::level(value),
            Self::Defringe => recipe.lens.defringe = ColorMix::level(value),
            Self::Straighten => recipe.geometry.straighten = value,
            Self::CropRatio | Self::CropSize | Self::CropX | Self::CropY => {
                let turns = recipe.geometry.turns.rem_euclid(4);
                let shown = recipe.crop.unwrap_or_default().turned(turns);
                recipe.crop = Some(self.with_crop(shown, value).turned(4 - turns));
            }
        }
        // Drops a crop that keeps the whole photo.
        recipe.clamped()
    }

    fn with_crop(self, mut crop: CropRecipe, value: i32) -> CropRecipe {
        match self {
            Self::CropRatio => {
                let at = usize::try_from(value).unwrap_or(0).min(CROP_RATIOS.len() - 1);
                if let Some(&(width, height)) = CROP_RATIOS.get(at) {
                    crop.ratio_width = width;
                    crop.ratio_height = height;
                }
            }
            Self::CropSize => crop.size = value,
            Self::CropX => crop.offset_x = value,
            Self::CropY => crop.offset_y = value,
            Self::Exposure
            | Self::Temperature
            | Self::Tint
            | Self::Contrast
            | Self::Highlights
            | Self::Shadows
            | Self::Whites
            | Self::Blacks
            | Self::Vibrance
            | Self::Saturation
            | Self::Clarity
            | Self::Texture
            | Self::Dehaze
            | Self::CurveLow
            | Self::CurveMiddle
            | Self::CurveHigh
            | Self::Mix(..)
            | Self::Sharpen
            | Self::SharpenRadius
            | Self::SharpenThreshold
            | Self::NoiseLuminance
            | Self::NoiseColor
            | Self::VignetteAmount
            | Self::VignetteMidpoint
            | Self::VignetteFeather
            | Self::Distortion
            | Self::RedFringe
            | Self::BlueFringe
            | Self::CornerLight
            | Self::CornerMidpoint
            | Self::Defringe
            | Self::Straighten => {}
        }
        crop
    }

    /// One step in the direction of `delta`. Exposure 0.10 EV (`large`: 0.50), the sharpening radius 0.1 px
    /// (`large`: 0.5), the other tone, colour, detail and vignette values 5 (`large`: 20),
    /// the crop ratio one entry, the crop size 1 % (`large`: 10 %), an offset 50 (`large`: 250), the straighten angle
    /// 0.10 degrees (`large`: 1.00), a lens value 1 (`large`: 10).
    #[must_use]
    pub fn stepped(self, recipe: EditRecipe, delta: i32, large: bool) -> EditRecipe {
        let (small_step, large_step): (i32, i32) = match self {
            Self::Exposure => (10, 50),
            Self::Temperature
            | Self::Tint
            | Self::Contrast
            | Self::Highlights
            | Self::Shadows
            | Self::Whites
            | Self::Blacks
            | Self::Vibrance
            | Self::Saturation
            | Self::Clarity
            | Self::Texture
            | Self::Dehaze
            | Self::CurveLow
            | Self::CurveMiddle
            | Self::CurveHigh
            | Self::Mix(..)
            | Self::Sharpen
            | Self::SharpenThreshold
            | Self::NoiseLuminance
            | Self::NoiseColor
            | Self::VignetteAmount
            | Self::VignetteMidpoint
            | Self::VignetteFeather => (5, 20),
            Self::SharpenRadius => (1, 5),
            Self::Distortion
            | Self::RedFringe
            | Self::BlueFringe
            | Self::CornerLight
            | Self::CornerMidpoint
            | Self::Defringe => (1, 10),
            Self::CropRatio => (1, 1),
            Self::CropSize => (10, 100),
            Self::CropX | Self::CropY => (50, 250),
            Self::Straighten => (10, 100),
        };
        let step = if large { large_step } else { small_step };
        let change = step.saturating_mul(delta.signum());
        let value = self.value(&recipe).saturating_add(change);
        self.with(recipe, value)
    }

    /// The smallest step in the direction of `delta`: exposure 0.02 EV, every other value one stored unit (the straighten
    /// angle 0.01 degrees).
    #[must_use]
    pub fn fine_stepped(self, recipe: EditRecipe, delta: i32) -> EditRecipe {
        let step = if self == Self::Exposure { 2 } else { 1 };
        let value = self.value(&recipe).saturating_add(step * delta.signum());
        self.with(recipe, value)
    }

    /// `recipe` with this parameter at `value`, kept inside its range. A negative crop ratio (a ratio of no list entry)
    /// changes nothing.
    #[must_use]
    pub fn set_to(self, recipe: EditRecipe, value: i32) -> EditRecipe {
        if self == Self::CropRatio && value < 0 {
            return recipe;
        }
        self.with(recipe, value)
    }

    /// `recipe` with this parameter back where it changes nothing.
    #[must_use]
    pub fn cleared(self, recipe: EditRecipe) -> EditRecipe {
        let neutral = match self {
            Self::CropSize => CROP_SIZE_FULL,
            _ => 0,
        };
        self.with(recipe, neutral)
    }

    /// The lowest and highest value a slider offers.
    #[must_use]
    pub fn range(self) -> (i32, i32) {
        match self {
            Self::Exposure => (-EXPOSURE_LIMIT, EXPOSURE_LIMIT),
            Self::Temperature
            | Self::Tint
            | Self::Contrast
            | Self::Highlights
            | Self::Shadows
            | Self::Whites
            | Self::Blacks
            | Self::Vibrance
            | Self::Saturation
            | Self::Clarity
            | Self::Texture
            | Self::Dehaze
            | Self::CurveLow
            | Self::CurveMiddle
            | Self::CurveHigh
            | Self::Mix(..)
            | Self::VignetteAmount
            | Self::VignetteMidpoint
            | Self::VignetteFeather
            | Self::Distortion
            | Self::RedFringe
            | Self::BlueFringe
            | Self::CornerLight => (-SLIDER_LIMIT, SLIDER_LIMIT),
            Self::CornerMidpoint => (-LENS_MIDPOINT_LIMIT, LENS_MIDPOINT_LIMIT),
            Self::Sharpen => (0, SHARPEN_LIMIT),
            Self::SharpenRadius => (SHARPEN_RADIUS_MIN, SHARPEN_RADIUS_MAX),
            Self::SharpenThreshold | Self::NoiseLuminance | Self::NoiseColor | Self::Defringe => (0, SLIDER_LIMIT),
            Self::CropRatio => (0, i32::try_from(CROP_RATIOS.len() - 1).unwrap_or(0)),
            Self::CropSize => (1, CROP_SIZE_FULL),
            Self::CropX | Self::CropY => (-CROP_OFFSET_LIMIT, CROP_OFFSET_LIMIT),
            Self::Straighten => (-STRAIGHTEN_LIMIT, STRAIGHTEN_LIMIT),
        }
    }
}

/// How a typed value relates to the stored one: the number shown is `(stored - offset) / scale`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TypedScale {
    /// 1, 10 or 100.
    pub scale: i32,
    pub offset: i32,
}

impl TypedScale {
    const PLAIN: Self = Self { scale: 1, offset: 0 };
    const TENTHS: Self = Self { scale: 10, offset: 0 };
    const HUNDREDTHS: Self = Self { scale: 100, offset: 0 };

    /// The stored value of the typed `text` (a comma or a dot before the decimals, a trailing `°`, `%` or `px`
    /// allowed), inside `min..=max`; `None` when it is no number.
    #[must_use]
    pub fn parse(self, text: &str, (min, max): (i32, i32)) -> Option<i32> {
        let text = text.trim();
        let text = text.strip_suffix("px").unwrap_or(text);
        let text = text.trim_end_matches(['°', '%']).trim().replace(',', ".");
        let shown: f64 = text.parse().ok().filter(|value: &f64| value.is_finite())?;
        let stored = (shown * f64::from(self.scale)).round() + f64::from(self.offset);
        // Clamped into an `i32` range first, so the cast cannot cut anything.
        Some(stored.clamp(f64::from(min), f64::from(max)) as i32)
    }

    /// The number shown for `stored`, without a unit.
    #[must_use]
    pub fn show(self, stored: i32) -> String {
        let value = f64::from(stored.saturating_sub(self.offset)) / f64::from(self.scale);
        let decimals = match self.scale {
            100 => 2,
            10 => 1,
            _ => 0,
        };
        format!("{value:.decimals$}")
    }
}

/// A slider whose value can be typed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TypedValue {
    Param(EditParam),
    Look(LookField),
    Raw(RawField),
}

impl TypedValue {
    /// `None` for the crop ratio, which is a list and not a number.
    #[must_use]
    pub fn scale(self) -> Option<TypedScale> {
        Some(match self {
            Self::Param(EditParam::CropRatio) => return None,
            Self::Param(EditParam::Exposure | EditParam::Straighten) | Self::Raw(RawField::Exposure) => {
                TypedScale::HUNDREDTHS
            }
            Self::Param(EditParam::CropSize) => TypedScale::TENTHS,
            // Tenths of a pixel around 1.0 px.
            Self::Param(EditParam::SharpenRadius) => TypedScale { scale: 10, offset: -10 },
            // Shown as 0..=100.
            Self::Param(EditParam::CornerMidpoint) => TypedScale {
                scale: 1,
                offset: -LENS_MIDPOINT_LIMIT,
            },
            Self::Look(LookField::PerspVertical | LookField::PerspHorizontal) => TypedScale::HUNDREDTHS,
            // 100 % is the picture at its own size.
            Self::Look(LookField::PerspScale) => TypedScale { scale: 1, offset: -100 },
            Self::Param(_) | Self::Look(_) | Self::Raw(_) => TypedScale::PLAIN,
        })
    }

    #[must_use]
    pub fn range(self) -> (i32, i32) {
        match self {
            Self::Param(param) => param.range(),
            Self::Look(field) => field.range(),
            Self::Raw(field) => field.range(),
        }
    }

    #[must_use]
    pub fn value(self, recipe: &EditRecipe) -> i32 {
        match self {
            Self::Param(param) => param.value(recipe),
            Self::Look(field) => field.value(recipe),
            Self::Raw(field) => field.value(&recipe.raw),
        }
    }
}

/// A value of "develop from sensor data". Not an [`EditParam`]: the keys do not walk these.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RawField {
    Exposure,
    Temperature,
    Tint,
    Recovery,
}

impl RawField {
    /// Every value, in the order of the panel's rows.
    pub const ALL: [Self; 4] = [Self::Exposure, Self::Temperature, Self::Tint, Self::Recovery];

    pub fn value(self, raw: &RawRecipe) -> i32 {
        match self {
            Self::Exposure => raw.exposure,
            Self::Temperature => raw.temperature,
            Self::Tint => raw.tint,
            Self::Recovery => raw.recovery,
        }
    }

    /// `recipe` with this value at `value`, inside its range. Without sensor development nothing changes.
    #[must_use]
    pub fn set_to(self, mut recipe: EditRecipe, value: i32) -> EditRecipe {
        match self {
            Self::Exposure => recipe.raw.exposure = value,
            Self::Temperature => recipe.raw.temperature = value,
            Self::Tint => recipe.raw.tint = value,
            Self::Recovery => recipe.raw.recovery = value,
        }
        recipe.clamped()
    }

    /// The lowest and highest value a slider offers.
    #[must_use]
    pub fn range(self) -> (i32, i32) {
        match self {
            Self::Exposure => (-RAW_EXPOSURE_LIMIT, RAW_EXPOSURE_LIMIT),
            Self::Temperature | Self::Tint => (-SLIDER_LIMIT, SLIDER_LIMIT),
            Self::Recovery => (0, RAW_RECOVERY_LIMIT),
        }
    }
}

/// A part of the picture colour grading tints.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum GradeRange {
    #[default]
    Shadows,
    Midtones,
    Highlights,
    Global,
}

impl GradeRange {
    pub const ALL: [Self; 4] = [Self::Shadows, Self::Midtones, Self::Highlights, Self::Global];

    /// The place of the range in the arrays of the grading of a recipe.
    pub fn index(self) -> usize {
        match self {
            Self::Shadows => 0,
            Self::Midtones => 1,
            Self::Highlights => 2,
            Self::Global => 3,
        }
    }
}

/// What colour grading changes about one range.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GradeAxis {
    Hue,
    Saturation,
    Luminance,
}

impl GradeAxis {
    pub const ALL: [Self; 3] = [Self::Hue, Self::Saturation, Self::Luminance];
}

/// The perspective values move the picture, so that there is room for an offset.
pub fn perspective_moves(values: Perspective) -> bool {
    values.vertical != 0 || values.horizontal != 0 || values.aspect != 0 || values.scale > 0
}

/// A primary of camera calibration.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Primary {
    Red,
    Green,
    Blue,
}

/// What camera calibration changes about one primary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PrimaryAxis {
    Hue,
    Saturation,
}

/// What Up and Down choose and `[`, `]` and Backspace change: a parameter, or a slider of colour grading, grain or
/// perspective. Those sliders are walked in the workspace only, as the lens values are.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyValue {
    Param(EditParam),
    Look(LookField),
}

impl KeyValue {
    /// The values the keys walk in the layout (`classic` or the workspace), in the order of the panels: grading after
    /// the colour mix, grain after the vignette, perspective after the straighten angle. Calibration is not walked.
    #[must_use]
    pub fn walk(classic: bool) -> Vec<Self> {
        let mut out = Vec::new();
        let looks = |out: &mut Vec<Self>, panel: PanelKind| {
            if !classic {
                let fields = LookField::ALL.into_iter().filter(|field| field.panel() == panel);
                out.extend(fields.map(Self::Look));
            }
        };
        for param in EditParam::ALL.into_iter().filter(|param| param.listed(classic)) {
            if param == EditParam::Sharpen {
                looks(&mut out, PanelKind::Grading);
            }
            out.push(Self::Param(param));
            if param == EditParam::VignetteFeather {
                looks(&mut out, PanelKind::Effects);
            }
        }
        looks(&mut out, PanelKind::Perspective);
        out
    }

    /// The one above (`delta` below zero) or below; the first and the last stay.
    #[must_use]
    pub fn neighbour(self, delta: i32, classic: bool) -> Self {
        let walk = Self::walk(classic);
        let Some(at) = walk.iter().position(|&value| value == self) else {
            return self;
        };
        let to = match delta.signum() {
            -1 => at.saturating_sub(1),
            1 => at.saturating_add(1),
            _ => at,
        };
        walk.get(to).copied().unwrap_or(self)
    }

    /// The first value of the group above (`delta` below zero) or below; in the first and the last group, itself.
    #[must_use]
    pub fn neighbour_group(self, delta: i32, classic: bool) -> Self {
        let walk = Self::walk(classic);
        let Some(at) = walk.iter().position(|&value| value == self) else {
            return self;
        };
        let own = self.group();
        let found = match delta.signum() {
            -1 => walk
                .iter()
                .take(at)
                .rfind(|value| value.group() != own)
                .map(|value| value.group())
                .and_then(|above| walk.iter().find(|value| value.group() == above)),
            1 => walk.iter().skip(at).find(|value| value.group() != own),
            _ => None,
        };
        found.copied().unwrap_or(self)
    }

    /// The groups of [`EditParam`], then one per grading range, blending with balance, grain and perspective.
    fn group(self) -> (bool, u8) {
        match self {
            Self::Param(param) => (false, param.group()),
            Self::Look(LookField::Grade(range, _)) => (true, range as u8),
            Self::Look(field) => match field.panel() {
                PanelKind::Grading => (true, 4),
                PanelKind::Effects => (true, 5),
                _ => (true, 6),
            },
        }
    }
}

/// A slider of colour grading, film grain, perspective or camera calibration. Not an [`EditParam`]: the keys walk
/// them as [`KeyValue::Look`] in the workspace (not calibration) and the Classic layout does not list them. Its values are the shown ones, which for some differ from the
/// stored ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LookField {
    Grade(GradeRange, GradeAxis),
    GradeBlending,
    GradeBalance,
    GrainAmount,
    GrainSize,
    GrainRoughness,
    /// The perspective values are those of the photo as the screen shows it. The angles are in hundredths of a degree.
    PerspVertical,
    PerspHorizontal,
    PerspAspect,
    PerspScale,
    PerspOffsetX,
    PerspOffsetY,
    /// The tint of the shadows of camera calibration.
    ShadowTint,
    Primary(Primary, PrimaryAxis),
}

impl LookField {
    pub const ALL: [Self; 30] = [
        Self::Grade(GradeRange::Shadows, GradeAxis::Hue),
        Self::Grade(GradeRange::Shadows, GradeAxis::Saturation),
        Self::Grade(GradeRange::Shadows, GradeAxis::Luminance),
        Self::Grade(GradeRange::Midtones, GradeAxis::Hue),
        Self::Grade(GradeRange::Midtones, GradeAxis::Saturation),
        Self::Grade(GradeRange::Midtones, GradeAxis::Luminance),
        Self::Grade(GradeRange::Highlights, GradeAxis::Hue),
        Self::Grade(GradeRange::Highlights, GradeAxis::Saturation),
        Self::Grade(GradeRange::Highlights, GradeAxis::Luminance),
        Self::Grade(GradeRange::Global, GradeAxis::Hue),
        Self::Grade(GradeRange::Global, GradeAxis::Saturation),
        Self::Grade(GradeRange::Global, GradeAxis::Luminance),
        Self::GradeBlending,
        Self::GradeBalance,
        Self::GrainAmount,
        Self::GrainSize,
        Self::GrainRoughness,
        Self::PerspVertical,
        Self::PerspHorizontal,
        Self::PerspAspect,
        Self::PerspScale,
        Self::PerspOffsetX,
        Self::PerspOffsetY,
        Self::ShadowTint,
        Self::Primary(Primary::Red, PrimaryAxis::Hue),
        Self::Primary(Primary::Red, PrimaryAxis::Saturation),
        Self::Primary(Primary::Green, PrimaryAxis::Hue),
        Self::Primary(Primary::Green, PrimaryAxis::Saturation),
        Self::Primary(Primary::Blue, PrimaryAxis::Hue),
        Self::Primary(Primary::Blue, PrimaryAxis::Saturation),
    ];

    /// The lowest and highest value a slider offers.
    #[must_use]
    pub fn range(self) -> (i32, i32) {
        match self {
            Self::Grade(_, GradeAxis::Hue) => (0, 359),
            Self::Grade(_, GradeAxis::Saturation) | Self::GrainAmount | Self::GrainSize | Self::GrainRoughness => {
                (0, SLIDER_LIMIT)
            }
            Self::Grade(_, GradeAxis::Luminance) | Self::GradeBalance => (-SLIDER_LIMIT, SLIDER_LIMIT),
            Self::GradeBlending => (0, 2 * GRADING_BLENDING_LIMIT),
            Self::PerspVertical | Self::PerspHorizontal => {
                let limit = i32::from(PERSPECTIVE_ANGLE_LIMIT);
                (-limit, limit)
            }
            Self::PerspAspect | Self::PerspOffsetX | Self::PerspOffsetY => (-SLIDER_LIMIT, SLIDER_LIMIT),
            Self::PerspScale => (0, SLIDER_LIMIT),
            Self::ShadowTint | Self::Primary(..) => (-SLIDER_LIMIT, SLIDER_LIMIT),
        }
    }

    /// The value of an unedited photo.
    #[must_use]
    pub fn neutral(self) -> i32 {
        match self {
            Self::Grade(..)
            | Self::GradeBalance
            | Self::GrainAmount
            | Self::PerspVertical
            | Self::PerspHorizontal
            | Self::PerspAspect
            | Self::PerspScale
            | Self::PerspOffsetX
            | Self::PerspOffsetY
            | Self::ShadowTint
            | Self::Primary(..) => 0,
            Self::GradeBlending => GRADING_BLENDING_LIMIT,
            Self::GrainSize => GRAIN_SIZE_DEFAULT,
            Self::GrainRoughness => GRAIN_ROUGHNESS_DEFAULT,
        }
    }

    /// The value of this slider in `recipe`.
    #[must_use]
    pub fn value(self, recipe: &EditRecipe) -> i32 {
        let grading = &recipe.develop.grading;
        let grain = recipe.develop.grain;
        let seen = recipe.geometry.perspective.turned(recipe.geometry.turns);
        match self {
            Self::Grade(range, axis) => {
                let at = range.index();
                match axis {
                    GradeAxis::Hue => i32::from(grading.hue[at]),
                    GradeAxis::Saturation => i32::from(grading.saturation[at]),
                    GradeAxis::Luminance => i32::from(grading.luminance[at]),
                }
            }
            Self::GradeBlending => i32::from(grading.blending) + GRADING_BLENDING_LIMIT,
            Self::GradeBalance => i32::from(grading.balance),
            Self::GrainAmount => i32::from(grain.amount),
            Self::GrainSize => i32::from(grain.size) + GRAIN_SIZE_DEFAULT,
            Self::GrainRoughness => i32::from(grain.roughness) + GRAIN_ROUGHNESS_DEFAULT,
            Self::PerspVertical => i32::from(seen.vertical),
            Self::PerspHorizontal => i32::from(seen.horizontal),
            Self::PerspAspect => i32::from(seen.aspect),
            Self::PerspScale => i32::from(seen.scale),
            Self::PerspOffsetX => i32::from(seen.offset_x),
            Self::PerspOffsetY => i32::from(seen.offset_y),
            Self::ShadowTint => i32::from(recipe.develop.calibration.shadow_tint),
            Self::Primary(primary, axis) => {
                let calibration = recipe.develop.calibration;
                i32::from(match (primary, axis) {
                    (Primary::Red, PrimaryAxis::Hue) => calibration.red_hue,
                    (Primary::Red, PrimaryAxis::Saturation) => calibration.red_saturation,
                    (Primary::Green, PrimaryAxis::Hue) => calibration.green_hue,
                    (Primary::Green, PrimaryAxis::Saturation) => calibration.green_saturation,
                    (Primary::Blue, PrimaryAxis::Hue) => calibration.blue_hue,
                    (Primary::Blue, PrimaryAxis::Saturation) => calibration.blue_saturation,
                })
            }
        }
    }

    /// Size and roughness have nothing to change without grain, an offset nothing without a moved picture.
    #[must_use]
    pub fn enabled(self, recipe: &EditRecipe) -> bool {
        match self {
            Self::GrainSize | Self::GrainRoughness => recipe.develop.grain.amount > 0,
            Self::PerspOffsetX | Self::PerspOffsetY => perspective_moves(recipe.geometry.perspective),
            Self::Grade(..)
            | Self::GradeBlending
            | Self::GradeBalance
            | Self::GrainAmount
            | Self::PerspVertical
            | Self::PerspHorizontal
            | Self::PerspAspect
            | Self::PerspScale
            | Self::ShadowTint
            | Self::Primary(..) => true,
        }
    }

    /// One key step in the direction of `delta`, inside the range: 5 (`large`: 20), a perspective angle 0.10 degrees
    /// (`large`: 1.00). A disabled slider stays.
    #[must_use]
    pub fn stepped(self, recipe: EditRecipe, delta: i32, large: bool) -> EditRecipe {
        if !self.enabled(&recipe) {
            return recipe;
        }
        let (small_step, large_step): (i32, i32) = match self {
            Self::PerspVertical | Self::PerspHorizontal => (10, 100),
            _ => (5, 20),
        };
        let step = if large { large_step } else { small_step };
        let value = self.value(&recipe).saturating_add(step.saturating_mul(delta.signum()));
        self.set_to(recipe, value)
    }

    /// One stored unit in the direction of `delta` (a perspective angle: 0.01 degrees). A disabled slider stays.
    #[must_use]
    pub fn fine_stepped(self, recipe: EditRecipe, delta: i32) -> EditRecipe {
        if !self.enabled(&recipe) {
            return recipe;
        }
        let value = self.value(&recipe).saturating_add(delta.signum());
        self.set_to(recipe, value)
    }

    /// `recipe` with this slider at `value`, inside its range. Grain without an amount keeps no size or roughness.
    #[must_use]
    pub fn set_to(self, mut recipe: EditRecipe, value: i32) -> EditRecipe {
        let (min, max) = self.range();
        let value = value.clamp(min, max);
        let grading = &mut recipe.develop.grading;
        let grain = &mut recipe.develop.grain;
        match self {
            Self::Grade(range, axis) => {
                let at = range.index();
                match axis {
                    GradeAxis::Hue => grading.hue[at] = i16::try_from(value).unwrap_or(0),
                    GradeAxis::Saturation => grading.saturation[at] = ColorMix::level(value),
                    GradeAxis::Luminance => grading.luminance[at] = ColorMix::level(value),
                }
            }
            Self::GradeBlending => grading.blending = ColorMix::level(value - GRADING_BLENDING_LIMIT),
            Self::GradeBalance => grading.balance = ColorMix::level(value),
            Self::GrainAmount => grain.amount = ColorMix::level(value),
            Self::GrainSize => grain.size = ColorMix::level(value - GRAIN_SIZE_DEFAULT),
            Self::GrainRoughness => grain.roughness = ColorMix::level(value - GRAIN_ROUGHNESS_DEFAULT),
            Self::PerspVertical
            | Self::PerspHorizontal
            | Self::PerspAspect
            | Self::PerspScale
            | Self::PerspOffsetX
            | Self::PerspOffsetY => {
                // Changed as the screen shows it, then turned back to the photo before its turn.
                let turns = recipe.geometry.turns.rem_euclid(4);
                let mut seen = recipe.geometry.perspective.turned(turns);
                let angle = i16::try_from(value).unwrap_or(0);
                match self {
                    Self::PerspVertical => seen.vertical = angle,
                    Self::PerspHorizontal => seen.horizontal = angle,
                    Self::PerspAspect => seen.aspect = ColorMix::level(value),
                    Self::PerspScale => seen.scale = ColorMix::level(value),
                    Self::PerspOffsetX => seen.offset_x = ColorMix::level(value),
                    _ => seen.offset_y = ColorMix::level(value),
                }
                recipe.geometry.perspective = seen.turned(4 - turns);
            }
            Self::ShadowTint => recipe.develop.calibration.shadow_tint = ColorMix::level(value),
            Self::Primary(primary, axis) => {
                let calibration = &mut recipe.develop.calibration;
                let slot = match (primary, axis) {
                    (Primary::Red, PrimaryAxis::Hue) => &mut calibration.red_hue,
                    (Primary::Red, PrimaryAxis::Saturation) => &mut calibration.red_saturation,
                    (Primary::Green, PrimaryAxis::Hue) => &mut calibration.green_hue,
                    (Primary::Green, PrimaryAxis::Saturation) => &mut calibration.green_saturation,
                    (Primary::Blue, PrimaryAxis::Hue) => &mut calibration.blue_hue,
                    (Primary::Blue, PrimaryAxis::Saturation) => &mut calibration.blue_saturation,
                };
                *slot = ColorMix::level(value);
            }
        }
        recipe.clamped()
    }

    /// The panel that holds the slider.
    pub fn panel(self) -> PanelKind {
        match self {
            Self::Grade(..) | Self::GradeBlending | Self::GradeBalance => PanelKind::Grading,
            Self::GrainAmount | Self::GrainSize | Self::GrainRoughness => PanelKind::Effects,
            Self::PerspVertical
            | Self::PerspHorizontal
            | Self::PerspAspect
            | Self::PerspScale
            | Self::PerspOffsetX
            | Self::PerspOffsetY => PanelKind::Perspective,
            Self::ShadowTint | Self::Primary(..) => PanelKind::Calibration,
        }
    }
}

/// A recipe to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSave {
    pub photo: String,
    pub handle: EditHandle,
}

/// The saves not finished: one runs at a time, and only the latest recipe of a photo waits.
#[derive(Debug, Default)]
pub struct SaveQueue {
    pending: VecDeque<PendingSave>,
    running: Option<PendingSave>,
}

impl SaveQueue {
    /// Queues `save`; it replaces one of the same photo that has not started.
    pub fn push(&mut self, save: PendingSave) {
        match self
            .pending
            .iter_mut()
            .find(|waiting| eq_ignore_case(&waiting.photo, &save.photo))
        {
            Some(waiting) => *waiting = save,
            None => self.pending.push_back(save),
        }
    }

    /// The save to run now; `None` while one runs or nothing waits.
    pub fn start(&mut self) -> Option<PendingSave> {
        if self.running.is_some() {
            return None;
        }
        let next = self.pending.pop_front()?;
        self.running = Some(next.clone());
        Some(next)
    }

    /// The running save ended.
    pub fn finish(&mut self) -> Option<PendingSave> {
        self.running.take()
    }

    /// The newest recipe of `photo` that may not be in the store yet.
    pub fn latest(&self, photo: &str) -> Option<EditHandle> {
        self.pending
            .iter()
            .chain(self.running.iter())
            .find(|save| eq_ignore_case(&save.photo, photo))
            .map(|save| save.handle.clone())
    }

    /// A save of `photo` waits or runs.
    pub fn has(&self, photo: &str) -> bool {
        self.latest(photo).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.running.is_none()
    }

    /// Files were renamed: what waits is stored under the new name.
    pub fn rename(&mut self, renames: &PathKeyMap) {
        for save in self.pending.iter_mut().chain(self.running.iter_mut()) {
            if let Some(renamed) = renames.get(&save.photo) {
                save.photo.clone_from(renamed);
            }
        }
    }
}

#[cfg(test)]
mod typed_tests {
    use super::*;

    fn parse(value: TypedValue, text: &str) -> Option<i32> {
        value.scale().expect("a number").parse(text, value.range())
    }

    #[test]
    fn a_typed_value_is_read_in_the_units_of_the_row() {
        let param = TypedValue::Param;
        assert_eq!(parse(param(EditParam::Temperature), " +13 "), Some(13));
        assert_eq!(parse(param(EditParam::Exposure), "-0,35"), Some(-35));
        assert_eq!(parse(param(EditParam::Straighten), "1.2°"), Some(120));
        assert_eq!(parse(param(EditParam::SharpenRadius), "1.5 px"), Some(5));
        assert_eq!(parse(param(EditParam::CropSize), "90%"), Some(900));
        assert_eq!(parse(param(EditParam::CornerMidpoint), "50"), Some(0));
        assert_eq!(parse(TypedValue::Look(LookField::PerspScale), "120%"), Some(20));
        assert_eq!(parse(TypedValue::Raw(RawField::Exposure), "0.5"), Some(50));
    }

    #[test]
    fn a_typed_value_is_clamped_and_garbage_is_refused() {
        let exposure = TypedValue::Param(EditParam::Exposure);
        assert_eq!(parse(exposure, "1e30"), Some(EXPOSURE_LIMIT));
        assert_eq!(parse(exposure, "-1e30"), Some(-EXPOSURE_LIMIT));
        for text in ["", "abc", "nan", "inf", "1.2.3"] {
            assert_eq!(parse(exposure, text), None, "{text}");
        }
        assert_eq!(TypedValue::Param(EditParam::CropRatio).scale(), None);
    }

    #[test]
    fn the_shown_number_reads_back_as_the_stored_value() {
        for value in [
            TypedValue::Param(EditParam::Exposure),
            TypedValue::Param(EditParam::SharpenRadius),
            TypedValue::Param(EditParam::CornerMidpoint),
            TypedValue::Look(LookField::PerspScale),
        ] {
            let scale = value.scale().expect("a number");
            let (min, max) = value.range();
            for stored in [min, 0.clamp(min, max), max] {
                assert_eq!(parse(value, &scale.show(stored)), Some(stored), "{value:?}");
            }
        }
    }
}
