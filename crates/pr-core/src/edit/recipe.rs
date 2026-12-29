//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E1): the values of one quick edit. All integers, so that a
//! recipe compares exactly and survives a round trip through its file.

use std::sync::Arc;

use super::blob_store::BlobKey;
use super::local::{Locals, MAX_MODEL_NAME};

/// Exposure is in hundredths of an EV: ±2 EV.
pub const EXPOSURE_LIMIT: i32 = 200;
/// Limit of temperature, tint and contrast, either way.
pub const SLIDER_LIMIT: i32 = 100;
/// Largest crop ratio term.
pub const CROP_RATIO_LIMIT: i32 = 10_000;

/// Crop size that fills the image, in thousandths; the smallest size is 1.
pub const CROP_SIZE_FULL: i32 = 1000;

/// Crop offsets are `-1000..=1000`; 0 is centred.
pub const CROP_OFFSET_LIMIT: i32 = 1000;

/// Straighten is in hundredths of a degree: ±15°.
pub const STRAIGHTEN_LIMIT: i32 = 1500;

/// Largest vertical or horizontal perspective angle, in hundredths of a degree: ±25°.
pub const PERSPECTIVE_ANGLE_LIMIT: i16 = 2500;
/// The range of a stored perspective focal length, in hundredths of the half diagonal; 0 stands for 125.
pub const PERSPECTIVE_FOCAL_MIN: i16 = 100;
pub const PERSPECTIVE_FOCAL_MAX: i16 = 1000;

/// The most of the denoised picture that AI noise reduction mixes in, percent.
pub const AI_NOISE_STRENGTH_MAX: u8 = 100;

/// Sharpening amount, percent: `0..=150`.
pub const SHARPEN_LIMIT: i32 = 150;

/// Sharpening radius offsets: the radius is `(10 + offset) / 10` pixels.
pub const SHARPEN_RADIUS_MIN: i32 = -5;
pub const SHARPEN_RADIUS_MAX: i32 = 20;

/// Limit of the corner light midpoint, either way.
pub const LENS_MIDPOINT_LIMIT: i32 = 50;

/// Exposure of a sensor development is in hundredths of an EV: ±3 EV.
pub const RAW_EXPOSURE_LIMIT: i32 = 300;
/// Largest highlight recovery of a sensor development.
pub const RAW_RECOVERY_LIMIT: i32 = 100;
/// Largest camera match, hundredths of an EV.
pub const RAW_BASE_LIMIT: i32 = 300;

/// The ranges of [`Grading`]: shadows, midtones, highlights and the whole picture.
pub const GRADING_RANGES: usize = 4;

/// Limit of the stored blending of [`Grading`], either way, around the middle that 0 stands for.
pub const GRADING_BLENDING_LIMIT: i32 = 50;

/// The colour ranges of [`ColorMix`].
pub const COLOR_BANDS: usize = 8;

/// The most points of one tone curve.
pub const CURVE_POINTS_MAX: usize = 16;
/// The full range of a curve input or output.
pub const CURVE_UNIT: u16 = 10_000;
/// The least distance between the inputs of two points of a curve.
pub const CURVE_MIN_GAP: u16 = 40;

/// The points `(input, output)` of a tone curve, both in ten-thousandths of the range. No point is the identity.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PointCurve(pub Vec<(u16, u16)>);

impl PointCurve {
    const ENDS: [(u16, u16); 2] = [(0, 0), (CURVE_UNIT, CURVE_UNIT)];

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// Every output equals its input. The outputs are flat outside the end points, so points on the diagonal that do
    /// not reach both ends still change the picture.
    pub fn is_identity(&self) -> bool {
        match (self.0.first(), self.0.last()) {
            (Some(&(first, _)), Some(&(last, _))) => {
                first == 0 && last >= CURVE_UNIT && self.0.iter().all(|&(input, output)| input == output)
            }
            _ => true,
        }
    }

