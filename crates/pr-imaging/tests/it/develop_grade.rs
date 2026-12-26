//! Colour grading (Rust-only). The expected values come from a separate script of the same formulas.

use std::sync::Arc;

use pr_core::edit::recipe::EditRecipe;
use pr_core::sync::CancelToken;
use pr_imaging::develop::grade::{GradeTable, range_weights};
use pr_imaging::develop::render::{render_crop, render_look, render_look_local, render_look_owned};
use pr_imaging::develop::wide::LocalStage;
use pr_imaging::develop::{CropRecipe, DevelopTone, Grading, Look, RenderScale};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

const EXTREMES: [i8; 3] = [-100, 0, 100];

fn graded(grading: Grading) -> Look {
    Look {
        develop: DevelopTone {
            grading,
            ..DevelopTone::default()
        },
        ..Look::default()
    }
}

/// Every range and value in use.
fn mixed() -> Grading {
    Grading {
        hue: [30, 0, 210, 0],
        saturation: [80, 0, 40, 20],
        luminance: [20, -30, 0, 10],
        blending: 20,
        balance: -35,
    }
}

fn table(grading: Grading) -> GradeTable {
    GradeTable::of(&grading).expect("table")
}

/// One range (`0..4`) with `hue` at full saturation.
fn tinted(range: usize, hue: i16) -> Grading {
    let mut grading = Grading::default();
    grading.hue[range] = hue;
    grading.saturation[range] = 100;
    grading
}

fn luma([blue, green, red]: [u8; 3]) -> i32 {
    (54 * i32::from(red) + 183 * i32::from(green) + 19 * i32::from(blue) + 128) >> 8
}

/// Coloured pixels of every alpha kind, `width` x 3.
fn source(layout: PixelLayout) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(64, 48, layout).expect("allocate");
    for (index, pixel) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let byte = |step: usize| u8::try_from((index * step) % 256).expect("below 256");
        let alpha = [255, 0, 128][index % 3];
        pixel.copy_from_slice(&match layout {
            // Premultiplied: no colour above the alpha.
            PixelLayout::Pbgra32 => [byte(7).min(alpha), byte(11).min(alpha), byte(13).min(alpha), alpha],
            PixelLayout::Bgr32 => [byte(7), byte(11), byte(13), alpha],
        });
    }
    buffer
}

fn bytes(buffer: &PixelBuffer) -> Vec<u8> {
    buffer.bytes().expect("bytes").to_vec()
}

struct Same;

impl LocalStage for Same {
    fn apply(&self, _x: f64, _y: f64, bgr: [u16; 3]) -> [u16; 3] {
        bgr
    }
}

