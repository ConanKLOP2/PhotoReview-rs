//! Masks limited by brightness or colour (Rust-only feature): there is no C# test to port.

use std::sync::Arc;

use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Range, RangeKind, Shape, Spot, SpotMode, Stroke};
use pr_core::edit::recipe::{CropRecipe, RawRecipe};
use pr_core::sync::CancelToken;
use pr_imaging::develop::mask::{DetailValue, MaskError, MaskStage, MaskWeight};
use pr_imaging::develop::plane_cache::PlaneCache;
use pr_imaging::develop::range::{RangeMap, RangePlane, range_weight};
use pr_imaging::develop::raw_base::make_base;
use pr_imaging::develop::render::{render_look, render_look_owned};
use pr_imaging::develop::{Geometry, Look, RenderScale};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::raw_linear::LinearImage;

/// `width` x `height` opaque pixels, each the blue, green, red that `colour` gives for its column.
fn columns(width: i32, height: i32, colour: impl Fn(i32) -> [u8; 3]) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    let mut x = 0;
    for pixel in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4) {
        let [blue, green, red] = colour(x);
        pixel.copy_from_slice(&[blue, green, red, 255]);
        x = (x + 1) % width;
    }
    buffer
}

/// Dark grey on the left half, light grey on the right one.
fn halves() -> PixelBuffer {
    columns(200, 100, |x| if x < 100 { [60; 3] } else { [190; 3] })
}

fn at(buffer: &PixelBuffer, x: usize, y: usize) -> [u8; 4] {
    let start = (y * usize::try_from(buffer.width()).expect("width") + x) * 4;
    let bytes = buffer.bytes().expect("bytes");
    bytes[start..start + 4].try_into().expect("a pixel")
}

fn luma(from: i32, to: i32, soft_from: i32, soft_to: i32) -> RangeKind {
    RangeKind::Luma {
        from,
        to,
        soft_from,
        soft_to,
    }
}

/// Selects the light half of [`halves`] and nothing of the dark one.
fn light() -> Range {
    Range {
        invert: false,
        kind: luma(60, 100, 10, 10),
    }
}

fn mask(shape: Shape, range: Option<Range>, tone: MaskTone) -> Arc<Mask> {
    Arc::new(Mask {
        on: true,
        invert: false,
        shape,
        range,
        tone,
    })
}

fn brighter() -> MaskTone {
    MaskTone {
        exposure: 100,
        ..MaskTone::default()
    }
}

/// Its amount of local contrast is the weight in percent.
fn percent() -> MaskTone {
    MaskTone {
        clarity: 100,
        ..MaskTone::default()
    }
}

fn weight_at(stage: &MaskStage, x: f64, y: f64) -> i32 {
    stage.amount_at(DetailValue::Clarity, 0, x, y, (-100, 100))
}

fn look(masks: Vec<Arc<Mask>>) -> Look {
    Look {
        locals: Some(Arc::new(Locals {
            masks,
            spots: Vec::new(),
            removals: Vec::new(),
        })),
        ..Look::default()
    }
}

fn plane(source: &PixelBuffer, raw: &RawRecipe, kind: &RangeKind) -> Arc<RangePlane> {
    let map = RangeMap::of(source, raw).expect("map");
    Arc::new(map.plane(kind).expect("plane"))
}

/// The stage of one mask on a picture of `width` x `height`, its plane made from `source`.
fn ranged(source: &PixelBuffer, mask: Arc<Mask>, width: i32, height: i32) -> MaskStage {
    let kind = mask.range.as_ref().expect("a range").kind.clone();
    let plane = plane(source, &RawRecipe::default(), &kind);
    MaskStage::default()
        .update_ranged(&[mask], width, height, &|_| Some(Arc::clone(&plane)))
        .expect("stage")
}

