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

use super::recipe::{COLOR_BANDS, ColorMix, Detail, DevelopSet, DevelopTone, Geometry, Presence, Vignette};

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
const CLARITY: &str = "clarity";
const DEHAZE: &str = "dehaze";
const TEXTURE: &str = "texture";
const PROCESS: &str = "process";
const KNOWN: [&str; 24] = [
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
    CLARITY,
    DEHAZE,
    TEXTURE,
    PROCESS,
];

/// The object cannot be used by this build.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Unreadable;

/// The values of `develop`, inside their ranges.
pub(super) fn read(develop: &Value) -> Result<DevelopSet, Unreadable> {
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
        presence: Presence {
            clarity: value(CLARITY)?,
            dehaze: value(DEHAZE)?,
            texture: value(TEXTURE)?,
        },
    };
    let geometry = Geometry {
        turns: value(TURNS)?,
        straighten: value(STRAIGHTEN)?,
    };
    Ok(DevelopSet { tone, geometry }.clamped())
}

/// Writes the values into a readable `develop` object. A value of 0 is removed, so an object with no unknown keys is `{}`
/// for neutral values.
pub(super) fn write(fields: &mut Map<String, Value>, set: &DevelopSet) {
    let DevelopSet { tone, geometry } = set.clamped();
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
        (CLARITY, tone.presence.clarity),
        (DEHAZE, tone.presence.dehaze),
        (TEXTURE, tone.presence.texture),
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
    // Absent means the first process.
    match needed_process(set) {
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
/// drop a local edit or need another decode needs a higher number. No value does yet.
fn needed_process(_set: &DevelopSet) -> u64 {
    1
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
            mix: ColorMix {
                hue: [1, 2, 3, 4, 5, 6, 7, 8],
                saturation: [-9, -10, -11, -12, -13, -14, -15, -16],
                luminance: [17, 18, 19, 20, 21, 22, 23, 24],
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
        };
        let geometry = Geometry {
            turns: 3,
            straighten: -120,
        };
        DevelopSet { tone, geometry }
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
        assert_eq!(
            object,
            json!({"highlights": -40, "shadows": 30, "whites": 20, "blacks": -10, "vibrance": 50,
                "saturation": -60, "curve": [1, -2, 3], "turns": 3, "straighten": -120,
                "hsl_hue": [1, 2, 3, 4, 5, 6, 7, 8],
                "hsl_saturation": [-9, -10, -11, -12, -13, -14, -15, -16],
                "hsl_luminance": [17, 18, 19, 20, 21, 22, 23, 24],
                "sharpen": 25, "sharpen_radius": -3, "sharpen_threshold": 26, "noise_luminance": 27,
                "noise_color": 28, "vignette": -29, "vignette_midpoint": 31, "vignette_feather": -32, "clarity": -33,
                "dehaze": 34, "texture": -35})
        );
    }

    #[test]
    fn neutral_values_write_an_empty_object_that_reads_as_neutral() {
        let mut fields = written(&all_values());

        write(&mut fields, &DevelopSet::default());

        assert!(fields.is_empty(), "{fields:?}");
        assert_eq!(read(&Value::Object(fields)), Ok(DevelopSet::default()));
    }

    #[test]
    fn unknown_keys_survive_a_write_and_are_reported() {
        let mut fields = Map::new();
        fields.insert("grain".into(), 7.into());
        fields.insert("process".into(), 1.into());
        assert!(has_unknown_keys(&fields));
        let set = all_values();

        write(&mut fields, &set);
        write(&mut fields, &DevelopSet::default());

        assert_eq!(Value::Object(fields), json!({"grain": 7}));
        assert!(!has_unknown_keys(&written(&set)));
    }

    #[test]
    fn values_outside_the_range_are_clamped() {
        let object = json!({"highlights": i64::MIN, "shadows": u64::MAX, "curve": [1000, -1000, 0],
            "turns": -1, "straighten": 100_000});

        let DevelopSet { tone, geometry } = read(&object).expect("readable");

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
            json!({"process": 2}),
            json!({"process": "1"}),
            json!({"process": -1}),
        ] {
            assert_eq!(read(&object), Err(Unreadable), "{object}");
        }
        assert!(read(&json!({"process": 1})).is_ok());
    }
}
