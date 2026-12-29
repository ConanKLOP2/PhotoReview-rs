//! Rust-only, no C# counterpart (ADR-D-2026-12-24): the `develop` object that an entry of `edits.json` or a preset holds
//! beside the four first values.
//!
//! `grade_hue`, `grade_saturation` and `grade_luminance` are arrays of the four ranges of a [`Grading`].
//!
//! `curve_points`, `curve_red`, `curve_green` and `curve_blue` are flat arrays `[x0, y0, x1, y1, ...]` of a
//! [`PointCurve`].
//!
//! ```json
//! {"highlights": -40, "curve": [0, 0, 10], "turns": 1, "straighten": 120, "hsl_hue": [0, 20, 0, 0, 0, 0, 0, 0],
//!  "sharpen": 40, "vignette": -30}
//! ```
//!
//! An absent key is 0, and `process` absent is 1, so a neutral value writes nothing. A wrong type, or a `process` this
//! build does not render, makes the whole object [`Unreadable`]: guessing would show and export wrong pixels. Keys this
//! build does not know are left alone.
//!
//! `locals` is not one of these values: it names the file of the local adjustments
//! ([`LocalsKey`](super::local_store::LocalsKey)), is written only when there are some, and needs `process` 2. In a
//! stored version ([`versions`](super::versions)) it needs `process` 3.
//!
//! `calibration` is an object of named numbers (`red_hue`, `red_saturation`, `green_hue`, `green_saturation`,
//! `blue_hue`, `blue_saturation`, `shadow_tint`; an absent one is 0), written only when one is not 0, and needs
//! `process` 8. A name this build does not know makes the whole object [`Unreadable`].
//!
//! `camera_profile` is the key of the camera profile (DCP) of a sensor development in `edit-blobs`, written only when
//! there is one, and needs `process` 9. Anything else than a key makes the whole object [`Unreadable`].
//!
//! `ai_noise` is an object that names the denoised picture of a RAW and its strength, and needs `process` 7 (5 is not
//! used), in an entry and in a stored version alike. A field missing, unknown or out of range makes the whole object
//! [`Unreadable`].
//!
//! ```json
//! {"ai_noise": {"base": "<64 hex>", "model": "name", "version": "1", "strength": 60}, "process": 7}
//! ```

use std::sync::Arc;

use serde_json::{Map, Value};

use super::blob_store::BlobKey;
use super::local_store::LocalsKey;
use super::recipe::{
    AI_NOISE_STRENGTH_MAX, AiNoise, COLOR_BANDS, CURVE_POINTS_MAX, CURVE_UNIT, Calibration, ColorMix, Curves, Detail,
    DevelopSet, DevelopTone, GRADING_RANGES, Geometry, Grading, Grain, LensRecipe, Perspective, PointCurve, Presence,
    RawRecipe, Vignette,
};

/// The newest `process` this build reads. `ai_noise` (7) is read and kept but not rendered yet: no release may be made
/// before view and export render it, or a stored strength would be shown and exported as noise without a warning. The
/// same holds for `calibration` (8): no release may be made before view and export render it (K2).
const NEWEST_PROCESS: u64 = 10;
/// The `process` of a stored version with local adjustments. The builds before versions held them read 2 and would apply
/// such a version with the adjustments the photo has.
const VERSION_LOCALS_PROCESS: u64 = 3;
/// The newest `process` of a stored version.
pub(super) const NEWEST_VERSION_PROCESS: u64 = NEWEST_PROCESS;
/// A build without local adjustments would show and export the photo without them.
const LOCALS_PROCESS: u64 = 2;
/// A build without sensor development would show and export the camera preview instead.
const RAW_PROCESS: u64 = 3;
/// A build that keeps `lens_profile` as an unknown key would show and export the photo without the correction.
const PROFILE_PROCESS: u64 = 4;
/// A build without perspective would show and export a crop on the wrong frame.
const PERSPECTIVE_PROCESS: u64 = 6;
/// A build without AI noise reduction would show and export the noisy photo.
const AI_NOISE_PROCESS: u64 = 7;
/// A build without camera calibration would show and export the photo without it.
const CALIBRATION_PROCESS: u64 = 8;
/// A build without camera profiles would show and export other colours.
const CAMERA_PROFILE_PROCESS: u64 = 9;
/// A build without [`RawRecipe::rendering`] would show and export the photo darker.
const RAW_RENDERING_PROCESS: u64 = 10;

