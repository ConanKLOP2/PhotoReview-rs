//! Quarter turns and straighten (Rust-only).

use pr_imaging::develop::geometry::straightened_size;
use pr_imaging::develop::render::{PARALLEL_MIN_PIXELS, render_look, render_tone};
use pr_imaging::develop::{CropRecipe, CropRect, DevelopTone, Geometry, Look, STRAIGHTEN_LIMIT, ToneRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelLayout, apply_orientation};

fn patterned(width: i32, height: i32) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    for (at, byte) in buffer.bytes_mut().expect("bytes").iter_mut().enumerate() {
        *byte = u8::try_from(at % 251).expect("byte");
    }
    buffer
}

/// The pixels of `area` as a picture of their own.
fn cut(src: &PixelBuffer, area: CropRect) -> PixelBuffer {
    let mut out = PixelBuffer::allocate(area.width, area.height, src.layout()).expect("allocate");
    let left = usize::try_from(area.x).expect("x") * 4;
    for y in 0..area.height {
        let row = out.get_row_mut(y).expect("row");
        let from = &src.get_row(area.y + y).expect("source row")[left..left + row.len()];
        row.copy_from_slice(from);
    }
    out
}

#[test]
fn light_colour_and_geometry_values_are_clamped_at_the_ends_of_i32() {
    for (value, limit) in [(i32::MIN, -100), (i32::MAX, 100)] {
        let tone = DevelopTone {
            highlights: value,
            shadows: value,
            whites: value,
            blacks: value,
            vibrance: value,
            saturation: value,
            curve: [value; 3],
        }
        .clamped();
        let expected = DevelopTone {
            highlights: limit,
            shadows: limit,
            whites: limit,
            blacks: limit,
            vibrance: limit,
            saturation: limit,
            curve: [limit; 3],
        };
        assert_eq!(tone, expected);
    }
    let low = Geometry {
        turns: i32::MIN,
        straighten: i32::MIN,
    };
    let high = Geometry {
        turns: i32::MAX,
        straighten: i32::MAX,
    };
    assert_eq!((low.clamped().turns, low.clamped().straighten), (0, -STRAIGHTEN_LIMIT));
    assert_eq!((high.clamped().turns, high.clamped().straighten), (3, STRAIGHTEN_LIMIT));
}

#[test]
fn four_quarter_turns_are_no_turn() {
    let crop = CropRecipe {
        ratio_width: 3,
        ratio_height: 2,
        size: 640,
        offset_x: 250,
        offset_y: -700,
    };
    assert_eq!(crop.turned(1).turned(1).turned(1).turned(1), crop);
    assert_eq!(crop.turned(4), crop);
    assert_eq!(crop.turned(-1), crop.turned(3));
    let rect = CropRect {
        x: 1,
        y: 2,
        width: 5,
        height: 3,
    };
    assert_eq!(rect.turned(13, 9, 4), rect);
}

#[test]
fn a_turned_rectangle_keeps_the_same_pixels() {
    let rect = CropRect {
        x: 2,
        y: 1,
        width: 5,
        height: 3,
    };
    // EXIF orientations 6, 3 and 8 are one, two and three quarter turns clockwise.
    for (turns, orientation) in [(1, 6), (2, 3), (3, 8)] {
        let turned = apply_orientation(patterned(13, 9), orientation).expect("turn");
        let expected = apply_orientation(cut(&patterned(13, 9), rect), orientation).expect("turn the part");
        let actual = cut(&turned, rect.turned(13, 9, turns));
        assert_eq!((actual.width(), actual.height()), (expected.width(), expected.height()));
        assert_eq!(
            actual.bytes().expect("bytes"),
            expected.bytes().expect("bytes"),
            "{turns}"
        );
    }
}

#[test]
fn a_turned_crop_keeps_the_same_part_of_the_turned_photo() {
    let crop = CropRecipe {
        ratio_width: 3,
        ratio_height: 2,
        size: 500,
        offset_x: 1000,
        offset_y: -500,
    };
    for turns in 0..4 {
        let (width, height) = if turns % 2 == 0 { (600, 400) } else { (400, 600) };
        let expected = crop.rect(600, 400).turned(600, 400, turns);
        let actual = crop.turned(turns).rect(width, height);
        assert_eq!(
            (actual.width, actual.height),
            (expected.width, expected.height),
            "{turns}"
        );
        assert!(
            (actual.x - expected.x).abs() <= 1 && (actual.y - expected.y).abs() <= 1,
            "{turns}: {actual:?} for {expected:?}"
        );
    }
}

#[test]
fn a_neutral_geometry_is_skipped() {
    let source = patterned(8, 6);
    let look = Look {
        geometry: Geometry {
            turns: 4,
            straighten: 0,
        },
        ..Look::default()
    };
    assert!(!look.reshapes());
    assert_eq!(look.size(8, 6), (8, 6));
    assert_eq!(straightened_size(8, 6, 0), (8, 6));
    assert!(render_look(&source, &look).expect("render").is_none());
}

/// One colour in a square, so a quarter turn moves no pixel and only the paint of a shaped picture is seen.
#[test]
fn a_turned_picture_is_toned() {
    let side = 1025;
    assert!(i64::from(side) * i64::from(side) > PARALLEL_MIN_PIXELS);
    let mut source = PixelBuffer::allocate(side, side, PixelLayout::Pbgra32).expect("allocate");
    for pixel in source.bytes_mut().expect("bytes").chunks_exact_mut(4) {
        pixel.copy_from_slice(&[40, 70, 100, 128]);
    }
    let tone = ToneRecipe {
        exposure: 50,
        temperature: 20,
        tint: -10,
        contrast: 30,
    };
    let look = Look {
        tone,
        geometry: Geometry {
            turns: 1,
            straighten: 0,
        },
        ..Look::default()
    };

    let turned = render_look(&source, &look).expect("render").expect("a new picture");
    let toned = render_tone(&source, &tone).expect("tone").expect("a new picture");

    assert_ne!(toned.bytes().expect("bytes"), source.bytes().expect("bytes"));
    assert_eq!((turned.width(), turned.height()), (side, side));
    // Not `assert_eq!`: a failure would print megabytes.
    assert!(turned.bytes().expect("bytes") == toned.bytes().expect("bytes"));
}
