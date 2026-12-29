//! The stored form of range masks and masks of the whole photo (locals version 5). Rust-only, no C# counterpart.

use std::sync::Arc;

use pr_core::edit::local::{
    EncodeError, Locals, MAX_LOCALS_BYTES, MAX_MASKS, MAX_RANGE_COLORS, Mask, MaskTone, NEWEST_LOCALS_VERSION, Point,
    Range, RangeKind, Shape, Spot, SpotMode, Stroke, Unreadable,
};
use serde_json::{Value, json};

fn at(x: i32, y: i32) -> Point {
    Point { x, y }
}

fn linear() -> Shape {
    Shape::Linear {
        from: at(0, 0),
        to: at(0, 50_000),
    }
}

fn one(shape: Shape, range: Option<Range>) -> Locals {
    Locals {
        masks: vec![Arc::new(Mask {
            on: true,
            invert: false,
            shape,
            range,
            tone: MaskTone::default(),
        })],
        spots: Vec::new(),
        removals: Vec::new(),
    }
}

fn luma() -> Range {
    Range {
        invert: false,
        kind: RangeKind::Luma {
            from: 20,
            to: 80,
            soft_from: 5,
            soft_to: 15,
        },
    }
}

fn color(colors: Vec<[u8; 3]>) -> Range {
    Range {
        invert: true,
        kind: RangeKind::Color { tolerance: 40, colors },
    }
}

fn read(value: &Value) -> Result<Locals, Unreadable> {
    Locals::decode_for(value.to_string().as_bytes(), 5)
}

fn document(locals: &Locals) -> Value {
    serde_json::from_str(&locals.encode_for(5).expect("encode")).expect("JSON")
}

#[test]
fn each_range_and_the_whole_photo_round_trip_as_version_5() {
    let cases = [
        (
            one(linear(), Some(luma())),
            r#"{"masks":[{"invert":false,"on":true,"range":{"from":20,"invert":false,"soft_from":5,"soft_to":15,"to":80,"type":"luma"},"shape":{"from":[0,0],"to":[0,50000],"type":"linear"},"tone":{}}],"v":5}"#,
        ),
        (
            one(linear(), Some(color(vec![[255, 128, 0], [1, 2, 3]]))),
            r#"{"masks":[{"invert":false,"on":true,"range":{"colors":[[255,128,0],[1,2,3]],"invert":true,"tolerance":40,"type":"color"},"shape":{"from":[0,0],"to":[0,50000],"type":"linear"},"tone":{}}],"v":5}"#,
        ),
        (
            one(Shape::All, None),
            r#"{"masks":[{"invert":false,"on":true,"shape":{"type":"all"},"tone":{}}],"v":5}"#,
        ),
    ];
    for (locals, text) in cases {
        assert_eq!(locals.needed_version(), 5);
        assert_eq!(locals.encode_for(5).as_deref(), Ok(text));
        assert_eq!(Locals::decode_for(text.as_bytes(), 5), Ok(locals));
    }
}

#[test]
fn a_range_on_a_mask_that_is_off_needs_version_5_too() {
    let mut locals = one(linear(), Some(color(Vec::new())));
    Arc::make_mut(&mut locals.masks[0]).on = false;
    assert_eq!(locals.needed_version(), 5);
    assert_eq!(read(&document(&locals)), Ok(locals));
}

#[test]
fn this_build_writes_and_reads_version_5_which_a_build_of_version_4_does_not() {
    assert_eq!(NEWEST_LOCALS_VERSION, 10);
    for locals in [one(linear(), Some(luma())), one(Shape::All, None)] {
        assert_eq!(locals.encode_for(4), Err(EncodeError::Unsupported(5)));
        let text = locals.encode().expect("encode");
        assert_eq!(Locals::decode(text.as_bytes()), Ok(locals));
        assert_eq!(Locals::decode_for(text.as_bytes(), 4), Err(Unreadable));
        // Under the number of an earlier version, whose build would not have known them.
        let early = text.replace("\"v\":5", "\"v\":4");
        assert_eq!(Locals::decode(early.as_bytes()), Err(Unreadable));
        assert_eq!(Locals::decode_for(early.as_bytes(), 5), Err(Unreadable));
    }
}

#[test]
fn a_range_decides_the_version_over_everything_an_earlier_one_holds() {
    let mut detail = one(linear(), Some(luma()));
    Arc::make_mut(&mut detail.masks[0]).tone.noise = 40;
    let brush = Shape::Brush {
        strokes: vec![Arc::new(Stroke {
            radius: 1_000,
            hardness: 50,
            flow: 100,
            erase: false,
            points: vec![at(10, 20)],
        })],
    };
    let mut spot = one(linear(), Some(luma()));
    spot.spots.push(Spot {
        mode: SpotMode::Heal,
        target: at(1, 2),
        source: at(3, 4),
        radius: 1_000,
        feather: 25,
        opacity: 100,
    });
    for locals in [detail, one(brush, Some(luma())), spot] {
        assert_eq!(locals.needed_version(), 5);
        assert_eq!(locals.encode_for(4), Err(EncodeError::Unsupported(5)));
    }
}

