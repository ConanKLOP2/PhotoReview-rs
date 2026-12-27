//! The masks of `pr_imaging::develop` (Rust-only feature): there is no C# test to port.

use std::sync::Arc;

use pr_core::edit::local::{
    LOCAL_FEATHER_MAX, LOCALS_SCALE, MASK_ANGLE_LIMIT, MASK_RADIUS_MAX, Mask, MaskTone, Point, Shape, Stroke,
};
use pr_imaging::develop::color::ColorTable;
use pr_imaging::develop::lut::ToneLut;
use pr_imaging::develop::mask::{BrushRaster, LocalTable, MaskStage, MaskWeight, RASTER_CACHE_BYTES, keeps_point};
use pr_imaging::develop::render::{render_look, render_look_local};
use pr_imaging::develop::wide::{LocalStage, WIDE_MAX, WIDE_WHITE, WideLut, wide_of};
use pr_imaging::develop::{DevelopTone, Look, ToneRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

fn point(x: i32, y: i32) -> Point {
    Point { x, y }
}

/// Weight 1 everywhere: a mask without any length, inverted.
fn everywhere(tone: MaskTone) -> Arc<Mask> {
    Arc::new(Mask {
        on: true,
        invert: true,
        shape: Shape::Linear {
            from: point(0, 0),
            to: point(0, 0),
        },
        range: None,
        tone,
    })
}

fn exposure(value: i32) -> MaskTone {
    MaskTone {
        exposure: value,
        ..MaskTone::default()
    }
}

fn table(tone: MaskTone) -> LocalTable {
    LocalTable::of(tone).expect("allocate").expect("a table")
}

fn exposed_look(value: i32) -> WideLut {
    let tone = ToneRecipe {
        exposure: value,
        ..ToneRecipe::default()
    };
    WideLut::from_look(&tone, &DevelopTone::default())
}

#[track_caller]
fn assert_weight(weight: &MaskWeight, x: f64, y: f64, expected: f64) {
    let actual = weight.at(x, y);
    assert!((actual - expected).abs() < 1e-9, "({x}, {y}): {actual} != {expected}");
}

#[test]
fn a_linear_mask_falls_smoothly_from_its_first_point_to_its_second() {
    // From the pixel position -0.5 to 99.5: 100 pixels.
    let shape = Shape::Linear {
        from: point(0, 0),
        to: point(50_000, 0),
    };
    let weight = MaskWeight::of(&shape, false, 200, 100).expect("allocate");
    let inverted = MaskWeight::of(&shape, true, 200, 100).expect("allocate");
    for (at, expected) in [
        (-10.0, 1.0),
        (0.0, 1.0),
        (25.0, 0.84375),
        (50.0, 0.5),
        (100.0, 0.0),
        (150.0, 0.0),
    ] {
        assert_weight(&weight, at - 0.5, 7.0, expected);
        assert_weight(&inverted, at - 0.5, 7.0, 1.0 - expected);
    }
    let nothing = Shape::Linear {
        from: point(10_000, 10_000),
        to: point(10_000, 10_000),
    };
    let nothing = MaskWeight::of(&nothing, false, 200, 100).expect("allocate");
    assert_weight(&nothing, 19.5, 9.5, 0.0);
    assert_weight(&nothing, 150.0, 80.0, 0.0);
}

/// The weight of a radial mask with `hypot` asked at every place.
fn radial_weight(shape: &Shape, (width, height): (i32, i32), (x, y): (f64, f64)) -> f64 {
    let Shape::Radial {
        center,
        rx,
        ry,
        angle,
        feather,
    } = shape
    else {
        panic!("a radial shape");
    };
    let pixels = |value: i32, side: f64| f64::from(value) * side / f64::from(LOCALS_SCALE);
    let (w, h) = (f64::from(width), f64::from(height));
    let radius = |value: i32| pixels(value.clamp(1, MASK_RADIUS_MAX), w.max(h));
    let angle = (f64::from((*angle).clamp(-MASK_ANGLE_LIMIT, MASK_ANGLE_LIMIT)) / 100.0).to_radians();
    let (sin, cos) = angle.sin_cos();
    let inner = 1.0 - f64::from((*feather).clamp(0, LOCAL_FEATHER_MAX)) / 100.0;
    let (dx, dy) = (x - (pixels(center.x, w) - 0.5), y - (pixels(center.y, h) - 0.5));
    let d = ((dx * cos + dy * sin) / radius(*rx)).hypot((dy * cos - dx * sin) / radius(*ry));
    if d >= 1.0 {
        0.0
    } else if d <= inner {
        1.0
    } else {
        let t = (d - inner) / (1.0 - inner);
        1.0 - t * t * (3.0 - 2.0 * t)
    }
}

#[test]
fn a_radial_mask_weighs_to_the_bit_what_the_distance_of_every_place_says() {
    let (width, height) = (640, 480);
    for (rx, ry, angle, feather) in [
        (20_000, 10_000, 0, 50),
        (7_000, 31_000, 3_700, 0),
        (45_000, 45_000, -12_300, 100),
        (12_345, 6_789, 9_000, 1),
        (1, 300_000, 18_000, 99),
    ] {
        let shape = Shape::Radial {
            center: point(43_210, 56_789),
            rx,
            ry,
            angle,
            feather,
        };
        let weight = MaskWeight::of(&shape, false, width, height).expect("allocate");
        let inverted = MaskWeight::of(&shape, true, width, height).expect("allocate");
        let mut places: Vec<(f64, f64)> = (0..60)
            .flat_map(|row| (0..80).map(move |column| (f64::from(column) * 8.3 - 10.0, f64::from(row) * 8.3 - 10.0)))
            .collect();
        // Places on and beside the edge and the start of the feather, all around.
        let long = f64::from(width.max(height));
        let across = f64::from(rx) * long / f64::from(LOCALS_SCALE);
        let down = f64::from(ry) * long / f64::from(LOCALS_SCALE);
        let centre = (
            f64::from(43_210) * f64::from(width) / f64::from(LOCALS_SCALE) - 0.5,
            f64::from(56_789) * f64::from(height) / f64::from(LOCALS_SCALE) - 0.5,
        );
        let (sin, cos) = (f64::from(angle) / 100.0).to_radians().sin_cos();
        let inner = 1.0 - f64::from(feather) / 100.0;
        for limit in [inner, 1.0] {
            for off in [-1e-5, -5e-7, -1e-7, -1e-12, 0.0, 1e-12, 1e-7, 5e-7, 1e-5] {
                for turn in 0..16 {
                    let (v, u) = (f64::from(turn) * std::f64::consts::PI / 8.0).sin_cos();
                    let (u, v) = (u * (limit + off) * across, v * (limit + off) * down);
                    places.push((centre.0 + u * cos - v * sin, centre.1 + u * sin + v * cos));
                }
            }
        }
        for &(x, y) in &places {
            let expected = radial_weight(&shape, (width, height), (x, y));
            let what = format!("{rx} x {ry}, {angle}, {feather} at ({x}, {y})");
            assert_eq!(weight.at(x, y).to_bits(), expected.to_bits(), "{what}");
            assert_eq!(
                inverted.at(x, y).to_bits(),
                (1.0 - expected).to_bits(),
                "{what}, inverted"
            );
        }
    }
}

#[test]
fn a_radial_mask_is_full_inside_its_feather_and_nothing_from_its_edge() {
    let radial = |ry: i32, angle: i32, feather: i32| {
        let shape = Shape::Radial {
            center: point(50_000, 50_000),
            rx: 10_000,
            ry,
            angle,
            feather,
        };
        MaskWeight::of(&shape, false, 1000, 1000).expect("allocate")
    };
    let soft = radial(10_000, 0, 50);
    for (distance, expected) in [(0.0, 1.0), (50.0, 1.0), (75.0, 0.5), (100.0, 0.0), (400.0, 0.0)] {
        assert_weight(&soft, 499.5 + distance, 499.5, expected);
    }
    let hard = radial(10_000, 0, 0);
    assert_weight(&hard, 499.5 + 99.0, 499.5, 1.0);
    assert_weight(&hard, 499.5 + 100.0, 499.5, 0.0);
    // Turned by a quarter, the radius of 100 pixels lies on the y axis and that of 50 on the x axis.
    let turned = radial(5_000, 9_000, 50);
    assert_weight(&turned, 499.5, 499.5 + 75.0, 0.5);
    assert_weight(&turned, 499.5 + 75.0, 499.5, 0.0);
    // A positive angle turns the x axis towards the y axis.
    let slanted = radial(2_000, 4_500, 0);
    assert_weight(&slanted, 499.5 + 50.0, 499.5 + 50.0, 1.0);
    assert_weight(&slanted, 499.5 + 50.0, 499.5 - 50.0, 0.0);
}

#[test]
fn a_mask_exposure_of_full_strength_is_the_global_exposure() {
    let tone = ToneRecipe {
        exposure: 100,
        ..ToneRecipe::default()
    };
    let expected = ToneLut::from_recipe(&tone);
    let neutral = exposed_look(0);
    let local = table(exposure(100));
    for value in 0..=u8::MAX {
        let out = neutral.apply(local.apply(1.0, [wide_of(value); 3]));
        let at = usize::from(value);
        for (actual, wanted) in out
            .iter()
            .zip([expected.blue[at], expected.green[at], expected.red[at]])
        {
            assert!(actual.abs_diff(wanted) <= 1, "{value}: {out:?} != {wanted}");
        }
        assert_eq!(local.apply(0.0, [wide_of(value); 3]), [wide_of(value); 3]);
    }
}

#[test]
fn what_a_mask_lifts_over_white_comes_back() {
    let up = table(exposure(100));
    let down = table(exposure(-100));
    let wide = exposed_look(100);
    for value in 0..=u8::MAX {
        let returned = wide.apply(down.apply(1.0, [wide_of(value); 3]));
        assert!(
            returned.iter().all(|byte| byte.abs_diff(value) <= 1),
            "{value}: {returned:?}"
        );
        let both = exposed_look(0).apply(down.apply(1.0, up.apply(1.0, [wide_of(value); 3])));
        assert!(both.iter().all(|byte| byte.abs_diff(value) <= 1), "{value}: {both:?}");
    }
    assert!(up.apply(1.0, [wide_of(230); 3])[0] > WIDE_WHITE);
}

#[test]
fn two_extreme_masks_never_fall() {
    let all = |end: i32| MaskTone {
        exposure: end * 2,
        temperature: end,
        tint: end,
        contrast: end,
        highlights: end,
        shadows: end,
        whites: end,
        blacks: end,
        ..MaskTone::default()
    };
    let crossed = MaskTone {
        exposure: 200,
        contrast: 100,
        highlights: -100,
        shadows: 100,
        whites: -100,
        blacks: 100,
        ..MaskTone::default()
    };
    let tones = [all(100), all(-100), crossed];
    let neutral = exposed_look(0);
    for first in tones {
        for second in tones {
            let (first_table, second_table) = (table(first), table(second));
            for strength in [0.37, 1.0] {
                let mut wide_before = [0u16; 3];
                let mut byte_before = [0u8; 3];
                for value in 0..=WIDE_MAX {
                    let wide = second_table.apply(strength, first_table.apply(strength, [value; 3]));
                    let byte = neutral.apply(wide);
                    assert!(
                        wide_before.iter().zip(wide).all(|(&low, high)| low <= high)
                            && byte_before.iter().zip(byte).all(|(&low, high)| low <= high),
                        "{value} at {strength}: {first:?} {second:?}"
                    );
                    (wide_before, byte_before) = (wide, byte);
                }
            }
        }
    }
}

#[test]
fn two_masks_without_contrast_give_flat_grey_not_a_negative() {
    let flat = MaskTone {
        contrast: -100,
        ..MaskTone::default()
    };
    let stage = MaskStage::new(&[everywhere(flat), everywhere(flat)], 100, 100).expect("allocate");
    let neutral = exposed_look(0);
    let grey = neutral.apply(stage.apply(3.0, 4.0, [0; 3]));
    assert!(grey.iter().all(|byte| (127..=128).contains(byte)), "{grey:?}");
    for value in 0..=u8::MAX {
        assert_eq!(
            neutral.apply(stage.apply(3.0, 4.0, [wide_of(value); 3])),
            grey,
            "{value}"
        );
    }
}

#[test]
fn a_mask_that_is_off_or_has_no_value_is_left_out() {
    let off = Arc::new(Mask {
        on: false,
        ..Mask::clone(&everywhere(exposure(100)))
    });
    let stage = MaskStage::new(&[off, everywhere(MaskTone::default())], 100, 100).expect("allocate");
    assert!(stage.is_empty());
    assert_eq!(stage.apply(1.0, 1.0, [5000; 3]), [5000; 3]);
    assert_eq!(stage.saturation_at(30, 1.0, 1.0), 30);
    assert_eq!(LocalTable::of(MaskTone::default()).expect("allocate"), None);
}

#[test]
fn a_mask_changes_the_picture_only_where_it_acts() {
    let mut source = PixelBuffer::allocate(200, 1, PixelLayout::Bgr32).expect("allocate");
    for pixel in source.bytes_mut().expect("bytes").chunks_exact_mut(4) {
        pixel.copy_from_slice(&[100, 100, 100, 255]);
    }
    let mask = Arc::new(Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: point(25_000, 0),
            to: point(75_000, 0),
        },
        range: None,
        tone: exposure(-100),
    });
    let stage = MaskStage::new(&[mask], source.width(), source.height()).expect("allocate");
    let shown = render_look_local(&source, &Look::default(), &stage)
        .expect("render")
        .expect("painted");
    let darker = render_look(
        &source,
        &Look {
            tone: ToneRecipe {
                exposure: -100,
                ..ToneRecipe::default()
            },
            ..Look::default()
        },
    )
    .expect("render")
    .expect("edited");
    let shown = shown.bytes().expect("bytes");
    let darker = darker.bytes().expect("bytes");
    assert!(shown[0].abs_diff(darker[0]) <= 1, "{} != {}", shown[0], darker[0]);
    assert_eq!(shown[199 * 4], 100);
    assert!(
        shown
            .chunks_exact(4)
            .zip(shown.chunks_exact(4).skip(1))
            .all(|(left, right)| left[0] <= right[0])
    );
}