    /// The canonical form: values inside the range, sorted by input, a point nearer than [`CURVE_MIN_GAP`] to the one
    /// before dropped, at most [`CURVE_POINTS_MAX`] points with the last one kept. Fewer than two points, and the two
    /// ends alone, are no point at all.
    #[must_use]
    pub fn normalized(&self) -> Self {
        let mut points: Vec<(u16, u16)> = self
            .0
            .iter()
            .map(|&(input, output)| (input.min(CURVE_UNIT), output.min(CURVE_UNIT)))
            .collect();
        // Stable: of two points with one input the first stays.
        points.sort_by_key(|&(input, _)| input);
        points.dedup_by(|next, kept| next.0 - kept.0 < CURVE_MIN_GAP);
        if points.len() > CURVE_POINTS_MAX {
            points.drain(CURVE_POINTS_MAX - 1..points.len() - 1);
        }
        if points.len() < 2 || points == Self::ENDS {
            points.clear();
        }
        Self(points)
    }

    /// [`Self::normalized`] would change nothing; answered without a copy.
    fn is_normal(&self) -> bool {
        let points = self.0.as_slice();
        points.is_empty()
            || ((2..=CURVE_POINTS_MAX).contains(&points.len())
                && points
                    .iter()
                    .all(|&(input, output)| input <= CURVE_UNIT && output <= CURVE_UNIT)
                && points
                    .windows(2)
                    .all(|pair| pair[1].0 >= pair[0].0.saturating_add(CURVE_MIN_GAP))
                && points != Self::ENDS)
    }
}

/// The tone curves of free points: `all` moves the three channels alike, then each channel has its own.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Curves {
    pub all: PointCurve,
    pub red: PointCurve,
    pub green: PointCurve,
    pub blue: PointCurve,
}

impl Curves {
    /// The canonical form: every curve normalized, `None` when all are empty. One that is canonical stays shared.
    fn canonical(curves: Option<&Arc<Self>>) -> Option<Arc<Self>> {
        let held = curves?;
        let each = [&held.all, &held.red, &held.green, &held.blue];
        if each.iter().all(|curve| curve.is_empty()) {
            return None;
        }
        if each.iter().all(|curve| curve.is_normal()) {
            return Some(Arc::clone(held));
        }
        let normal = Self {
            all: held.all.normalized(),
            red: held.red.normalized(),
            green: held.green.normalized(),
            blue: held.blue.normalized(),
        };
        (normal != Self::default()).then(|| Arc::new(normal))
    }
}

/// The curve of the three older values (the outputs at 25, 50 and 75 % of the input) as points.
#[must_use]
pub fn legacy_points(curve: [i32; 3]) -> PointCurve {
    let quarters = [2_500u16, 5_000, 7_500].into_iter().zip(curve).map(|(input, value)| {
        // 12 ten-thousandths per step of a value: what a value of 100 moves its point in the renderer.
        let moved = i32::from(input) + 12 * value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT);
        // 1300..=8700: it always fits.
        (input, u16::try_from(moved).unwrap_or(input))
    });
    let mut points = vec![(0, 0)];
    points.extend(quarters);
    points.push((CURVE_UNIT, CURVE_UNIT));
    PointCurve(points)
}

/// Sharpening and noise reduction, in pixels of the full photo.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Detail {
    /// `0..=150` percent.
    pub sharpen: i32,
    /// `-5..=20`: the radius is `(10 + radius) / 10` px, so 0 is 1.0 px.
    pub radius: i32,
    /// `0..=100`.
    pub threshold: i32,
    /// `0..=100`.
    pub noise_luminance: i32,
    /// `0..=100`.
    pub noise_color: i32,
}

impl Detail {
    /// Every value inside its range.
    #[must_use]
    pub fn clamped(self) -> Self {
        let share = |value: i32| value.clamp(0, SLIDER_LIMIT);
        Self {
            sharpen: self.sharpen.clamp(0, SHARPEN_LIMIT),
            radius: self.radius.clamp(SHARPEN_RADIUS_MIN, SHARPEN_RADIUS_MAX),
            threshold: share(self.threshold),
            noise_luminance: share(self.noise_luminance),
            noise_color: share(self.noise_color),
        }
    }

    /// Changes nothing.
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }
}

/// Hue, saturation and luminance per colour range, each `-100..=100`. Order of each array: red, orange, yellow, green,
/// aqua, blue, purple, magenta. `i8` keeps [`EditRecipe`] small (it is held by value in several enums).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ColorMix {
    pub hue: [i8; COLOR_BANDS],
    pub saturation: [i8; COLOR_BANDS],
    pub luminance: [i8; COLOR_BANDS],
}