#[test]
fn a_luma_range_has_soft_ends_outside_from_and_to() {
    // The grey v has the brightness v * 100 / 255, so 51, 102, 153 and 204 are 20, 40, 60 and 80.
    let kind = luma(40, 60, 20, 20);
    let weight = |grey: u8| range_weight(&kind, [grey; 3]);

    for (grey, expected) in [
        (0, 0.0),
        (51, 0.0),
        (102, 1.0),
        (127, 1.0),
        (153, 1.0),
        (204, 0.0),
        (255, 0.0),
    ] {
        assert!((weight(grey) - expected).abs() < 1e-9, "{grey}: {}", weight(grey));
    }
    assert!(weight(76) > 0.0 && weight(76) < 1.0);
    assert!(weight(178) > 0.0 && weight(178) < 1.0);
    assert!((0..102).all(|grey| weight(grey) <= weight(grey + 1)));
    assert!((153..255).all(|grey| weight(grey) >= weight(grey + 1)));

    let everything = luma(0, 100, 10, 10);
    assert!((0..=255).all(|grey| range_weight(&everything, [grey; 3]) == 1.0));
}

#[test]
fn a_colour_range_takes_the_picked_colour_and_not_a_far_hue() {
    let source = columns(16, 16, |_| [50, 100, 200]);
    let map = RangeMap::of(&source, &RawRecipe::default()).expect("map");
    let picked = map.range_color_at(8.0, 8.0, (16, 16));
    assert_eq!(picked, [200, 100, 50]);
    let kind = RangeKind::Color {
        tolerance: 30,
        colors: vec![[10, 10, 10], picked],
    };

    assert!(
        map.plane(&kind)
            .expect("plane")
            .bytes()
            .iter()
            .all(|&weight| weight == 255)
    );
    assert_eq!(range_weight(&kind, [50, 100, 200]), 1.0);
    assert_eq!(range_weight(&kind, [200, 60, 30]), 0.0);
}

#[test]
fn a_range_narrows_every_shape_and_both_inversions_multiply() {
    let source = columns(200, 100, |_| [128; 3]);
    let kind = luma(60, 100, 20, 10);
    // What the plane holds for this grey.
    let q = f64::from(plane(&source, &RawRecipe::default(), &kind).bytes()[0]) / 255.0;
    assert!((q - 131.0 / 255.0).abs() < 1e-12);
    let stroke = Arc::new(Stroke {
        radius: 10_000,
        hardness: 0,
        flow: 100,
        erase: false,
        points: vec![Point { x: 20_000, y: 50_000 }, Point { x: 80_000, y: 50_000 }],
    });
    let shapes = [
        Shape::Linear {
            from: Point { x: 0, y: 0 },
            to: Point { x: 100_000, y: 0 },
        },
        Shape::Radial {
            center: Point { x: 50_000, y: 50_000 },
            rx: 30_000,
            ry: 20_000,
            angle: 0,
            feather: 100,
        },
        Shape::Brush { strokes: vec![stroke] },
    ];
    for shape in shapes {
        for (invert, turned) in [(false, false), (false, true), (true, false), (true, true)] {
            let range = Range {
                invert: turned,
                kind: kind.clone(),
            };
            let narrowed = Arc::new(Mask {
                invert,
                ..Mask::clone(&mask(shape.clone(), Some(range), percent()))
            });
            let stage = ranged(&source, narrowed, 200, 100);
            let alone = MaskWeight::of(&shape, invert, 200, 100).expect("weight");
            let factor = if turned { 1.0 - q } else { q };
            for (x, y) in [(10.0, 50.0), (80.0, 55.0), (120.0, 40.0), (190.0, 90.0)] {
                let expected = (alone.at(x, y) * factor * 100.0).round() as i32;
                assert_eq!(weight_at(&stage, x, y), expected, "{shape:?} {invert} {turned} {x} {y}");
            }
        }
    }
}

#[test]
fn a_colour_range_without_a_colour_selects_nothing_inverted_or_not() {
    for invert in [false, true] {
        let range = Range {
            invert,
            kind: RangeKind::default_color(),
        };
        let stage = ranged(&halves(), mask(Shape::All, Some(range), percent()), 200, 100);
        assert_eq!(weight_at(&stage, 10.0, 10.0), 0, "{invert}");
        assert_eq!(weight_at(&stage, 190.0, 10.0), 0, "{invert}");
    }
}

#[test]
fn a_mask_with_a_range_and_no_weights_is_an_error() {
    let ranged = mask(Shape::All, Some(light()), brighter());

    let stage = MaskStage::new(&[ranged], 200, 100);

    assert_eq!(stage.err(), Some(MaskError::NoRangePlane));
}

