//! Tests for `pr_imaging::develop` (Rust-only feature, `docs/LIGHTROOM-PLAN.md` E2): there is no C# test to port.

use pr_imaging::develop::lut::ToneLut;
use pr_imaging::develop::render::{
    MAX_THREADS, PARALLEL_MIN_PIXELS, premultiply, render_tone, render_with_lut, unpremultiply, worker_count,
};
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
        let lut = ToneLut::from_recipe(&tiny);
        match render_tone(&source, &tiny).expect("render") {
            None => assert!(lut.is_identity(), "{tiny:?}"),
            Some(edited) => {
                assert!(!lut.is_identity(), "{tiny:?}");
                assert_eq!(
                    bytes_of(&edited),
                    bytes_of(&render_with_lut(&source, &lut).expect("render")),
                    "{tiny:?}"
                );
            }
        }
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
fn extreme_recipes_render_the_table_of_their_clamped_recipe() {
    for extreme in [
        recipe(EXPOSURE_LIMIT, SLIDER_LIMIT, SLIDER_LIMIT, SLIDER_LIMIT),
        recipe(-EXPOSURE_LIMIT, -SLIDER_LIMIT, -SLIDER_LIMIT, -SLIDER_LIMIT),
        recipe(i32::MAX, i32::MIN, i32::MAX, i32::MIN),
    ] {
        let lut = ToneLut::from_recipe(&extreme);
        let source = patterned(11, 5, PixelLayout::Bgr32);
        let edited = render_tone(&source, &extreme).expect("render").expect("edited");
        assert_eq!(
            (edited.width(), edited.height(), edited.layout()),
            (11, 5, PixelLayout::Bgr32)
        );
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
        assert_eq!(edited.bytes().expect("bytes"), expected.as_slice(), "{extreme:?}");

        let pbgra = patterned(11, 5, PixelLayout::Pbgra32);
        let rendered = render_tone(&pbgra, &extreme).expect("render").expect("edited");
        let before = pbgra.bytes().expect("bytes");
        let after = rendered.bytes().expect("bytes");
        assert_eq!(before.len(), after.len());
        assert!(
            before
                .chunks_exact(4)
                .zip(after.chunks_exact(4))
                .all(|(a, b)| a[3] == b[3] && b[..3].iter().all(|&c| c <= b[3]))
        );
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

fn table_at(table: &[u8; 256]) -> [u8; 6] {
    [0usize, 16, 64, 128, 192, 255].map(|input| table[input])
}

/// Values worked out independently of the Rust code with the formulas of `lut.rs` (sRGB curve, `2^stops`, contrast slope), at the inputs
/// 0, 16, 64, 128, 192 and 255.
#[test]
fn tables_match_hand_computed_anchor_values() {
    let cases = [
        (
            recipe(100, 0, 0, 0),
            [0, 26, 90, 176, 255, 255],
            [0, 26, 90, 176, 255, 255],
            [0, 26, 90, 176, 255, 255],
        ),
        (
            recipe(-150, 0, 0, 0),
            [0, 6, 37, 78, 120, 160],
            [0, 6, 37, 78, 120, 160],
            [0, 6, 37, 78, 120, 160],
        ),
        (
            recipe(0, 60, 0, 0),
            [0, 14, 58, 116, 175, 233],
            [0, 16, 64, 128, 192, 255],
            [0, 19, 71, 141, 211, 255],
        ),
        (
            recipe(0, 0, -40, 0),
            [0, 16, 64, 128, 192, 255],
            [0, 17, 67, 133, 199, 255],
            [0, 16, 64, 128, 192, 255],
        ),
        (
            recipe(0, 0, 0, 50),
            [0, 0, 32, 128, 224, 255],
            [0, 0, 32, 128, 224, 255],
            [0, 0, 32, 128, 224, 255],
        ),
        (
            recipe(0, 0, 0, -30),
            [38, 49, 83, 128, 173, 217],
            [38, 49, 83, 128, 173, 217],
            [38, 49, 83, 128, 173, 217],
        ),
        (
            recipe(50, 20, -10, 15),
            [0, 4, 65, 148, 231, 255],
            [0, 5, 69, 155, 241, 255],
            [0, 6, 71, 159, 247, 255],
        ),
    ];
    for (adjust, blue, green, red) in cases {
        let lut = ToneLut::from_recipe(&adjust);
        assert_eq!(table_at(&lut.blue), blue, "blue {adjust:?}");
        assert_eq!(table_at(&lut.green), green, "green {adjust:?}");
        assert_eq!(table_at(&lut.red), red, "red {adjust:?}");
    }
}

#[test]
fn a_table_is_the_identity_only_when_all_three_channels_are() {
    let mut blue = ToneLut::identity();
    blue.blue[10] = 11;
    let mut green = ToneLut::identity();
    green.green[200] = 199;
    let mut red = ToneLut::identity();
    red.red[0] = 1;
    for changed in [blue, green, red] {
        assert!(!changed.is_identity());
    }
}

#[test]
fn worker_count_follows_the_size_the_stride_and_the_hardware() {
    assert_eq!(worker_count(PARALLEL_MIN_PIXELS - 1, 4096, 8), 1);
    assert_eq!(worker_count(PARALLEL_MIN_PIXELS, 4096, 8), 8);
    assert_eq!(worker_count(PARALLEL_MIN_PIXELS, 4096, 3), 3);
    assert_eq!(worker_count(PARALLEL_MIN_PIXELS, 4096, 64), MAX_THREADS);
    assert_eq!(worker_count(PARALLEL_MIN_PIXELS, 4096, 0), 1);
    assert_eq!(worker_count(PARALLEL_MIN_PIXELS, 0, 8), 1);
    assert_eq!(worker_count(i64::MAX, 4096, 4), 4);
    assert_eq!(worker_count(0, 4096, 8), 1);
}

#[test]
fn unpremultiply_and_premultiply_round_as_documented() {
    for (colour, alpha, expected) in [
        (0, 1, 0),
        (1, 1, 255),
        (100, 200, 128),
        (50, 100, 128),
        (64, 128, 128),
        (255, 10, 255),
        (200, 254, 201),
        (7, 3, 255),
        (1, 254, 1),
        (128, 129, 253),
    ] {
        assert_eq!(
            unpremultiply(colour, alpha),
            expected,
            "unpremultiply({colour}, {alpha})"
        );
    }
    for (colour, alpha, expected) in [
        (255, 128, 128),
        (128, 128, 64),
        (200, 100, 78),
        (1, 254, 1),
        (0, 50, 0),
        (255, 1, 1),
        (255, 254, 254),
        (37, 77, 11),
    ] {
        assert_eq!(premultiply(colour, alpha), expected, "premultiply({colour}, {alpha})");
    }
}

fn pbgra_pixels(pixels: &[[u8; 4]]) -> PixelBuffer {
    let mut buffer =
        PixelBuffer::allocate(i32::try_from(pixels.len()).expect("width"), 1, PixelLayout::Pbgra32).expect("allocate");
    for (to, from) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).zip(pixels) {
        to.copy_from_slice(from);
    }
    buffer
}

#[test]
fn partial_alpha_goes_through_unpremultiply_table_premultiply() {
    let source = pbgra_pixels(&[
        [64, 32, 16, 128],
        [10, 20, 30, 60],
        [200, 100, 50, 250],
        [9, 8, 7, 0],
        [5, 6, 7, 255],
    ]);
    let identity = render_with_lut(&source, &ToneLut::identity()).expect("render");
    assert_eq!(identity.bytes().expect("bytes"), source.bytes().expect("bytes"));

    let mut invert = ToneLut::identity();
    for table in [&mut invert.blue, &mut invert.green, &mut invert.red] {
        table.reverse();
    }
    let inverted = render_with_lut(&source, &invert).expect("render");
    assert_eq!(
        inverted.bytes().expect("bytes"),
        [
            64, 96, 112, 128, 50, 40, 30, 60, 50, 150, 200, 250, 9, 8, 7, 0, 250, 249, 248, 255
        ]
    );
}

#[test]
fn only_the_all_zero_recipe_is_neutral() {
    assert!(ToneRecipe::default().is_neutral());
    for changed in [
        recipe(1, 0, 0, 0),
        recipe(0, -1, 0, 0),
        recipe(0, 0, 1, 0),
        recipe(0, 0, 0, -1),
    ] {
        assert!(!changed.is_neutral(), "{changed:?}");
    }
}