#[test]
fn the_masks_add_their_saturation_to_the_global_value() {
    let saturation = |value: i32| MaskTone {
        saturation: value,
        ..MaskTone::default()
    };
    let stage = MaskStage::new(&[everywhere(saturation(-100))], 100, 100).expect("allocate");
    assert_eq!(stage.apply(0.0, 0.0, [123, 456, 789]), [123, 456, 789]);
    let effective = stage.saturation_at(0, 0.0, 0.0);
    assert_eq!(effective, -100);
    let color = ColorTable::of(&DevelopTone {
        saturation: effective,
        ..DevelopTone::default()
    })
    .expect("a table");
    assert_eq!(color.apply([50, 100, 200]), [117; 3]);
    assert_eq!(stage.saturation_at(70, 0.0, 0.0), -30);
    let twice = [everywhere(saturation(-100)), everywhere(saturation(-60))];
    let twice = MaskStage::new(&twice, 100, 100).expect("allocate");
    assert_eq!(twice.saturation_at(0, 0.0, 0.0), -100);
}

fn stroke(radius: i32, hardness: i32, flow: i32, erase: bool, points: &[Point]) -> Arc<Stroke> {
    Arc::new(Stroke {
        radius,
        hardness,
        flow,
        erase,
        points: points.to_vec(),
    })
}

