//! Rust-only (Develop): the vignette.

use std::sync::Arc;

use pr_core::sync::CancelToken;
use pr_imaging::develop::render::{render_crop, render_look, render_look_owned};
use pr_imaging::develop::vignette::VignetteMap;
use pr_imaging::develop::{CropRecipe, Detail, DevelopTone, Geometry, Look, RenderScale, Vignette};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

fn vignette(amount: i32, midpoint: i32, feather: i32) -> Vignette {
    Vignette {
        amount,
        midpoint,
        feather,
    }
}

fn look(vignette: Vignette) -> Look {
    Look {
        develop: DevelopTone {
            vignette,
            ..DevelopTone::default()
        },
        ..Look::default()
    }
}

/// An opaque buffer whose colour at `(x, y)` is `colour(x, y)`.
fn picture(width: i32, height: i32, colour: impl Fn(usize, usize) -> [u8; 3]) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    let stride = usize::try_from(buffer.stride()).expect("stride");
    for (y, row) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(stride).enumerate() {
        for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
            let [blue, green, red] = colour(x, y);
            pixel.copy_from_slice(&[blue, green, red, 255]);
        }
    }
    buffer
}

fn grey(width: i32, height: i32) -> PixelBuffer {
    picture(width, height, |_, _| [200; 3])
}

fn patterned(width: i32, height: i32) -> PixelBuffer {
    picture(width, height, |x, y| {
        [0, 1, 2].map(|channel| u8::try_from((x * 7 + y * 13 + channel * 31) % 256).expect("byte"))
    })
}

fn rendered(source: &PixelBuffer, look: &Look) -> PixelBuffer {
    render_look(source, look).expect("render").expect("a changed picture")
}

fn at(buffer: &PixelBuffer, x: usize, y: usize) -> [u8; 3] {
    let row = buffer.get_row(i32::try_from(y).expect("y")).expect("row");
    [row[x * 4], row[x * 4 + 1], row[x * 4 + 2]]
}

fn assert_same(left: &PixelBuffer, right: &PixelBuffer, what: &str) {
    assert_eq!((left.width(), left.height()), (right.width(), right.height()), "{what}");
    assert!(left.bytes().expect("bytes") == right.bytes().expect("bytes"), "{what}");
}

#[test]
fn a_neutral_vignette_needs_no_map() {
    assert!(VignetteMap::of(&Vignette::default(), 96, 64).is_none());
    assert!(VignetteMap::of(&vignette(0, 50, 0), 96, 64).is_none());
    assert!(VignetteMap::of(&vignette(-50, 0, 0), 0, 64).is_none());
    assert!(VignetteMap::of(&vignette(-50, 0, 0), 96, -1).is_none());
}

#[test]
fn the_amount_darkens_or_brightens_towards_the_corners() {
    let source = grey(100, 100);
    let dark = rendered(&source, &look(vignette(-100, 0, 0)));
    assert_eq!(at(&dark, 0, 0), [0; 3]);
    assert_eq!(at(&dark, 50, 50), [200; 3]);
    assert_eq!(at(&dark, 0, 50), [70; 3]);

    assert_eq!(at(&rendered(&source, &look(vignette(-50, 0, 0))), 0, 0), [100; 3]);
    assert_eq!(at(&rendered(&source, &look(vignette(50, 0, 0))), 0, 0), [228; 3]);
}

#[test]
fn the_midpoint_works_at_both_ends_of_the_softness() {
    let source = grey(100, 100);
    for (midpoint, feather, expected) in [(-100, 100, 44), (100, 100, 197), (-100, -100, 0), (100, -100, 200)] {
        let dark = rendered(&source, &look(vignette(-100, midpoint, feather)));
        assert_eq!(at(&dark, 10, 50), [expected; 3], "{midpoint} {feather}");
        assert_eq!(at(&dark, 50, 50), [200; 3], "{midpoint} {feather}");
    }
    // Midpoint and softness at the top: the corner gets less than the full amount.
    assert_eq!(at(&rendered(&source, &look(vignette(-100, 100, 100))), 0, 0), [67; 3]);
}

#[test]
fn the_picture_is_symmetric_across_both_axes() {
    for (width, height) in [(100_usize, 100_usize), (101, 67), (64, 33)] {
        let source = grey(
            i32::try_from(width).expect("width"),
            i32::try_from(height).expect("height"),
        );
        let dark = rendered(&source, &look(vignette(-80, -40, 20)));
        let corner = at(&dark, 0, 0);
        assert!(corner[0] < 200, "{width}x{height}");
        for (x, y) in [(width - 1, 0), (0, height - 1), (width - 1, height - 1)] {
            assert_eq!(at(&dark, x, y), corner, "{width}x{height} at {x},{y}");
        }
        for y in 0..height {
            for x in 0..width {
                let here = at(&dark, x, y);
                assert_eq!(at(&dark, width - 1 - x, y), here, "{width}x{height} at {x},{y}");
                assert_eq!(at(&dark, x, height - 1 - y), here, "{width}x{height} at {x},{y}");
            }
        }
    }
}

