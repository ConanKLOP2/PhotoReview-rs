//! The lens profile of a file in a render (Rust-only).

use std::sync::Arc;

use pr_imaging::develop::render::render_look;
use pr_imaging::develop::{LensProfile, LensRecipe, Look, RawRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

const WIDTH: i32 = 601;
const HEIGHT: i32 = 801;

fn image(pixel: impl Fn(i32, i32) -> u8) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(WIDTH, HEIGHT, PixelLayout::Bgr32).expect("allocate");
    for y in 0..HEIGHT {
        let row = buffer.get_row_mut(y).expect("row");
        for (x, to) in (0..WIDTH).zip(row.chunks_exact_mut(4)) {
            let value = pixel(x, y);
            to.copy_from_slice(&[value, value, value, 255]);
        }
    }
    buffer
}

fn at(buffer: &PixelBuffer, x: i32, y: i32) -> [u8; 3] {
    let row = buffer.get_row(y).expect("row");
    let start = usize::try_from(x).expect("column") * 4;
    [row[start], row[start + 1], row[start + 2]]
}

fn warp(k0: f64, k1: f64) -> LensProfile {
    LensProfile {
        warp: Some([[k0, k1, 0.0, 0.0]; 3]),
        vignette: None,
        vignette_after_warp: false,
    }
}

/// A look developed from sensor data that applies `profile`.
fn with(profile: LensProfile) -> Look {
    Look {
        raw: RawRecipe {
            source: 1,
            profile: 1,
            ..RawRecipe::default()
        },
        profile: Some(Arc::new(profile)),
        ..Look::default()
    }
}

fn rendered(src: &PixelBuffer, look: &Look) -> PixelBuffer {
    render_look(src, look).expect("render").expect("a new picture")
}

fn assert_near(actual: f64, expected: f64, within: f64) {
    assert!((actual - expected).abs() <= within, "{actual} for {expected}");
}

fn assert_point(actual: (f64, f64), expected: (f64, f64), within: f64) {
    assert_near(actual.0, expected.0, within);
    assert_near(actual.1, expected.1, within);
}

#[test]
fn a_profile_counts_only_when_the_recipe_asks_for_it() {
    let source = image(|x, _| u8::try_from(x / 4).expect("a byte"));
    let asked = with(warp(1.0, -0.1));
    let not_asked = Look {
        raw: RawRecipe {
            source: 1,
            ..RawRecipe::default()
        },
        ..asked.clone()
    };
    let no_sensor = Look {
        raw: RawRecipe {
            profile: 1,
            ..RawRecipe::default()
        },
        ..asked.clone()
    };

    for look in [not_asked, no_sensor] {
        assert!(look.lens_profile().is_none() && !look.reshapes());
        assert!(render_look(&source, &look).expect("render").is_none());
    }
    assert!(asked.lens_profile().is_some() && asked.reshapes());
    assert_eq!(asked.size(WIDTH, HEIGHT), (WIDTH, HEIGHT));
}

#[test]
fn a_profile_that_changes_nothing_leaves_every_byte() {
    let source = image(|x, y| u8::try_from((x * 7 + y * 13) % 251).expect("a byte"));

    let shown = rendered(&source, &with(warp(1.0, 0.0)));

    assert_eq!(shown.bytes().expect("bytes"), source.bytes().expect("bytes"));
}

#[test]
fn the_warp_gives_the_captured_place_of_each_corrected_pixel() {
    // (150, 200) from the middle at r^2 = 0.24930, so the factor is 0.97507.
    let look = with(warp(1.0, -0.1));

    let from = look.source_point(450.0, 600.0, WIDTH, HEIGHT);

    assert_point(from, (446.260_48, 595.013_97), 1e-4);
    assert_point(look.shown_point(from.0, from.1, WIDTH, HEIGHT), (450.0, 600.0), 1e-6);
    // What is rendered there is what lies at that place of the photo.
    let source = image(|x, y| u8::try_from(x / 4 + y / 8).expect("a byte"));
    let shown = rendered(&source, &look);
    for (x, y) in [(450, 600), (20, 30), (580, 400), (300, 780)] {
        let (from_x, from_y) = look.source_point(f64::from(x), f64::from(y), WIDTH, HEIGHT);
        assert_near(f64::from(at(&shown, x, y)[1]), from_x / 4.0 + from_y / 8.0, 2.0);
    }
}

