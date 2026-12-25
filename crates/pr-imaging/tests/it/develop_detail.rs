//! Rust-only (Develop): noise reduction and sharpening.
//!
//! The expected values come from a separate Python rewrite of the formulas (whole picture, no tiles).

use std::sync::Arc;

use pr_core::sync::CancelToken;
use pr_imaging::develop::detail::DetailPlan;
use pr_imaging::develop::render::{
    LookError, PARALLEL_MIN_PIXELS, premultiply, render_look, render_look_cancellable, render_look_owned, unpremultiply,
};
use pr_imaging::develop::{CropRecipe, Detail, DevelopTone, Geometry, Look, RenderScale};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

const LAYOUTS: [PixelLayout; 2] = [PixelLayout::Bgr32, PixelLayout::Pbgra32];

const ALL_MAX: Detail = Detail {
    sharpen: 150,
    radius: 20,
    threshold: 100,
    noise_luminance: 100,
    noise_color: 100,
};

const ALL_STAGES: Detail = Detail {
    sharpen: 80,
    radius: 3,
    threshold: 20,
    noise_luminance: 40,
    noise_color: 60,
};

/// A picture of the pixels `pixel(x, y)`, stored as they are (blue first).
fn picture(width: usize, height: usize, layout: PixelLayout, pixel: impl Fn(usize, usize) -> [u8; 4]) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(
        i32::try_from(width).expect("width"),
        i32::try_from(height).expect("height"),
        layout,
    )
    .expect("allocate");
    let bytes = buffer.bytes_mut().expect("bytes");
    for (y, row) in bytes.chunks_exact_mut(width * 4).enumerate() {
        for (x, target) in row.chunks_exact_mut(4).enumerate() {
            target.copy_from_slice(&pixel(x, y));
        }
    }
    buffer
}

fn grey(value: u8) -> [u8; 4] {
    [value, value, value, 255]
}

fn rgb(red: u8, green: u8, blue: u8) -> [u8; 4] {
    [blue, green, red, 255]
}

fn byte(value: usize) -> u8 {
    u8::try_from(value % 256).expect("byte")
}

fn pixel_at(buffer: &PixelBuffer, x: usize, y: usize) -> [u8; 4] {
    let row = buffer.get_row(i32::try_from(y).expect("y")).expect("row");
    [row[4 * x], row[4 * x + 1], row[4 * x + 2], row[4 * x + 3]]
}

fn bytes_of(buffer: &PixelBuffer) -> &[u8] {
    buffer.bytes().expect("bytes")
}

/// `source` after `detail` at `scale`.
fn applied(mut source: PixelBuffer, detail: Detail, scale: RenderScale) -> PixelBuffer {
    DetailPlan::of(&detail, scale)
        .expect("a plan")
        .apply(&mut source, &CancelToken::none())
        .expect("apply");
    source
}

fn quarter() -> RenderScale {
    RenderScale::of((1, 1), (4, 4))
}

fn detail_look(detail: Detail) -> Look {
    Look {
        develop: DevelopTone {
            detail,
            ..DevelopTone::default()
        },
        ..Look::default()
    }
}

/// Pseudo-random colours of a linear congruential generator.
fn noise(width: usize, height: usize) -> PixelBuffer {
    let mut buffer = picture(width, height, PixelLayout::Bgr32, |_, _| [0; 4]);
    let mut state = 1_u32;
    for value in buffer.bytes_mut().expect("bytes") {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *value = state.to_be_bytes()[0];
    }
    buffer
}

#[test]
fn a_detail_without_a_stage_needs_no_plan() {
    let full = RenderScale::FULL;
    assert!(DetailPlan::of(&Detail::default(), full).is_none());
    let radius = Detail {
        radius: 5,
        ..Detail::default()
    };
    assert!(DetailPlan::of(&radius, full).is_none());
    let threshold = Detail {
        threshold: 50,
        ..Detail::default()
    };
    assert!(DetailPlan::of(&threshold, full).is_none());
    assert!(DetailPlan::of(&ALL_MAX, RenderScale::OFF).is_none());
    // Radius 0.5 px of the full photo is below 0.2 px at a quarter of its size.
    let fine = Detail {
        sharpen: 100,
        radius: -5,
        ..Detail::default()
    };
    assert!(DetailPlan::of(&fine, quarter()).is_none());
    assert!(DetailPlan::of(&fine, full).is_some());
}

#[test]
fn a_flat_colour_stays_as_it_is_with_every_value_at_its_maximum() {
    for layout in LAYOUTS {
        let flat = || picture(40, 30, layout, |_, _| rgb(200, 40, 90));

        let actual = applied(flat(), ALL_MAX, RenderScale::FULL);

        assert!(bytes_of(&actual) == bytes_of(&flat()), "{layout:?}");
    }
}