#[test]
fn the_ranges_a_new_mask_starts_with() {
    assert_eq!(
        RangeKind::default_luma(),
        RangeKind::Luma {
            from: 0,
            to: 100,
            soft_from: 10,
            soft_to: 10
        }
    );
    assert_eq!(
        RangeKind::default_color(),
        RangeKind::Color {
            tolerance: 30,
            colors: Vec::new()
        }
    );
}

#[test]
fn range_numbers_out_of_range_are_clamped_and_to_is_not_below_from() {
    let mut value = document(&one(linear(), Some(luma())));
    value["masks"][0]["range"] =
        json!({"type": "luma", "invert": false, "from": 101, "to": -1, "soft_from": -5, "soft_to": u64::MAX});
    let kind = |value: &Value| {
        read(value).expect("clamped").masks[0]
            .range
            .clone()
            .expect("range")
            .kind
    };
    assert_eq!(
        kind(&value),
        RangeKind::Luma {
            from: 100,
            to: 100,
            soft_from: 0,
            soft_to: 100
        }
    );
    value["masks"][0]["range"] =
        json!({"type": "luma", "invert": false, "from": -1, "to": 101, "soft_from": 101, "soft_to": -1});
    assert_eq!(
        kind(&value),
        RangeKind::Luma {
            from: 0,
            to: 100,
            soft_from: 100,
            soft_to: 0
        }
    );
    value["masks"][0]["range"] =
        json!({"type": "color", "invert": false, "tolerance": 101, "colors": [[-1, 256, u64::MAX]]});
    assert_eq!(
        kind(&value),
        RangeKind::Color {
            tolerance: 100,
            colors: vec![[0, 255, 255]]
        }
    );
    value["masks"][0]["range"]["tolerance"] = json!(-1);
    assert!(matches!(kind(&value), RangeKind::Color { tolerance: 0, .. }));
}

#[test]
fn the_writer_clamps_range_numbers_too() {
    let kind = RangeKind::Luma {
        from: i32::MAX,
        to: i32::MIN,
        soft_from: -1,
        soft_to: 101,
    };
    let locals = one(linear(), Some(Range { invert: true, kind }));
    assert_eq!(
        document(&locals)["masks"][0]["range"],
        json!({"type": "luma", "invert": true, "from": 100, "to": 100, "soft_from": 0, "soft_to": 100})
    );
    let kind = RangeKind::Color {
        tolerance: i32::MIN,
        colors: Vec::new(),
    };
    let locals = one(linear(), Some(Range { invert: false, kind }));
    assert_eq!(
        document(&locals)["masks"][0]["range"],
        json!({"type": "color", "invert": false, "tolerance": 0, "colors": []})
    );
}

#[test]
fn a_sixth_colour_is_refused_not_trimmed() {
    let five = one(linear(), Some(color(vec![[9, 8, 7]; MAX_RANGE_COLORS])));
    let mut value = document(&five);
    assert_eq!(read(&value), Ok(five));
    value["masks"][0]["range"]["colors"]
        .as_array_mut()
        .expect("colors")
        .push(json!([9, 8, 7]));
    assert_eq!(read(&value), Err(Unreadable));
    let six = one(linear(), Some(color(vec![[9, 8, 7]; MAX_RANGE_COLORS + 1])));
    assert_eq!(six.encode_for(5), Err(EncodeError::TooManyColors));
}

#[test]
fn a_missing_field_and_an_unknown_key_or_type_are_unreadable() {
    for range in [luma(), color(vec![[1, 2, 3]])] {
        let good = document(&one(linear(), Some(range)));
        assert!(read(&good).is_ok());
        let fields: Vec<String> = good["masks"][0]["range"]
            .as_object()
            .expect("range")
            .keys()
            .cloned()
            .collect();
        for key in fields {
            let mut value = good.clone();
            value["masks"][0]["range"].as_object_mut().expect("range").remove(&key);
            assert_eq!(read(&value), Err(Unreadable), "without {key}");
        }
        for (key, wrong) in [("new", json!(1)), ("type", json!("depth")), ("invert", json!(0))] {
            let mut value = good.clone();
            value["masks"][0]["range"][key] = wrong;
            assert_eq!(read(&value), Err(Unreadable), "{key}");
        }
    }
    let good = document(&one(linear(), Some(color(vec![[1, 2, 3]]))));
    for wrong in [
        json!([[1, 2]]),
        json!([[1, 2, 3, 4]]),
        json!([[1, 2, 3.5]]),
        json!([1]),
        json!({}),
    ] {
        let mut value = good.clone();
        value["masks"][0]["range"]["colors"] = wrong.clone();
        assert_eq!(read(&value), Err(Unreadable), "{wrong}");
    }
    let mut value = good.clone();
    value["masks"][0]["range"] = Value::Null;
    assert_eq!(read(&value), Err(Unreadable));
    let mut value = document(&one(Shape::All, None));
    value["masks"][0]["shape"]["new"] = json!(1);
    assert_eq!(read(&value), Err(Unreadable));
}