#[test]
fn values_that_tint_nothing_give_no_table_and_no_new_picture() {
    let idle = Grading {
        hue: [10, 20, 30, 40],
        blending: 50,
        balance: -100,
        ..Grading::default()
    };
    assert!(GradeTable::of(&Grading::default()).is_none());
    assert!(GradeTable::of(&idle).is_none());

    let look = Look::of(&EditRecipe {
        develop: DevelopTone {
            grading: idle,
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    });

    assert_eq!(look, Look::default());
    assert!(
        render_look(&source(PixelLayout::Bgr32), &look)
            .expect("render")
            .is_none()
    );
}

#[test]
fn a_look_keeps_only_the_hues_that_have_a_saturation() {
    let recipe = EditRecipe {
        develop: DevelopTone {
            grading: Grading {
                hue: [10, 20, 30, 40],
                saturation: [5, 0, 0, 0],
                luminance: [0, 7, 0, 0],
                blending: 3,
                balance: 4,
            },
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    };

    let grading = Look::of(&recipe).develop.grading;

    assert_eq!(grading.hue, [10, 0, 0, 0]);
    assert_eq!((grading.saturation, grading.luminance), ([5, 0, 0, 0], [0, 7, 0, 0]));
    assert_eq!((grading.blending, grading.balance), (3, 4));
}

#[test]
fn the_offsets_follow_the_formula() {
    let table = table(mixed());

    let pixels = [[10, 20, 30], [120, 130, 140], [200, 90, 40], [250, 250, 250]];

    assert_eq!(
        pixels.map(|pixel| table.apply(pixel)),
        [[5, 22, 42], [109, 122, 148], [187, 86, 56], [251, 250, 250]]
    );
}

#[test]
fn black_and_white_never_change() {
    for luminance in EXTREMES {
        for balance in EXTREMES {
            let table = table(Grading {
                hue: [0, 90, 180, 270],
                saturation: [100; 4],
                luminance: [luminance; 4],
                blending: 50,
                balance,
            });
            assert_eq!(table.apply([0; 3]), [0; 3], "{luminance} {balance}");
            assert_eq!(table.apply([255; 3]), [255; 3], "{luminance} {balance}");
        }
    }
}

#[test]
fn a_grey_goes_towards_the_hue_and_keeps_its_brightness() {
    for range in 0..4 {
        for hue in (0..360).step_by(15) {
            let table = table(tinted(range, hue));
            for level in 0..=u8::MAX {
                let out = table.apply([level; 3]);
                assert!(
                    (luma(out) - i32::from(level)).abs() <= 1,
                    "{range} {hue} {level}: {out:?}"
                );
            }
        }
        let [blue, green, red] = table(tinted(range, 0)).apply([128; 3]);
        assert!(red >= green && green == blue, "{range}");
        let [blue, green, red] = table(tinted(range, 240)).apply([128; 3]);
        assert!(blue >= green && green == red, "{range}");
    }
    assert_eq!(table(tinted(3, 0)).apply([128; 3]), [115, 115, 178]);
    assert_eq!(table(tinted(1, 90)).apply([128; 3]), [82, 138, 110]);
}

#[test]
fn a_grey_ramp_stays_a_ramp_at_the_extreme_luminances() {
    for index in 0..81 {
        let luminance = std::array::from_fn(|range: usize| EXTREMES[index / 3_usize.pow(range as u32) % 3]);
        for blending in [-50, 50] {
            for balance in EXTREMES {
                let grading = Grading {
                    luminance,
                    blending,
                    balance,
                    ..Grading::default()
                };
                let Some(table) = GradeTable::of(&grading) else {
                    continue;
                };
                let mut highest = 0;
                for level in 0..=u8::MAX {
                    let out = luma(table.apply([level; 3]));
                    assert!(out >= highest - 1, "{grading:?} at {level}: {out} after {highest}");
                    highest = highest.max(out);
                }
            }
        }
    }
}

#[test]
fn the_balance_moves_the_tint_towards_the_chosen_end() {
    let at = |balance| {
        table(Grading {
            balance,
            ..tinted(2, 240)
        })
        .apply([128; 3])
    };

    assert_eq!(at(-100), [128, 128, 128]);
    assert_eq!(at(0), [132, 128, 128]);
    assert_eq!(at(100), [143, 127, 127]);
}

#[test]
fn the_weights_of_the_three_ranges_share_one() {
    for blending in [-50, 0, 50] {
        for balance in EXTREMES {
            let grading = Grading {
                blending,
                balance,
                ..Grading::default()
            };
            for level in 0..=u8::MAX {
                let weights = range_weights(&grading, level);
                assert!(
                    weights.iter().all(|weight| (-1e-12..=1.0).contains(weight)),
                    "{weights:?}"
                );
                assert!((weights.iter().sum::<f64>() - 1.0).abs() < 1e-12, "{weights:?}");
            }
        }
    }
}

#[test]
fn saturation_at_minus_100_with_grading_tints_a_monochrome_photo() {
    let mut look = graded(Grading {
        hue: [0, 0, 0, 40],
        saturation: [0, 0, 0, 60],
        ..Grading::default()
    });
    look.develop.saturation = -100;
    let mut picture = PixelBuffer::allocate(2, 1, PixelLayout::Bgr32).expect("allocate");
    picture
        .bytes_mut()
        .expect("bytes")
        .copy_from_slice(&[20, 40, 220, 7, 110, 120, 140, 9]);

    let out = render_look(&picture, &look).expect("render").expect("an image");

    assert_eq!(bytes(&out), [54, 75, 86, 7, 97, 122, 135, 9]);
}

#[test]
fn painting_over_copying_reshaping_and_the_wide_stage_give_the_same_pixels() {
    let look = graded(mixed());
    let cancel = CancelToken::none();
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let src = source(layout);
        let copied = render_look(&src, &look).expect("render").expect("an image");
        assert_ne!(bytes(&copied), bytes(&src));

        let owned = render_look_owned(Arc::new(source(layout)), &look, RenderScale::FULL, &cancel).expect("render");
        assert_eq!(bytes(&owned), bytes(&copied), "{layout:?}");

        let wide = render_look_local(&src, &look, &Same)
            .expect("render")
            .expect("an image");
        assert_eq!(bytes(&wide), bytes(&copied), "{layout:?}");

        let crop = CropRecipe {
            size: 500,
            ..CropRecipe::default()
        };
        let cropped = Look {
            crop: Some(crop),
            ..look.clone()
        };
        let reshaped = render_look(&src, &cropped).expect("render").expect("an image");
        let expected = render_crop(&copied, &crop).expect("render").expect("an image");
        assert_eq!(bytes(&reshaped), bytes(&expected), "{layout:?}");
    }
}