#[test]
fn sharpening_overshoots_on_both_sides_of_an_edge() {
    let sharpen = |sharpen: i32, radius: i32, threshold: i32| Detail {
        sharpen,
        radius,
        threshold,
        ..Detail::default()
    };
    let cases = [
        (sharpen(100, 0, 0), RenderScale::FULL, [100, 94, 70, 230, 206, 200]),
        (sharpen(50, 0, 0), RenderScale::FULL, [100, 97, 85, 215, 203, 200]),
        (sharpen(100, 0, 100), RenderScale::FULL, [100, 99, 77, 223, 201, 200]),
        (sharpen(100, -5, 0), RenderScale::FULL, [100, 100, 87, 213, 200, 200]),
        (sharpen(100, 20, 0), RenderScale::FULL, [80, 69, 57, 243, 231, 220]),
        (sharpen(100, 0, 0), quarter(), [100, 100, 97, 203, 200, 200]),
    ];
    for (detail, scale, expected) in cases {
        let side = |before: bool| grey(if before { 100 } else { 200 });
        let upright = picture(32, 24, PixelLayout::Bgr32, |x, _| side(x < 16));
        let level = picture(24, 32, PixelLayout::Bgr32, |_, y| side(y < 16));

        let upright = applied(upright, detail, scale);
        let level = applied(level, detail, scale);

        for (offset, value) in expected.into_iter().enumerate() {
            let at = 13 + offset;
            assert_eq!(pixel_at(&upright, at, 10), grey(value), "{detail:?} column {at}");
            assert_eq!(pixel_at(&level, 10, at), grey(value), "{detail:?} row {at}");
        }
    }
}

#[test]
fn luminance_noise_reduction_flattens_a_fine_checkerboard() {
    let detail = Detail {
        noise_luminance: 100,
        ..Detail::default()
    };
    let board = picture(32, 32, PixelLayout::Bgr32, |x, y| {
        grey(if (x + y) % 2 == 0 { 120 } else { 136 })
    });

    let actual = applied(board, detail, RenderScale::FULL);

    for y in 8..24 {
        for x in 8..24 {
            let value = pixel_at(&actual, x, y)[0];
            assert!(value == 126 || value == 130, "({x}, {y}) is {value}");
        }
    }
}

#[test]
fn luminance_noise_reduction_keeps_a_strong_edge() {
    let edge = || picture(32, 24, PixelLayout::Bgr32, |x, _| grey(if x < 16 { 40 } else { 220 }));
    for (noise_luminance, most) in [(25, 0), (100, 3)] {
        let detail = Detail {
            noise_luminance,
            ..Detail::default()
        };

        let actual = applied(edge(), detail, RenderScale::FULL);

        let moved = bytes_of(&actual)
            .iter()
            .zip(bytes_of(&edge()))
            .map(|(&new, &old)| new.abs_diff(old))
            .max();
        assert!(moved <= Some(most), "{noise_luminance}: {moved:?}");
    }
}

/// Both of luma 74.
const RED: (u8, u8, u8) = (200, 40, 40);
const GREEN: (u8, u8, u8) = (0, 103, 0);

fn luma(pixel: [u8; 4]) -> u32 {
    (54 * u32::from(pixel[2]) + 183 * u32::from(pixel[1]) + 19 * u32::from(pixel[0]) + 128) >> 8
}

const COLOR_ONLY: Detail = Detail {
    sharpen: 0,
    radius: 0,
    threshold: 0,
    noise_luminance: 0,
    noise_color: 100,
};

#[test]
fn colour_noise_reduction_leaves_grey_alone() {
    let greys = || picture(40, 30, PixelLayout::Bgr32, |x, y| grey(byte(x * 7 + y * 13)));

    let actual = applied(greys(), COLOR_ONLY, RenderScale::FULL);

    assert!(bytes_of(&actual) == bytes_of(&greys()));
}

#[test]
fn colour_noise_reduction_removes_a_colour_checkerboard_and_keeps_the_brightness() {
    let (red, green) = (rgb(RED.0, RED.1, RED.2), rgb(GREEN.0, GREEN.1, GREEN.2));
    assert_eq!((luma(red), luma(green)), (74, 74));
    let board = picture(
        48,
        48,
        PixelLayout::Bgr32,
        |x, y| if (x + y) % 2 == 0 { red } else { green },
    );

    let actual = applied(board, COLOR_ONLY, RenderScale::FULL);

    for y in 20..28 {
        for x in 20..28 {
            let (here, next) = (pixel_at(&actual, x, y), pixel_at(&actual, x + 1, y));
            let channels = here.iter().zip(&next).zip(red.iter().zip(&green)).take(3);
            for ((&here, &next), (&red, &green)) in channels {
                let before = u32::from(red.abs_diff(green));
                let after = u32::from(here.abs_diff(next));
                assert!(after * 10 <= before, "({x}, {y}): {after} of {before}");
            }
            assert!(luma(here).abs_diff(74) <= 1, "({x}, {y}): {}", luma(here));
        }
    }
}

