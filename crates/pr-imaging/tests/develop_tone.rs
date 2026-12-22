//! Tests for `pr_imaging::develop` (Rust-only feature, `docs/LIGHTROOM-PLAN.md` E2): there is no C# test to port.

use pr_imaging::develop::lut::ToneLut;
use pr_imaging::develop::render::{render_tone, render_with_lut};
use pr_imaging::develop::{EXPOSURE_LIMIT, SLIDER_LIMIT, ToneRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelBufferError, PixelLayout};

fn recipe(exposure: i32, temperature: i32, tint: i32, contrast: i32) -> ToneRecipe {
    ToneRecipe {
        exposure,
        temperature,
        tint,
        contrast,
    }
}

/// A buffer whose pixels walk through many values: `(x * 7 + y * 13 + channel * 31) mod 256`.
fn patterned(width: i32, height: i32, layout: PixelLayout) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, layout).expect("allocate");
    let stride = usize::try_from(buffer.stride()).expect("stride");
    let bytes = buffer.bytes_mut().expect("bytes");
    for (y, row) in bytes.chunks_exact_mut(stride).enumerate() {
        for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
            for (channel, byte) in pixel.iter_mut().enumerate() {
                *byte = u8::try_from((x * 7 + y * 13 + channel * 31) % 256).expect("byte");
            }
        }
    }
    buffer
}

fn solid(value: u8, layout: PixelLayout) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(2, 2, layout).expect("allocate");
    for byte in buffer.bytes_mut().expect("bytes").iter_mut() {
        *byte = value;
    }
    buffer
}

fn bytes_of(buffer: &PixelBuffer) -> Vec<u8> {
    buffer.bytes().expect("bytes").to_vec()
}

#[test]
fn neutral_recipe_returns_none_and_the_identity_table() {
    let source = patterned(5, 3, PixelLayout::Bgr32);
    assert!(render_tone(&source, &ToneRecipe::default()).expect("render").is_none());
    assert!(ToneLut::from_recipe(&ToneRecipe::default()).is_identity());
    assert!(ToneLut::identity().is_identity());
}

#[test]
fn render_tone_returns_none_exactly_when_the_table_is_the_identity() {
    let source = patterned(4, 4, PixelLayout::Bgr32);
    for tiny in [
        recipe(1, 0, 0, 0),
        recipe(0, 1, 0, 0),
        recipe(0, 0, 1, 0),
        recipe(0, 0, 0, 1),
        recipe(-1, 1, -1, 1),
    ] {
        let identity = ToneLut::from_recipe(&tiny).is_identity();
        assert_eq!(
            render_tone(&source, &tiny).expect("render").is_none(),
            identity,
            "{tiny:?}"
        );
    }
    assert!(!ToneLut::from_recipe(&recipe(100, 0, 0, 0)).is_identity());
}

#[test]
fn render_never_changes_the_source() {
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let source = patterned(9, 7, layout);
        let before = bytes_of(&source);
        let id = source.id();
        let edited = render_tone(&source, &recipe(80, 30, -20, 40))
            .expect("render")
            .expect("edited");
        assert_eq!(bytes_of(&source), before, "{layout:?}");
        assert_eq!(source.id(), id);
        assert_ne!(edited.id(), id);
        assert_eq!((edited.width(), edited.height(), edited.layout()), (9, 7, layout));
    }
}

#[test]
fn exposure_table_is_monotonic_in_the_input_and_in_the_exposure() {
    for exposure in (-EXPOSURE_LIMIT..=EXPOSURE_LIMIT).step_by(20) {
        let lut = ToneLut::from_recipe(&recipe(exposure, 0, 0, 0));
        for table in [&lut.blue, &lut.green, &lut.red] {
            assert!(
                table.windows(2).all(|pair| pair[0] <= pair[1]),
                "input order at {exposure}"
            );
        }
    }
    let mut previous = ToneLut::from_recipe(&recipe(-EXPOSURE_LIMIT, 0, 0, 0));
    for exposure in (-EXPOSURE_LIMIT + 10..=EXPOSURE_LIMIT).step_by(10) {
        let next = ToneLut::from_recipe(&recipe(exposure, 0, 0, 0));
        for (low, high) in [
            (&previous.blue, &next.blue),
            (&previous.green, &next.green),
            (&previous.red, &next.red),
        ] {
            assert!(
                low.iter().zip(high.iter()).all(|(a, b)| a <= b),
                "exposure order at {exposure}"
            );
        }
        previous = next;
    }
}

