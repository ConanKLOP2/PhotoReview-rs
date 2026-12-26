//! The picture steps before and after the local models (`pr_imaging::ai`, Rust-only).

use pr_core::sync::CancelToken;
use pr_imaging::ai::holes::{MODEL_SIDE, Removal, default_grow, plan};
use pr_imaging::ai::input::{Fit, Normalisation, layout, prepare};
use pr_imaging::ai::refine::{ProbMap, SKY, SKY_CLASS, SUBJECT, refine, sky_map};
use pr_imaging::ai::{Rect, StepError};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

const PLAIN: Normalisation = Normalisation {
    scale: 1.0,
    mean: [0.0; 3],
    std: [1.0; 3],
};

/// A picture whose pixel at (x, y) is `colour(x, y)` in R, G, B.
fn picture(width: usize, height: usize, colour: impl Fn(usize, usize) -> [u8; 3]) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width as i32, height as i32, PixelLayout::Bgr32).unwrap();
    for (i, pixel) in buffer.bytes_mut().unwrap().chunks_exact_mut(4).enumerate() {
        let [r, g, b] = colour(i % width, i / width);
        pixel.copy_from_slice(&[b, g, r, 255]);
    }
    buffer
}

fn textured(x: usize, y: usize) -> [u8; 3] {
    let v = ((x * 31 + y * 17) % 97) as u8;
    [v + 40, v + 90, v + 140]
}

/// A mask that is painted inside each rectangle.
fn painted(width: usize, height: usize, rects: &[Rect]) -> Vec<u8> {
    let mut mask = vec![0u8; width * height];
    for r in rects {
        for y in r.y..r.y + r.height {
            mask[y * width + r.x..y * width + r.x + r.width].fill(255);
        }
    }
    mask
}

fn rect(x: usize, y: usize, width: usize, height: usize) -> Rect {
    Rect { x, y, width, height }
}

fn canceled() -> CancelToken {
    let token = CancelToken::new();
    token.cancel();
    token
}

#[test]
fn aspect_layout_keeps_the_shape_in_multiples() {
    let fit = Fit::Aspect {
        short: 800,
        long: 1333,
        multiple: 32,
    };
    for (source, size) in [
        ((6000, 4000), (1216, 800)),
        ((4000, 6000), (800, 1216)),
        ((10_000, 10), (1312, 32)),
        ((1, 1), (800, 800)),
    ] {
        let mapping = layout(source, fit).unwrap();
        assert_eq!((mapping.width, mapping.height), size, "{source:?}");
        assert_eq!(mapping.content, rect(0, 0, size.0 as usize, size.1 as usize));
    }
    assert_eq!(layout((0, 5), fit), Err(StepError::Shape));
}

#[test]
fn a_letterbox_maps_points_there_and_back() {
    let fit = Fit::Letterbox {
        width: 100,
        height: 100,
    };
    let mapping = layout((200, 100), fit).unwrap();
    assert_eq!(mapping.content, rect(0, 25, 100, 50));
    assert_eq!(mapping.region(), [0.0, 0.25, 1.0, 0.5]);
    assert_eq!(mapping.to_tensor(200.0, 100.0), (100.0, 75.0));
    for point in [(0.0, 0.0), (13.0, 77.0), (200.0, 100.0)] {
        let (x, y) = mapping.to_tensor(point.0, point.1);
        let back = mapping.to_source(x, y);
        assert!((back.0 - point.0).abs() < 1e-9 && (back.1 - point.1).abs() < 1e-9);
    }
}

#[test]
fn prepare_averages_areas_into_planar_rgb() {
    let source = picture(4, 1, |x, _| [[0, 100, 200, 40][x], 10, 20]);
    let fit = Fit::Stretch { width: 2, height: 1 };
    let input = prepare(&source, fit, &PLAIN, &CancelToken::none()).unwrap();
    assert_eq!(input.data, [50.0, 120.0, 10.0, 10.0, 20.0, 20.0]);

    let boxed = Fit::Letterbox { width: 4, height: 3 };
    let halved = Normalisation { scale: 0.5, ..PLAIN };
    let input = prepare(&source, boxed, &halved, &CancelToken::none()).unwrap();
    assert_eq!(
        input.data[..12],
        [0.0, 0.0, 0.0, 0.0, 0.0, 50.0, 100.0, 20.0, 0.0, 0.0, 0.0, 0.0]
    );
    assert_eq!(prepare(&source, fit, &PLAIN, &canceled()), Err(StepError::Canceled));
}