const HIGHLIGHTS: &str = "highlights";
const SHADOWS: &str = "shadows";
const WHITES: &str = "whites";
const BLACKS: &str = "blacks";
const VIBRANCE: &str = "vibrance";
const SATURATION: &str = "saturation";
const CURVE: &str = "curve";
const CURVE_POINTS: &str = "curve_points";
const CURVE_RED: &str = "curve_red";
const CURVE_GREEN: &str = "curve_green";
const CURVE_BLUE: &str = "curve_blue";
/// The keys of the curves of free points.
pub(super) const CURVE_KEYS: [&str; 4] = [CURVE_POINTS, CURVE_RED, CURVE_GREEN, CURVE_BLUE];
const TURNS: &str = "turns";
const STRAIGHTEN: &str = "straighten";
const PERSP_VERTICAL: &str = "persp_vertical";
const PERSP_HORIZONTAL: &str = "persp_horizontal";
const PERSP_FOCAL: &str = "persp_focal";
const PERSP_ASPECT: &str = "persp_aspect";
const PERSP_SCALE: &str = "persp_scale";
const PERSP_X: &str = "persp_x";
const PERSP_Y: &str = "persp_y";
/// The keys of the perspective correction.
pub(super) const PERSPECTIVE_KEYS: [&str; 7] = [
    PERSP_VERTICAL,
    PERSP_HORIZONTAL,
    PERSP_FOCAL,
    PERSP_ASPECT,
    PERSP_SCALE,
    PERSP_X,
    PERSP_Y,
];
const HSL_HUE: &str = "hsl_hue";
const HSL_SATURATION: &str = "hsl_saturation";
const HSL_LUMINANCE: &str = "hsl_luminance";
const GRADE_HUE: &str = "grade_hue";
const GRADE_SATURATION: &str = "grade_saturation";
const GRADE_LUMINANCE: &str = "grade_luminance";
const GRADE_BLENDING: &str = "grade_blending";
const GRADE_BALANCE: &str = "grade_balance";
/// The keys of colour grading.
pub(super) const GRADE_KEYS: [&str; 5] = [
    GRADE_HUE,
    GRADE_SATURATION,
    GRADE_LUMINANCE,
    GRADE_BLENDING,
    GRADE_BALANCE,
];
const GRAIN: &str = "grain";
const GRAIN_SIZE: &str = "grain_size";
const GRAIN_ROUGHNESS: &str = "grain_roughness";
const GRAIN_SEED: &str = "grain_seed";
/// The keys of film grain.
pub(super) const GRAIN_KEYS: [&str; 4] = [GRAIN, GRAIN_SIZE, GRAIN_ROUGHNESS, GRAIN_SEED];
const SHARPEN: &str = "sharpen";
const SHARPEN_RADIUS: &str = "sharpen_radius";
const SHARPEN_THRESHOLD: &str = "sharpen_threshold";
const NOISE_LUMINANCE: &str = "noise_luminance";
const NOISE_COLOR: &str = "noise_color";
const VIGNETTE: &str = "vignette";
const VIGNETTE_MIDPOINT: &str = "vignette_midpoint";
const VIGNETTE_FEATHER: &str = "vignette_feather";
const CLARITY: &str = "clarity";
const DEHAZE: &str = "dehaze";
const TEXTURE: &str = "texture";
const LENS_DISTORTION: &str = "lens_distortion";
const LENS_CA_RED: &str = "lens_ca_red";
const LENS_CA_BLUE: &str = "lens_ca_blue";
const LENS_FALLOFF: &str = "lens_falloff";
const LENS_FALLOFF_MID: &str = "lens_falloff_mid";
const LENS_DEFRINGE: &str = "lens_defringe";
const LENS_DATABASE: &str = "lens_database";
const RAW_SOURCE: &str = "raw_source";
const RAW_EXPOSURE: &str = "raw_exposure";
const RAW_TEMPERATURE: &str = "raw_temperature";
const RAW_TINT: &str = "raw_tint";
const RAW_RECOVERY: &str = "raw_recovery";
const RAW_RENDERING: &str = "raw_rendering";
/// Written whenever the camera match was measured, also as 0.
const RAW_BASE: &str = "raw_base";
const LENS_PROFILE: &str = "lens_profile";
const CAMERA_PROFILE: &str = "camera_profile";
const PROCESS: &str = "process";
const LOCALS: &str = "locals";
const AI_NOISE: &str = "ai_noise";
const AI_BASE: &str = "base";
const AI_MODEL: &str = "model";
const AI_VERSION: &str = "version";
const AI_STRENGTH: &str = "strength";
/// The fields of `ai_noise`.
const AI_NOISE_KEYS: [&str; 4] = [AI_BASE, AI_MODEL, AI_VERSION, AI_STRENGTH];
/// The key of camera calibration.
pub(super) const CALIBRATION: &str = "calibration";
const CALIBRATION_KEYS: [&str; 7] = [
    "red_hue",
    "red_saturation",
    "green_hue",
    "green_saturation",
    "blue_hue",
    "blue_saturation",
    "shadow_tint",
];
const KNOWN: [&str; 63] = [
    HIGHLIGHTS,
    SHADOWS,
    WHITES,
    BLACKS,
    VIBRANCE,
    SATURATION,
    CURVE,
    CURVE_POINTS,
    CURVE_RED,
    CURVE_GREEN,
    CURVE_BLUE,
    TURNS,
    STRAIGHTEN,
    HSL_HUE,
    HSL_SATURATION,
    HSL_LUMINANCE,
    GRADE_HUE,
    GRADE_SATURATION,
    GRADE_LUMINANCE,
    GRADE_BLENDING,
    GRADE_BALANCE,
    GRAIN,
    GRAIN_SIZE,
    GRAIN_ROUGHNESS,
    GRAIN_SEED,
    SHARPEN,
    SHARPEN_RADIUS,
    SHARPEN_THRESHOLD,
    NOISE_LUMINANCE,
    NOISE_COLOR,
    VIGNETTE,
    VIGNETTE_MIDPOINT,
    VIGNETTE_FEATHER,
    CLARITY,
    DEHAZE,
    TEXTURE,
    LENS_DISTORTION,
    LENS_CA_RED,
    LENS_CA_BLUE,
    LENS_FALLOFF,
    LENS_FALLOFF_MID,
    LENS_DEFRINGE,
    LENS_DATABASE,
    RAW_SOURCE,
    RAW_EXPOSURE,
    RAW_TEMPERATURE,
    RAW_TINT,
    RAW_RECOVERY,
    RAW_RENDERING,
    RAW_BASE,
    LENS_PROFILE,
    PROCESS,
    LOCALS,
    PERSP_VERTICAL,
    PERSP_HORIZONTAL,
    PERSP_FOCAL,
    PERSP_ASPECT,
    PERSP_SCALE,
    PERSP_X,
    PERSP_Y,
    AI_NOISE,
    CALIBRATION,
    CAMERA_PROFILE,
];

/// The object cannot be used by this build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unreadable;

/// The values of `develop`, inside their ranges.
pub(super) fn read(develop: &Value) -> Result<DevelopSet, Unreadable> {
    read_up_to(develop, NEWEST_PROCESS)
}

/// [`read`] that takes a `process` up to `newest`.
pub(super) fn read_up_to(develop: &Value, newest: u64) -> Result<DevelopSet, Unreadable> {
    let fields = develop.as_object().ok_or(Unreadable)?;
    let newer = fields
        .get(PROCESS)
        .is_some_and(|process| process.as_u64().is_none_or(|process| process > newest));
    if newer {
        return Err(Unreadable);
    }
    let value = |key: &str| fields.get(key).map_or(Ok(0), integer);
    let tone = DevelopTone {
        highlights: value(HIGHLIGHTS)?,
        shadows: value(SHADOWS)?,
        whites: value(WHITES)?,
        blacks: value(BLACKS)?,
        vibrance: value(VIBRANCE)?,
        saturation: value(SATURATION)?,
        curve: numbers(fields, CURVE)?,
        curves: read_curves(fields)?,
        mix: ColorMix {
            hue: numbers::<COLOR_BANDS>(fields, HSL_HUE)?.map(ColorMix::level),
            saturation: numbers::<COLOR_BANDS>(fields, HSL_SATURATION)?.map(ColorMix::level),
            luminance: numbers::<COLOR_BANDS>(fields, HSL_LUMINANCE)?.map(ColorMix::level),
        },
        grading: Grading {
            // Inside one turn first, so the narrowing cannot fail.
            hue: numbers::<GRADING_RANGES>(fields, GRADE_HUE)?
                .map(|hue| i16::try_from(hue.rem_euclid(360)).unwrap_or(0)),
            saturation: numbers::<GRADING_RANGES>(fields, GRADE_SATURATION)?.map(ColorMix::level),
            luminance: numbers::<GRADING_RANGES>(fields, GRADE_LUMINANCE)?.map(ColorMix::level),
            blending: ColorMix::level(value(GRADE_BLENDING)?),
            balance: ColorMix::level(value(GRADE_BALANCE)?),
        },
        detail: Detail {
            sharpen: value(SHARPEN)?,
            radius: value(SHARPEN_RADIUS)?,
            threshold: value(SHARPEN_THRESHOLD)?,
            noise_luminance: value(NOISE_LUMINANCE)?,
            noise_color: value(NOISE_COLOR)?,
        },
        vignette: Vignette {
            amount: value(VIGNETTE)?,
            midpoint: value(VIGNETTE_MIDPOINT)?,
            feather: value(VIGNETTE_FEATHER)?,
        },
        presence: Presence {
            clarity: value(CLARITY)?,
            dehaze: value(DEHAZE)?,
            texture: value(TEXTURE)?,
        },
        grain: Grain {
            amount: ColorMix::level(value(GRAIN)?),
            size: ColorMix::level(value(GRAIN_SIZE)?),
            roughness: ColorMix::level(value(GRAIN_ROUGHNESS)?),
            seed: value(GRAIN_SEED)?,
        },
        calibration: read_calibration(fields)?,
    };
    // `level` saturates to the widest range; `clamped` narrows the others.
    let level = |key: &str| value(key).map(ColorMix::level);
    let short =
        |key: &str| value(key).map(|value| i16::try_from(value).unwrap_or(if value < 0 { i16::MIN } else { i16::MAX }));
    let geometry = Geometry {
        turns: value(TURNS)?,
        straighten: value(STRAIGHTEN)?,
        perspective: Perspective {
            vertical: short(PERSP_VERTICAL)?,
            horizontal: short(PERSP_HORIZONTAL)?,
            focal: short(PERSP_FOCAL)?,
            aspect: level(PERSP_ASPECT)?,
            scale: level(PERSP_SCALE)?,
            offset_x: level(PERSP_X)?,
            offset_y: level(PERSP_Y)?,
        },
    };
    let lens = LensRecipe {
        distortion: level(LENS_DISTORTION)?,
        ca_red: level(LENS_CA_RED)?,
        ca_blue: level(LENS_CA_BLUE)?,
        falloff: level(LENS_FALLOFF)?,
        falloff_mid: level(LENS_FALLOFF_MID)?,
        defringe: level(LENS_DEFRINGE)?,
        database: level(LENS_DATABASE)?,
    };
    let raw = RawRecipe {
        source: value(RAW_SOURCE)?,
        exposure: value(RAW_EXPOSURE)?,
        temperature: value(RAW_TEMPERATURE)?,
        tint: value(RAW_TINT)?,
        recovery: value(RAW_RECOVERY)?,
        profile: value(LENS_PROFILE)?,
        camera_profile: read_camera_profile(fields)?,
        rendering: value(RAW_RENDERING)?,
        base_exposure: fields.get(RAW_BASE).map(integer).transpose()?,
    };
    Ok(DevelopSet {
        tone,
        geometry,
        lens,
        raw,
        ai_noise: read_ai_noise(fields)?,
    }
    .clamped())
}