#[test]
fn exposure_moves_mid_grey_the_expected_way() {
    let mid = usize::from(128u8);
    let brighter = ToneLut::from_recipe(&recipe(100, 0, 0, 0));
    let darker = ToneLut::from_recipe(&recipe(-100, 0, 0, 0));
    assert!(brighter.green[mid] > 128 && darker.green[mid] < 128);
    // Black stays black and white stays white under pure exposure.
    assert_eq!((brighter.green[0], darker.green[0]), (0, 0));
    assert_eq!(
        (
            brighter.green[255],
            ToneLut::from_recipe(&recipe(EXPOSURE_LIMIT, 0, 0, 0)).green[255]
        ),
        (255, 255)
    );
}

#[test]
fn temperature_warms_and_tint_shifts_green() {
    let mid = usize::from(128u8);
    let warm = ToneLut::from_recipe(&recipe(0, 60, 0, 0));
    assert!(warm.red[mid] > 128 && warm.blue[mid] < 128 && warm.green[mid] == 128);
    let cool = ToneLut::from_recipe(&recipe(0, -60, 0, 0));
    assert!(cool.red[mid] < 128 && cool.blue[mid] > 128);
    let magenta = ToneLut::from_recipe(&recipe(0, 0, 60, 0));
    assert!(magenta.green[mid] < 128 && magenta.red[mid] == 128 && magenta.blue[mid] == 128);
    let green = ToneLut::from_recipe(&recipe(0, 0, -60, 0));
    assert!(green.green[mid] > 128);
}

#[test]
fn contrast_spreads_around_mid_grey_and_the_minimum_flattens() {
    let strong = ToneLut::from_recipe(&recipe(0, 0, 0, SLIDER_LIMIT));
    assert!(strong.green[64] < 64 && strong.green[192] > 192);
    assert_eq!((strong.green[0], strong.green[255]), (0, 255));
    let flat = ToneLut::from_recipe(&recipe(0, 0, 0, -SLIDER_LIMIT));
    assert!(flat.green.iter().all(|&value| value == flat.green[0]));
    assert!((127..=128).contains(&flat.green[0]));
}

#[test]
fn recipe_values_outside_their_range_are_clamped() {
    let wild = recipe(i32::MIN, i32::MAX, i32::MIN, i32::MAX);
    assert_eq!(
        wild.clamped(),
        recipe(-EXPOSURE_LIMIT, SLIDER_LIMIT, -SLIDER_LIMIT, SLIDER_LIMIT)
    );
    assert_eq!(ToneLut::from_recipe(&wild), ToneLut::from_recipe(&wild.clamped()));
    let other = recipe(i32::MAX, i32::MIN, i32::MAX, i32::MIN);
    assert_eq!(ToneLut::from_recipe(&other), ToneLut::from_recipe(&other.clamped()));
}

#[test]
fn extreme_recipes_render_valid_images_of_the_same_size() {
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        for extreme in [
            recipe(EXPOSURE_LIMIT, SLIDER_LIMIT, SLIDER_LIMIT, SLIDER_LIMIT),
            recipe(-EXPOSURE_LIMIT, -SLIDER_LIMIT, -SLIDER_LIMIT, -SLIDER_LIMIT),
            recipe(i32::MAX, i32::MIN, i32::MAX, i32::MIN),
        ] {
            let source = patterned(11, 5, layout);
            let edited = render_tone(&source, &extreme).expect("render").expect("edited");
            assert_eq!((edited.width(), edited.height()), (11, 5));
            assert_eq!(
                edited.bytes().expect("bytes").len(),
                source.bytes().expect("bytes").len()
            );
        }
    }
}

#[test]
fn bgr32_keeps_the_fourth_byte() {
    let source = patterned(8, 8, PixelLayout::Bgr32);
    let edited = render_tone(&source, &recipe(50, 0, 0, 0))
        .expect("render")
        .expect("edited");
    let before = source.bytes().expect("bytes");
    let after = edited.bytes().expect("bytes");
    assert!(
        before
            .chunks_exact(4)
            .zip(after.chunks_exact(4))
            .all(|(a, b)| a[3] == b[3])
    );
}

