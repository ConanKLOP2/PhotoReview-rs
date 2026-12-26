//! Saturation and vibrance (Rust-only). The expected values come from a separate script of the same integer formulas.

use pr_core::edit::recipe::EditRecipe;
use pr_imaging::develop::color::ColorTable;
use pr_imaging::develop::lut::ToneLut;
use pr_imaging::develop::render::{PARALLEL_MIN_PIXELS, premultiply, render_look, unpremultiply};
use pr_imaging::develop::{ColorMix, Detail, DevelopTone, Look, ToneRecipe, Vignette};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

fn colour(saturation: i32, vibrance: i32) -> DevelopTone {
    DevelopTone {
        saturation,
        vibrance,
        ..DevelopTone::default()
    }
}

fn table(saturation: i32, vibrance: i32) -> ColorTable {
    ColorTable::of(&colour(saturation, vibrance)).expect("table")
}

fn look(saturation: i32, vibrance: i32) -> Look {
    Look {
        develop: colour(saturation, vibrance),
        ..Look::default()
    }
}

fn buffer_of(pixels: &[[u8; 4]], width: i32, layout: PixelLayout) -> PixelBuffer {
    let height = i32::try_from(pixels.len()).expect("length") / width;
    let mut buffer = PixelBuffer::allocate(width, height, layout).expect("allocate");
    for (to, from) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).zip(pixels) {
        to.copy_from_slice(from);
    }
    buffer
}

fn rendered(source: &PixelBuffer, look: &Look) -> Vec<u8> {
    let out = render_look(source, look).expect("render").expect("an image");
    assert_eq!((out.width(), out.height()), (source.width(), source.height()));
    out.bytes().expect("bytes").to_vec()
}

#[test]
fn neutral_colour_values_build_no_table() {
    assert!(ColorTable::of(&DevelopTone::default()).is_none());
}

#[test]
fn colour_values_outside_their_range_are_clamped() {
    assert_eq!(table(i32::MAX, i32::MAX), table(100, 100));
    assert_eq!(table(i32::MIN, i32::MIN), table(-100, -100));
}

#[test]
fn a_grey_pixel_is_unchanged_by_every_combination() {
    for (saturation, vibrance) in [
        (-100, 0),
        (100, 0),
        (0, -100),
        (0, 100),
        (100, 100),
        (-100, -100),
        (-37, 50),
    ] {
        let table = table(saturation, vibrance);
        for level in 0..=u8::MAX {
            assert_eq!(table.apply([level; 3]), [level; 3], "{saturation} {vibrance}");
        }
    }
}

#[test]
fn saturation_and_vibrance_move_pixels_away_from_or_towards_their_grey() {
    let pixels = [[110, 120, 140], [20, 40, 220], [200, 90, 30]];
    for (saturation, vibrance, expected) in [
        (-100, 0, [[123, 123, 123], [76, 76, 76], [86, 86, 86]]),
        (50, 0, [[104, 119, 149], [0, 22, 255], [255, 92, 2]]),
        (-40, 0, [[115, 121, 133], [42, 54, 162], [154, 88, 52]]),
        (0, 100, [[99, 117, 155], [8, 32, 251], [238, 91, 11]]),
        (0, -100, [[121, 123, 125], [32, 48, 189], [162, 89, 49]]),
        (100, 100, [[86, 114, 172], [0, 0, 255], [255, 95, 0]]),
        (-100, -100, [[123, 123, 123], [76, 76, 76], [86, 86, 86]]),
    ] {
        let table = table(saturation, vibrance);
        assert_eq!(
            pixels.map(|pixel| table.apply(pixel)),
            expected,
            "{saturation} {vibrance}"
        );
    }
}

#[test]
fn saturation_at_minus_100_is_grey() {
    let table = table(-100, 0);
    for blue in (0..=u8::MAX).step_by(17) {
        for green in (0..=u8::MAX).step_by(17) {
            for red in (0..=u8::MAX).step_by(17) {
                let [first, second, third] = table.apply([blue, green, red]);
                assert!(first == second && second == third, "{blue} {green} {red}");
            }
        }
    }
}

#[test]
fn vibrance_changes_a_pale_colour_more_than_a_strong_one() {
    let table = table(0, 100);
    let spread =
        |[blue, green, red]: [u8; 3]| f64::from(blue.max(green).max(red)) - f64::from(blue.min(green).min(red));
    let growth = |pixel: [u8; 3]| spread(table.apply(pixel)) / spread(pixel);
    // 30 -> 56 and 200 -> 243.
    assert!(growth([110, 120, 140]) > 1.8);
    assert!(growth([20, 40, 220]) < 1.25);
}