fn raster(width: i32, height: i32, strokes: &[Arc<Stroke>]) -> BrushRaster {
    let mut raster = BrushRaster::new(width, height).expect("allocate");
    raster.update(strokes);
    raster
}

/// A radius of 20 pixels on a 2000 x 2000 source; the point is the centre of the pixel (500, 500).
fn dot(hardness: i32, flow: i32, erase: bool) -> Arc<Stroke> {
    stroke(1000, hardness, flow, erase, &[point(25_025, 25_025)])
}

#[test]
fn a_brush_is_full_up_to_its_hardness_and_nothing_from_its_radius() {
    let raster = raster(2000, 2000, &[dot(50, 100, false)]);
    assert_eq!(raster.size(), (2000, 2000));
    for (x, expected) in [(500, 255), (510, 255), (515, 128), (520, 0), (600, 0)] {
        assert_eq!(raster.bytes()[500 * 2000 + x], expected, "{x}");
    }
    assert!((raster.sample(515.0, 500.0) - 128.0 / 255.0).abs() < 1e-9);
}

#[test]
fn strokes_build_up_in_order_and_an_eraser_takes_away() {
    let centre = |strokes: &[Arc<Stroke>]| raster(2000, 2000, strokes).bytes()[500 * 2000 + 500];
    // 0.5, then half of what is left.
    assert_eq!(centre(&[dot(50, 50, false), dot(50, 50, false)]), 192);
    assert_eq!(centre(&[dot(50, 100, false), dot(50, 100, true)]), 0);
    assert_eq!(centre(&[dot(50, 100, true), dot(50, 100, false)]), 255);
}

