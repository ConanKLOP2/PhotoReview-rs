//! Rust-only (Develop): camera calibration. The expected values come from a separate script of the same formulas.

use std::sync::Arc;

use pr_core::edit::recipe::{Calibration, EditRecipe};
use pr_core::sync::CancelToken;
use pr_imaging::develop::calibrate::CalibrationTable;
use pr_imaging::develop::raw_base::sensor_values_only;
use pr_imaging::develop::render::{
    PARALLEL_MIN_PIXELS, premultiply, render_look, render_look_cancellable, render_look_local, render_look_owned,
    render_tone, unpremultiply,
};
use pr_imaging::develop::wide::LocalStage;
use pr_imaging::develop::{Detail, DevelopTone, Look, RawRecipe, RenderScale, ToneRecipe, Vignette};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

/// Every value set, so that a pixel of any colour moves.
const MIXED: Calibration = Calibration {
    red_hue: 60,
    red_saturation: 0,
    green_hue: 0,
    green_saturation: -50,
    blue_hue: 0,
    blue_saturation: 30,
    shadow_tint: 40,
};

/// Blue first: orange, azure, green, a dark grey and a dark green.
const PIXELS: [[u8; 3]; 5] = [[40, 80, 200], [200, 90, 30], [60, 160, 70], [40, 40, 40], [20, 60, 30]];

fn table(calibration: Calibration) -> CalibrationTable {
    CalibrationTable::of(&calibration).expect("table")
}

fn look(calibration: Calibration) -> Look {
    Look {
        develop: DevelopTone {
            calibration,
            ..DevelopTone::default()
        },
        ..Look::default()
    }
}

/// The values with only the one named by `index` set to `value`.
fn only(index: usize, value: i8) -> Calibration {
    let mut values = [0; 7];
    values[index] = value;
    let [
        red_hue,
        red_saturation,
        green_hue,
        green_saturation,
        blue_hue,
        blue_saturation,
        shadow_tint,
    ] = values;
    Calibration {
        red_hue,
        red_saturation,
        green_hue,
        green_saturation,
        blue_hue,
        blue_saturation,
        shadow_tint,
    }
}

fn picture(width: i32, height: i32, layout: PixelLayout, pixel: impl Fn(usize) -> [u8; 4]) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, layout).expect("allocate");
    for (index, to) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        to.copy_from_slice(&pixel(index));
    }
    buffer
}

/// Many colours, the fourth byte too.
fn patterned(width: i32, height: i32) -> PixelBuffer {
    picture(width, height, PixelLayout::Bgr32, |index| {
        [index * 7, index * 13 + 80, index / 3 + 160, index * 5].map(|value| u8::try_from(value % 256).expect("byte"))
    })
}

fn bytes(buffer: &PixelBuffer) -> &[u8] {
    buffer.bytes().expect("bytes")
}

fn rendered(source: &PixelBuffer, look: &Look) -> PixelBuffer {
    render_look(source, look).expect("render").expect("a changed picture")
}

/// `source` with every colour through the table of `calibration`, the fourth byte kept.
fn calibrated(source: &PixelBuffer, calibration: Calibration) -> Vec<u8> {
    let table = table(calibration);
    let mut expected = bytes(source).to_vec();
    for pixel in expected.chunks_exact_mut(4) {
        let colour = table.apply([pixel[0], pixel[1], pixel[2]]);
        pixel[..3].copy_from_slice(&colour);
    }
    expected
}

#[test]
fn neutral_values_build_no_table_and_change_nothing() {
    assert!(CalibrationTable::of(&Calibration::default()).is_none());
    let source = patterned(16, 8);
    assert!(
        render_look(&source, &look(Calibration::default()))
            .expect("render")
            .is_none()
    );
}

#[test]
fn values_outside_their_range_are_clamped() {
    for index in 0..7 {
        assert_eq!(table(only(index, i8::MAX)), table(only(index, 100)), "{index}");
        assert_eq!(table(only(index, i8::MIN)), table(only(index, -100)), "{index}");
    }
}

