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
            ..DevelopTone::default()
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
            ..DevelopTone::default()
        };
        assert_eq!(tone, expected);
    }
    let low = Geometry {
        turns: i32::MIN,
        straighten: i32::MIN,
        ..Geometry::default()
    };
    let high = Geometry {
        turns: i32::MAX,
        straighten: i32::MAX,
        ..Geometry::default()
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
            ..Geometry::default()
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
            ..Geometry::default()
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

/// A picture whose pixel `(x, y)` is `paint(x, y)`.
fn picture(width: i32, height: i32, layout: PixelLayout, paint: impl Fn(i32, i32) -> [u8; 4]) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, layout).expect("allocate");
    for y in 0..height {
        let row = buffer.get_row_mut(y).expect("row");
        for (x, pixel) in (0..width).zip(row.chunks_exact_mut(4)) {
            pixel.copy_from_slice(&paint(x, y));
        }
    }
    buffer
}

fn pixel(buffer: &PixelBuffer, x: i32, y: i32) -> [u8; 4] {
    let at = usize::try_from(x).expect("x") * 4;
    buffer.get_row(y).expect("row")[at..at + 4].try_into().expect("pixel")
}

fn shaped(source: &PixelBuffer, turns: i32, straighten: i32, crop: Option<CropRecipe>) -> PixelBuffer {
    let look = Look {
        geometry: Geometry {
            turns,
            straighten,
            ..Geometry::default()
        },
        crop,
        ..Look::default()
    };
    render_look(source, &look).expect("render").expect("a new picture")
}

fn assert_same(actual: &PixelBuffer, expected: &PixelBuffer, case: &str) {
    assert_eq!(
        (actual.width(), actual.height()),
        (expected.width(), expected.height()),
        "{case}"
    );
    // Not `assert_eq!` on the bytes: a failure could print megabytes.
    assert!(
        actual.bytes().expect("bytes") == expected.bytes().expect("bytes"),
        "{case}"
    );
}

#[test]
fn four_turns_of_the_pixels_give_the_original_bytes() {
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let source = picture(70, 45, layout, |x, y| [x as u8, y as u8, (x * y) as u8, (x + y) as u8]);
        let mut turned = shaped(&source, 1, 0, None);
        assert_eq!((turned.width(), turned.height()), (45, 70));
        for _ in 0..3 {
            turned = shaped(&turned, 1, 0, None);
        }
        assert_same(&turned, &source, "four turns");
    }
}

/// Large enough for several threads; EXIF orientations 6, 3 and 8 are one, two and three turns clockwise.
#[test]
fn a_quarter_turn_of_a_large_picture_turns_clockwise() {
    for (turns, orientation) in [(1, 6), (2, 3), (3, 8)] {
        let expected = apply_orientation(patterned(1200, 900), orientation).expect("turn");
        assert_same(
            &shaped(&patterned(1200, 900), turns, 0, None),
            &expected,
            "quarter turn",
        );
    }
}