fn read_camera_profile(fields: &Map<String, Value>) -> Result<Option<BlobKey>, Unreadable> {
    let Some(value) = fields.get(CAMERA_PROFILE) else {
        return Ok(None);
    };
    value.as_str().and_then(BlobKey::parse).map(Some).ok_or(Unreadable)
}

/// The AI noise reduction of `fields`, with exactly its four fields. Nothing is clamped: a strength or a name outside
/// the range was not written by a build of this `process`.
fn read_ai_noise(fields: &Map<String, Value>) -> Result<Option<Arc<AiNoise>>, Unreadable> {
    let Some(value) = fields.get(AI_NOISE) else {
        return Ok(None);
    };
    let object = value.as_object().ok_or(Unreadable)?;
    if object.keys().any(|key| !AI_NOISE_KEYS.contains(&key.as_str())) {
        return Err(Unreadable);
    }
    let name = |key: &str| {
        object
            .get(key)
            .and_then(Value::as_str)
            .filter(|name| AiNoise::is_name(name))
            .map(str::to_owned)
            .ok_or(Unreadable)
    };
    Ok(Some(Arc::new(AiNoise {
        base: object
            .get(AI_BASE)
            .and_then(Value::as_str)
            .and_then(BlobKey::parse)
            .ok_or(Unreadable)?,
        model: name(AI_MODEL)?,
        version: name(AI_VERSION)?,
        strength: object
            .get(AI_STRENGTH)
            .and_then(Value::as_u64)
            .and_then(|strength| u8::try_from(strength).ok())
            .filter(|&strength| strength <= AI_NOISE_STRENGTH_MAX)
            .ok_or(Unreadable)?,
    })))
}

fn write_ai_noise(fields: &mut Map<String, Value>, noise: Option<&AiNoise>) {
    let Some(noise) = noise else {
        fields.remove(AI_NOISE);
        return;
    };
    let mut object = Map::new();
    object.insert(AI_BASE.into(), noise.base.to_hex().into());
    object.insert(AI_MODEL.into(), noise.model.as_str().into());
    object.insert(AI_VERSION.into(), noise.version.as_str().into());
    object.insert(AI_STRENGTH.into(), noise.strength.into());
    fields.insert(AI_NOISE.into(), Value::Object(object));
}

/// The camera calibration of `fields`. A value outside the range is clamped, as the sliders are.
fn read_calibration(fields: &Map<String, Value>) -> Result<Calibration, Unreadable> {
    let Some(value) = fields.get(CALIBRATION) else {
        return Ok(Calibration::default());
    };
    let object = value.as_object().ok_or(Unreadable)?;
    if object.keys().any(|key| !CALIBRATION_KEYS.contains(&key.as_str())) {
        return Err(Unreadable);
    }
    let mut values = [0; CALIBRATION_KEYS.len()];
    for (slot, key) in values.iter_mut().zip(CALIBRATION_KEYS) {
        *slot = ColorMix::level(object.get(key).map_or(Ok(0), integer)?);
    }
    let [
        red_hue,
        red_saturation,
        green_hue,
        green_saturation,
        blue_hue,
        blue_saturation,
        shadow_tint,
    ] = values;
    Ok(Calibration {
        red_hue,
        red_saturation,
        green_hue,
        green_saturation,
        blue_hue,
        blue_saturation,
        shadow_tint,
    })
}

fn write_calibration(fields: &mut Map<String, Value>, calibration: Calibration) {
    let Calibration {
        red_hue,
        red_saturation,
        green_hue,
        green_saturation,
        blue_hue,
        blue_saturation,
        shadow_tint,
    } = calibration;
    let values = [
        red_hue,
        red_saturation,
        green_hue,
        green_saturation,
        blue_hue,
        blue_saturation,
        shadow_tint,
    ];
    let object: Map<String, Value> = CALIBRATION_KEYS
        .into_iter()
        .zip(values)
        .filter(|&(_, value)| value != 0)
        .map(|(key, value)| (key.to_owned(), value.into()))
        .collect();
    if object.is_empty() {
        fields.remove(CALIBRATION);
    } else {
        fields.insert(CALIBRATION.into(), Value::Object(object));
    }
}

/// The key of the local adjustments of `develop`; anything else than a key is unreadable.
pub(super) fn read_locals_key(develop: &Value) -> Result<Option<LocalsKey>, Unreadable> {
    let Some(key) = develop.get(LOCALS) else {
        return Ok(None);
    };
    key.as_str().and_then(LocalsKey::parse).map(Some).ok_or(Unreadable)
}

/// Sets or removes the key of the local adjustments. Call it before [`write()`], which chooses `process` by it.
pub(super) fn write_locals(fields: &mut Map<String, Value>, key: Option<LocalsKey>) {
    match key {
        Some(key) => {
            fields.insert(LOCALS.into(), key.to_hex().into());
        }
        None => {
            fields.remove(LOCALS);
        }
    }
}

/// Marks the `develop` object of a stored version that has local adjustments. Call it after [`write()`].
pub(super) fn mark_version_locals(fields: &mut Map<String, Value>) {
    if fields.contains_key(LOCALS) {
        let written = fields.get(PROCESS).and_then(Value::as_u64).unwrap_or(1);
        fields.insert(PROCESS.into(), written.max(VERSION_LOCALS_PROCESS).into());
    }
}

fn locals_process(fields: &Map<String, Value>) -> u64 {
    if fields.contains_key(LOCALS) { LOCALS_PROCESS } else { 1 }
}