#[test]
fn a_turned_picture_gets_the_turned_vignette() {
    let source = grey(120, 80);
    let dark = look(vignette(-70, -20, 0));
    let upright = rendered(&source, &dark);
    for turns in 1..=3 {
        let turn = Look {
            geometry: Geometry {
                turns,
                straighten: 0,
                ..Geometry::default()
            },
            ..Look::default()
        };
        let turned_dark = Look {
            geometry: turn.geometry,
            ..dark.clone()
        };
        assert_same(
            &rendered(&source, &turned_dark),
            &rendered(&upright, &turn),
            &format!("turns {turns}"),
        );
    }
}

#[test]
fn the_vignette_follows_the_cropped_and_straightened_frame() {
    let dark = look(vignette(-70, -20, 0));

    let source = patterned(120, 80);
    let crop = CropRecipe {
        ratio_width: 1,
        ratio_height: 1,
        size: 700,
        offset_x: 600,
        offset_y: -300,
    };
    let cropped = render_crop(&source, &crop).expect("render").expect("cropped");
    let both = Look {
        crop: Some(crop),
        ..dark.clone()
    };
    assert_same(&rendered(&source, &both), &rendered(&cropped, &dark), "crop");

    let straightened = Look {
        geometry: Geometry {
            turns: 0,
            straighten: 500,
            ..Geometry::default()
        },
        ..dark.clone()
    };
    let (width, height) = straightened.size(120, 80);
    assert!(width < 120 && height < 80, "{width}x{height}");
    assert_same(
        &rendered(&grey(120, 80), &straightened),
        &rendered(&grey(width, height), &dark),
        "straighten",
    );
}

#[test]
fn every_band_of_a_large_picture_uses_its_own_rows() {
    // Above the size that is split between threads.
    let dark = vignette(-100, 0, 0);
    let map = VignetteMap::of(&dark, 1200, 900).expect("map");
    let copied = rendered(&grey(1200, 900), &look(dark));
    let owned = render_look_owned(
        Arc::new(grey(1200, 900)),
        &look(dark),
        RenderScale::FULL,
        &CancelToken::none(),
    )
    .expect("render");
    for y in 0..900 {
        for x in 0..1200 {
            let expected = map.apply(x, y, [200; 3]);
            assert_eq!(at(&copied, x, y), expected, "copied at {x},{y}");
            assert_eq!(at(&owned, x, y), expected, "owned at {x},{y}");
        }
    }
}

#[test]
fn every_size_of_a_photo_gets_the_same_picture() {
    for settings in [vignette(-100, 0, 0), vignette(-100, 0, -100), vignette(100, -100, -100)] {
        let small = rendered(&grey(400, 300), &look(settings));
        let large = rendered(&grey(1600, 1200), &look(settings));
        for y in 0..300 {
            for x in 0..400 {
                let here = at(&small, x, y)[0];
                for inside in [1, 2] {
                    let there = at(&large, 4 * x + inside, 4 * y + inside)[0];
                    assert!(here.abs_diff(there) <= 2, "{settings:?} at {x},{y}: {here} {there}");
                }
            }
        }
    }
}

#[test]
fn the_vignette_comes_after_sharpening() {
    let source = patterned(96, 64);
    let dark = vignette(-60, -30, 0);
    let mut sharpened = Look::default();
    sharpened.develop.detail = Detail {
        sharpen: 100,
        ..Detail::default()
    };
    let mut both = sharpened.clone();
    both.develop.vignette = dark;

    let without = render_look(&source, &sharpened).expect("render");
    let without = without.as_ref().unwrap_or(&source);
    let with = rendered(&source, &both);
    let map = VignetteMap::of(&dark, 96, 64).expect("map");
    for y in 0..64 {
        for x in 0..96 {
            assert_eq!(at(&with, x, y), map.apply(x, y, at(without, x, y)), "at {x},{y}");
        }
    }
    let owned = render_look_owned(
        Arc::new(patterned(96, 64)),
        &both,
        RenderScale::FULL,
        &CancelToken::none(),
    )
    .expect("render");
    assert_same(&owned, &with, "owned");
}

#[test]
fn a_frame_of_one_row_or_column_is_rendered() {
    for (width, height) in [(1, 1), (1, 50), (50, 1)] {
        let dark = rendered(&grey(width, height), &look(vignette(-100, -100, 0)));
        assert_eq!((dark.width(), dark.height()), (width, height));
    }
    let map = VignetteMap::of(&vignette(-100, -100, 0), 4, 4).expect("map");
    assert_eq!(map.apply(4, 0, [200; 3]), [200; 3]);
    assert_eq!(map.apply(0, 4, [200; 3]), [200; 3]);
}

#[test]
fn the_colour_never_exceeds_the_alpha() {
    const ALPHAS: [u8; 5] = [0, 1, 128, 254, 255];
    let mut source = PixelBuffer::allocate(5, 1, PixelLayout::Pbgra32).expect("allocate");
    for (pixel, alpha) in source.bytes_mut().expect("bytes").chunks_exact_mut(4).zip(ALPHAS) {
        pixel.fill(alpha);
    }
    for amount in [-100, 100] {
        let changed = rendered(&source, &look(vignette(amount, -100, 0)));
        let row = changed.get_row(0).expect("row");
        for (pixel, alpha) in row.chunks_exact(4).zip(ALPHAS) {
            assert_eq!(pixel[3], alpha, "amount {amount}");
            assert!(
                pixel[..3].iter().all(|&colour| colour <= alpha),
                "amount {amount}: {pixel:?}"
            );
        }
    }
}