#[test]
fn colour_noise_reduction_keeps_a_colour_edge() {
    let (red, green) = (rgb(RED.0, RED.1, RED.2), rgb(GREEN.0, GREEN.1, GREEN.2));
    let edge = picture(64, 24, PixelLayout::Bgr32, |x, _| if x < 32 { red } else { green });

    let actual = applied(edge, COLOR_ONLY, RenderScale::FULL);

    let difference = |a: [u8; 4], b: [u8; 4]| -> u32 { (0..3).map(|c| u32::from(a[c].abs_diff(b[c]))).sum() };
    let (left, right) = (pixel_at(&actual, 28, 12), pixel_at(&actual, 35, 12));
    assert!(
        difference(left, right) * 10 >= difference(red, green) * 7,
        "{left:?} {right:?}"
    );
    for x in (0..=14).chain(49..64) {
        assert_eq!(pixel_at(&actual, x, 12), if x < 32 { red } else { green }, "column {x}");
    }
}

/// Eight colours that repeat along one axis: the result must repeat too, across the tiles and slabs.
#[test]
fn a_repeating_picture_stays_repeating_across_tiles_and_slabs() {
    let color = |at: usize| {
        let at = at % 8;
        rgb(byte(at * 90), byte(at * at * 20), byte(255 - at * 30))
    };
    for upright in [true, false] {
        let (width, height) = if upright { (600, 24) } else { (24, 600) };
        let source = picture(width, height, PixelLayout::Bgr32, |x, y| {
            color(if upright { x } else { y })
        });

        let actual = applied(source, ALL_STAGES, RenderScale::FULL);

        for at in 24..568 {
            let (here, later) = if upright {
                (pixel_at(&actual, at, 12), pixel_at(&actual, at + 8, 12))
            } else {
                (pixel_at(&actual, 12, at), pixel_at(&actual, 12, at + 8))
            };
            assert_eq!(here, later, "upright {upright}, {at}");
        }
    }
}

#[test]
fn a_large_picture_painted_in_place_equals_the_copying_render() {
    let look = detail_look(ALL_STAGES);
    let source = noise(1200, 901);
    assert!(i64::from(source.width()) * i64::from(source.height()) >= PARALLEL_MIN_PIXELS);
    let expected = render_look(&source, &look).expect("render").expect("a new picture");
    let id = source.id();

    let actual = render_look_owned(Arc::new(source), &look, RenderScale::FULL, &CancelToken::new()).expect("render");

    assert_eq!(actual.id(), id);
    assert!(bytes_of(&actual) == bytes_of(&expected));
}

#[test]
fn detail_comes_after_the_crop_the_turn_and_the_straighten() {
    let crop = Look {
        crop: Some(CropRecipe {
            size: 700,
            ..CropRecipe::default()
        }),
        ..Look::default()
    };
    let turn = Look {
        geometry: Geometry {
            turns: 1,
            ..Geometry::default()
        },
        ..Look::default()
    };
    let straighten = Look {
        geometry: Geometry {
            straighten: 300,
            ..Geometry::default()
        },
        ..Look::default()
    };
    for (name, shape) in [("crop", crop), ("turn", turn), ("straighten", straighten)] {
        let look = Look {
            develop: detail_look(ALL_STAGES).develop,
            ..shape.clone()
        };
        let source = noise(96, 64);
        let shaped = render_look(&source, &shape).expect("render").expect("a new picture");
        let expected = applied(shaped, ALL_STAGES, RenderScale::FULL);

        let actual = render_look(&source, &look).expect("render").expect("a new picture");

        assert!(bytes_of(&actual) == bytes_of(&expected), "{name}");
    }
}

#[test]
fn the_scale_is_that_of_the_source_not_of_the_crop() {
    let shape = Look {
        crop: Some(CropRecipe {
            size: 500,
            ..CropRecipe::default()
        }),
        ..Look::default()
    };
    let look = Look {
        develop: detail_look(ALL_STAGES).develop,
        ..shape.clone()
    };
    let source = noise(96, 64);
    let cropped = render_look(&source, &shape).expect("render").expect("a new picture");
    let expected = applied(cropped, ALL_STAGES, quarter());

    let actual = render_look_cancellable(&source, &look, quarter(), &CancelToken::new())
        .expect("render")
        .expect("a new picture");

    assert!(bytes_of(&actual) == bytes_of(&expected));
}

