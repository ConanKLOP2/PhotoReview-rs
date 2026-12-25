//! Rust-only, no C# counterpart (ADR-D-2026-12-24): the `develop` object that an entry of `edits.json` or a preset holds
//! beside the four first values.
//!
//! ```json
//! {"highlights": -40, "curve": [0, 0, 10], "turns": 1, "straighten": 120, "hsl_hue": [0, 20, 0, 0, 0, 0, 0, 0],
//!  "sharpen": 40, "vignette": -30}
//! ```
//!
//! An absent key is 0, and `process` absent is 1, so a neutral value writes nothing. A wrong type, or a `process` this
//! build does not render, makes the whole object [`Unreadable`]: guessing would show and export wrong pixels. Keys this
//! build does not know are left alone.

use serde_json::{Map, Value};

use super::recipe::{COLOR_BANDS, ColorMix, Detail, DevelopTone, Geometry, Vignette};

/// The newest `process` this build renders.
const NEWEST_PROCESS: u64 = 1;

const HIGHLIGHTS: &str = "highlights";
const SHADOWS: &str = "shadows";
const WHITES: &str = "whites";
const BLACKS: &str = "blacks";
const VIBRANCE: &str = "vibrance";
const SATURATION: &str = "saturation";
const CURVE: &str = "curve";
const TURNS: &str = "turns";
const STRAIGHTEN: &str = "straighten";
const HSL_HUE: &str = "hsl_hue";
const HSL_SATURATION: &str = "hsl_saturation";
const HSL_LUMINANCE: &str = "hsl_luminance";
const SHARPEN: &str = "sharpen";
const SHARPEN_RADIUS: &str = "sharpen_radius";
const SHARPEN_THRESHOLD: &str = "sharpen_threshold";
const NOISE_LUMINANCE: &str = "noise_luminance";
const NOISE_COLOR: &str = "noise_color";
const VIGNETTE: &str = "vignette";
const VIGNETTE_MIDPOINT: &str = "vignette_midpoint";
const VIGNETTE_FEATHER: &str = "vignette_feather";
const PROCESS: &str = "process";
const KNOWN: [&str; 21] = [
    HIGHLIGHTS,
    SHADOWS,
    WHITES,
    BLACKS,
    VIBRANCE,
    SATURATION,
    CURVE,
    TURNS,
    STRAIGHTEN,
    HSL_HUE,
    HSL_SATURATION,
    HSL_LUMINANCE,
    SHARPEN,
    SHARPEN_RADIUS,
    SHARPEN_THRESHOLD,
    NOISE_LUMINANCE,
    NOISE_COLOR,
    VIGNETTE,
    VIGNETTE_MIDPOINT,
    VIGNETTE_FEATHER,
    PROCESS,
];

/// The object cannot be used by this build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unreadable;

/// The values of `develop`, inside their ranges.
pub(super) fn read(develop: &Value) -> Result<(DevelopTone, Geometry), Unreadable> {
    let fields = develop.as_object().ok_or(Unreadable)?;
    let newer = fields
        .get(PROCESS)
        .is_some_and(|process| process.as_u64().is_none_or(|process| process > NEWEST_PROCESS));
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
        mix: ColorMix {
            hue: numbers::<COLOR_BANDS>(fields, HSL_HUE)?.map(ColorMix::level),
            saturation: numbers::<COLOR_BANDS>(fields, HSL_SATURATION)?.map(ColorMix::level),
            luminance: numbers::<COLOR_BANDS>(fields, HSL_LUMINANCE)?.map(ColorMix::level),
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
    };
    let geometry = Geometry {
        turns: value(TURNS)?,
        straighten: value(STRAIGHTEN)?,
    };
    Ok((tone.clamped(), geometry.clamped()))
}

/// Writes the values into a readable `develop` object. A value of 0 is removed, so an object with no unknown keys is `{}`
/// for neutral values.
pub(super) fn write(fields: &mut Map<String, Value>, tone: DevelopTone, geometry: Geometry) {
    let tone = tone.clamped();
    let geometry = geometry.clamped();
    for (key, value) in [
        (HIGHLIGHTS, tone.highlights),
        (SHADOWS, tone.shadows),
        (WHITES, tone.whites),
        (BLACKS, tone.blacks),
        (VIBRANCE, tone.vibrance),
        (SATURATION, tone.saturation),
        (TURNS, geometry.turns),
        (STRAIGHTEN, geometry.straighten),
        (SHARPEN, tone.detail.sharpen),
        (SHARPEN_RADIUS, tone.detail.radius),
        (SHARPEN_THRESHOLD, tone.detail.threshold),
        (NOISE_LUMINANCE, tone.detail.noise_luminance),
        (NOISE_COLOR, tone.detail.noise_color),
        (VIGNETTE, tone.vignette.amount),
        (VIGNETTE_MIDPOINT, tone.vignette.midpoint),
        (VIGNETTE_FEATHER, tone.vignette.feather),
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
    // Absent means the first process, the only one there is.
    fields.remove(PROCESS);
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