#[test]
fn the_raster_follows_the_source_between_its_limits() {
    let size = |width, height| BrushRaster::new(width, height).expect("allocate").size();
    assert_eq!(size(100, 50), (512, 256));
    assert_eq!(size(1000, 1500), (1000, 1500));
    assert_eq!(size(8256, 5504), (2048, 1365));
}

#[test]
fn a_brush_mask_samples_its_raster_and_can_be_inverted() {
    let shape = Shape::Brush {
        strokes: vec![dot(100, 100, false)],
    };
    let weight = MaskWeight::of(&shape, false, 2000, 2000).expect("allocate");
    let inverted = MaskWeight::of(&shape, true, 2000, 2000).expect("allocate");
    assert_weight(&weight, 500.0, 500.0, 1.0);
    assert_weight(&weight, 900.0, 900.0, 0.0);
    assert_weight(&inverted, 500.0, 500.0, 0.0);
    assert_weight(&inverted, 900.0, 900.0, 1.0);
}

#[test]
fn a_point_nearer_than_a_quarter_of_the_radius_is_not_drawn() {
    let (first, near, far) = (point(25_025, 25_025), point(25_200, 25_025), point(25_300, 25_025));
    // The radius is 20 pixels: 3.5 pixels is too near, 5.5 is not.
    assert!(!keeps_point(first, near, 1000, (2000, 2000)));
    assert!(keeps_point(first, far, 1000, (2000, 2000)));
    let one = raster(2000, 2000, &[stroke(1000, 100, 100, false, &[first])]);
    let with_near = raster(2000, 2000, &[stroke(1000, 100, 100, false, &[first, near])]);
    let with_far = raster(2000, 2000, &[stroke(1000, 100, 100, false, &[first, far])]);
    assert!(one.bytes() == with_near.bytes());
    assert!(one.bytes() != with_far.bytes());
}