#[test]
fn a_grey_stays_the_same_grey_for_every_primary_value() {
    let mut tables = Vec::new();
    for index in 0..6 {
        for value in [-100, -37, 1, 100] {
            tables.push(table(only(index, value)));
        }
    }
    // Every corner of the six values, where the rows are furthest from a sum of 1.
    for corner in 0..64_u8 {
        let value = |bit: u8| if corner & (1 << bit) == 0 { -100 } else { 100 };
        tables.push(table(Calibration {
            red_hue: value(0),
            red_saturation: value(1),
            green_hue: value(2),
            green_saturation: value(3),
            blue_hue: value(4),
            blue_saturation: value(5),
            shadow_tint: 0,
        }));
    }
    for (number, table) in tables.iter().enumerate() {
        for level in 0..=u8::MAX {
            assert_eq!(table.apply([level; 3]), [level; 3], "table {number}");
        }
    }
}

#[test]
fn a_hue_value_turns_its_primary_towards_the_named_neighbour() {
    // Blue first.
    let (red, green, blue) = ([0, 0, 255], [0, 255, 0], [255, 0, 0]);
    for (index, value, pixel, expected) in [
        (0, 100, red, [0, 149, 255]),    // yellow
        (0, -100, red, [149, 0, 255]),   // magenta
        (2, 100, green, [149, 255, 0]),  // cyan
        (2, -100, green, [0, 255, 149]), // yellow
        (4, 100, blue, [255, 0, 149]),   // magenta
        (4, -100, blue, [255, 149, 0]),  // cyan
    ] {
        assert_eq!(table(only(index, value)).apply(pixel), expected, "{index} {value}");
    }
}

#[test]
fn the_seven_values_give_the_expected_pixels() {
    let turned = Calibration {
        green_saturation: 60,
        blue_hue: -40,
        ..Calibration::default()
    };
    for (calibration, expected) in [
        (
            only(1, 100),
            [[0, 46, 200], [209, 94, 30], [59, 166, 70], [40, 40, 40], [19, 62, 30]],
        ),
        (
            only(1, -100),
            [[80, 102, 200], [190, 86, 30], [61, 153, 70], [40, 40, 40], [21, 58, 30]],
        ),
        (
            turned,
            [[23, 76, 216], [215, 111, 0], [0, 152, 0], [40, 40, 40], [0, 57, 18]],
        ),
        (
            MIXED,
            [[50, 115, 187], [186, 79, 42], [89, 149, 95], [40, 39, 40], [31, 55, 37]],
        ),
    ] {
        let table = table(calibration);
        assert_eq!(PIXELS.map(|pixel| table.apply(pixel)), expected, "{calibration:?}");
    }
}

#[test]
fn the_shadow_tint_moves_the_green_of_the_shadows_only() {
    let (magenta, green) = (table(only(6, 100)), table(only(6, -100)));
    assert_eq!(magenta.apply([40, 40, 40]), [40, 37, 40]);
    assert_eq!(green.apply([40, 40, 40]), [40, 43, 40]);
    assert_eq!(magenta.apply([20, 60, 30]), [20, 57, 30]);
    assert_eq!(green.apply([20, 60, 30]), [20, 63, 30]);
    for level in 128..=u8::MAX {
        assert_eq!(magenta.apply([level; 3]), [level; 3]);
        assert_eq!(green.apply([level; 3]), [level; 3]);
    }
    // Lumas of 140 and more.
    for pixel in [[60, 160, 200], [255, 150, 90], [0, 255, 0]] {
        assert_eq!(magenta.apply(pixel), pixel);
        assert_eq!(green.apply(pixel), pixel);
    }
}

#[test]
fn every_pixel_of_a_picture_split_between_threads_goes_through_the_table() {
    let source = patterned(1280, 1024);
    assert!(i64::from(source.width()) * i64::from(source.height()) >= PARALLEL_MIN_PIXELS);

    let out = rendered(&source, &look(MIXED));

    assert!(bytes(&out) == calibrated(&source, MIXED));
}

#[test]
fn painting_over_the_source_gives_the_same_bytes() {
    let source = patterned(96, 64);
    let expected = calibrated(&source, MIXED);

    let out =
        render_look_owned(Arc::new(source), &look(MIXED), RenderScale::FULL, &CancelToken::new()).expect("render");

    assert!(bytes(&out) == expected);
}