#[test]
fn global_stages_crop_and_turns_leave_the_range_where_it_is_on_the_photo() {
    let source = halves();
    let mut plain = Look::default();
    // Darkens the light half below the range: a selection taken afterwards would lose it.
    plain.tone.exposure = -150;
    plain.tone.contrast = 40;
    plain.develop.detail.noise_luminance = 60;
    plain.develop.presence.clarity = 50;
    let narrowed = Look {
        locals: look(vec![mask(Shape::All, Some(light()), brighter())]).locals,
        ..plain.clone()
    };
    let crop = CropRecipe {
        size: 500,
        ..CropRecipe::default()
    };
    for (crop, turns, dark, bright, y) in [
        (None, 0, 20, 180, 50),
        (Some(crop), 0, 10, 90, 25),
        (Some(crop), 2, 90, 10, 25),
    ] {
        let render = |look: &Look| {
            let look = Look {
                crop,
                geometry: Geometry {
                    turns,
                    straighten: 0,
                    ..Geometry::default()
                },
                ..look.clone()
            };
            render_look(&source, &look).expect("render").expect("a picture")
        };
        let (without, with) = (render(&plain), render(&narrowed));

        assert_eq!(at(&with, dark, y), at(&without, dark, y), "{turns}");
        assert!(at(&with, bright, y)[0] > at(&without, bright, y)[0], "{turns}");
    }
}

#[test]
fn a_spot_is_part_of_what_the_range_selects() {
    let source = halves();
    let narrowed = look(vec![mask(Shape::All, Some(light()), brighter())]);
    let mut spotted = narrowed.clone();
    let mut locals = spotted.locals.as_deref().cloned().expect("masks");
    locals.spots.push(Spot {
        mode: SpotMode::Clone,
        target: Point { x: 25_000, y: 50_000 },
        source: Point { x: 75_000, y: 50_000 },
        radius: 3_000,
        feather: 0,
        opacity: 100,
    });
    spotted.locals = Some(Arc::new(locals));

    let without = render_look(&source, &narrowed).expect("render").expect("a picture");
    let with = render_look(&source, &spotted).expect("render").expect("a picture");

    assert_eq!(at(&without, 49, 49), [60, 60, 60, 255]);
    assert_eq!(at(&with, 49, 49), at(&with, 150, 50));
    assert!(at(&with, 49, 49)[0] > 190);
}

#[test]
fn sensor_exposure_and_temperature_do_not_move_the_selection() {
    // Linear light 0.30, 0.18, 0.10 in red, green, blue: nothing clips with the values below.
    let image = LinearImage {
        width: 16,
        height: 16,
        rgb: [19_660, 11_796, 6_554].repeat(16 * 16),
        scale: 1.0,
    };
    let kinds = [
        luma(60, 100, 30, 10),
        RangeKind::Color {
            tolerance: 30,
            colors: vec![[175, 95, 75]],
        },
    ];
    let developed = |exposure: i32, temperature: i32| {
        let raw = RawRecipe {
            source: 1,
            exposure,
            temperature,
            ..RawRecipe::default()
        };
        (make_base(&image, &raw, i64::MAX).expect("base"), raw)
    };
    let weights = |base: &PixelBuffer, raw: &RawRecipe| kinds.each_ref().map(|kind| plane(base, raw, kind).bytes()[0]);
    let (neutral, raw) = developed(0, 0);
    let expected = weights(&neutral, &raw);
    assert!(
        expected.iter().all(|&weight| weight > 20 && weight < 235),
        "{expected:?}"
    );

    for (exposure, temperature) in [(60, 0), (-60, 0), (0, 60), (0, -60), (60, 60), (-60, -60)] {
        let (base, raw) = developed(exposure, temperature);
        assert_ne!(at(&base, 8, 8), at(&neutral, 8, 8));
        let actual = weights(&base, &raw);
        assert!(
            actual.iter().zip(&expected).all(|(&a, &b)| a.abs_diff(b) <= 3),
            "{exposure} {temperature}: {actual:?} for {expected:?}"
        );
    }
}