impl ColorMix {
    /// `value` as one entry: clamped to `-100..=100` before it is narrowed.
    pub fn level(value: i32) -> i8 {
        i8::try_from(value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT)).unwrap_or(0)
    }

    /// Every value inside its range.
    #[must_use]
    pub fn clamped(self) -> Self {
        let clamp = |value: i8| Self::level(i32::from(value));
        Self {
            hue: self.hue.map(clamp),
            saturation: self.saturation.map(clamp),
            luminance: self.luminance.map(clamp),
        }
    }

    /// Changes nothing.
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }
}

/// A tint and a lightness for shadows, midtones, highlights and the whole picture, each array in that order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Grading {
    /// The hue of the tint in degrees, `0..=359`. It stays without saturation, so that it can be chosen first.
    pub hue: [i16; GRADING_RANGES],
    /// `0..=100`.
    pub saturation: [i8; GRADING_RANGES],
    /// `-100..=100`.
    pub luminance: [i8; GRADING_RANGES],
    /// `-50..=50`: how far the ranges run into each other, around the default; shown as `0..=100`.
    pub blending: i8,
    /// `-100..=100`; above 0 gives more of the picture to the highlights.
    pub balance: i8,
}

impl Grading {
    /// Every value inside its range.
    #[must_use]
    pub fn clamped(self) -> Self {
        let level = |value: i8| ColorMix::level(i32::from(value));
        let blending = i32::from(self.blending).clamp(-GRADING_BLENDING_LIMIT, GRADING_BLENDING_LIMIT);
        Self {
            hue: self.hue.map(|hue| hue.rem_euclid(360)),
            saturation: self.saturation.map(|value| level(value.max(0))),
            luminance: self.luminance.map(level),
            blending: ColorMix::level(blending),
            balance: level(self.balance),
        }
    }

    /// Some pixel changes: a hue, the blending or the balance alone tints nothing.
    pub fn changes_pixels(&self) -> bool {
        self.saturation != [0; GRADING_RANGES] || self.luminance != [0; GRADING_RANGES]
    }
}

/// The stored size of [`Grain`] is around this shown size, so that the default writes no key.
pub const GRAIN_SIZE_DEFAULT: i32 = 25;
/// The same for the roughness.
pub const GRAIN_ROUGHNESS_DEFAULT: i32 = 50;

/// Film grain.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Grain {
    /// `0..=100`.
    pub amount: i8,
    /// `-25..=75`, shown as `0..=100`.
    pub size: i8,
    /// `-50..=50`, shown as `0..=100`.
    pub roughness: i8,
    /// Chooses the pattern, not negative. It stays 0 until a change gives the photo its own ([`Grain::seeded`]).
    pub seed: i32,
}

impl Grain {
    /// Every value inside its range; everything zero without an amount.
    #[must_use]
    pub fn clamped(self) -> Self {
        let amount = i32::from(self.amount).clamp(0, SLIDER_LIMIT);
        if amount == 0 {
            return Self::default();
        }
        let around =
            |value: i8, default: i32| ColorMix::level(i32::from(value).clamp(-default, SLIDER_LIMIT - default));
        Self {
            amount: ColorMix::level(amount),
            size: around(self.size, GRAIN_SIZE_DEFAULT),
            roughness: around(self.roughness, GRAIN_ROUGHNESS_DEFAULT),
            seed: self.seed.max(0),
        }
    }

    /// [`Self::clamped`], with `seed` when there is grain that has none yet.
    #[must_use]
    pub fn seeded(self, seed: i32) -> Self {
        let mut grain = self.clamped();
        if grain.amount > 0 && grain.seed == 0 {
            grain.seed = seed;
        }
        grain
    }
}

/// Darkening or brightening towards the corners, each `-100..=100`; `amount` below 0 darkens.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Vignette {
    pub amount: i32,
    pub midpoint: i32,
    pub feather: i32,
}

impl Vignette {
    /// Every value inside its range.
    #[must_use]
    pub fn clamped(self) -> Self {
        let clamp = |value: i32| value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT);
        Self {
            amount: clamp(self.amount),
            midpoint: clamp(self.midpoint),
            feather: clamp(self.feather),
        }
    }

    /// Changes nothing.
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }
}

/// Values that follow what lies around a pixel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Presence {
    /// Local contrast, `-100..=100`.
    pub clarity: i32,
    /// Haze removal, `-100..=100`; above 0 takes haze away.
    pub dehaze: i32,
    /// Surface detail, `-100..=100`.
    pub texture: i32,
}

