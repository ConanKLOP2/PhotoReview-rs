//! Rust-only, no C# counterpart (ADR-D-2026-12-24): the `develop` object that an entry of `edits.json` or a preset holds
//! beside the four first values.
//!
//! ```json
//! {"highlights": -40, "curve": [0, 0, 10], "turns": 1, "straighten": 120}
//! ```
//!
//! An absent key is 0, and `process` absent is 1, so a neutral value writes nothing. A wrong type, or a `process` this
//! build does not render, makes the whole object [`Unreadable`]: guessing would show and export wrong pixels. Keys this
//! build does not know are left alone.

use serde_json::{Map, Value};

use super::recipe::{DevelopTone, Geometry};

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
const PROCESS: &str = "process";
const KNOWN: [&str; 10] = [
    HIGHLIGHTS, SHADOWS, WHITES, BLACKS, VIBRANCE, SATURATION, CURVE, TURNS, STRAIGHTEN, PROCESS,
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
    let curve = match fields.get(CURVE) {
        None => [0; 3],
        Some(Value::Array(points)) if points.len() == 3 => {
            let mut curve = [0; 3];
            for (slot, point) in curve.iter_mut().zip(points) {
                *slot = integer(point)?;
            }
            curve
        }
        Some(_) => return Err(Unreadable),
    };
    let tone = DevelopTone {
        highlights: value(HIGHLIGHTS)?,
        shadows: value(SHADOWS)?,
        whites: value(WHITES)?,
        blacks: value(BLACKS)?,
        vibrance: value(VIBRANCE)?,
        saturation: value(SATURATION)?,
        curve,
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
    // Absent means the first process, the only one there is.
    fields.remove(PROCESS);
}

/// Whether the object holds something this build must not lose.
pub(super) fn has_unknown_keys(fields: &Map<String, Value>) -> bool {
    fields.keys().any(|key| !KNOWN.contains(&key.as_str()))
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

    fn all_values() -> (DevelopTone, Geometry) {
        let tone = DevelopTone {
            highlights: -40,
            shadows: 30,
            whites: 20,
            blacks: -10,
            vibrance: 50,
            saturation: -60,
            curve: [1, -2, 3],
        };
        let geometry = Geometry {
            turns: 3,
            straighten: -120,
        };
        (tone, geometry)
    }

    fn written(tone: DevelopTone, geometry: Geometry) -> Map<String, Value> {
        let mut fields = Map::new();
        write(&mut fields, tone, geometry);
        fields
    }

    #[test]
    fn written_values_are_read_back() {
        let (tone, geometry) = all_values();
        let object = Value::Object(written(tone, geometry));

        assert_eq!(read(&object), Ok((tone, geometry)));
        assert_eq!(
            object,
            json!({"highlights": -40, "shadows": 30, "whites": 20, "blacks": -10, "vibrance": 50,
                "saturation": -60, "curve": [1, -2, 3], "turns": 3, "straighten": -120})
        );
    }

    #[test]
    fn neutral_values_write_an_empty_object_that_reads_as_neutral() {
        let (tone, geometry) = all_values();
        let mut fields = written(tone, geometry);

        write(&mut fields, DevelopTone::default(), Geometry::default());

        assert!(fields.is_empty(), "{fields:?}");
        assert_eq!(
            read(&Value::Object(fields)),
            Ok((DevelopTone::default(), Geometry::default()))
        );
    }

    #[test]
    fn unknown_keys_survive_a_write_and_are_reported() {
        let mut fields = Map::new();
        fields.insert("grain".into(), 7.into());
        fields.insert("process".into(), 1.into());
        assert!(has_unknown_keys(&fields));
        let (tone, geometry) = all_values();

        write(&mut fields, tone, geometry);
        write(&mut fields, DevelopTone::default(), Geometry::default());

        assert_eq!(Value::Object(fields), json!({"grain": 7}));
        assert!(!has_unknown_keys(&written(tone, geometry)));
    }

    #[test]
    fn values_outside_the_range_are_clamped() {
        let object = json!({"highlights": i64::MIN, "shadows": u64::MAX, "curve": [1000, -1000, 0],
            "turns": -1, "straighten": 100_000});

        let (tone, geometry) = read(&object).expect("readable");

        assert_eq!((tone.highlights, tone.shadows), (-100, 100));
        assert_eq!(tone.curve, [100, -100, 0]);
        assert_eq!((geometry.turns, geometry.straighten), (3, 1500));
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