/// The bytes a build before version 5 wrote for the same content.
#[test]
fn content_of_versions_1_to_4_keeps_its_bytes() {
    let mask = |on: bool, invert: bool, shape: Shape, tone: MaskTone| {
        Arc::new(Mask {
            on,
            invert,
            shape,
            range: None,
            tone,
        })
    };
    let gradient = mask(
        true,
        false,
        Shape::Linear {
            from: at(0, 0),
            to: at(100_000, 0),
        },
        MaskTone {
            exposure: -50,
            ..MaskTone::default()
        },
    );
    let ellipse = mask(
        false,
        true,
        Shape::Radial {
            center: at(-100_000, 200_000),
            rx: 1,
            ry: 300_000,
            angle: -18_000,
            feather: 100,
        },
        MaskTone {
            exposure: 200,
            temperature: 1,
            tint: -2,
            contrast: 3,
            highlights: -4,
            shadows: 5,
            whites: -6,
            blacks: 7,
            saturation: -100,
            ..MaskTone::default()
        },
    );
    let brush = mask(
        true,
        false,
        Shape::Brush {
            strokes: vec![Arc::new(Stroke {
                radius: 1_000,
                hardness: 50,
                flow: 100,
                erase: false,
                points: vec![at(10, 20), at(15, 18), at(-100_000, 200_000)],
            })],
        },
        MaskTone::default(),
    );
    let spot = |mode| Spot {
        mode,
        target: at(1, 2),
        source: at(3, 4),
        radius: 1_000,
        feather: 25,
        opacity: 100,
    };
    let detail = mask(
        true,
        false,
        Shape::Radial {
            center: at(50_000, 50_000),
            rx: 10_000,
            ry: 10_000,
            angle: 0,
            feather: 0,
        },
        MaskTone {
            noise: 40,
            ..MaskTone::default()
        },
    );
    let cases = [
        (
            Locals {
                masks: vec![gradient.clone(), ellipse.clone()],
                spots: Vec::new(),
                removals: Vec::new(),
            },
            r#"{"masks":[{"invert":false,"on":true,"shape":{"from":[0,0],"to":[100000,0],"type":"linear"},"tone":{"exposure":-50}},{"invert":true,"on":false,"shape":{"angle":-18000,"center":[-100000,200000],"feather":100,"rx":1,"ry":300000,"type":"radial"},"tone":{"blacks":7,"contrast":3,"exposure":200,"highlights":-4,"saturation":-100,"shadows":5,"temperature":1,"tint":-2,"whites":-6}}],"v":1}"#,
        ),
        (
            Locals {
                masks: Vec::new(),
                spots: vec![spot(SpotMode::Clone)],
                removals: Vec::new(),
            },
            r#"{"spots":[{"feather":25,"mode":"clone","opacity":100,"radius":1000,"source":[3,4],"target":[1,2]}],"v":2}"#,
        ),
        (
            Locals {
                masks: vec![gradient, ellipse, brush],
                spots: vec![spot(SpotMode::Heal), spot(SpotMode::Clone)],
                removals: Vec::new(),
            },
            r#"{"masks":[{"invert":false,"on":true,"shape":{"from":[0,0],"to":[100000,0],"type":"linear"},"tone":{"exposure":-50}},{"invert":true,"on":false,"shape":{"angle":-18000,"center":[-100000,200000],"feather":100,"rx":1,"ry":300000,"type":"radial"},"tone":{"blacks":7,"contrast":3,"exposure":200,"highlights":-4,"saturation":-100,"shadows":5,"temperature":1,"tint":-2,"whites":-6}},{"invert":false,"on":true,"shape":{"strokes":[{"erase":false,"flow":100,"hardness":50,"points":"10,20,5,-2,-100015,199982","radius":1000}],"type":"brush"},"tone":{}}],"spots":[{"feather":25,"mode":"heal","opacity":100,"radius":1000,"source":[3,4],"target":[1,2]},{"feather":25,"mode":"clone","opacity":100,"radius":1000,"source":[3,4],"target":[1,2]}],"v":3}"#,
        ),
        (
            Locals {
                masks: vec![detail],
                spots: Vec::new(),
                removals: Vec::new(),
            },
            r#"{"masks":[{"invert":false,"on":true,"shape":{"angle":0,"center":[50000,50000],"feather":0,"rx":10000,"ry":10000,"type":"radial"},"tone":{"noise":40}}],"v":4}"#,
        ),
    ];
    for (locals, text) in cases {
        assert_eq!(locals.encode().as_deref(), Ok(text));
    }
}

#[test]
fn eight_masks_of_five_colours_stay_under_the_size_limit() {
    let mut locals = one(Shape::All, Some(color(vec![[255, 255, 255]; MAX_RANGE_COLORS])));
    locals.masks = vec![Arc::clone(&locals.masks[0]); MAX_MASKS];
    let text = locals.encode_for(5).expect("encode");
    assert!(text.len() < MAX_LOCALS_BYTES);
    assert_eq!(Locals::decode_for(text.as_bytes(), 5), Ok(locals));
}