impl Presence {
    /// Every value inside its range.
    #[must_use]
    pub fn clamped(self) -> Self {
        let clamp = |value: i32| value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT);
        Self {
            clarity: clamp(self.clarity),
            dehaze: clamp(self.dehaze),
            texture: clamp(self.texture),
        }
    }

    /// Changes nothing.
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }
}

/// Camera calibration: hue and saturation of the three primaries and the tint of the shadows, each `-100..=100`. `i8`,
/// as in [`ColorMix`], keeps [`EditRecipe`] small.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Calibration {
    pub red_hue: i8,
    pub red_saturation: i8,
    pub green_hue: i8,
    pub green_saturation: i8,
    pub blue_hue: i8,
    pub blue_saturation: i8,
    pub shadow_tint: i8,
}

impl Calibration {
    /// Every value inside its range.
    #[must_use]
    pub fn clamped(self) -> Self {
        let level = |value: i8| ColorMix::level(i32::from(value));
        Self {
            red_hue: level(self.red_hue),
            red_saturation: level(self.red_saturation),
            green_hue: level(self.green_hue),
            green_saturation: level(self.green_saturation),
            blue_hue: level(self.blue_hue),
            blue_saturation: level(self.blue_saturation),
            shadow_tint: level(self.shadow_tint),
        }
    }

    /// Changes nothing.
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }
}

/// The light, colour and curve values added after the first four sliders, each `-100..=100`.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DevelopTone {
    pub highlights: i32,
    pub shadows: i32,
    pub whites: i32,
    pub blacks: i32,
    pub vibrance: i32,
    pub saturation: i32,
    /// The tone curve at 25, 50 and 75 %; zero while `curves` has points for all channels.
    pub curve: [i32; 3],
    /// The curves of free points; `None` without any.
    pub curves: Option<Arc<Curves>>,
    pub mix: ColorMix,
    pub grading: Grading,
    pub detail: Detail,
    pub vignette: Vignette,
    pub presence: Presence,
    pub grain: Grain,
    pub calibration: Calibration,
}

impl DevelopTone {
    /// Every value inside its range.
    #[must_use]
    pub fn clamped(&self) -> Self {
        let clamp = |value: i32| value.clamp(-SLIDER_LIMIT, SLIDER_LIMIT);
        let curves = Curves::canonical(self.curves.as_ref());
        // The points take the place of the three values, so only one of the two can hold the curve of all channels.
        let replaced = curves.as_ref().is_some_and(|curves| !curves.all.is_empty());
        Self {
            highlights: clamp(self.highlights),
            shadows: clamp(self.shadows),
            whites: clamp(self.whites),
            blacks: clamp(self.blacks),
            vibrance: clamp(self.vibrance),
            saturation: clamp(self.saturation),
            curve: if replaced { [0; 3] } else { self.curve.map(clamp) },
            curves,
            mix: self.mix.clamped(),
            grading: self.grading.clamped(),
            detail: self.detail.clamped(),
            vignette: self.vignette.clamped(),
            presence: self.presence.clamped(),
            grain: self.grain.clamped(),
            calibration: self.calibration.clamped(),
        }
    }

    /// Changes nothing.
    pub fn is_neutral(&self) -> bool {
        *self == Self::default()
    }
}

/// The correction of a tilted camera, all integers. The default changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Perspective {
    /// Hundredths of a degree, `-2500..=2500`; positive widens the top.
    pub vertical: i16,
    /// Hundredths of a degree, `-2500..=2500`; positive widens the left.
    pub horizontal: i16,
    /// The focal length in hundredths of the half diagonal, `100..=1000`; 0 stands for 125; always 0 without an angle.
    pub focal: i16,
    /// `-100..=100`; above 0 widens the picture and lowers it.
    pub aspect: i8,
    /// `0..=100`: the picture is cut down by `1 + scale / 100`.
    pub scale: i8,
    /// `-100..=100`: where the picture lies in its free space; 0 without an angle, an aspect and a scale.
    pub offset_x: i8,
    pub offset_y: i8,
}

