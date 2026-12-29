//! The stored form of local adjustments: round trip, versions, every limit and clamp. Rust-only, no C# counterpart.

use std::sync::Arc;

use pr_core::edit::local::{
    EncodeError, Locals, MAX_BRUSH_POINTS, MAX_LOCALS_BYTES, MAX_MASKS, MAX_SPOTS, Mask, MaskTone,
    NEWEST_LOCALS_VERSION, Point, Shape, Spot, SpotMode, Stroke, Unreadable,
};
use serde_json::{Value, json};

/// The newest version the format has.
const ALL: u32 = 9;

fn at(x: i32, y: i32) -> Point {
    Point { x, y }
}

fn mask(shape: Shape, tone: MaskTone) -> Arc<Mask> {
    Arc::new(Mask {
        on: true,
        invert: false,
        shape,
        range: None,
        tone,
    })
}

fn linear() -> Arc<Mask> {
    let tone = MaskTone {
        exposure: -50,
        ..MaskTone::default()
    };
    mask(
        Shape::Linear {
            from: at(0, 0),
            to: at(100_000, 0),
        },
        tone,
    )
}

fn radial() -> Arc<Mask> {
    Arc::new(Mask {
        on: false,
        invert: true,
        shape: Shape::Radial {
            center: at(-100_000, 200_000),
            rx: 1,
            ry: 300_000,
            angle: -18_000,
            feather: 100,
        },
        range: None,
        tone: MaskTone {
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
    })
}

fn stroke(points: Vec<Point>) -> Arc<Stroke> {
    Arc::new(Stroke {
        radius: 1_000,
        hardness: 50,
        flow: 100,
        erase: false,
        points,
    })
}

fn brush(strokes: Vec<Arc<Stroke>>) -> Arc<Mask> {
    mask(Shape::Brush { strokes }, MaskTone::default())
}

fn spot(mode: SpotMode) -> Spot {
    Spot {
        mode,
        target: at(1, 2),
        source: at(3, 4),
        radius: 1_000,
        feather: 25,
        opacity: 100,
    }
}

fn gradients() -> Locals {
    Locals {
        masks: vec![linear(), radial()],
        spots: Vec::new(),
        removals: Vec::new(),
    }
}

fn everything() -> Locals {
    let points = vec![at(10, 20), at(15, 18), at(-100_000, 200_000)];
    Locals {
        masks: vec![linear(), radial(), brush(vec![stroke(points)])],
        spots: vec![spot(SpotMode::Heal), spot(SpotMode::Clone)],
        removals: Vec::new(),
    }
}

fn read(value: &Value, newest: u32) -> Result<Locals, Unreadable> {
    Locals::decode_for(value.to_string().as_bytes(), newest)
}

fn document(locals: &Locals) -> Value {
    serde_json::from_str(&locals.encode_for(ALL).expect("encode")).expect("JSON")
}

#[test]
fn gradient_masks_round_trip_as_version_1() {
    let locals = gradients();
    let text = locals.encode().expect("encode");
    assert_eq!(document(&locals)["v"], 1);
    assert_eq!(Locals::decode(text.as_bytes()), Ok(locals));
}

#[test]
fn the_stored_form_is_compact_and_leaves_out_zero_values() {
    let locals = Locals {
        masks: vec![linear()],
        spots: Vec::new(),
        removals: Vec::new(),
    };
    assert_eq!(
        locals.encode().expect("encode"),
        r#"{"masks":[{"invert":false,"on":true,"shape":{"from":[0,0],"to":[100000,0],"type":"linear"},"tone":{"exposure":-50}}],"v":1}"#
    );
    assert_eq!(Locals::default().encode().expect("encode"), r#"{"v":1}"#);
    assert_eq!(Locals::decode(br#"{"v":1}"#), Ok(Locals::default()));
}

#[test]
fn spots_and_brush_round_trip_for_a_build_that_draws_them() {
    let locals = everything();
    let value = document(&locals);
    assert_eq!(value["v"], 3);
    assert_eq!(
        value["masks"][2]["shape"]["strokes"][0]["points"],
        "10,20,5,-2,-100015,199982"
    );
    assert_eq!(read(&value, ALL), Ok(locals));

    let spots = Locals {
        masks: Vec::new(),
        spots: vec![spot(SpotMode::Clone)],
        removals: Vec::new(),
    };
    assert_eq!(spots.needed_version(), 2);
    assert_eq!(read(&document(&spots), 2), Ok(spots));
}

#[test]
fn brush_masks_are_stored_as_version_3_and_nothing_newer_is_read() {
    assert_eq!(NEWEST_LOCALS_VERSION, 10);
    let text = everything().encode().expect("encode");
    assert_eq!(document(&everything())["v"], 3);
    assert_eq!(Locals::decode(text.as_bytes()), Ok(everything()));
    assert_eq!(Locals::decode_for(text.as_bytes(), 2), Err(Unreadable));
    assert_eq!(everything().encode_for(2), Err(EncodeError::Unsupported(3)));
    assert_eq!(Locals::decode(br#"{"v":11}"#), Err(Unreadable));
}

#[test]
fn spots_are_stored_as_version_2_which_a_build_of_version_1_does_not_read() {
    let spots = Locals {
        masks: Vec::new(),
        spots: vec![spot(SpotMode::Heal)],
        removals: Vec::new(),
    };
    let text = spots.encode().expect("encode");
    assert_eq!(document(&spots)["v"], 2);
    assert_eq!(Locals::decode(text.as_bytes()), Ok(spots.clone()));
    assert_eq!(Locals::decode_for(text.as_bytes(), 1), Err(Unreadable));
    assert_eq!(spots.encode_for(1), Err(EncodeError::Unsupported(2)));
}

#[test]
fn a_version_below_what_the_content_needs_is_unreadable() {
    let mut value = document(&everything());
    value["v"] = json!(2);
    assert_eq!(read(&value, ALL), Err(Unreadable));
    value["v"] = json!(0);
    assert_eq!(read(&value, ALL), Err(Unreadable));
    value["v"] = json!(10);
    assert_eq!(read(&value, ALL), Err(Unreadable));
}

#[test]
fn anything_unknown_or_missing_makes_the_whole_content_unreadable() {
    let good = document(&everything());
    assert!(read(&good, ALL).is_ok());
    let objects = [
        "",
        "/masks/0",
        "/masks/0/shape",
        "/masks/0/tone",
        "/masks/1/shape",
        "/masks/2/shape",
        "/masks/2/shape/strokes/0",
        "/spots/0",
    ];
    for pointer in objects {
        let mut value = good.clone();
        value.pointer_mut(pointer).expect("object")["new"] = json!(1);
        assert_eq!(read(&value, ALL), Err(Unreadable), "unknown key in '{pointer}'");
    }
    let wrong = [
        ("/v", json!("1")),
        ("/masks", json!({})),
        ("/masks/0/on", json!(1)),
        ("/masks/0/shape/type", json!("subject")),
        ("/masks/0/shape/from", json!([1])),
        ("/masks/0/tone/exposure", json!(1.5)),
        ("/masks/2/shape/strokes/0/points", json!("")),
        ("/masks/2/shape/strokes/0/points", json!("1,2,3")),
        ("/masks/2/shape/strokes/0/points", json!("1,a")),
        ("/spots/0/mode", json!("fill")),
    ];
    for (pointer, replacement) in wrong {
        let mut value = good.clone();
        *value.pointer_mut(pointer).expect("value") = replacement;
        assert_eq!(read(&value, ALL), Err(Unreadable), "{pointer}");
    }
    for key in ["on", "invert", "shape", "tone"] {
        let mut value = good.clone();
        value["masks"][0].as_object_mut().expect("mask").remove(key);
        assert_eq!(read(&value, ALL), Err(Unreadable), "without {key}");
    }
    for bytes in [&b""[..], b"[]", b"{", br#"{"masks":[]}"#] {
        assert_eq!(Locals::decode(bytes), Err(Unreadable));
    }
}

#[test]
fn numbers_out_of_range_are_clamped() {
    let mut value = document(&everything());
    value["masks"][1]["shape"] = json!({"type": "radial", "center": [-200000, u64::MAX], "rx": 0,
        "ry": 400000, "angle": -20000, "feather": 101});
    value["masks"][1]["tone"] = json!({"exposure": 900, "saturation": -900});
    value["masks"][2]["shape"]["strokes"][0] = json!({"radius": 1, "hardness": -1, "flow": 0,
        "erase": true, "points": "300000,-300000,-1,1"});
    value["spots"][0]["radius"] = json!(9000);
    value["spots"][0]["opacity"] = json!(0);
    let locals = read(&value, ALL).expect("clamped");
    assert_eq!(
        locals.masks[1].shape,
        Shape::Radial {
            center: at(-100_000, 200_000),
            rx: 1,
            ry: 300_000,
            angle: -18_000,
            feather: 100,
        }
    );
    assert_eq!(locals.masks[1].tone.exposure, 200);
    assert_eq!(locals.masks[1].tone.saturation, -100);
    let Shape::Brush { strokes } = &locals.masks[2].shape else {
        panic!("brush");
    };
    assert_eq!(
        *strokes[0],
        Stroke {
            radius: 100,
            hardness: 0,
            flow: 1,
            erase: true,
            points: vec![at(200_000, -100_000), at(199_999, -99_999)],
        }
    );
    assert_eq!((locals.spots[0].radius, locals.spots[0].opacity), (3_000, 1));
}

/// Checks the stored numbers themselves: the reader clamps too and would hide a writer that does not.
#[test]
fn the_writer_clamps_too() {
    let far = at(i32::MIN, i32::MAX);
    let tone = MaskTone {
        exposure: 900,
        temperature: -900,
        contrast: 500,
        ..MaskTone::default()
    };
    let radial = Shape::Radial {
        center: far,
        rx: 0,
        ry: i32::MAX,
        angle: i32::MIN,
        feather: 101,
    };
    let painted = Arc::new(Stroke {
        radius: 1,
        hardness: -1,
        flow: 0,
        erase: false,
        points: vec![at(300_000, -300_000), at(0, 0)],
    });
    let locals = Locals {
        masks: vec![
            mask(Shape::Linear { from: far, to: far }, tone),
            mask(radial, MaskTone::default()),
            brush(vec![painted]),
        ],
        spots: vec![Spot {
            mode: SpotMode::Heal,
            target: far,
            source: far,
            radius: i32::MAX,
            feather: -1,
            opacity: 0,
        }],
        removals: Vec::new(),
    };
    let value = document(&locals);
    let stored = json!([-100_000, 200_000]);
    assert_eq!(
        value["masks"][0]["shape"],
        json!({"type": "linear", "from": stored, "to": stored})
    );
    assert_eq!(
        value["masks"][0]["tone"],
        json!({"exposure": 200, "temperature": -100, "contrast": 100})
    );
    assert_eq!(
        value["masks"][1]["shape"],
        json!({"type": "radial", "center": stored, "rx": 1, "ry": 300_000, "angle": -18_000, "feather": 100})
    );
    // The differences are taken between the clamped points.
    assert_eq!(
        value["masks"][2]["shape"]["strokes"][0],
        json!({"radius": 100, "hardness": 0, "flow": 1, "erase": false,
            "points": "200000,-100000,-200000,100000"})
    );
    assert_eq!(
        value["spots"][0],
        json!({"mode": "heal", "target": stored, "source": stored, "radius": 3_000, "feather": 0, "opacity": 1})
    );
}

/// Text as a build has stored it: a renamed key or a changed order of the tone values must not pass unseen.
#[test]
fn stored_text_keeps_its_meaning() {
    let radial = br#"{"v":1,"masks":[{"on":true,"invert":false,
        "shape":{"type":"radial","center":[11,12],"rx":13,"ry":14,"angle":15,"feather":16},
        "tone":{"exposure":1,"temperature":2,"tint":3,"contrast":4,"highlights":5,"shadows":6,
            "whites":7,"blacks":8,"saturation":9}}]}"#;
    let expected = Locals {
        masks: vec![mask(
            Shape::Radial {
                center: at(11, 12),
                rx: 13,
                ry: 14,
                angle: 15,
                feather: 16,
            },
            MaskTone {
                exposure: 1,
                temperature: 2,
                tint: 3,
                contrast: 4,
                highlights: 5,
                shadows: 6,
                whites: 7,
                blacks: 8,
                saturation: 9,
                ..MaskTone::default()
            },
        )],
        spots: Vec::new(),
        removals: Vec::new(),
    };
    assert_eq!(Locals::decode(radial), Ok(expected));

    let later = br#"{"v":3,
        "masks":[{"on":false,"invert":true,"tone":{},"shape":{"type":"brush","strokes":[
            {"radius":500,"hardness":20,"flow":30,"erase":true,"points":"10,20,5,-2"}]}}],
        "spots":[
            {"mode":"heal","target":[1,2],"source":[3,4],"radius":250,"feather":35,"opacity":45},
            {"mode":"clone","target":[5,6],"source":[7,8],"radius":260,"feather":36,"opacity":46}]}"#;
    let expected = Locals {
        masks: vec![Arc::new(Mask {
            on: false,
            invert: true,
            shape: Shape::Brush {
                strokes: vec![Arc::new(Stroke {
                    radius: 500,
                    hardness: 20,
                    flow: 30,
                    erase: true,
                    points: vec![at(10, 20), at(15, 18)],
                })],
            },
            range: None,
            tone: MaskTone::default(),
        })],
        spots: vec![
            Spot {
                mode: SpotMode::Heal,
                target: at(1, 2),
                source: at(3, 4),
                radius: 250,
                feather: 35,
                opacity: 45,
            },
            Spot {
                mode: SpotMode::Clone,
                target: at(5, 6),
                source: at(7, 8),
                radius: 260,
                feather: 36,
                opacity: 46,
            },
        ],
        removals: Vec::new(),
    };
    assert_eq!(Locals::decode_for(later, ALL), Ok(expected));
}

#[test]
fn masks_spots_and_points_over_a_limit_are_refused_not_trimmed() {
    let mut locals = Locals {
        masks: vec![linear(); MAX_MASKS],
        spots: vec![spot(SpotMode::Heal); MAX_SPOTS],
        removals: Vec::new(),
    };
    let full = document(&locals);
    assert!(read(&full, ALL).is_ok());
    for key in ["masks", "spots"] {
        let mut value = full.clone();
        let items = value[key].as_array_mut().expect("list");
        items.push(items[0].clone());
        assert_eq!(read(&value, ALL), Err(Unreadable), "{key}");
    }
    locals.masks.push(linear());
    assert_eq!(locals.encode_for(ALL), Err(EncodeError::TooManyMasks));
    locals.masks.pop();
    locals.spots.push(spot(SpotMode::Heal));
    assert_eq!(locals.encode_for(ALL), Err(EncodeError::TooManySpots));

    // The points of all masks count together.
    let half = vec![at(0, 0); MAX_BRUSH_POINTS / 2];
    let mut painted = Locals {
        masks: vec![brush(vec![stroke(half.clone())]), brush(vec![stroke(half)])],
        spots: Vec::new(),
        removals: Vec::new(),
    };
    let mut value = document(&painted);
    assert!(read(&value, ALL).is_ok());
    let points = &mut value["masks"][1]["shape"]["strokes"][0]["points"];
    *points = json!(format!("{},0,0", points.as_str().expect("points")));
    assert_eq!(read(&value, ALL), Err(Unreadable));
    painted.masks.push(brush(vec![stroke(vec![at(0, 0)])]));
    assert_eq!(painted.encode_for(ALL), Err(EncodeError::TooManyPoints));

    let empty = Locals {
        masks: vec![brush(vec![stroke(Vec::new())])],
        spots: Vec::new(),
        removals: Vec::new(),
    };
    assert_eq!(empty.encode_for(ALL), Err(EncodeError::EmptyStroke));
}

#[test]
fn only_more_than_64_spots_need_version_7() {
    let many = |count: usize| Locals {
        masks: Vec::new(),
        spots: vec![spot(SpotMode::Heal); count],
        removals: Vec::new(),
    };
    let one = r#"{"feather":25,"mode":"heal","opacity":100,"radius":1000,"source":[3,4],"target":[1,2]}"#;
    let text = many(64).encode().expect("encode");
    assert_eq!(text, format!(r#"{{"spots":[{}],"v":2}}"#, [one; 64].join(",")));
    assert_eq!(Locals::decode_for(text.as_bytes(), 2), Ok(many(64)));

    assert_eq!(many(65).needed_version(), 7);
    assert_eq!(many(65).encode_for(6), Err(EncodeError::Unsupported(7)));
    let mut value = document(&many(65));
    assert_eq!(value["v"], 7);
    value["v"] = json!(6);
    assert_eq!(read(&value, ALL), Err(Unreadable));

    assert_eq!(MAX_SPOTS, 256);
    let full = many(MAX_SPOTS).encode().expect("encode");
    assert!(full.len() < MAX_LOCALS_BYTES);
    assert_eq!(Locals::decode(full.as_bytes()), Ok(many(MAX_SPOTS)));
    assert_eq!(many(257).encode(), Err(EncodeError::TooManySpots));
}

#[test]
fn content_over_the_size_limit_is_refused() {
    // Within the point limit, but every stroke brings its own keys.
    let locals = Locals {
        masks: vec![brush(vec![stroke(vec![at(1, 1)]); MAX_BRUSH_POINTS])],
        spots: Vec::new(),
        removals: Vec::new(),
    };
    assert_eq!(locals.encode_for(ALL), Err(EncodeError::TooLarge));

    let mut padded = gradients().encode().expect("encode").into_bytes();
    padded.resize(MAX_LOCALS_BYTES, b' ');
    assert_eq!(Locals::decode(&padded), Ok(gradients()));
    padded.push(b' ');
    assert_eq!(Locals::decode(&padded), Err(Unreadable));
}

#[test]
fn sharpness_noise_and_local_contrast_of_a_mask_need_version_4() {
    let radial = Shape::Radial {
        center: Point { x: 50_000, y: 50_000 },
        rx: 10_000,
        ry: 10_000,
        angle: 0,
        feather: 0,
    };
    let one = |tone: MaskTone| Locals {
        masks: vec![mask(radial.clone(), tone)],
        spots: Vec::new(),
        removals: Vec::new(),
    };
    let sharpness = MaskTone {
        sharpness: -250,
        ..MaskTone::default()
    };
    let noise = MaskTone {
        noise: 40,
        ..MaskTone::default()
    };
    let clarity = MaskTone {
        clarity: 7,
        ..MaskTone::default()
    };
    for (tone, key, stored) in [
        (sharpness, "sharpness", -100),
        (noise, "noise", 40),
        (clarity, "clarity", 7),
    ] {
        let locals = one(tone);
        assert_eq!(locals.needed_version(), 4, "{key}");
        let value = document(&locals);
        assert_eq!(value["v"], 4);
        assert_eq!(value["masks"][0]["tone"], json!({ key: stored }));
        assert_eq!(locals.encode_for(3), Err(EncodeError::Unsupported(4)));
        let text = locals.encode().expect("encode");
        assert_eq!(Locals::decode_for(text.as_bytes(), 3), Err(Unreadable));
        let back = Locals::decode(text.as_bytes()).expect("decode");
        assert_eq!(back.encode().expect("encode"), text);
    }
    // The keys under an earlier number: a build of that number would not have known them.
    let early = one(noise).encode().expect("encode").replace("\"v\":4", "\"v\":3");
    assert_eq!(Locals::decode(early.as_bytes()), Err(Unreadable));
    // Without them nothing changes about the stored form.
    assert_eq!(one(MaskTone::default()).needed_version(), 1);
}

#[test]
fn surface_detail_of_a_mask_needs_version_8() {
    let one = |tone: MaskTone| Locals {
        masks: vec![mask(
            Shape::Brush {
                strokes: vec![stroke(vec![at(1, 2)])],
            },
            tone,
        )],
        spots: Vec::new(),
        removals: Vec::new(),
    };
    let softened = one(MaskTone {
        texture: -250,
        ..MaskTone::default()
    });
    assert_eq!(softened.needed_version(), 8);
    let value = document(&softened);
    assert_eq!(value["v"], 8);
    assert_eq!(value["masks"][0]["tone"], json!({"texture": -100}));
    assert_eq!(softened.encode_for(7), Err(EncodeError::Unsupported(8)));
    let text = softened.encode().expect("encode");
    assert_eq!(Locals::decode_for(text.as_bytes(), 7), Err(Unreadable));
    let back = Locals::decode(text.as_bytes()).expect("decode");
    assert_eq!(back.masks[0].tone.texture, -100);
    assert_eq!(back.encode().expect("encode"), text);
    // Under the number of an earlier version, whose build would not have known the key.
    let early = text.replace("\"v\":8", "\"v\":7");
    assert_eq!(Locals::decode(early.as_bytes()), Err(Unreadable));
    // Without it the content keeps its version and its bytes.
    assert_eq!(
        one(MaskTone::default()).encode().expect("encode"),
        r#"{"masks":[{"invert":false,"on":true,"shape":{"strokes":[{"erase":false,"flow":100,"hardness":50,"points":"1,2","radius":1000}],"type":"brush"},"tone":{}}],"v":3}"#
    );
}