#[test]
fn a_profile_that_reaches_outside_the_photo_is_zoomed_until_it_does_not() {
    let look = with(warp(1.0, 0.1));

    for (x, y) in [(0, 0), (600, 0), (0, 800), (600, 800), (0, 400), (300, 0), (600, 400)] {
        let (from_x, from_y) = look.source_point(f64::from(x), f64::from(y), WIDTH, HEIGHT);
        assert!((-1e-3..=600.001).contains(&from_x), "({x}, {y}): {from_x}");
        assert!((-1e-3..=800.001).contains(&from_y), "({x}, {y}): {from_y}");
    }
    // Not further than that: a corner still shows the corner.
    assert_point(look.source_point(0.0, 0.0, WIDTH, HEIGHT), (0.0, 0.0), 2.0);
}

#[test]
fn the_profile_comes_before_the_manual_values_in_one_map() {
    let lens = LensRecipe {
        distortion: 40,
        ..LensRecipe::default()
    };
    let manual = Look {
        lens,
        ..Look::default()
    };
    let profile = with(warp(1.0, -0.1));
    let both = Look {
        lens,
        ..profile.clone()
    };

    for (x, y) in [(10.0, 20.0), (450.0, 600.0), (590.0, 400.0)] {
        let (between_x, between_y) = manual.source_point(x, y, WIDTH, HEIGHT);
        let expected = profile.source_point(between_x, between_y, WIDTH, HEIGHT);
        let from = both.source_point(x, y, WIDTH, HEIGHT);
        assert_point(from, expected, 1e-6);
        assert_point(both.shown_point(from.0, from.1, WIDTH, HEIGHT), (x, y), 1e-6);
    }
}

#[test]
fn three_planes_sample_red_and_blue_at_their_own_places() {
    let source = image(|x, _| u8::try_from(x / 4).expect("a byte"));
    let look = with(LensProfile {
        warp: Some([[0.9, 0.0, 0.0, 0.0], [1.0, 0.0, 0.0, 0.0], [0.8, 0.0, 0.0, 0.0]]),
        vignette: None,
        vignette_after_warp: false,
    });

    let [blue, green, red] = at(&rendered(&source, &look), 450, 400);

    // Green stays at x = 450, red comes from 435 and blue from 420.
    assert_near(f64::from(green), 112.0, 1.0);
    assert_near(f64::from(red), 108.75, 1.0);
    assert_near(f64::from(blue), 105.0, 1.0);
}

#[test]
fn the_corner_light_of_a_profile_lifts_the_corners() {
    // The corner lies at r^2 = 0.99721, so the linear light is multiplied by 1.4986.
    let source = image(|_, _| 100);
    let look = with(LensProfile {
        warp: None,
        vignette: Some([0.5, 0.0, 0.0, 0.0, 0.0]),
        vignette_after_warp: false,
    });

    let shown = rendered(&source, &look);

    assert_near(f64::from(at(&shown, 300, 400)[1]), 100.0, 1.0);
    assert_near(f64::from(at(&shown, 0, 0)[1]), 121.0, 1.0);
}

#[test]
fn the_order_of_the_file_says_which_radius_the_corner_light_uses() {
    let source = image(|_, _| 80);
    let shown = |vignette_after_warp| {
        let look = with(LensProfile {
            vignette: Some([2.0, 0.0, 0.0, 0.0, 0.0]),
            vignette_after_warp,
            ..warp(1.0, -0.15)
        });
        f64::from(at(&rendered(&source, &look), 525, 700)[1])
    };

    // At r^2 = 0.5609 of the corrected picture, which shows the captured radius r^2 = 0.4705.
    assert_near(shown(false), 109.9, 1.0);
    assert_near(shown(true), 114.6, 1.0);
}