impl Perspective {
    /// Every value inside its range, and 0 where it would mean nothing.
    #[must_use]
    pub fn clamped(self) -> Self {
        let angle = |value: i16| value.clamp(-PERSPECTIVE_ANGLE_LIMIT, PERSPECTIVE_ANGLE_LIMIT);
        let level = |value: i8| ColorMix::level(i32::from(value));
        let (vertical, horizontal) = (angle(self.vertical), angle(self.horizontal));
        let tilted = vertical != 0 || horizontal != 0;
        let (aspect, scale) = (level(self.aspect), level(self.scale.max(0)));
        let moves = tilted || aspect != 0 || scale != 0;
        Self {
            vertical,
            horizontal,
            focal: if tilted && self.focal != 0 {
                self.focal.clamp(PERSPECTIVE_FOCAL_MIN, PERSPECTIVE_FOCAL_MAX)
            } else {
                0
            },
            aspect,
            scale,
            offset_x: if moves { level(self.offset_x) } else { 0 },
            offset_y: if moves { level(self.offset_y) } else { 0 },
        }
    }

    /// Changes nothing.
    pub fn is_neutral(&self) -> bool {
        self.clamped() == Self::default()
    }

    /// The values that do to a photo after `turns` quarter turns clockwise what these did before them.
    #[must_use]
    pub fn turned(self, turns: i32) -> Self {
        let mut values = self.clamped();
        for _ in 0..turns.rem_euclid(4) {
            values = Self {
                vertical: values.horizontal,
                horizontal: -values.vertical,
                aspect: -values.aspect,
                offset_x: -values.offset_y,
                offset_y: values.offset_x,
                ..values
            };
        }
        values
    }
}

/// How the upright photo is turned, straightened and corrected for perspective.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Geometry {
    /// Quarter turns clockwise, `0..=3`.
    pub turns: i32,
    /// Hundredths of a degree, positive is clockwise.
    pub straighten: i32,
    pub perspective: Perspective,
}

impl Geometry {
    /// The turns within one round, every other value inside its range.
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            turns: self.turns.rem_euclid(4),
            straighten: self.straighten.clamp(-STRAIGHTEN_LIMIT, STRAIGHTEN_LIMIT),
            perspective: self.perspective.clamped(),
        }
    }

    /// Neither turned, straightened nor corrected for perspective.
    pub fn is_neutral(&self) -> bool {
        self.clamped() == Self::default()
    }
}

/// Corrections that fit a lens rather than one picture, so presets and pasted values do not carry them. `i8`, as in
/// [`ColorMix`], keeps [`EditRecipe`] small.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LensRecipe {
    /// `-100..=100`; positive corrects barrel distortion.
    pub distortion: i8,
    /// `-100..=100`: how far red is moved from the centre, against red/cyan edges.
    pub ca_red: i8,
    /// `-100..=100`: the same for blue, against blue/yellow edges.
    pub ca_blue: i8,
    /// `-100..=100`: corner light; above 0 brightens the corners.
    pub falloff: i8,
    /// `-50..=50`: above 0 keeps the change of the light nearer to the corners; 0 without corner light.
    pub falloff_mid: i8,
    /// `0..=100`: how much of a purple fringe is greyed.
    pub defringe: i8,
    /// 1: the photo is corrected by the profile of its lens in the lens database. A lens profile inside the file
    /// ([`RawRecipe::profile`]) goes before it.
    pub database: i8,
}

impl LensRecipe {
    /// Every value inside its range.
    #[must_use]
    pub fn clamped(self) -> Self {
        let level = |value: i8| ColorMix::level(i32::from(value));
        let falloff = level(self.falloff);
        let midpoint = i32::from(self.falloff_mid).clamp(-LENS_MIDPOINT_LIMIT, LENS_MIDPOINT_LIMIT);
        Self {
            distortion: level(self.distortion),
            ca_red: level(self.ca_red),
            ca_blue: level(self.ca_blue),
            falloff,
            falloff_mid: if falloff == 0 { 0 } else { ColorMix::level(midpoint) },
            defringe: level(self.defringe.max(0)),
            database: self.database.clamp(0, 1),
        }
    }

    /// Changes nothing.
    pub fn is_neutral(&self) -> bool {
        self.clamped() == Self::default()
    }

    /// Pixels move: the distortion or a colour edge is corrected.
    pub fn warps(&self) -> bool {
        self.distortion != 0 || self.ca_red != 0 || self.ca_blue != 0
    }
}