#[test]
fn drawing_point_by_point_gives_the_bytes_of_drawing_at_once() {
    let zigzag = |from: i32| -> Vec<Point> {
        (0..30)
            .map(|step| point(from + step * 2_000, 20_000 + (step % 3) * 9_000 + step * 700))
            .collect()
    };
    let paint = stroke(4_000, 30, 80, false, &zigzag(5_000));
    let erase = stroke(2_500, 60, 100, true, &zigzag(12_000));
    let last = zigzag(1_000);
    let mut grown = BrushRaster::new(600, 400).expect("allocate");
    for count in 1..=last.len() {
        let strokes = [
            Arc::clone(&paint),
            Arc::clone(&erase),
            stroke(3_000, 0, 40, false, &last[..count]),
        ];
        grown.update(&strokes);
        assert!(grown.bytes() == raster(600, 400, &strokes).bytes(), "{count} points");
    }
    // Undo of the last stroke, an eraser that grows, and a different first stroke.
    let shorter = [Arc::clone(&paint), stroke(2_500, 60, 100, true, &zigzag(12_000)[..4])];
    grown.update(&shorter);
    assert!(grown.bytes() == raster(600, 400, &shorter).bytes());
    let longer = [
        Arc::clone(&paint),
        Arc::clone(&erase),
        stroke(3_000, 0, 40, false, &last),
    ];
    grown.update(&longer);
    assert!(grown.bytes() == raster(600, 400, &longer).bytes());
    let other = [Arc::clone(&erase), Arc::clone(&paint)];
    grown.update(&other);
    assert!(grown.bytes() == raster(600, 400, &other).bytes());
    grown.update(&[]);
    assert!(grown.bytes().iter().all(|&byte| byte == 0));
}