#[test]
fn a_pixel_that_is_not_opaque_keeps_its_bytes() {
    const ALPHAS: [u8; 6] = [255, 0, 1, 128, 254, 255];
    let source = || {
        picture(48, 36, PixelLayout::Pbgra32, |x, y| {
            let alpha = ALPHAS[(x / 3 + y / 2) % ALPHAS.len()];
            let colour = |value: usize| byte(value).min(alpha);
            [colour(x * 37 + y), colour(x + y * 53), colour(x * 11 + y * 17), alpha]
        })
    };
    let before = source();

    let actual = applied(source(), ALL_STAGES, RenderScale::FULL);

    let mut changed = 0;
    for (new, old) in bytes_of(&actual).chunks_exact(4).zip(bytes_of(&before).chunks_exact(4)) {
        assert_eq!(new[3], old[3]);
        if old[3] == 255 {
            changed += usize::from(new != old);
        } else {
            assert_eq!(new, old);
        }
    }
    assert!(changed > 0);
}

#[test]
fn a_neighbour_that_is_not_opaque_is_read_without_its_alpha() {
    let see_through = |x: usize, y: usize| (x / 3 + y / 2) % 2 == 1;
    let colour = |x: usize, y: usize| [byte(x * 37 + y), byte(x + y * 53), byte(x * 11 + y * 17)];
    let stored = |x: usize, y: usize| colour(x, y).map(|value| premultiply(value, 128));
    let mixed = picture(48, 36, PixelLayout::Pbgra32, |x, y| {
        let ([blue, green, red], alpha) = if see_through(x, y) {
            (stored(x, y), 128)
        } else {
            (colour(x, y), 255)
        };
        [blue, green, red, alpha]
    });
    let opaque = picture(48, 36, PixelLayout::Pbgra32, |x, y| {
        let [blue, green, red] = if see_through(x, y) {
            stored(x, y).map(|value| unpremultiply(value, 128))
        } else {
            colour(x, y)
        };
        [blue, green, red, 255]
    });

    let mixed = applied(mixed, ALL_STAGES, RenderScale::FULL);
    let opaque = applied(opaque, ALL_STAGES, RenderScale::FULL);

    for y in 0..36 {
        for x in (0..48).filter(|&x| !see_through(x, y)) {
            assert_eq!(pixel_at(&mixed, x, y), pixel_at(&opaque, x, y), "({x}, {y})");
        }
    }
}

#[test]
fn a_canceled_render_gives_no_picture() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let source = noise(96, 64);

    let actual = render_look_cancellable(&source, &detail_look(ALL_MAX), RenderScale::FULL, &cancel);

    assert!(matches!(actual, Err(LookError::Canceled)));
}

#[test]
fn a_picture_smaller_than_the_filters_is_rendered() {
    for (width, height) in [(1, 1), (1, 50), (50, 1), (3, 3)] {
        for layout in LAYOUTS {
            let source = picture(width, height, layout, |x, y| grey(byte(x * 80 + y * 40)));

            let actual = applied(source, ALL_MAX, RenderScale::FULL);

            assert_eq!(
                bytes_of(&actual).len(),
                width * height * 4,
                "{width}x{height} {layout:?}"
            );
        }
    }
}

/// FNV-1a.
fn hash(bytes: &[u8]) -> u64 {
    bytes.iter().fold(0xcbf2_9ce4_8422_2325, |hash, &value| {
        (hash ^ u64::from(value)).wrapping_mul(0x0100_0000_01b3)
    })
}

#[test]
fn every_stage_together_gives_the_stored_bytes() {
    let source = picture(37, 29, PixelLayout::Bgr32, |x, y| {
        rgb(byte((x / 5 + y / 4) * 61), byte(x * x + y * 5), byte(x * 7 + y * 13))
    });

    let actual = applied(source, ALL_STAGES, RenderScale::FULL);

    assert_eq!(hash(bytes_of(&actual)), 0xd886_c5ef_e98b_9666);
}

/// Wider than a tile, every window size of the four scales, and pixels that are not opaque.
#[test]
fn every_stage_across_tiles_and_scales_gives_the_stored_bytes() {
    let colours = noise(300, 70);
    let scales = [
        quarter(),
        RenderScale::of((1, 1), (2, 2)),
        RenderScale::of((3, 3), (4, 4)),
        RenderScale::FULL,
    ];
    for (layout, expected) in LAYOUTS.into_iter().zip([0x3316_bdb0_f6cd_895c, 0x2f58_5ff3_e35c_f27f]) {
        let source = || {
            picture(300, 70, layout, |x, y| {
                let [blue, green, red, other] = pixel_at(&colours, x, y);
                let see_through = layout == PixelLayout::Pbgra32 && (x / 7 + y / 3) % 4 == 0;
                [blue, green, red, if see_through { other } else { 255 }]
            })
        };

        let actual: Vec<u8> = scales
            .into_iter()
            .flat_map(|scale| bytes_of(&applied(source(), ALL_STAGES, scale)).to_vec())
            .collect();

        assert_eq!(hash(&actual), expected, "{layout:?}");
    }
}