#[test]
fn a_map_of_a_smaller_copy_weighs_the_same_place_of_the_photo() {
    let grey = |quarter: i32| [[40, 100, 160, 220][usize::try_from(quarter).expect("quarter")]; 3];
    let full = columns(400, 200, |x| grey(x / 100));
    let half = columns(200, 100, |x| grey(x / 50));
    let range = Range {
        invert: false,
        kind: luma(50, 70, 30, 30),
    };
    let narrowed = mask(Shape::All, Some(range), percent());

    let from_full = ranged(&full, Arc::clone(&narrowed), 400, 200);
    let from_half = ranged(&half, narrowed, 400, 200);

    for x in [50.0, 150.0, 250.0, 350.0] {
        let (full, half) = (weight_at(&from_full, x, 100.0), weight_at(&from_half, x, 100.0));
        assert!(full.abs_diff(half) <= 1, "{x}: {full} {half}");
    }
    assert_ne!(weight_at(&from_full, 50.0, 100.0), weight_at(&from_full, 150.0, 100.0));
}

#[test]
fn a_large_source_is_reduced_and_transparent_pixels_have_no_colour_in_the_map() {
    let mut source = PixelBuffer::allocate(4096, 1000, PixelLayout::Pbgra32).expect("allocate");
    for pair in source.bytes_mut().expect("bytes").chunks_exact_mut(8) {
        pair.copy_from_slice(&[50, 100, 200, 255, 0, 0, 0, 0]);
    }

    let map = RangeMap::of(&source, &RawRecipe::default()).expect("map");

    assert_eq!(map.size(), (2048, 500));
    assert_eq!(map.range_color_at(2000.0, 500.0, (4096, 1000)), [200, 100, 50]);
}

#[test]
fn a_range_of_every_brightness_gives_the_bytes_of_no_range_and_no_range_makes_no_map() {
    let source = halves();
    let plain = look(vec![mask(Shape::All, None, brighter())]);
    let everything = Range {
        invert: false,
        kind: RangeKind::default_luma(),
    };
    let cache = Arc::new(PlaneCache::default());

    let without = cache
        .lease()
        .run(|| render_look(&source, &plain).expect("render").expect("a picture"));
    assert_eq!((cache.ranges_made(), cache.range_planes_made()), (0, 0));
    let with = render_look(&source, &look(vec![mask(Shape::All, Some(everything), brighter())]))
        .expect("render")
        .expect("a picture");

    assert_eq!(with.bytes().expect("bytes"), without.bytes().expect("bytes"));
}

#[test]
fn a_picture_painted_over_itself_with_a_range_is_the_copied_one() {
    let look = look(vec![mask(Shape::All, Some(light()), brighter())]);
    let expected = render_look(&halves(), &look).expect("render").expect("a picture");

    let owned = render_look_owned(Arc::new(halves()), &look, RenderScale::FULL, &CancelToken::none()).expect("render");

    assert_eq!(owned.bytes().expect("bytes"), expected.bytes().expect("bytes"));
}

#[test]
fn the_map_and_the_planes_are_kept_for_the_two_pictures_of_a_drag() {
    let (full, reduced) = (halves(), columns(100, 50, |x| if x < 50 { [60; 3] } else { [190; 3] }));
    let narrowed = |exposure: i32| {
        let mut look = look(vec![mask(Shape::All, Some(light()), brighter())]);
        look.tone.exposure = exposure;
        look
    };
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let render = |source: &PixelBuffer, exposure: i32| {
        lease.run(|| render_look(source, &narrowed(exposure)).expect("render"));
        (cache.ranges_made(), cache.range_planes_made())
    };

    assert_eq!(render(&full, 0), (1, 1));
    assert_eq!(render(&reduced, 0), (2, 2));
    assert_eq!(render(&full, 0), (2, 2));
    assert_eq!(render(&full, 30), (2, 2));
    assert_eq!(render(&halves(), 30), (3, 3));
    cache.clear();
    // The lease of before the clear keeps nothing.
    assert_eq!(render(&full, 0), (3, 3));
}