#[test]
fn a_stroke_already_drawn_is_not_drawn_again() {
    let strokes = [dot(0, 100, false)];
    let mut drawn = raster(2000, 2000, &strokes);
    let work = drawn.work();
    assert!(work > 0);
    drawn.update(&strokes);
    assert_eq!(drawn.work(), work);
}

#[test]
fn thousands_of_wide_segments_do_not_each_visit_every_pixel() {
    // A radius of 128 pixels, from side to side all down a 512 x 512 raster, without any hardness.
    let points: Vec<Point> = (0..2000)
        .map(|step| point(if step % 2 == 0 { 0 } else { 100_000 }, step * 50))
        .collect();
    let drawn = raster(512, 512, &[stroke(25_000, 0, 100, false, &points)]);
    // Every segment at every pixel would be 524 million; the boxes need about 4 million.
    assert!(drawn.work() < 40_000_000, "{}", drawn.work());
    assert!(drawn.bytes().iter().all(|&byte| byte > 200));
}

/// Every slider alone, both ways: a mask of full strength gives what the global tone gives, channel by channel.
#[test]
fn every_mask_slider_moves_the_picture_as_the_global_one_does() {
    let neutral = exposed_look(0);
    for slider in 0..7 {
        for value in [-70, 70] {
            let mut recipe = ToneRecipe::default();
            let mut develop = DevelopTone::default();
            let mut tone = MaskTone::default();
            match slider {
                0 => (tone.temperature, recipe.temperature) = (value, value),
                1 => (tone.tint, recipe.tint) = (value, value),
                2 => (tone.contrast, recipe.contrast) = (value, value),
                3 => (tone.highlights, develop.highlights) = (value, value),
                4 => (tone.shadows, develop.shadows) = (value, value),
                5 => (tone.whites, develop.whites) = (value, value),
                _ => (tone.blacks, develop.blacks) = (value, value),
            }
            let expected = ToneLut::from_look(&recipe, &develop);
            assert!(!expected.is_identity(), "{tone:?}");
            let local = table(tone);
            for level in 0..=u8::MAX {
                let out = neutral.apply(local.apply(1.0, [wide_of(level); 3]));
                let at = usize::from(level);
                let wanted = [expected.blue[at], expected.green[at], expected.red[at]];
                assert!(
                    out.iter().zip(wanted).all(|(&out, wanted)| out.abs_diff(wanted) <= 1),
                    "{tone:?} at {level}: {out:?} != {wanted:?}"
                );
            }
        }
    }
}

#[test]
fn a_strength_between_two_rows_of_a_table_is_between_them() {
    let local = table(exposure(200));
    let input = [wide_of(100); 3];
    let row = local.apply(1.0 / 16.0, input)[0];
    let half = local.apply(1.0 / 32.0, input)[0];
    assert!(row > input[0] + 100, "{row}");
    assert!(half.abs_diff((input[0] + row) / 2) <= 1, "{half} of {row}");
}

#[test]
fn a_brush_mask_is_placed_by_the_source_not_by_its_raster() {
    // A dot at a quarter of the width and height, its radius 1 % of the side.
    let at = |side: i32, x: f64| {
        let shape = Shape::Brush {
            strokes: vec![dot(100, 100, false)],
        };
        MaskWeight::of(&shape, false, side, side).expect("allocate").at(x, x)
    };
    // A source larger than the raster: the dot is at 1024.5 of it, at 512 of the raster.
    assert!((at(4096, 1024.5) - 1.0).abs() < 1e-9);
    assert!(at(4096, 512.0).abs() < 1e-9);
    // A smaller one: at 63.5 of it, at 127.6 of the raster.
    assert!((at(256, 63.5) - 1.0).abs() < 1e-9);
    assert!(at(256, 127.5).abs() < 1e-9);
}