#[test]
fn a_tiny_and_a_very_long_picture_are_prepared() {
    let fit = Fit::Stretch { width: 8, height: 8 };
    for (width, height) in [(1, 1), (5000, 1), (1, 5000)] {
        let source = picture(width, height, |_, _| [60, 70, 80]);
        let input = prepare(&source, fit, &PLAIN, &CancelToken::none()).unwrap();
        assert!(
            input.data[..64].iter().all(|v| (v - 60.0).abs() < 0.01),
            "{width}x{height}"
        );
    }
}

#[test]
fn refine_follows_the_picture_and_keeps_full_values_away_from_edges() {
    let source = picture(256, 32, |x, _| if x < 128 { [0; 3] } else { [255; 3] });
    let values: Vec<f32> = (0..32).map(|i| if i % 8 < 4 { 0.0 } else { 1.0 }).collect();
    let map = ProbMap {
        width: 8,
        height: 4,
        values: &values,
    };
    for settings in [SKY, SUBJECT] {
        let mask = refine(&source, &map, [0.0, 0.0, 1.0, 1.0], &settings, &CancelToken::none())
            .unwrap()
            .unwrap();
        assert_eq!((mask.width, mask.height), (256, 32));
        let row = &mask.data[256 * 16..256 * 17];
        assert_eq!((row[0], row[255]), (0, 255));
        assert!(row[124] < 64 && row[131] > 192, "{} {}", row[124], row[131]);
    }
    assert_eq!(
        refine(&source, &map, [0.0, 0.0, 1.0, 1.0], &SKY, &canceled()),
        Err(StepError::Canceled)
    );
}

#[test]
fn a_long_picture_gets_a_mask_of_the_long_side() {
    let source = picture(3000, 20, |_, _| [90; 3]);
    let map = ProbMap {
        width: 2,
        height: 2,
        values: &[1.0; 4],
    };
    let mask = refine(&source, &map, [0.0, 0.0, 1.0, 1.0], &SKY, &CancelToken::none())
        .unwrap()
        .unwrap();
    assert_eq!((mask.width, mask.height), (1024, 7));
    assert!(mask.data.iter().all(|&v| v == 255));
}

#[test]
fn a_weak_answer_finds_nothing_and_padding_does_not_count() {
    let source = picture(8, 8, |_, _| [90; 3]);
    let weak = ProbMap {
        width: 4,
        height: 4,
        values: &[0.49; 16],
    };
    let whole = [0.0, 0.0, 1.0, 1.0];
    assert_eq!(refine(&source, &weak, whole, &SKY, &CancelToken::none()), Ok(None));
    let mut values = [0.0; 16];
    values[..4].fill(1.0);
    let padded = ProbMap {
        width: 4,
        height: 4,
        values: &values,
    };
    let lower_half = [0.0, 0.5, 1.0, 0.5];
    assert_eq!(
        refine(&source, &padded, lower_half, &SKY, &CancelToken::none()),
        Ok(None)
    );
    values[0] = f32::NAN;
    let broken = ProbMap {
        width: 4,
        height: 4,
        values: &values,
    };
    assert_eq!(
        refine(&source, &broken, whole, &SKY, &CancelToken::none()),
        Err(StepError::NotFinite)
    );
}

#[test]
fn the_sky_loses_a_pixel_to_a_class_that_fits_better() {
    let classes = 251;
    let mut logits = vec![0.0f32; 3 * classes];
    logits[SKY_CLASS] = 20.0;
    logits[classes + 5] = 20.0;
    logits[3 * classes - 1] = 20.0;
    let masks = [10.0, 10.0, -10.0, -10.0, 20.0, -10.0, 30.0, 30.0, 30.0];
    let map = sky_map(&logits, classes, &masks, (3, 1), &CancelToken::none()).unwrap();
    assert_eq!(map, [1.0, 0.0, 0.0]);
    assert_eq!(
        sky_map(&logits, classes, &masks, (3, 1), &canceled()),
        Err(StepError::Canceled)
    );
    assert_eq!(
        sky_map(&logits, classes, &masks, (2, 1), &CancelToken::none()),
        Err(StepError::Shape)
    );
}

#[test]
fn a_weak_query_and_a_weak_pixel_are_not_sky() {
    let classes = 251;
    // A query score of about 0.37 is too low, and so is a pixel value of about 0.12 from a sure query.
    for (class_logit, mask_logit) in [(5.0, 20.0), (20.0, -2.0)] {
        let mut logits = vec![0.0f32; classes];
        logits[SKY_CLASS] = class_logit;
        let map = sky_map(&logits, classes, &[mask_logit], (1, 1), &CancelToken::none()).unwrap();
        assert_eq!(map, [0.0], "{class_logit} {mask_logit}");
    }
}