/// The settings of "develop from sensor data" (RAW only), all integers. They choose what the 8-bit base of the photo
/// is made from; every other value of a recipe then works on that base.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RawRecipe {
    /// 0: the photo is not developed from sensor data and the other values mean nothing; 1: it is.
    pub source: i32,
    /// Exposure in hundredths of an EV, `-300..=300`; positive is brighter.
    pub exposure: i32,
    /// `-100..=100`, positive is warmer; relative to the white balance of the camera.
    pub temperature: i32,
    /// `-100..=100`, positive is more magenta.
    pub tint: i32,
    /// Highlight recovery, `0..=100`.
    pub recovery: i32,
    /// 1: the lens profile inside the file is applied. No preset and no paste carries it.
    pub profile: i32,
    /// The camera profile (DCP) the photo is developed with: the file in `edit-blobs`, which also holds its name and
    /// copyright. No preset and no paste carries it.
    pub camera_profile: Option<BlobKey>,
    /// How the sensor data is rendered. 0: the plain curve (every recipe stored before this value). 1: with
    /// [`Self::base_exposure`] and a highlight shoulder. No preset and no paste carries it.
    pub rendering: i32,
    /// The camera match of this one photo, hundredths of an EV, `0..=`[`RAW_BASE_LIMIT`]: how much brighter the JPEG
    /// of the camera is than the neutral base. `None`: not measured yet, or `rendering` is 0. No preset and no paste
    /// carries it, and no XMP sidecar holds it.
    pub base_exposure: Option<i32>,
}

impl RawRecipe {
    /// Every value inside its range; everything zero when `source` is 0.
    #[must_use]
    pub fn clamped(self) -> Self {
        let source = self.source.clamp(0, 1);
        if source == 0 {
            return Self::default();
        }
        Self {
            source,
            exposure: self.exposure.clamp(-RAW_EXPOSURE_LIMIT, RAW_EXPOSURE_LIMIT),
            temperature: self.temperature.clamp(-SLIDER_LIMIT, SLIDER_LIMIT),
            tint: self.tint.clamp(-SLIDER_LIMIT, SLIDER_LIMIT),
            recovery: self.recovery.clamp(0, RAW_RECOVERY_LIMIT),
            profile: self.profile.clamp(0, 1),
            camera_profile: self.camera_profile,
            rendering: self.rendering.clamp(0, 1),
            base_exposure: self
                .base_exposure
                .filter(|_| self.rendering > 0)
                .map(|base| base.clamp(0, RAW_BASE_LIMIT)),
        }
    }

    /// Sensor development as it is switched on for a photo now: neutral values, the camera match still to measure.
    #[must_use]
    pub fn switched_on() -> Self {
        Self {
            source: 1,
            rendering: 1,
            ..Self::default()
        }
    }

    /// The camera match of this recipe is still to be measured.
    #[must_use]
    pub fn needs_camera_match(&self) -> bool {
        self.is_on() && self.rendering > 0 && self.base_exposure.is_none()
    }

    /// The photo is developed from its sensor data.
    pub fn is_on(&self) -> bool {
        self.source > 0
    }
}

/// AI noise reduction of a RAW: the stored denoised picture and how much of it shows. The picture was made from one
/// photo, so it is no part of [`DevelopTone`] and no preset, paste or batch edit can carry it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AiNoise {
    /// The denoised picture in `edit-blobs`.
    pub base: BlobKey,
    /// Id of the model that made it; `1..=`[`MAX_MODEL_NAME`] bytes, as is `version`.
    pub model: String,
    pub version: String,
    /// `0..=100`. At 0 nothing of it shows; the picture stays named, so that the strength can be raised again.
    pub strength: u8,
}

impl AiNoise {
    /// A model id or version that can be stored.
    pub(super) fn is_name(name: &str) -> bool {
        !name.is_empty() && name.len() <= MAX_MODEL_NAME
    }

    /// The form a recipe keeps: the strength inside its range, `None` when a name cannot be stored. One that is in that
    /// form stays shared.
    pub(super) fn canonical(held: Option<&Arc<Self>>) -> Option<Arc<Self>> {
        let held = held.filter(|noise| Self::is_name(&noise.model) && Self::is_name(&noise.version))?;
        if held.strength <= AI_NOISE_STRENGTH_MAX {
            return Some(Arc::clone(held));
        }
        Some(Arc::new(Self {
            strength: AI_NOISE_STRENGTH_MAX,
            ..Self::clone(held)
        }))
    }
}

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
    /// The form an [`EditRecipe`] keeps: clamped, a ratio with a 0 term written as `0:0`, and `None` when that leaves the
    /// image's own ratio at full size (the offsets then move nothing).
    pub fn normalized(self) -> Option<Self> {
        let mut crop = self.clamped();
        if crop.ratio_width == 0 || crop.ratio_height == 0 {
            crop.ratio_width = 0;
            crop.ratio_height = 0;
            if crop.size == CROP_SIZE_FULL {
                return None;
            }
        }
        Some(crop)
    }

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