#[test]
fn a_look_has_the_size_of_the_rendered_picture() {
    let crop = CropRecipe {
        ratio_width: 3,
        ratio_height: 2,
        size: 700,
        offset_x: 1000,
        offset_y: -1000,
    };
    for (width, height) in [(64, 48), (3, 50), (50, 1), (1, 1)] {
        let source = patterned(width, height);
        for straighten in [-STRAIGHTEN_LIMIT, -700, -1, 0, 1, 250, STRAIGHTEN_LIMIT] {
            for turns in 0..4 {
                for crop in [None, Some(crop)] {
                    let look = Look {
                        geometry: Geometry {
                            turns,
                            straighten,
                            ..Geometry::default()
                        },
                        crop,
                        ..Look::default()
                    };
                    let actual = render_look(&source, &look)
                        .expect("render")
                        .map_or((width, height), |buffer| (buffer.width(), buffer.height()));
                    assert_eq!(
                        look.size(width, height),
                        actual,
                        "{width}x{height} {turns} {straighten} {crop:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn a_straightened_picture_is_the_largest_of_the_same_ratio_inside_the_turned_photo() {
    assert_eq!(straightened_size(6000, 4000, 100), (5847, 3898));
    assert_eq!(straightened_size(4000, 6000, -STRAIGHTEN_LIMIT), (2953, 4430));
    assert_eq!(straightened_size(64, 48, i32::MAX), (48, 36));
    assert_eq!(straightened_size(0, 48, 100), (0, 48));
}

#[test]
fn one_colour_stays_one_colour() {
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let colour = [40, 70, 100, 128];
        let source = picture(97, 61, layout, |_, _| colour);
        for straighten in [-STRAIGHTEN_LIMIT, -333, 1, 100, STRAIGHTEN_LIMIT] {
            for turns in 0..4 {
                let result = shaped(&source, turns, straighten, None);
                let bytes = result.bytes().expect("bytes");
                assert!(bytes.chunks_exact(4).all(|p| p == colour), "{turns} {straighten}");
            }
        }
    }
}

/// A cubic reproduces a linear ramp, so each pixel tells the position it was sampled at: clockwise by the angle, about the
/// middle.
#[test]
fn a_straightened_pixel_is_taken_from_the_photo_turned_back_about_its_middle() {
    let (width, height) = (60, 40);
    // Four levels a pixel: the nearest source pixel would be up to two levels off.
    let source = picture(width, height, PixelLayout::Bgr32, |x, y| {
        [(4 * x) as u8, (4 * y) as u8, 0, 255]
    });
    for straighten in [700, -700] {
        let result = shaped(&source, 0, straighten, None);
        let (sin, cos) = (f64::from(straighten) / 100.0).to_radians().sin_cos();
        let mut checked = 0;
        for y in 0..result.height() {
            for x in 0..result.width() {
                let across = f64::from(x) + 0.5 - f64::from(result.width()) / 2.0;
                let down = f64::from(y) + 0.5 - f64::from(result.height()) / 2.0;
                let from_x = across * cos + down * sin + f64::from(width) / 2.0 - 0.5;
                let from_y = down * cos - across * sin + f64::from(height) / 2.0 - 0.5;
                // Nearer the edge a tap is repeated and the ramp bends.
                if !(1.0..f64::from(width - 2)).contains(&from_x) || !(1.0..f64::from(height - 2)).contains(&from_y) {
                    continue;
                }
                let [blue, green, ..] = pixel(&result, x, y);
                assert!(
                    (f64::from(blue) - 4.0 * from_x).abs() <= 0.51 && (f64::from(green) - 4.0 * from_y).abs() <= 0.51,
                    "{straighten} ({x}, {y}): {blue}, {green} for {from_x}, {from_y}"
                );
                checked += 1;
            }
        }
        assert!(checked > result.width() * result.height() / 2);
    }
}

#[test]
fn a_one_pixel_line_keeps_its_contrast_at_one_degree() {
    let level = |on: bool| if on { [255, 255, 255, 255] } else { [0, 0, 0, 255] };
    let flat = picture(300, 200, PixelLayout::Bgr32, |_, y| level(y == 100));
    let upright = picture(300, 200, PixelLayout::Bgr32, |x, _| level(x == 150));
    for straighten in [100, -100] {
        let result = shaped(&flat, 0, straighten, None);
        for x in 0..result.width() {
            let most = (0..result.height()).map(|y| pixel(&result, x, y)[0]).max();
            // 55 % of 255 is 140.25.
            assert!(most >= Some(141), "{straighten} column {x}: {most:?}");
        }
        let result = shaped(&upright, 0, straighten, None);
        for y in 0..result.height() {
            let most = (0..result.width()).map(|x| pixel(&result, x, y)[0]).max();
            assert!(most >= Some(141), "{straighten} row {y}: {most:?}");
        }
    }
}

/// Pseudo-random bytes, the hardest picture for a cubic: neighbours differ by up to 255.
fn noise(width: i32, height: i32, layout: PixelLayout) -> PixelBuffer {
    let mut state = 0x2545_F491u32;
    let mut buffer = PixelBuffer::allocate(width, height, layout).expect("allocate");
    for pixel in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4) {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        pixel.copy_from_slice(&state.to_le_bytes());
        if layout == PixelLayout::Pbgra32 {
            let alpha = pixel[3];
            for colour in &mut pixel[..3] {
                *colour = (*colour).min(alpha);
            }
        }
    }
    buffer
}

/// The Catmull-Rom sample of `source` at `(x, y)` in `f64`, one tap at a time, edges repeated.
fn exact_sample(source: &PixelBuffer, x: f64, y: f64) -> [u8; 4] {
    let weights = |t: f64| {
        let (t2, t3) = (t * t, t * t * t);
        [
            0.5 * (-t3 + 2.0 * t2 - t),
            0.5 * (3.0 * t3 - 5.0 * t2 + 2.0),
            0.5 * (-3.0 * t3 + 4.0 * t2 + t),
            0.5 * (t3 - t2),
        ]
    };
    let mut sum = [0.0f64; 4];
    for (row, down) in (-1..).zip(weights(y - y.floor())) {
        for (column, across) in (-1..).zip(weights(x - x.floor())) {
            let tap = pixel(
                source,
                (x.floor() as i32 + column).clamp(0, source.width() - 1),
                (y.floor() as i32 + row).clamp(0, source.height() - 1),
            );
            for (total, value) in sum.iter_mut().zip(tap) {
                *total += down * across * f64::from(value);
            }
        }
    }
    let mut result = sum.map(|value| value.round().clamp(0.0, 255.0) as u8);
    if source.layout() == PixelLayout::Pbgra32 {
        for channel in 0..3 {
            result[channel] = result[channel].min(result[3]);
        }
    }
    result
}

/// The renderer takes its weights from a table: each channel stays within one level of the cubic at the exact position.
#[test]
fn a_straightened_channel_is_within_one_level_of_the_exact_cubic() {
    let (width, height) = (131, 87);
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let source = noise(width, height, layout);
        for straighten in [-STRAIGHTEN_LIMIT, -333, -1, 1, 45, 700, STRAIGHTEN_LIMIT] {
            let result = shaped(&source, 0, straighten, None);
            let (sin, cos) = (f64::from(straighten) / 100.0).to_radians().sin_cos();
            for y in 0..result.height() {
                for x in 0..result.width() {
                    let across = f64::from(x) + 0.5 - f64::from(result.width()) / 2.0;
                    let down = f64::from(y) + 0.5 - f64::from(result.height()) / 2.0;
                    let expected = exact_sample(
                        &source,
                        across * cos + down * sin + f64::from(width) / 2.0 - 0.5,
                        down * cos - across * sin + f64::from(height) / 2.0 - 0.5,
                    );
                    let actual = pixel(&result, x, y);
                    assert!(
                        actual.iter().zip(expected).all(|(&a, e)| a.abs_diff(e) <= 1),
                        "{layout:?} {straighten} ({x}, {y}): {actual:?} for {expected:?}"
                    );
                }
            }
        }
    }
}

/// The paint of a shaped picture is made run by run; it must be the paint of the finished shape.
#[test]
fn a_shaped_and_painted_picture_is_the_shaped_picture_painted() {
    let paint = Look {
        tone: ToneRecipe {
            exposure: 50,
            contrast: 30,
            ..ToneRecipe::default()
        },
        develop: DevelopTone {
            shadows: 40,
            vibrance: 30,
            saturation: 10,
            ..DevelopTone::default()
        },
        ..Look::default()
    };
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let source = noise(1600, 1200, layout);
        for (turns, straighten) in [(1, 0), (0, 120), (3, -700)] {
            let geometry = Geometry {
                turns,
                straighten,
                ..Geometry::default()
            };
            let actual = render_look(
                &source,
                &Look {
                    geometry,
                    ..paint.clone()
                },
            )
            .expect("render")
            .expect("a new picture");
            let expected = render_look(&shaped(&source, turns, straighten, None), &paint)
                .expect("render")
                .expect("a new picture");
            assert!(i64::from(actual.width()) * i64::from(actual.height()) > PARALLEL_MIN_PIXELS);
            assert_same(&actual, &expected, "painted shape");
        }
    }
}

/// The cubic overshoots colour and alpha by different amounts.
#[test]
fn a_straightened_colour_never_exceeds_its_alpha() {
    let source = picture(40, 30, PixelLayout::Pbgra32, |x, y| {
        if (x / 3 + y / 3) % 2 == 0 {
            [0, 0, 0, 255]
        } else {
            [128, 128, 128, 128]
        }
    });
    let result = shaped(&source, 0, 700, None);
    for p in result.bytes().expect("bytes").chunks_exact(4) {
        assert!(p[0] <= p[3] && p[1] <= p[3] && p[2] <= p[3], "{p:?}");
    }
}

/// The small crop is made by one thread, the whole picture by several.
#[test]
fn a_crop_of_a_straightened_picture_is_that_part_of_it_whatever_the_size() {
    let source = patterned(1600, 900);
    let whole = shaped(&source, 0, 250, None);
    assert!(i64::from(whole.width()) * i64::from(whole.height()) > PARALLEL_MIN_PIXELS);
    let crop = CropRecipe {
        size: 300,
        offset_x: 400,
        offset_y: -600,
        ..CropRecipe::default()
    };
    let rect = crop.rect(whole.width(), whole.height());
    assert_same(&shaped(&source, 0, 250, Some(crop)), &cut(&whole, rect), "crop");
    let turned = apply_orientation(cut(&whole, rect), 6).expect("turn");
    assert_same(&shaped(&source, 1, 250, Some(crop)), &turned, "turned crop");
}

#[test]
fn the_smallest_and_the_largest_sizes_do_not_panic() {
    for (width, height) in [(i32::MAX, i32::MAX), (i32::MAX, 1), (1, i32::MAX), (1, 1)] {
        for straighten in [i32::MIN, -1, 1, i32::MAX] {
            let (across, down) = straightened_size(width, height, straighten);
            assert!(
                (1..=width).contains(&across) && (1..=height).contains(&down),
                "{width}x{height} {straighten}: {across}x{down}"
            );
            let look = Look {
                geometry: Geometry {
                    turns: 1,
                    straighten,
                    ..Geometry::default()
                },
                ..Look::default()
            };
            assert_eq!(look.size(width, height), (down, across));
        }
    }
    for (width, height) in [(1, 1), (1, 500), (500, 1)] {
        let source = patterned(width, height);
        for straighten in [-STRAIGHTEN_LIMIT, 0, STRAIGHTEN_LIMIT] {
            let result = shaped(&source, 1, straighten, None);
            assert!(result.width() >= 1 && result.height() >= 1);
        }
    }
}