fn answer(value: f32) -> Vec<f32> {
    vec![value; 3 * MODEL_SIDE * MODEL_SIDE]
}

/// Whether (x, y) is within `grow` pixels of the rectangle.
fn near(r: Rect, grow: usize, x: usize, y: usize) -> bool {
    x + grow >= r.x && x < r.x + r.width + grow && y + grow >= r.y && y < r.y + r.height + grow
}

fn plan_of(width: usize, height: usize, rects: &[Rect], grow: usize) -> Result<Removal, StepError> {
    plan(
        &painted(width, height, rects),
        width,
        height,
        grow,
        &CancelToken::none(),
    )
}

#[test]
fn only_the_grown_area_changes_at_each_border_and_corner() {
    let (width, height) = (600, 400);
    for x in [0, 290, 580] {
        for y in [0, 190, 380] {
            let spot = rect(x, y, 20, 20);
            let removal = plan_of(width, height, &[spot], 4).unwrap();
            let [hole] = removal.holes() else { panic!("one hole") };
            let crop = hole.crop;
            // The grown hole is 28 pixels wide or high where it does not touch a border.
            let side = if x == 290 || y == 190 { 284 } else { 280 };
            assert_eq!((crop.width, crop.height), (side, side));
            assert!(crop.x + crop.width <= width && crop.y + crop.height <= height);

            let mut out = picture(width, height, textured);
            let before = out.bytes().unwrap().to_vec();
            let id = out.id();
            removal
                .apply(&mut out, 0, &answer(3.0), 7, &CancelToken::none())
                .unwrap();
            assert_ne!(out.id(), id);
            let after = out.bytes().unwrap();
            for (i, (old, new)) in before.chunks_exact(4).zip(after.chunks_exact(4)).enumerate() {
                if !near(spot, 4, i % width, i / width) {
                    assert_eq!(old, new, "{x},{y} at {},{}", i % width, i / width);
                }
                assert_eq!(new[3], 255);
            }
            assert_ne!(before, after);
        }
    }
}

#[test]
fn a_flat_picture_stays_flat() {
    let removal = plan_of(700, 500, &[rect(300, 200, 60, 40)], default_grow(700, 500)).unwrap();
    for value in [0.0, 200.0] {
        let mut out = picture(700, 500, |_, _| [30, 120, 220]);
        let before = out.bytes().unwrap().to_vec();
        removal
            .apply(&mut out, 0, &answer(value), 1, &CancelToken::none())
            .unwrap();
        assert_eq!(out.bytes().unwrap(), before);
    }
}

#[test]
fn the_grain_of_the_ring_is_added_and_repeats_with_its_seed() {
    let removal = plan_of(300, 300, &[rect(140, 140, 20, 20)], 4).unwrap();
    let noisy = |x: usize, y: usize| [if (x + y) % 2 == 0 { 118 } else { 122 }; 3];
    let fill = |seed| {
        let mut out = picture(300, 300, noisy);
        removal
            .apply(&mut out, 0, &answer(120.0), seed, &CancelToken::none())
            .unwrap();
        out.bytes().unwrap().to_vec()
    };
    let first = fill(5);
    assert_eq!(first, fill(5));
    assert_ne!(first, fill(6));
    let row = &first[150 * 300 * 4 + 140 * 4..150 * 300 * 4 + 160 * 4];
    assert!(row.chunks_exact(4).any(|p| p[0] != row[0]));
}

#[test]
fn a_premultiplied_colour_stays_within_its_alpha() {
    let spot = rect(140, 140, 20, 20);
    let removal = plan_of(300, 300, &[spot], 4).unwrap();
    let mut out = PixelBuffer::allocate(300, 300, PixelLayout::Pbgra32).unwrap();
    for (i, pixel) in out.bytes_mut().unwrap().chunks_exact_mut(4).enumerate() {
        let (x, y) = (i % 300, i / 300);
        // Bright and opaque around the area, dim and translucent inside it, one pixel clear.
        let [colour, alpha] = match (near(spot, 4, x, y), (x, y)) {
            (_, (150, 150)) => [0, 0],
            (true, _) => [100, 100],
            (false, _) => [200, 255],
        };
        pixel.copy_from_slice(&[colour, colour, colour, alpha]);
    }
    let before = out.bytes().unwrap().to_vec();
    removal
        .apply(&mut out, 0, &answer(120.0), 3, &CancelToken::none())
        .unwrap();
    assert_eq!(out.bytes().unwrap(), before);
}