impl CropRecipe {
    /// The crop that keeps `rect` of a `width` x `height` image, as near as thousandths can say it: each edge is off by at
    /// most a thousandth of the side, plus a pixel of rounding. `ratio`: the terms to store (a 0 term: the image's own);
    /// `None` stores the shape of `rect`. A crop of the whole image is the default.
    #[must_use]
    pub fn from_rect(rect: CropRect, width: i32, height: i32, ratio: Option<(i32, i32)>) -> Self {
        let (w, h) = (width.max(1), height.max(1));
        let (rect_w, rect_h) = (rect.width.clamp(1, w), rect.height.clamp(1, h));
        let (x, y) = (rect.x.clamp(0, w - rect_w), rect.y.clamp(0, h - rect_h));
        let (ratio_width, ratio_height) = ratio.unwrap_or_else(|| ratio_terms(rect_w, rect_h));
        let shape = Self {
            ratio_width,
            ratio_height,
            ..Self::default()
        }
        .clamped();
        // The longer side of the largest rectangle has the finer thousandths.
        let largest = shape.rect(w, h);
        let size = if largest.width >= largest.height {
            nearest(i64::from(rect_w) * i64::from(CROP_SIZE_FULL), i64::from(largest.width))
        } else {
            nearest(i64::from(rect_h) * i64::from(CROP_SIZE_FULL), i64::from(largest.height))
        };
        let sized = Self {
            size: to_i32(size).clamp(1, CROP_SIZE_FULL),
            ..shape
        };
        let kept = sized.rect(w, h);
        if kept.width == w && kept.height == h {
            return Self::default();
        }
        // The middle stays where it was when the thousandths change the size a little.
        let offset = |start: i32, length: i32, kept: i32, full: i32| {
            let space = i64::from(full - kept);
            if space <= 0 {
                return 0;
            }
            // Twice the start of the kept part: half pixels are kept.
            let twice = (2 * i64::from(start) + i64::from(length) - i64::from(kept)).clamp(0, 2 * space);
            to_i32(nearest(twice * i64::from(CROP_OFFSET_LIMIT), space)) - CROP_OFFSET_LIMIT
        };
        Self {
            offset_x: offset(x, rect_w, kept.width, w),
            offset_y: offset(y, rect_h, kept.height, h),
            ..sized
        }
    }
}

impl CropRecipe {
    /// The same part of the photo after `turns` quarter turns clockwise. A ratio with a 0 term stays the image's own.
    #[must_use]
    pub fn turned(self, turns: i32) -> Self {
        let mut crop = self.clamped();
        for _ in 0..turns.rem_euclid(4) {
            crop = Self {
                ratio_width: crop.ratio_height,
                ratio_height: crop.ratio_width,
                offset_x: -crop.offset_y,
                offset_y: crop.offset_x,
                ..crop
            };
        }
        crop
    }
}

impl CropRect {
    /// This rectangle of a `width` x `height` image (before the turns) after `turns` quarter turns clockwise.
    #[must_use]
    pub fn turned(self, width: i32, height: i32, turns: i32) -> Self {
        let mut rect = self;
        let (mut width, mut height) = (width, height);
        for _ in 0..turns.rem_euclid(4) {
            rect = Self {
                x: height.saturating_sub(rect.y).saturating_sub(rect.height),
                y: rect.x,
                width: rect.height,
                height: rect.width,
            };
            (width, height) = (height, width);
        }
        rect
    }
}

/// `value / by`, rounded; both are positive.
fn nearest(value: i64, by: i64) -> i64 {
    (value + by / 2) / by
}