/// Writes the values into a readable `develop` object. A value of 0 is removed, so an object with no unknown keys is `{}`
/// for neutral values.
pub(super) fn write(fields: &mut Map<String, Value>, set: &DevelopSet) {
    let DevelopSet {
        tone,
        geometry,
        lens,
        raw,
        ai_noise,
    } = set.clamped();
    for (key, value) in [
        (HIGHLIGHTS, tone.highlights),
        (SHADOWS, tone.shadows),
        (WHITES, tone.whites),
        (BLACKS, tone.blacks),
        (VIBRANCE, tone.vibrance),
        (SATURATION, tone.saturation),
        (TURNS, geometry.turns),
        (STRAIGHTEN, geometry.straighten),
        (PERSP_VERTICAL, i32::from(geometry.perspective.vertical)),
        (PERSP_HORIZONTAL, i32::from(geometry.perspective.horizontal)),
        (PERSP_FOCAL, i32::from(geometry.perspective.focal)),
        (PERSP_ASPECT, i32::from(geometry.perspective.aspect)),
        (PERSP_SCALE, i32::from(geometry.perspective.scale)),
        (PERSP_X, i32::from(geometry.perspective.offset_x)),
        (PERSP_Y, i32::from(geometry.perspective.offset_y)),
        (GRADE_BLENDING, i32::from(tone.grading.blending)),
        (GRADE_BALANCE, i32::from(tone.grading.balance)),
        (SHARPEN, tone.detail.sharpen),
        (SHARPEN_RADIUS, tone.detail.radius),
        (SHARPEN_THRESHOLD, tone.detail.threshold),
        (NOISE_LUMINANCE, tone.detail.noise_luminance),
        (NOISE_COLOR, tone.detail.noise_color),
        (VIGNETTE, tone.vignette.amount),
        (VIGNETTE_MIDPOINT, tone.vignette.midpoint),
        (VIGNETTE_FEATHER, tone.vignette.feather),
        (CLARITY, tone.presence.clarity),
        (DEHAZE, tone.presence.dehaze),
        (TEXTURE, tone.presence.texture),
        (GRAIN, i32::from(tone.grain.amount)),
        (GRAIN_SIZE, i32::from(tone.grain.size)),
        (GRAIN_ROUGHNESS, i32::from(tone.grain.roughness)),
        (GRAIN_SEED, tone.grain.seed),
        (LENS_DISTORTION, i32::from(lens.distortion)),
        (LENS_CA_RED, i32::from(lens.ca_red)),
        (LENS_CA_BLUE, i32::from(lens.ca_blue)),
        (LENS_FALLOFF, i32::from(lens.falloff)),
        (LENS_FALLOFF_MID, i32::from(lens.falloff_mid)),
        (LENS_DEFRINGE, i32::from(lens.defringe)),
        (LENS_DATABASE, i32::from(lens.database)),
        (RAW_SOURCE, raw.source),
        (RAW_EXPOSURE, raw.exposure),
        (RAW_TEMPERATURE, raw.temperature),
        (RAW_TINT, raw.tint),
        (RAW_RECOVERY, raw.recovery),
        (RAW_RENDERING, raw.rendering),
        (LENS_PROFILE, raw.profile),
    ] {
        if value == 0 {
            fields.remove(key);
        } else {
            fields.insert(key.into(), value.into());
        }
    }
    if tone.curve == [0; 3] {
        fields.remove(CURVE);
    } else {
        fields.insert(CURVE.into(), tone.curve.to_vec().into());
    }
    let empty = Curves::default();
    let curves = tone.curves.as_deref().unwrap_or(&empty);
    let each = [&curves.all, &curves.red, &curves.green, &curves.blue];
    for (key, curve) in CURVE_KEYS.into_iter().zip(each) {
        if curve.is_empty() {
            fields.remove(key);
        } else {
            let flat: Vec<u16> = curve.0.iter().flat_map(|&(input, output)| [input, output]).collect();
            fields.insert(key.into(), flat.into());
        }
    }
    for (key, bands) in [
        (HSL_HUE, tone.mix.hue),
        (HSL_SATURATION, tone.mix.saturation),
        (HSL_LUMINANCE, tone.mix.luminance),
    ] {
        if bands == [0; COLOR_BANDS] {
            fields.remove(key);
        } else {
            fields.insert(key.into(), bands.to_vec().into());
        }
    }
    for (key, ranges) in [
        (GRADE_HUE, tone.grading.hue.map(i32::from)),
        (GRADE_SATURATION, tone.grading.saturation.map(i32::from)),
        (GRADE_LUMINANCE, tone.grading.luminance.map(i32::from)),
    ] {
        if ranges == [0; GRADING_RANGES] {
            fields.remove(key);
        } else {
            fields.insert(key.into(), ranges.to_vec().into());
        }
    }
    write_ai_noise(fields, ai_noise.as_deref());
    write_calibration(fields, tone.calibration);
    match raw.base_exposure {
        Some(base) => {
            fields.insert(RAW_BASE.into(), base.into());
        }
        None => {
            fields.remove(RAW_BASE);
        }
    }
    match raw.camera_profile {
        Some(key) => {
            fields.insert(CAMERA_PROFILE.into(), key.to_hex().into());
        }
        None => {
            fields.remove(CAMERA_PROFILE);
        }
    }
    // Absent means the first process.
    match needed_process(set).max(locals_process(fields)) {
        1 => {
            fields.remove(PROCESS);
        }
        process => {
            fields.insert(PROCESS.into(), process.into());
        }
    }
}

/// The smallest `process` whose builds show `set` as the user saw it; a build reads nothing above its own. A value whose
/// loss gives a less finished version of the same picture stays at 1. One whose loss would bring back something removed,
/// drop a local edit or need another decode needs a higher number: developing from sensor data does, and so do the
/// local adjustments ([`locals_process`]), perspective, without which a crop lies on another frame, AI noise
/// reduction, camera calibration and camera profiles, without which the colours would be others.
fn needed_process(set: &DevelopSet) -> u64 {
    let raw = set.raw.clamped();
    let tilted = !set.geometry.perspective.is_neutral();
    // Every need is listed here; the highest wins, so the order says nothing.
    [
        (raw.is_on(), RAW_PROCESS),
        (raw.profile > 0, PROFILE_PROCESS),
        (tilted, PERSPECTIVE_PROCESS),
        // At strength 0 too: the picture stays named, and only a build that knows the key vouches for it.
        (AiNoise::canonical(set.ai_noise.as_ref()).is_some(), AI_NOISE_PROCESS),
        (!set.tone.calibration.is_neutral(), CALIBRATION_PROCESS),
        (raw.camera_profile.is_some(), CAMERA_PROFILE_PROCESS),
        (raw.rendering > 0, RAW_RENDERING_PROCESS),
    ]
    .into_iter()
    .filter_map(|(needed, process)| needed.then_some(process))
    .max()
    .unwrap_or(1)
}

/// Whether the object holds something this build must not lose.
pub(super) fn has_unknown_keys(fields: &Map<String, Value>) -> bool {
    fields.keys().any(|key| !KNOWN.contains(&key.as_str()))
}

/// An array of exactly `N` integers; absent is all zeros.
fn numbers<const N: usize>(fields: &Map<String, Value>, key: &str) -> Result<[i32; N], Unreadable> {
    let mut numbers = [0; N];
    match fields.get(key) {
        None => {}
        Some(Value::Array(items)) if items.len() == N => {
            for (slot, item) in numbers.iter_mut().zip(items) {
                *slot = integer(item)?;
            }
        }
        Some(_) => return Err(Unreadable),
    }
    Ok(numbers)
}

/// The curves of free points; `None` when no key is there. `clamped` normalizes them.
fn read_curves(fields: &Map<String, Value>) -> Result<Option<Arc<Curves>>, Unreadable> {
    if !CURVE_KEYS.iter().any(|&key| fields.contains_key(key)) {
        return Ok(None);
    }
    Ok(Some(Arc::new(Curves {
        all: points(fields, CURVE_POINTS)?,
        red: points(fields, CURVE_RED)?,
        green: points(fields, CURVE_GREEN)?,
        blue: points(fields, CURVE_BLUE)?,
    })))
}