#[test]
fn calibration_comes_before_the_tone() {
    let source = patterned(96, 64);
    let tone = ToneRecipe {
        exposure: 60,
        contrast: 30,
        ..ToneRecipe::default()
    };
    let both = Look { tone, ..look(MIXED) };
    let first = rendered(&source, &look(MIXED));
    let expected = render_tone(&first, &tone).expect("render").expect("a picture");

    assert!(bytes(&rendered(&source, &both)) == bytes(&expected));
}

/// Takes the renderer through its wide way without changing a pixel.
struct Same;

impl LocalStage for Same {
    fn apply(&self, _x: f64, _y: f64, bgr: [u16; 3]) -> [u16; 3] {
        bgr
    }
}

#[test]
fn calibration_comes_before_the_tone_on_the_wide_way() {
    let source = patterned(96, 64);
    let tone = ToneRecipe {
        exposure: 60,
        contrast: 30,
        ..ToneRecipe::default()
    };
    let both = Look { tone, ..look(MIXED) };
    let tone_only = Look {
        tone,
        ..Look::default()
    };
    let first = rendered(&source, &look(MIXED));
    let wide = |source: &PixelBuffer, look: &Look| {
        render_look_local(source, look, &Same)
            .expect("render")
            .expect("a picture")
    };

    assert!(bytes(&wide(&source, &both)) == bytes(&wide(&first, &tone_only)));
}

#[test]
fn a_premultiplied_pixel_is_calibrated_on_its_colour_on_both_ways_of_painting() {
    // Alpha 0, 1, 128, 254 and 255 in turn; the colour never above the alpha.
    let source = picture(100, 10, PixelLayout::Pbgra32, |index| {
        let alpha: u8 = [0, 1, 128, 254, 255][index % 5];
        let [blue, green, red] = PIXELS[index / 5 % PIXELS.len()].map(|value| premultiply(value, alpha));
        [blue, green, red, alpha]
    });
    let table = table(MIXED);
    let mut expected = bytes(&source).to_vec();
    for pixel in expected.chunks_exact_mut(4) {
        let alpha = pixel[3];
        if alpha == 0 {
            continue;
        }
        let straight = [pixel[0], pixel[1], pixel[2]].map(|value| {
            if alpha == 255 {
                value
            } else {
                unpremultiply(value, alpha)
            }
        });
        let colour = table.apply(straight).map(|value| premultiply(value, alpha));
        pixel[..3].copy_from_slice(&colour);
    }

    let narrow = rendered(&source, &look(MIXED));
    let wide = render_look_local(&source, &look(MIXED), &Same)
        .expect("render")
        .expect("a picture");

    assert!(bytes(&narrow) == expected);
    assert!(bytes(&wide) == expected);
}

#[test]
fn a_vignette_that_waits_for_sharpening_does_not_calibrate_twice() {
    let source = patterned(96, 64);
    let mut finished = DevelopTone {
        vignette: Vignette {
            amount: -60,
            ..Vignette::default()
        },
        detail: Detail {
            sharpen: 80,
            ..Detail::default()
        },
        ..DevelopTone::default()
    };
    let without = Look {
        develop: finished.clone(),
        ..Look::default()
    };
    finished.calibration = MIXED;
    let with = Look {
        develop: finished,
        ..Look::default()
    };
    let first = rendered(&source, &look(MIXED));

    assert!(bytes(&rendered(&source, &with)) == bytes(&rendered(&first, &without)));
}

#[test]
fn a_preview_is_calibrated_as_the_full_picture_is() {
    let source = patterned(96, 64);
    let preview = render_look_cancellable(
        &source,
        &look(MIXED),
        RenderScale::of((96, 64), (384, 256)),
        &CancelToken::new(),
    )
    .expect("render")
    .expect("a picture");

    assert!(bytes(&preview) == bytes(&rendered(&source, &look(MIXED))));
}

#[test]
fn a_calibrated_raw_does_not_export_its_sensor_values() {
    let mut recipe = EditRecipe {
        raw: RawRecipe {
            source: 1,
            ..RawRecipe::default()
        },
        ..EditRecipe::default()
    };
    assert!(sensor_values_only(&Look::of(&recipe)));

    recipe.develop.calibration = only(6, 1);

    assert!(!sensor_values_only(&Look::of(&recipe)));
}