#[test]
fn two_painted_columns_grow_apart_in_the_same_hole() {
    // The bar below grows into a span that bridges both grown columns where their rows meet.
    let areas = [rect(100, 100, 2, 20), rect(120, 100, 2, 20), rect(100, 124, 14, 1)];
    let removal = plan_of(300, 300, &areas, 4).unwrap();
    let bounds: Vec<Rect> = removal.holes().iter().map(|h| h.bounds).collect();
    assert_eq!(bounds, [rect(96, 96, 30, 33)]);
    let apart: Vec<usize> = (96..106).chain(116..126).collect();
    for (y, expected) in [
        (96, apart.clone()),
        (110, apart.clone()),
        (119, apart),
        (122, (96..126).collect()),
        (125, (96..118).collect()),
    ] {
        let covered: Vec<usize> = (0..300).filter(|&x| removal.covers(x, y)).collect();
        assert_eq!(covered, expected, "row {y}");
    }
}

#[test]
fn near_parts_share_a_hole_and_far_ones_do_not() {
    let removal = plan_of(
        2000,
        1000,
        &[rect(10, 10, 5, 5), rect(30, 10, 5, 5), rect(1500, 800, 5, 5)],
        4,
    )
    .unwrap();
    let bounds: Vec<Rect> = removal.holes().iter().map(|h| h.bounds).collect();
    assert_eq!(bounds, [rect(6, 6, 33, 13), rect(1496, 796, 13, 13)]);
    assert!(removal.covers(6, 6) && !removal.covers(22, 10) && !removal.covers(5, 6));
    assert!(plan_of(50, 50, &[], 4).unwrap().holes().is_empty());
}

#[test]
fn the_model_sees_every_hole_in_its_crop() {
    let removal = plan_of(512, 512, &[rect(100, 100, 10, 10), rect(200, 100, 10, 10)], 0).unwrap();
    assert_eq!(removal.holes().len(), 2);
    let source = picture(512, 512, textured);
    let input = removal.input(&source, 0, &CancelToken::none()).unwrap();
    assert_eq!(removal.holes()[0].crop, rect(0, 0, 266, 266));
    let inside = |x: usize, y: usize| input.mask[(y * 512 + 133) / 266 * MODEL_SIDE + (x * 512 + 133) / 266];
    assert_eq!((inside(105, 105), inside(205, 105), inside(150, 105)), (1.0, 1.0, 0.0));
    assert!(input.image.iter().all(|v| (0.0..=1.0).contains(v)));
}

#[test]
fn a_hole_that_covers_everything_is_refused() {
    for (width, height) in [(1, 1), (40, 30), (900, 3)] {
        let all = [rect(0, 0, width, height)];
        assert_eq!(plan_of(width, height, &all, 2), Err(StepError::CoversEverything));
    }
}

#[test]
fn a_very_long_picture_has_a_hole_filled() {
    let removal = plan_of(5000, 3, &[rect(2500, 1, 2, 1)], 1).unwrap();
    let mut out = picture(5000, 3, |_, _| [9, 8, 7]);
    let before = out.bytes().unwrap().to_vec();
    removal
        .apply(&mut out, 0, &answer(100.0), 0, &CancelToken::none())
        .unwrap();
    assert_eq!(out.bytes().unwrap(), before);
}

#[test]
fn a_canceled_or_bad_removal_leaves_the_picture_alone() {
    let mask = painted(100, 100, &[rect(10, 10, 5, 5)]);
    assert_eq!(plan(&mask, 100, 100, 4, &canceled()), Err(StepError::Canceled));
    assert_eq!(plan(&mask, 99, 100, 4, &CancelToken::none()), Err(StepError::Shape));
    let removal = plan(&mask, 100, 100, 4, &CancelToken::none()).unwrap();
    let mut out = picture(100, 100, textured);
    let before = out.bytes().unwrap().to_vec();
    assert_eq!(removal.input(&out, 0, &canceled()), Err(StepError::Canceled));
    assert_eq!(
        removal.apply(&mut out, 0, &answer(1.0), 0, &canceled()),
        Err(StepError::Canceled)
    );
    assert_eq!(
        removal.apply(&mut out, 0, &answer(f32::INFINITY), 0, &CancelToken::none()),
        Err(StepError::NotFinite)
    );
    assert_eq!(
        removal.apply(&mut out, 1, &answer(1.0), 0, &CancelToken::none()),
        Err(StepError::Shape)
    );
    assert_eq!(out.bytes().unwrap(), before);
}