/// Points from side to side and back along one line, `shake` units up and down.
fn scrub(shake: i32) -> Vec<Point> {
    (0..8000)
        .map(|step| {
            let y = 50_000 + ((step * 37) % 11 - 5) * shake;
            point(if step % 2 == 0 { 0 } else { 100_000 }, y)
        })
        .collect()
}

#[test]
fn a_brush_scrubbed_along_one_line_does_not_pay_for_every_pass() {
    let wide = |points: &[Point]| stroke(25_000, 0, 100, false, points);
    // Every pass at every pixel of the band would be about a thousand million.
    let exact = raster(512, 512, &[wide(&scrub(0))]);
    assert!(exact.work() < 1_000_000, "{}", exact.work());
    let once = raster(512, 512, &[wide(&scrub(0)[..2])]);
    assert!(exact.bytes() == once.bytes());
    // Two pixels up and down.
    let points = scrub(80);
    let shaken = raster(512, 512, &[wide(&points)]);
    assert!(shaken.work() < 5_000_000, "{}", shaken.work());
    let mut grown = BrushRaster::new(512, 512).expect("allocate");
    for count in 1..=40 {
        let strokes = [wide(&points[..count])];
        grown.update(&strokes);
        assert!(grown.bytes() == raster(512, 512, &strokes).bytes(), "{count} points");
    }
}

#[test]
fn an_updated_stage_computes_only_what_changed() {
    let linear = |value: i32| {
        Arc::new(Mask {
            shape: Shape::Linear {
                from: point(0, 0),
                to: point(100_000, 0),
            },
            invert: false,
            ..Mask::clone(&everywhere(exposure(value)))
        })
    };
    let points = [
        point(10_000, 50_000),
        point(40_000, 50_000),
        point(70_000, 50_000),
        point(90_000, 50_000),
    ];
    let brush = |count: usize| {
        Arc::new(Mask {
            shape: Shape::Brush {
                strokes: vec![stroke(1000, 50, 100, false, &points[..count])],
            },
            invert: false,
            ..Mask::clone(&everywhere(exposure(-50)))
        })
    };
    let same = |stage: &MaskStage, masks: &[Arc<Mask>]| {
        let fresh = MaskStage::new(masks, 1000, 1000).expect("allocate");
        [(100.0, 500.0), (550.0, 505.0), (850.0, 500.0), (850.0, 100.0)]
            .iter()
            .all(|&(x, y)| stage.apply(x, y, [8000; 3]) == fresh.apply(x, y, [8000; 3]))
    };
    let kept = brush(2);
    let first = MaskStage::new(&[linear(100), Arc::clone(&kept)], 1000, 1000).expect("allocate");
    assert_eq!((first.cost().tables, first.cost().weights), (2, 2));

    let slid = [linear(60), kept];
    let second = first.update(&slid, 1000, 1000).expect("allocate");
    assert_eq!((second.cost().tables, second.cost().weights), (1, 0));
    assert_eq!(second.cost().drawing, 0);
    assert!(same(&second, &slid));

    // The first point painted on a finished brush draws it again, the next one only draws on.
    let third = second.update(&[linear(60), brush(3)], 1000, 1000).expect("allocate");
    assert_eq!((third.cost().tables, third.cost().weights), (0, 1));
    let painted = [linear(60), brush(4)];
    let fourth = third.update(&painted, 1000, 1000).expect("allocate");
    let whole = raster(1000, 1000, &[stroke(1000, 50, 100, false, &points)]).work();
    assert!(fourth.cost().drawing > 0);
    assert!(fourth.cost().drawing < whole, "{} of {whole}", fourth.cost().drawing);
    assert!(same(&fourth, &painted));

    // Only Invert changes: the weight is taken over, but not the way it was turned.
    let inverted = [
        Arc::new(Mask {
            invert: true,
            ..Mask::clone(&painted[0])
        }),
        Arc::clone(&painted[1]),
    ];
    assert!(!same(&fourth, &inverted));
    let fifth = fourth.update(&inverted, 1000, 1000).expect("allocate");
    assert_eq!((fifth.cost().tables, fifth.cost().weights), (0, 0));
    assert!(same(&fifth, &inverted));

    let resized = fourth.update(&painted, 500, 500).expect("allocate");
    assert_eq!((resized.cost().tables, resized.cost().weights), (0, 2));
}