/// The shape of a `width` x `height` rectangle in terms of at most [`CROP_RATIO_LIMIT`].
fn ratio_terms(width: i32, height: i32) -> (i32, i32) {
    let (mut a, mut b) = (width, height);
    while b != 0 {
        (a, b) = (b, a % b);
    }
    let divisor = a.max(1);
    let (across, down) = (i64::from(width / divisor), i64::from(height / divisor));
    let longest = across.max(down);
    let limit = i64::from(CROP_RATIO_LIMIT);
    if longest <= limit {
        return (to_i32(across), to_i32(down));
    }
    let term = |value: i64| to_i32(nearest(value * limit, longest).max(1));
    (term(across), term(down))
}

/// Every value passed here is between 0 and an `i32` dimension, so the fallback is never taken.
fn to_i32(value: i64) -> i32 {
    i32::try_from(value).unwrap_or(i32::MAX)
}

/// What the `develop` object of a stored recipe or preset holds: every value added after the four first sliders and the
/// crop. It is not `Copy`, so that a later value can share data. A value added here is stored, compared and kept by
/// [`EditStore`](super::store::EditStore) through this type.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct DevelopSet {
    pub tone: DevelopTone,
    pub geometry: Geometry,
    pub lens: LensRecipe,
    pub raw: RawRecipe,
    pub ai_noise: Option<Arc<AiNoise>>,
}

impl DevelopSet {
    /// Every value inside its range.
    #[must_use]
    pub fn clamped(&self) -> Self {
        Self {
            tone: self.tone.clamped(),
            geometry: self.geometry.clamped(),
            lens: self.lens.clamped(),
            raw: self.raw.clamped(),
            ai_noise: AiNoise::canonical(self.ai_noise.as_ref()),
        }
    }

    /// Changes nothing.
    pub fn is_neutral(&self) -> bool {
        self.clamped() == Self::default()
    }
}

/// One quick edit; the default changes nothing. Not `Copy`: a later value may share data, so copies are explicit.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct EditRecipe {
    /// Hundredths of an EV.
    pub exposure: i32,
    pub temperature: i32,
    pub tint: i32,
    pub contrast: i32,
    pub crop: Option<CropRecipe>,
    pub develop: DevelopTone,
    pub geometry: Geometry,
    pub lens: LensRecipe,
    /// Develop from the sensor data of a RAW.
    pub raw: RawRecipe,
    /// Shared, as the recipe is held by value in several enums. One of strength 0 shows nothing but is not neutral: it
    /// has to stay stored.
    pub ai_noise: Option<Arc<AiNoise>>,
    /// The masks; `None` when there are none. `edits.json` holds only the key of their file, so a recipe read from it
    /// has `None` until somebody loads that file.
    pub locals: Option<Arc<Locals>>,
}

impl EditRecipe {
    /// The values its `develop` object holds.
    #[must_use]
    pub fn develop_set(&self) -> DevelopSet {
        // Every field is named, so that a new one cannot be left out of the stored object without a decision.
        let Self {
            exposure: _,
            temperature: _,
            tint: _,
            contrast: _,
            crop: _,
            develop,
            geometry,
            lens,
            raw,
            ai_noise,
            locals: _,
        } = self;
        DevelopSet {
            tone: develop.clone(),
            geometry: *geometry,
            lens: *lens,
            raw: *raw,
            ai_noise: ai_noise.clone(),
        }
    }

    /// Every value inside its range.
    #[must_use]
    pub fn clamped(&self) -> Self {
        Self {
            exposure: self.exposure.clamp(-EXPOSURE_LIMIT, EXPOSURE_LIMIT),
            temperature: self.temperature.clamp(-SLIDER_LIMIT, SLIDER_LIMIT),
            tint: self.tint.clamp(-SLIDER_LIMIT, SLIDER_LIMIT),
            contrast: self.contrast.clamp(-SLIDER_LIMIT, SLIDER_LIMIT),
            crop: self.crop.and_then(CropRecipe::normalized),
            develop: self.develop.clamped(),
            geometry: self.geometry.clamped(),
            lens: self.lens.clamped(),
            raw: self.raw.clamped(),
            ai_noise: AiNoise::canonical(self.ai_noise.as_ref()),
            locals: self.locals.clone().filter(|locals| !locals.is_empty()),
        }
    }

    /// The recipe as `edits.json` holds its values: without the local adjustments.
    #[must_use]
    pub fn without_locals(&self) -> Self {
        Self {
            locals: None,
            ..self.clone()
        }
    }

    /// Whether showing the photo with this recipe is showing the photo.
    pub fn is_neutral(&self) -> bool {
        self.clamped() == Self::default()
    }
}