#[test]
fn saturation_alone_gives_an_image_and_keeps_the_fourth_byte() {
    let source = buffer_of(&[[110, 120, 140, 7], [20, 40, 220, 9]], 2, PixelLayout::Bgr32);
    assert_eq!(rendered(&source, &look(-100, 0)), [123, 123, 123, 7, 76, 76, 76, 9]);
}

#[test]
fn colour_is_applied_after_the_tone_tables() {
    let source = buffer_of(&[[20, 40, 220, 7]], 1, PixelLayout::Bgr32);
    let look = Look {
        tone: ToneRecipe {
            exposure: 100,
            ..ToneRecipe::default()
        },
        ..look(-100, 0)
    };
    // Colour first would give 106.
    assert_eq!(rendered(&source, &look), [98, 98, 98, 7]);
}

#[test]
fn premultiplied_colour_is_mapped_un_premultiplied_and_never_exceeds_the_alpha() {
    let source = buffer_of(
        &[
            [0, 0, 0, 0],
            [0, 1, 1, 1],
            [20, 64, 128, 128],
            [10, 100, 254, 254],
            [20, 40, 220, 255],
        ],
        5,
        PixelLayout::Pbgra32,
    );
    let strong = rendered(&source, &look(100, 0));
    assert_eq!(
        strong,
        [0, 0, 0, 0, 0, 1, 1, 1, 0, 54, 128, 128, 0, 74, 254, 254, 0, 4, 255, 255]
    );
    let grey = rendered(&source, &look(-100, 0));
    assert_eq!(
        grey,
        [
            0, 0, 0, 0, 1, 1, 1, 1, 74, 74, 74, 128, 126, 126, 126, 254, 76, 76, 76, 255
        ]
    );
}

#[test]
fn an_image_split_between_threads_equals_the_pixel_by_pixel_result() {
    let width = 1031;
    let height = 1021;
    assert!(i64::from(width) * i64::from(height) >= PARALLEL_MIN_PIXELS);
    let table = table(30, 60);
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let mut source = PixelBuffer::allocate(width, height, layout).expect("allocate");
        for (index, byte) in source.bytes_mut().expect("bytes").iter_mut().enumerate() {
            *byte = u8::try_from(index.wrapping_mul(31) % 251).expect("byte");
        }
        let expected: Vec<u8> = source
            .bytes()
            .expect("bytes")
            .chunks_exact(4)
            .flat_map(|pixel| {
                let (colour, alpha) = ([pixel[0], pixel[1], pixel[2]], pixel[3]);
                let [blue, green, red] = match (layout, alpha) {
                    (PixelLayout::Pbgra32, 0) => colour,
                    (PixelLayout::Pbgra32, 1..=254) => table
                        .apply(colour.map(|value| unpremultiply(value, alpha)))
                        .map(|value| premultiply(value, alpha)),
                    _ => table.apply(colour),
                };
                [blue, green, red, alpha]
            })
            .collect();
        assert!(rendered(&source, &look(30, 60)) == expected, "{layout:?}");
    }
}

fn look_of(develop: DevelopTone) -> Look {
    Look::of(&EditRecipe {
        develop,
        ..EditRecipe::default()
    })
}

#[test]
fn a_value_that_changes_no_pixel_leaves_the_look_neutral() {
    let idle = DevelopTone {
        vignette: Vignette {
            amount: 0,
            midpoint: 50,
            feather: -50,
        },
        detail: Detail {
            radius: 5,
            threshold: 20,
            ..Detail::default()
        },
        ..DevelopTone::default()
    };
    assert!(look_of(idle.clone()).is_neutral());

    let active = DevelopTone {
        vignette: Vignette {
            amount: -1,
            ..idle.vignette
        },
        detail: Detail {
            sharpen: 1,
            ..idle.detail
        },
        ..DevelopTone::default()
    };
    assert_eq!(look_of(active.clone()).develop, active);
}

#[test]
fn the_pixel_values_build_no_tone_table() {
    let develop = DevelopTone {
        mix: ColorMix {
            hue: [50; 8],
            ..ColorMix::default()
        },
        detail: Detail {
            sharpen: 40,
            noise_luminance: 20,
            ..Detail::default()
        },
        vignette: Vignette {
            amount: -30,
            ..Vignette::default()
        },
        ..DevelopTone::default()
    };
    assert!(ToneLut::from_look(&ToneRecipe::default(), &develop).is_identity());
}