#[test]
fn a_stage_holds_no_more_raster_bytes_than_the_cache_may_keep() {
    const PLANE: usize = 2048 * 2048;
    // Four brush masks of one point each. They are drawn on from the last to the first, so the one being painted stands
    // before those painted earlier; `more` points are added to the first mask at the end.
    let masks = |grown: usize, more: usize| -> Vec<Arc<Mask>> {
        (0..4_usize)
            .map(|index| {
                let x = 10_000 + 20_000 * i32::try_from(index).expect("index");
                let points = [point(x, 50_000), point(x + 5_000, 50_000), point(x + 10_000, 50_000)];
                let count = if index + grown >= 4 { 2 } else { 1 };
                let count = count + if index == 0 { more } else { 0 };
                Arc::new(Mask {
                    shape: Shape::Brush {
                        strokes: vec![stroke(1000, 50, 100, false, &points[..count])],
                    },
                    invert: false,
                    ..Mask::clone(&everywhere(exposure(50 + x / 1000)))
                })
            })
            .collect()
    };
    let same = |stage: &MaskStage, masks: &[Arc<Mask>]| {
        let fresh = MaskStage::new(masks, 2048, 2048).expect("allocate");
        [204.0, 307.0, 614.0, 716.0, 1024.0, 1126.0, 1434.0, 1900.0]
            .iter()
            .all(|&x| stage.apply(x, 1024.0, [8000; 3]) == fresh.apply(x, 1024.0, [8000; 3]))
    };

    let mut stage = MaskStage::new(&masks(0, 0), 2048, 2048).expect("allocate");
    assert_eq!(stage.raster_bytes(), 4 * PLANE);
    // Each mask drawn on keeps three planes until there is no room: then the oldest gives two back.
    for (grown, planes) in [(1, 6), (2, 8), (3, 8), (4, 8)] {
        stage = stage.update(&masks(grown, 0), 2048, 2048).expect("allocate");
        assert_eq!(stage.raster_bytes(), planes * PLANE, "{grown}");
        assert!(stage.raster_bytes() <= RASTER_CACHE_BYTES);
        assert!(same(&stage, &masks(grown, 0)), "{grown}");
    }

    // The brush painted last kept what it draws on: its next point is drawn alone.
    let painted = masks(4, 1);
    let next = stage.update(&painted, 2048, 2048).expect("allocate");
    let whole = MaskStage::new(&painted[..1], 2048, 2048)
        .expect("allocate")
        .cost()
        .drawing;
    assert!(next.cost().drawing > 0);
    assert!(next.cost().drawing < whole, "{} of {whole}", next.cost().drawing);
    assert!(next.raster_bytes() <= RASTER_CACHE_BYTES);
    assert!(same(&next, &painted));
}

#[test]
fn a_mask_of_the_whole_photo_weighs_one_everywhere_and_holds_no_raster() {
    for (invert, expected) in [(false, 1.0), (true, 0.0)] {
        let weight = MaskWeight::of(&Shape::All, invert, 40, 30).expect("weight");
        for (x, y) in [(0.0, 0.0), (39.0, 29.0), (-100.0, 500.0)] {
            assert_eq!(weight.at(x, y), expected, "{invert} {x} {y}");
        }
    }
    let tone = MaskTone {
        exposure: 50,
        ..MaskTone::default()
    };
    let all = Arc::new(Mask {
        on: true,
        invert: false,
        shape: Shape::All,
        range: None,
        tone,
    });
    let stage = MaskStage::new(&[all], 40, 30).expect("stage");
    assert!(stage.paints());
    assert_eq!(stage.raster_bytes(), 0);
}