/// A flat array of two to [`CURVE_POINTS_MAX`] points; absent is no point.
fn points(fields: &Map<String, Value>, key: &str) -> Result<PointCurve, Unreadable> {
    let items = match fields.get(key) {
        None => return Ok(PointCurve::default()),
        Some(Value::Array(items)) => items,
        Some(_) => return Err(Unreadable),
    };
    if items.len() % 2 != 0 || !(4..=2 * CURVE_POINTS_MAX).contains(&items.len()) {
        return Err(Unreadable);
    }
    let level = |item: &Value| {
        // Inside the range first, so the narrowing cannot fail.
        integer(item).map(|value| u16::try_from(value.clamp(0, i32::from(CURVE_UNIT))).unwrap_or(0))
    };
    items
        .chunks_exact(2)
        .map(|pair| Ok((level(&pair[0])?, level(&pair[1])?)))
        .collect::<Result<_, _>>()
        .map(PointCurve)
}

/// An integer; one outside `i32` saturates, anything else is unreadable.
fn integer(value: &Value) -> Result<i32, Unreadable> {
    let Value::Number(number) = value else {
        return Err(Unreadable);
    };
    let number = number
        .as_i64()
        .or_else(|| number.as_u64().map(|_| i64::MAX))
        .ok_or(Unreadable)?;
    Ok(i32::try_from(number).unwrap_or(if number < 0 { i32::MIN } else { i32::MAX }))
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn all_values() -> DevelopSet {
        let tone = DevelopTone {
            highlights: -40,
            shadows: 30,
            whites: 20,
            blacks: -10,
            vibrance: 50,
            saturation: -60,
            curve: [1, -2, 3],
            curves: None,
            mix: ColorMix {
                hue: [1, 2, 3, 4, 5, 6, 7, 8],
                saturation: [-9, -10, -11, -12, -13, -14, -15, -16],
                luminance: [17, 18, 19, 20, 21, 22, 23, 24],
            },
            grading: Grading {
                hue: [40, 41, 42, 359],
                saturation: [43, 44, 45, 46],
                luminance: [-47, 48, -49, 50],
                blending: -45,
                balance: 52,
            },
            detail: Detail {
                sharpen: 25,
                radius: -3,
                threshold: 26,
                noise_luminance: 27,
                noise_color: 28,
            },
            vignette: Vignette {
                amount: -29,
                midpoint: 31,
                feather: -32,
            },
            presence: Presence {
                clarity: -33,
                dehaze: 34,
                texture: -35,
            },
            grain: Grain {
                amount: 53,
                size: -5,
                roughness: 6,
                seed: 123_456,
            },
            calibration: Calibration::default(),
        };
        let geometry = Geometry {
            turns: 3,
            straighten: -120,
            perspective: Perspective {
                vertical: -1200,
                horizontal: 340,
                focal: 200,
                aspect: -40,
                scale: 15,
                offset_x: 7,
                offset_y: -8,
            },
        };
        let lens = LensRecipe {
            distortion: -34,
            ca_red: 35,
            ca_blue: -36,
            falloff: 37,
            falloff_mid: -38,
            defringe: 39,
            database: 1,
        };
        let raw = RawRecipe {
            source: 1,
            exposure: -150,
            temperature: 12,
            tint: -13,
            recovery: 60,
            profile: 1,
            camera_profile: None,
            rendering: 1,
            base_exposure: Some(120),
        };
        DevelopSet {
            tone,
            geometry,
            lens,
            raw,
            ai_noise: None,
        }
    }

    fn noise(strength: u8) -> DevelopSet {
        DevelopSet {
            ai_noise: Some(Arc::new(AiNoise {
                base: BlobKey::parse(&"ab".repeat(32)).expect("key"),
                model: "rawnind".to_owned(),
                version: "1".to_owned(),
                strength,
            })),
            ..DevelopSet::default()
        }
    }

    #[test]
    fn a_camera_profile_needs_process_nine_and_is_read_back() {
        let set = DevelopSet {
            raw: RawRecipe {
                source: 1,
                camera_profile: BlobKey::parse(&"cd".repeat(32)),
                ..RawRecipe::default()
            },
            ..DevelopSet::default()
        };

        let mut fields = written(&set);
        let object = Value::Object(fields.clone());

        assert_eq!(
            object,
            json!({"raw_source": 1, "camera_profile": "cd".repeat(32), "process": 9})
        );
        assert_eq!(read(&object), Ok(set));
        assert_eq!(read_up_to(&object, 8), Err(Unreadable));
        assert!(!has_unknown_keys(&fields));
        assert_eq!(read(&json!({"camera_profile": 3, "process": 9})), Err(Unreadable));

        write(&mut fields, &DevelopSet::default());
        assert!(fields.is_empty(), "{fields:?}");
    }

    #[test]
    fn calibration_needs_process_eight_only_when_set() {
        let mut set = DevelopSet::default();
        set.tone.calibration.blue_hue = -3;

        let object = Value::Object(written(&set));

        assert_eq!(object, json!({"calibration": {"blue_hue": -3}, "process": 8}));
        assert_eq!(read(&object), Ok(set));
        assert_eq!(read_up_to(&object, 7), Err(Unreadable));
        assert!(!has_unknown_keys(object.as_object().expect("object")));
    }

    fn noise_object(strength: u8) -> Value {
        json!({"ai_noise": {"base": "ab".repeat(32), "model": "rawnind", "version": "1", "strength": strength},
            "process": 7})
    }

    #[test]
    fn ai_noise_needs_process_seven_at_every_strength_and_is_read_back() {
        for strength in [0, 60, 100] {
            let set = noise(strength);
            let mut fields = written(&set);
            let object = Value::Object(fields.clone());

            assert_eq!(object, noise_object(strength));
            assert_eq!(read(&object), Ok(set.clone()));
            assert_eq!(read_up_to(&object, 6), Err(Unreadable));
            assert!(!has_unknown_keys(&fields));
            assert!(!set.is_neutral());

            // A stored version with masks keeps the higher number.
            write_locals(&mut fields, Some(LocalsKey::of(b"masks")));
            write(&mut fields, &set);
            mark_version_locals(&mut fields);
            assert_eq!(fields[PROCESS], json!(7));

            write_locals(&mut fields, None);
            write(&mut fields, &DevelopSet::default());
            assert!(fields.is_empty(), "{fields:?}");
        }
    }

    #[test]
    fn a_strength_above_the_range_is_clamped_and_a_name_that_cannot_be_stored_is_not_written() {
        assert_eq!(Value::Object(written(&noise(200))), noise_object(100));

        for name in [String::new(), "m".repeat(65)] {
            let mut set = noise(60);
            set.ai_noise = set.ai_noise.map(|held| {
                Arc::new(AiNoise {
                    model: name.clone(),
                    ..AiNoise::clone(&held)
                })
            });
            assert!(written(&set).is_empty(), "{name}");
        }
    }

    #[test]
    fn ai_noise_of_another_shape_is_unreadable() {
        let good = noise_object(60)["ai_noise"].clone();
        let mut wrong = vec![json!(null), json!(7), json!("ab".repeat(32)), json!([]), json!({})];
        for key in AI_NOISE_KEYS {
            let mut object = good.clone();
            object.as_object_mut().expect("object").remove(key);
            wrong.push(object);
        }
        for (key, value) in [
            (AI_BASE, json!("abc")),
            (AI_BASE, json!("AB".repeat(32))),
            (AI_BASE, json!(7)),
            (AI_MODEL, json!("")),
            (AI_MODEL, json!("m".repeat(65))),
            (AI_VERSION, json!(1)),
            (AI_STRENGTH, json!(101)),
            (AI_STRENGTH, json!(256)),
            (AI_STRENGTH, json!(-1)),
            (AI_STRENGTH, json!(1.5)),
            (AI_STRENGTH, json!("60")),
            ("later", json!(1)),
        ] {
            let mut object = good.clone();
            object[key] = value;
            wrong.push(object);
        }
        for value in wrong {
            let object = json!({"ai_noise": value, "process": 7});
            assert_eq!(read(&object), Err(Unreadable), "{object}");
        }
    }

    fn written(set: &DevelopSet) -> Map<String, Value> {
        let mut fields = Map::new();
        write(&mut fields, set);
        fields
    }

    #[test]
    fn written_values_are_read_back() {
        let set = all_values();
        let object = Value::Object(written(&set));

        assert_eq!(read(&object), Ok(set));
        // As text: `json!` stops at so many entries.
        let expected: Value = serde_json::from_str(
            r#"{"highlights": -40, "shadows": 30, "whites": 20, "blacks": -10, "vibrance": 50,
                "saturation": -60, "curve": [1, -2, 3], "turns": 3, "straighten": -120,
                "hsl_hue": [1, 2, 3, 4, 5, 6, 7, 8],
                "hsl_saturation": [-9, -10, -11, -12, -13, -14, -15, -16],
                "hsl_luminance": [17, 18, 19, 20, 21, 22, 23, 24],
                "grade_hue": [40, 41, 42, 359], "grade_saturation": [43, 44, 45, 46],
                "grade_luminance": [-47, 48, -49, 50], "grade_blending": -45, "grade_balance": 52,
                "sharpen": 25, "sharpen_radius": -3, "sharpen_threshold": 26, "noise_luminance": 27,
                "noise_color": 28, "vignette": -29, "vignette_midpoint": 31, "vignette_feather": -32, "clarity": -33,
                "dehaze": 34, "texture": -35, "grain": 53, "grain_size": -5, "grain_roughness": 6,
                "grain_seed": 123456, "lens_distortion": -34, "lens_ca_red": 35, "lens_ca_blue": -36,
                "lens_falloff": 37, "lens_falloff_mid": -38, "lens_defringe": 39, "lens_database": 1,
                "raw_source": 1, "raw_rendering": 1, "raw_base": 120,
                "raw_exposure": -150, "raw_temperature": 12, "raw_tint": -13, "raw_recovery": 60, "lens_profile": 1,
                "persp_vertical": -1200, "persp_horizontal": 340, "persp_focal": 200, "persp_aspect": -40,
                "persp_scale": 15, "persp_x": 7, "persp_y": -8,
                "process": 10}"#,
        )
        .expect("json");
        assert_eq!(object, expected);
    }

    #[test]
    fn neutral_values_write_an_empty_object_that_reads_as_neutral() {
        let mut fields = written(&all_values());

        write(&mut fields, &DevelopSet::default());

        assert!(fields.is_empty(), "{fields:?}");
        assert_eq!(read(&Value::Object(fields)), Ok(DevelopSet::default()));
    }

    #[test]
    fn the_process_is_the_highest_one_a_value_needs() {
        let with = |source, profile| DevelopSet {
            raw: RawRecipe {
                source,
                profile,
                ..RawRecipe::default()
            },
            ..DevelopSet::default()
        };

        assert_eq!(needed_process(&with(1, 1)), PROFILE_PROCESS);
        assert_eq!(needed_process(&with(1, 0)), RAW_PROCESS);
        // Without sensor development the profile means nothing.
        assert_eq!(needed_process(&with(0, 1)), 1);
        assert_eq!(needed_process(&DevelopSet::default()), 1);
    }

    #[test]
    fn unknown_keys_survive_a_write_and_are_reported() {
        let mut fields = Map::new();
        fields.insert("future_value".into(), 7.into());
        fields.insert("process".into(), 1.into());
        assert!(has_unknown_keys(&fields));
        let set = all_values();

        write(&mut fields, &set);
        write(&mut fields, &DevelopSet::default());

        assert_eq!(Value::Object(fields), json!({"future_value": 7}));
        assert!(!has_unknown_keys(&written(&set)));
    }

    #[test]
    fn an_integer_outside_i32_saturates_on_its_own_side() {
        for (value, expected) in [
            (json!(-5_000_000_000_i64), i32::MIN),
            (json!(5_000_000_000_i64), i32::MAX),
            (json!(u64::MAX), i32::MAX),
            (json!(-7), -7),
        ] {
            assert_eq!(integer(&value), Ok(expected), "{value}");
        }
    }

    #[test]
    fn values_outside_the_range_are_clamped() {
        let object = json!({"highlights": i64::MIN, "shadows": u64::MAX, "curve": [1000, -1000, 0],
            "turns": -1, "straighten": 100_000});

        let DevelopSet { tone, geometry, .. } = read(&object).expect("readable");

        assert_eq!((tone.highlights, tone.shadows), (-100, 100));
        assert_eq!(tone.curve, [100, -100, 0]);
        assert_eq!((geometry.turns, geometry.straighten), (3, 1500));
    }

    #[test]
    fn the_pixel_values_are_clamped() {
        let object = json!({"sharpen": 1000, "sharpen_radius": -100, "sharpen_threshold": -1,
            "noise_luminance": 101, "vignette": u64::MAX, "clarity": -1000, "dehaze": 1000, "texture": -101,
            "hsl_hue": [i64::MIN, u64::MAX, 0, 0, 0, 0, 0, 0]});

        let tone = read(&object).expect("readable").tone;

        assert_eq!((tone.detail.sharpen, tone.detail.radius), (150, -5));
        assert_eq!((tone.detail.threshold, tone.detail.noise_luminance), (0, 100));
        assert_eq!(tone.vignette.amount, 100);
        assert_eq!(tone.presence.clarity, -100);
        assert_eq!((tone.presence.dehaze, tone.presence.texture), (100, -100));
        assert_eq!(tone.mix.hue, [-100, 100, 0, 0, 0, 0, 0, 0]);
        let negative = read(&json!({"sharpen": -5})).expect("readable").tone;
        assert_eq!(negative.detail.sharpen, 0);
    }

    #[test]
    fn the_lens_values_are_clamped_and_the_midpoint_needs_corner_light() {
        let object = json!({"lens_distortion": -1000, "lens_ca_red": u64::MAX, "lens_ca_blue": i64::MIN,
            "lens_falloff": 101, "lens_falloff_mid": 99, "lens_defringe": -5});

        let lens = read(&object).expect("readable").lens;

        assert_eq!((lens.distortion, lens.ca_red, lens.ca_blue), (-100, 100, -100));
        assert_eq!((lens.falloff, lens.falloff_mid, lens.defringe), (100, 50, 0));
        let midpoint_alone = read(&json!({"lens_falloff_mid": -20})).expect("readable");
        assert_eq!(midpoint_alone, DevelopSet::default());
        let wrong = json!({"lens_falloff": "5"});
        assert_eq!(read(&wrong), Err(Unreadable));
    }

    #[test]
    fn the_lens_database_switch_is_zero_or_one_and_stays_at_the_first_process() {
        let mut set = DevelopSet::default();
        set.lens.database = 1;
        let fields = written(&set);
        assert_eq!(Value::Object(fields.clone()), json!({"lens_database": 1}));
        assert!(!has_unknown_keys(&fields));
        assert_eq!(read(&Value::Object(fields)), Ok(set));

        for (stored, kept) in [(9, 1), (-1, 0), (0, 0)] {
            let lens = read(&json!({"lens_database": stored})).expect("readable").lens;
            assert_eq!(lens.database, kept, "{stored}");
        }
        assert_eq!(read(&json!({"lens_database": "1"})), Err(Unreadable));
    }

    #[test]
    fn a_colour_array_of_another_length_or_type_is_unreadable() {
        for key in [HSL_HUE, HSL_SATURATION, HSL_LUMINANCE] {
            for value in [
                json!([0, 0, 0, 0, 0, 0, 0]),
                json!([0, 0, 0, 0, 0, 0, 0, 0, 0]),
                json!([0, 0, 0, "1", 0, 0, 0, 0]),
                json!(3),
                json!(null),
            ] {
                let mut fields = Map::new();
                fields.insert(key.into(), value);
                assert_eq!(read(&Value::Object(fields.clone())), Err(Unreadable), "{fields:?}");
            }
        }
    }

    #[test]
    fn a_grading_array_of_another_length_or_type_is_unreadable() {
        for key in [GRADE_HUE, GRADE_SATURATION, GRADE_LUMINANCE] {
            for value in [
                json!([0, 0, 0]),
                json!([0, 0, 0, 0, 0]),
                json!([0, 0, "1", 0]),
                json!(3),
                json!(null),
            ] {
                let mut fields = Map::new();
                fields.insert(key.into(), value);
                assert_eq!(read(&Value::Object(fields.clone())), Err(Unreadable), "{fields:?}");
            }
        }
        for key in [GRADE_BLENDING, GRADE_BALANCE] {
            let mut fields = Map::new();
            fields.insert(key.into(), "1".into());
            assert_eq!(read(&Value::Object(fields.clone())), Err(Unreadable), "{fields:?}");
        }
    }

    #[test]
    fn the_grading_values_are_clamped_and_a_hue_goes_round() {
        let object = json!({"grade_hue": [-1, 360, 725, i64::MIN], "grade_saturation": [-5, 101, 0, u64::MAX],
            "grade_luminance": [i64::MIN, 101, -101, 0], "grade_blending": 1000, "grade_balance": -1000});

        let grading = read(&object).expect("readable").tone.grading;

        assert_eq!(grading.hue, [359, 0, 5, 232]);
        assert_eq!(grading.saturation, [0, 100, 0, 100]);
        assert_eq!(grading.luminance, [-100, 100, -100, 0]);
        assert_eq!((grading.blending, grading.balance), (50, -100));
    }

    #[test]
    fn the_grain_values_are_clamped_and_nothing_is_kept_without_an_amount() {
        let wild = json!({"grain": 1000, "grain_size": -1000, "grain_roughness": u64::MAX, "grain_seed": -5});
        let grain = read(&wild).expect("readable").tone.grain;
        assert_eq!(
            (grain.amount, grain.size, grain.roughness, grain.seed),
            (100, -25, 50, 0)
        );
        let large = json!({"grain": 1, "grain_size": 1000, "grain_roughness": -1000});
        let grain = read(&large).expect("readable").tone.grain;
        assert_eq!((grain.size, grain.roughness), (75, -50));

        let off = json!({"grain": -3, "grain_size": 10, "grain_roughness": 10, "grain_seed": 9});
        assert_eq!(read(&off), Ok(DevelopSet::default()));
        for key in GRAIN_KEYS {
            let mut fields = Map::new();
            fields.insert(key.into(), "1".into());
            assert_eq!(read(&Value::Object(fields.clone())), Err(Unreadable), "{fields:?}");
        }
    }

    #[test]
    fn grain_that_is_set_and_then_cleared_leaves_no_key() {
        let mut set = DevelopSet::default();
        set.tone.grain = Grain {
            amount: 20,
            seed: 77,
            ..Grain::default()
        };
        let mut fields = written(&set);
        assert_eq!(Value::Object(fields.clone()), json!({"grain": 20, "grain_seed": 77}));
        assert!(!has_unknown_keys(&fields));

        set.tone.grain.amount = 0;
        write(&mut fields, &set);

        assert!(fields.is_empty(), "{fields:?}");
        assert!(set.is_neutral());
    }

    #[test]
    fn a_hue_alone_is_kept_without_a_higher_process() {
        let mut set = DevelopSet::default();
        set.tone.grading.hue[1] = 200;

        let object = Value::Object(written(&set));

        assert_eq!(object, json!({"grade_hue": [0, 200, 0, 0]}));
        assert_eq!(read(&object), Ok(set));
    }

    #[test]
    fn a_wrong_type_or_a_newer_process_is_unreadable() {
        for object in [
            json!(null),
            json!([]),
            json!({"highlights": "5"}),
            json!({"shadows": 1.5}),
            json!({"saturation": null}),
            json!({"turns": true}),
            json!({"straighten": {}}),
            json!({"curve": [1, 2]}),
            json!({"curve": [1, 2, 3, 4]}),
            json!({"curve": [1, "2", 3]}),
            json!({"curve": 3}),
            json!({"process": 11}),
            json!({"process": "1"}),
            json!({"raw_source": "1"}),
            json!({"process": -1}),
        ] {
            assert_eq!(read(&object), Err(Unreadable), "{object}");
        }
        assert!(read(&json!({"process": 1})).is_ok());
        assert!(read(&json!({"process": 2})).is_ok());
        assert!(read(&json!({"process": 3})).is_ok());
        assert!(read(&json!({"process": 4})).is_ok());
        assert!(read(&json!({"process": 6})).is_ok());
        assert!(read(&json!({"process": 7})).is_ok());
        assert!(read(&json!({"process": 8})).is_ok());
    }

    #[test]
    fn perspective_needs_process_six_whatever_else_is_set() {
        let mut set = DevelopSet::default();
        set.geometry.perspective.vertical = 100;
        assert_eq!(
            Value::Object(written(&set)),
            json!({"persp_vertical": 100, "process": 6})
        );

        set.raw.source = 1;
        set.raw.profile = 1;
        assert_eq!(needed_process(&set), PERSPECTIVE_PROCESS);

        let mut fields = Map::new();
        write_locals(&mut fields, Some(LocalsKey::of(b"masks")));
        write(&mut fields, &set);
        assert_eq!(fields[PROCESS], json!(6));
        // A stored version with masks keeps the higher number.
        mark_version_locals(&mut fields);
        assert_eq!(fields[PROCESS], json!(6));
        assert_eq!(read_up_to(&Value::Object(fields), 4), Err(Unreadable));
    }

    #[test]
    fn wild_perspective_numbers_saturate_and_values_of_nothing_are_not_kept() {
        let wild = json!({"persp_vertical": 5_000_000_000_i64, "persp_horizontal": -70_000, "persp_focal": 7,
                          "persp_aspect": -1000, "persp_scale": -3, "persp_x": 300, "persp_y": -300});
        let perspective = read(&wild).expect("readable").geometry.perspective;
        assert_eq!(
            perspective,
            Perspective {
                vertical: 2500,
                horizontal: -2500,
                focal: 100,
                aspect: -100,
                scale: 0,
                offset_x: 100,
                offset_y: -100,
            }
        );

        // Without an angle there is no focal length, and without any change nothing to move.
        let nothing = json!({"persp_focal": 200, "persp_x": 50, "persp_y": -50});
        let set = read(&nothing).expect("readable");
        assert_eq!(set, DevelopSet::default());
        assert!(written(&set).is_empty());
        for text in [json!({"persp_vertical": "1"}), json!({"persp_x": 1.5})] {
            assert_eq!(read(&text), Err(Unreadable), "{text}");
        }
    }

    #[test]
    fn a_sensor_development_needs_process_three_and_nothing_is_kept_of_one_that_is_off() {
        let mut set = DevelopSet::default();
        set.raw.source = 1;
        assert_eq!(Value::Object(written(&set)), json!({"raw_source": 1, "process": 3}));

        let off = DevelopSet {
            raw: RawRecipe {
                source: 0,
                exposure: 100,
                ..RawRecipe::default()
            },
            ..DevelopSet::default()
        };
        assert!(written(&off).is_empty());

        let wild = json!({"raw_source": 7, "raw_exposure": -1000, "raw_temperature": 1000, "raw_recovery": -1});
        let raw = read(&wild).expect("readable").raw;
        assert_eq!(
            (raw.source, raw.exposure, raw.temperature, raw.recovery),
            (1, -300, 100, 0)
        );
    }

    #[test]
    fn a_rendering_needs_process_ten_and_a_match_of_zero_is_kept() {
        let mut set = DevelopSet {
            raw: RawRecipe::switched_on(),
            ..DevelopSet::default()
        };
        let pending = written(&set);
        assert_eq!(
            Value::Object(pending.clone()),
            json!({"raw_source": 1, "raw_rendering": 1, "process": 10})
        );
        assert_eq!(read(&Value::Object(pending)).expect("readable"), set);
        set.raw.base_exposure = Some(0);
        let measured = written(&set);
        assert_eq!(measured.get("raw_base"), Some(&json!(0)));
        assert_eq!(read(&Value::Object(measured)).expect("readable"), set);
    }

    #[test]
    fn a_stored_development_without_a_rendering_reads_as_the_plain_one() {
        let raw = read(&json!({"raw_source": 1, "process": 3})).expect("readable").raw;
        assert_eq!((raw.rendering, raw.base_exposure), (0, None));
        assert!(!raw.needs_camera_match());
        let wild = json!({"raw_source": 1, "raw_rendering": 1, "raw_base": 900, "process": 10});
        assert_eq!(read(&wild).expect("readable").raw.base_exposure, Some(300));
    }

    #[test]
    fn the_lens_profile_needs_a_sensor_development_and_process_four() {
        let mut set = DevelopSet::default();
        set.raw.profile = 1;
        assert!(
            written(&set).is_empty(),
            "without a sensor development it means nothing"
        );
        assert_eq!(read(&json!({"lens_profile": 1})), Ok(DevelopSet::default()));

        set.raw.source = 1;
        let mut fields = written(&set);
        assert_eq!(
            Value::Object(fields.clone()),
            json!({"raw_source": 1, "lens_profile": 1, "process": 4})
        );
        assert!(!has_unknown_keys(&fields));
        // A stored version with local adjustments keeps the higher number.
        write_locals(&mut fields, Some(LocalsKey::of(b"masks")));
        write(&mut fields, &set);
        mark_version_locals(&mut fields);
        assert_eq!(fields[PROCESS], json!(4));
        assert_eq!(read_up_to(&Value::Object(fields), 3), Err(Unreadable));

        let wild = json!({"raw_source": 1, "lens_profile": 9});
        assert_eq!(read(&wild).expect("readable").raw.profile, 1);
    }

    #[test]
    fn the_key_of_the_local_adjustments_raises_the_process_and_goes_with_it() {
        let key = LocalsKey::of(b"masks");
        let mut fields = Map::new();

        write_locals(&mut fields, Some(key));
        write(&mut fields, &DevelopSet::default());

        let object = Value::Object(fields.clone());
        assert_eq!(object, json!({"locals": key.to_hex(), "process": 2}));
        assert_eq!(read_locals_key(&object), Ok(Some(key)));
        assert!(!has_unknown_keys(&fields));

        // With a sensor development the higher one is needed.
        let mut set = DevelopSet::default();
        set.raw.source = 1;
        write(&mut fields, &set);
        assert_eq!(fields[PROCESS], json!(3));
        write(&mut fields, &DevelopSet::default());
        assert_eq!(fields[PROCESS], json!(2));

        write_locals(&mut fields, None);
        write(&mut fields, &DevelopSet::default());

        assert!(fields.is_empty(), "{fields:?}");
        assert_eq!(read_locals_key(&Value::Object(fields)), Ok(None));
    }

    #[test]
    fn a_locals_value_that_is_no_key_is_unreadable() {
        for value in [json!(null), json!(7), json!("abc"), json!("A".repeat(64))] {
            let object = json!({ "locals": value });
            assert_eq!(read_locals_key(&object), Err(Unreadable), "{object}");
        }
    }
}