#[test]
fn pbgra32_keeps_alpha_and_never_lets_colour_pass_it() {
    // Every alpha value with every colour value up to it.
    let mut source = PixelBuffer::allocate(256, 256, PixelLayout::Pbgra32).expect("allocate");
    let stride = usize::try_from(source.stride()).expect("stride");
    for (alpha, row) in source.bytes_mut().expect("bytes").chunks_exact_mut(stride).enumerate() {
        for (colour, pixel) in row.chunks_exact_mut(4).enumerate() {
            let value = u8::try_from(colour.min(alpha)).expect("byte");
            pixel.copy_from_slice(&[value, value, value, u8::try_from(alpha).expect("byte")]);
        }
    }
    for extreme in [
        recipe(EXPOSURE_LIMIT, 100, -100, 100),
        recipe(-EXPOSURE_LIMIT, -100, 100, -100),
        recipe(60, 20, 10, 30),
    ] {
        let edited = render_tone(&source, &extreme).expect("render").expect("edited");
        let before = source.bytes().expect("bytes");
        let after = edited.bytes().expect("bytes");
        for (a, b) in before.chunks_exact(4).zip(after.chunks_exact(4)) {
            assert_eq!(a[3], b[3], "alpha is copied");
            assert!(
                b[0] <= b[3] && b[1] <= b[3] && b[2] <= b[3],
                "colour {b:?} must not exceed alpha"
            );
            if a[3] == 0 {
                assert_eq!(a, b, "a transparent pixel is copied");
            }
        }
    }
}

#[test]
fn pbgra32_opaque_pixels_use_the_table_directly() {
    let source = patterned(16, 4, PixelLayout::Pbgra32);
    let opaque = {
        let mut copy = PixelBuffer::allocate(16, 4, PixelLayout::Pbgra32).expect("allocate");
        for (to, from) in copy
            .bytes_mut()
            .expect("bytes")
            .chunks_exact_mut(4)
            .zip(source.bytes().expect("bytes").chunks_exact(4))
        {
            to.copy_from_slice(&[from[0], from[1], from[2], 255]);
        }
        copy
    };
    let adjust = recipe(40, 25, 0, 10);
    let lut = ToneLut::from_recipe(&adjust);
    let edited = render_tone(&opaque, &adjust).expect("render").expect("edited");
    for (from, to) in opaque
        .bytes()
        .expect("bytes")
        .chunks_exact(4)
        .zip(edited.bytes().expect("bytes").chunks_exact(4))
    {
        assert_eq!(
            to,
            [
                lut.blue[usize::from(from[0])],
                lut.green[usize::from(from[1])],
                lut.red[usize::from(from[2])],
                255
            ]
        );
    }
}

#[test]
fn a_big_image_is_the_same_as_the_table_applied_pixel_by_pixel() {
    // 1200 x 1000 pixels is above the threshold that splits the work between threads.
    let source = patterned(1200, 1000, PixelLayout::Bgr32);
    let adjust = recipe(-35, 15, 5, 20);
    let lut = ToneLut::from_recipe(&adjust);
    let edited = render_with_lut(&source, &lut).expect("render");
    let expected: Vec<u8> = source
        .bytes()
        .expect("bytes")
        .chunks_exact(4)
        .flat_map(|p| {
            [
                lut.blue[usize::from(p[0])],
                lut.green[usize::from(p[1])],
                lut.red[usize::from(p[2])],
                p[3],
            ]
        })
        .collect();
    assert_eq!(edited.bytes().expect("bytes"), expected.as_slice());
}

#[test]
fn render_with_the_identity_table_copies_the_bytes() {
    let source = patterned(6, 6, PixelLayout::Bgr32);
    let copy = render_with_lut(&source, &ToneLut::identity()).expect("render");
    assert_eq!(bytes_of(&copy), bytes_of(&source));
    assert_ne!(copy.id(), source.id());
}

#[test]
fn a_disposed_source_is_an_error() {
    let mut source = solid(100, PixelLayout::Bgr32);
    source.dispose();
    assert_eq!(
        render_tone(&source, &recipe(50, 0, 0, 0)).expect_err("disposed"),
        PixelBufferError::Disposed
    );
}

#[test]
fn bright_exposure_on_a_solid_image_gives_a_solid_brighter_image() {
    let edited = render_tone(&solid(100, PixelLayout::Bgr32), &recipe(100, 0, 0, 0))
        .expect("render")
        .expect("edited");
    let first = edited.bytes().expect("bytes")[0];
    assert!(first > 100);
    assert!(
        edited
            .bytes()
            .expect("bytes")
            .chunks_exact(4)
            .all(|p| p[0] == first && p[1] == first && p[2] == first)
    );
}