#[test]
fn ranges_leave_the_brush_being_painted_its_incremental_drawing() {
    let painted = |points: usize, range: Option<Range>| -> Vec<Arc<Mask>> {
        (0..8_i32)
            .map(|index| {
                let y = 10_000 + 10_000 * index;
                let all = [10_000, 40_000, 70_000, 90_000].map(|x| Point { x, y });
                let count = if index == 0 { points } else { 2 };
                let stroke = Arc::new(Stroke {
                    radius: 2_000,
                    hardness: 50,
                    flow: 100,
                    erase: false,
                    points: all[..count].to_vec(),
                });
                mask(Shape::Brush { strokes: vec![stroke] }, range.clone(), brighter())
            })
            .collect()
    };
    let shared = plane(&halves(), &RawRecipe::default(), &light().kind);
    let drawn = |range: Option<Range>| {
        let mut stage = MaskStage::default();
        for points in [2, 3, 4] {
            stage = stage
                .update_ranged(&painted(points, range.clone()), 1000, 1000, &|_| {
                    Some(Arc::clone(&shared))
                })
                .expect("stage");
        }
        stage
    };

    let (with, without) = (drawn(Some(light())), drawn(None));

    assert_eq!(with.cost(), without.cost());
    assert_eq!(with.raster_bytes(), without.raster_bytes());
    // One plane, shared by the eight masks of an equal kind.
    assert_eq!(with.range_bytes(), 200 * 100);
    assert_eq!(without.range_bytes(), 0);
}

/// `width` x `height` opaque pixels, each the blue, green, red that `colour` gives for its place.
fn picture(width: usize, height: usize, colour: impl Fn(usize, usize) -> [u8; 3]) -> PixelBuffer {
    let side = |value: usize| i32::try_from(value).expect("side");
    let mut buffer = PixelBuffer::allocate(side(width), side(height), PixelLayout::Bgr32).expect("allocate");
    for (index, pixel) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let [blue, green, red] = colour(index % width, index / width);
        pixel.copy_from_slice(&[blue, green, red, 255]);
    }
    buffer
}

#[test]
fn the_map_is_blurred_across_and_down_with_the_edge_pixels_repeated() {
    // A line one pixel wide along the top and the left border, and a hard edge before column 4.
    let source = picture(6, 5, |x, y| {
        if x == 0 || y == 0 {
            [200, 120, 80]
        } else if x < 4 {
            [40, 60, 100]
        } else {
            [160, 20, 240]
        }
    });

    let map = RangeMap::of(&source, &RawRecipe::default()).expect("map");

    for ((x, y), expected) in [
        ((0, 0), [81, 116, 190]),
        ((5, 0), [120, 95, 190]),
        ((0, 4), [85, 105, 160]),
        ((1, 1), [91, 86, 110]),
        ((2, 2), [100, 60, 40]),
        ((3, 2), [135, 50, 70]),
        ((4, 2), [205, 30, 130]),
        ((5, 4), [240, 20, 160]),
    ] {
        let actual = map.range_color_at(f64::from(x), f64::from(y), (6, 5));
        assert_eq!(actual, expected, "{x} {y}");
    }
}

#[test]
fn a_colour_is_sampled_at_its_place_of_a_source_larger_than_the_map() {
    let source = picture(40, 20, |x, y| match (x < 20, y < 10) {
        (true, true) => [10, 20, 30],
        (false, true) => [40, 50, 60],
        (true, false) => [70, 80, 90],
        (false, false) => [100, 110, 120],
    });

    let map = RangeMap::of(&source, &RawRecipe::default()).expect("map");

    // Positions of a source twice the size of the map; each would be in another quadrant unscaled or turned round.
    for (x, y, expected) in [
        (30.0, 16.0, [30, 20, 10]),
        (50.0, 16.0, [60, 50, 40]),
        (30.0, 32.0, [90, 80, 70]),
        (50.0, 32.0, [120, 110, 100]),
    ] {
        assert_eq!(map.range_color_at(x, y, (80, 40)), expected, "{x} {y}");
    }
}

#[test]
fn another_range_of_a_noise_mask_makes_the_planes_of_the_noise_reduced_picture_again() {
    let source = halves();
    let narrowed = |invert: bool| {
        let tone = MaskTone {
            noise: 50,
            ..MaskTone::default()
        };
        let mut look = look(vec![mask(Shape::All, Some(Range { invert, ..light() }), tone)]);
        look.develop.presence.clarity = 50;
        look
    };
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let render = |invert: bool| {
        lease.run(|| render_look(&source, &narrowed(invert)).expect("render"));
        cache.made()
    };

    let first = render(false);
    assert!(first > 0);
    assert_eq!(render(false), first);
    assert!(render(true) > first);
}