#[cfg(test)]
mod curve_tests {
    use serde_json::json;

    use super::*;

    fn curve(points: &[(u16, u16)]) -> PointCurve {
        PointCurve(points.to_vec())
    }

    fn with_curves() -> DevelopSet {
        let tone = DevelopTone {
            curves: Some(Arc::new(Curves {
                all: curve(&[(0, 500), (2500, 2000), (10_000, 9500)]),
                red: curve(&[(0, 0), (5000, 6000)]),
                green: curve(&[(100, 0), (10_000, 10_000)]),
                blue: curve(&[(0, 10_000), (10_000, 0)]),
            })),
            ..DevelopTone::default()
        };
        DevelopSet {
            tone,
            ..DevelopSet::default()
        }
    }

    #[test]
    fn the_curves_are_flat_arrays_that_are_read_back_and_removed() {
        let set = with_curves();
        let mut fields = Map::new();
        write(&mut fields, &set);

        let object = Value::Object(fields.clone());
        assert_eq!(
            object,
            json!({"curve_points": [0, 500, 2500, 2000, 10000, 9500], "curve_red": [0, 0, 5000, 6000],
                "curve_green": [100, 0, 10000, 10000], "curve_blue": [0, 10000, 10000, 0]})
        );
        assert_eq!(read(&object), Ok(set));
        assert!(!has_unknown_keys(&fields));

        write(&mut fields, &DevelopSet::default());
        assert!(fields.is_empty(), "{fields:?}");
    }

    #[test]
    fn values_out_of_range_or_order_are_normalized() {
        let object = json!({"curve_red": [20000, -5, 0, i64::MAX]});

        let curves = read(&object).expect("readable").tone.curves.expect("curves");

        assert_eq!(curves.red, curve(&[(0, 10_000), (10_000, 0)]));
    }

    #[test]
    fn a_curve_of_another_shape_is_unreadable() {
        let long: Vec<i32> = (0..34).collect();
        for value in [
            json!(3),
            json!("0, 0"),
            json!([]),
            json!([1, 2]),
            json!([0, 0, 1000, 1000, 2000]),
            json!([0, 0, "1000", 1000]),
            json!([0, 0, 1000.5, 1000]),
            json!(long),
        ] {
            for key in CURVE_KEYS {
                let mut fields = Map::new();
                fields.insert(key.into(), value.clone());
                assert_eq!(read(&Value::Object(fields)), Err(Unreadable), "{key}: {value}");
            }
        }
    }
}
