//! Tests for `pr_imaging::develop::raw_base` (Rust-only feature): there is no C# test to port.

use std::sync::Arc;

use pr_core::edit::blob_store::BlobKey;
use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Range, RangeKind, Shape, Spot, SpotMode};
use pr_core::edit::recipe::{AiNoise, EditRecipe};
use pr_core::sync::CancelToken;
use pr_imaging::develop::camera_match::camera_exposure;
use pr_imaging::develop::range::RangeMap;
use pr_imaging::develop::raw_base::{
    RawBaseError, RawRecipe, RgbU16, blend_linear, make_base, make_base16, reduce_linear, reduce_rgb16,
    sensor_values_only,
};
use pr_imaging::develop::render::render_look_owned;
use pr_imaging::develop::{
    CURVE_UNIT, ColorMix, CropRecipe, Curves, Detail, DevelopTone, Geometry, Grading, Grain, LensRecipe, Look,
    Perspective, PointCurve, Presence, RenderScale, Vignette,
};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::raw_linear::{Denoise, LinearImage};

/// Samples of the linear values 0.18, 0.5 and 0.75 at scale 1, rounded.
const GREY_18: u16 = 11_796;
const HALF: u16 = 32_768;
const THREE_QUARTERS: u16 = 49_151;

fn recipe(exposure: i32, temperature: i32, tint: i32, recovery: i32) -> RawRecipe {
    RawRecipe {
        source: 1,
        exposure,
        temperature,
        tint,
        recovery,
        profile: 0,
        camera_profile: None,
        rendering: 0,
        base_exposure: None,
    }
}

fn image(width: i32, height: i32, scale: f32, pixels: &[[u16; 3]]) -> LinearImage {
    LinearImage {
        width,
        height,
        rgb: pixels.iter().flatten().copied().collect(),
        scale,
    }
}

fn bytes_of(buffer: &PixelBuffer) -> Vec<u8> {
    buffer.bytes().expect("bytes").to_vec()
}

/// The BGRX bytes of one pixel holding `rgb`.
fn developed(rgb: [u16; 3], scale: f32, recipe: RawRecipe) -> Vec<u8> {
    bytes_of(&make_base(&image(1, 1, scale, &[rgb]), &recipe, 1).expect("base"))
}

fn grey(sample: u16, scale: f32, recipe: RawRecipe) -> u8 {
    let pixel = developed([sample; 3], scale, recipe);
    assert_eq!(pixel, [pixel[0], pixel[0], pixel[0], 255]);
    pixel[0]
}

/// Every sample value once, grey, in one row.
fn ramp(scale: f32) -> LinearImage {
    LinearImage {
        width: 65_536,
        height: 1,
        rgb: (0..=u16::MAX).flat_map(|sample| [sample; 3]).collect(),
        scale,
    }
}

#[test]
fn mid_grey_follows_the_curve_of_the_8_bit_decode_and_the_exposure() {
    assert_eq!(grey(GREY_18, 1.0, recipe(0, 0, 0, 0)), 104);
    assert_eq!(grey(GREY_18, 1.0, recipe(100, 0, 0, 0)), 152);
    assert_eq!(grey(GREY_18, 1.0, recipe(-100, 0, 0, 0)), 70);
}

#[test]
fn lower_exposure_brings_back_data_above_white_that_clipping_lost() {
    // l = 1.5 of an image that kept its highlights, l = 1.0 of one that was clipped.
    assert_eq!(grey(THREE_QUARTERS, 2.0, recipe(-100, 0, 0, 0)), 221);
    assert_eq!(grey(u16::MAX, 1.0, recipe(-100, 0, 0, 0)), 180);
}

#[test]
fn recovery_at_exposure_zero_separates_values_above_white() {
    assert_eq!(grey(THREE_QUARTERS, 2.0, recipe(0, 0, 0, 0)), 255);
    assert_eq!(grey(HALF, 2.0, recipe(0, 0, 0, 0)), 255);
    assert_eq!(grey(THREE_QUARTERS, 2.0, recipe(0, 0, 0, 100)), 213);
    assert_eq!(grey(HALF, 2.0, recipe(0, 0, 0, 100)), 168);
}

#[test]
fn recovery_counts_a_positive_exposure_as_reachable() {
    // Linear 0.72 at +1 EV is above white; only recovery brings it back.
    assert_eq!(grey(47_184, 1.0, recipe(100, 0, 0, 0)), 255);
    assert_eq!(grey(47_184, 1.0, recipe(100, 0, 0, 100)), 208);
}

#[test]
fn recovery_counts_the_largest_white_balance_gain_as_reachable() {
    let warm = recipe(0, 100, 0, 100);
    assert_eq!(developed([HALF; 3], 2.0, warm), [136, 158, 185, 255]);
    assert_eq!(developed([u16::MAX; 3], 2.0, warm), [185, 218, 255, 255]);
}

#[test]
fn recovery_never_takes_the_reachable_white_below_display_white() {
    // At -1 EV nothing of an image of scale 1 gets to white.
    assert_eq!(grey(THREE_QUARTERS, 1.0, recipe(-100, 0, 0, 100)), 110);
    assert_eq!(grey(u16::MAX, 1.0, recipe(-100, 0, 0, 100)), 127);
}

#[test]
fn clipped_highlights_keep_grey_only_at_neutral_white_balance() {
    let clipped = [u16::MAX; 3];
    assert_eq!(developed(clipped, 1.0, recipe(0, 100, 0, 0)), [215, 255, 255, 255]);
    assert_eq!(developed(clipped, 1.0, recipe(0, 100, 0, 100)), [148, 189, 255, 255]);
}

#[test]
fn channels_are_written_blue_green_red_and_white_balance_moves_them() {
    assert_eq!(
        developed([u16::MAX, GREY_18, 0], 1.0, recipe(0, 0, 0, 0)),
        [0, 104, 255, 255]
    );
    let grey_18 = [GREY_18; 3];
    assert_eq!(developed(grey_18, 1.0, recipe(0, 100, 0, 0)), [86, 104, 126, 255]);
    assert_eq!(developed(grey_18, 1.0, recipe(0, 0, 100, 0)), [104, 93, 104, 255]);
}

#[test]
fn neutral_recipe_matches_the_8_bit_decode_within_one_level() {
    let base = make_base(&ramp(1.0), &recipe(0, 0, 0, 0), 65_536).expect("base");
    assert_eq!((base.width(), base.height()), (65_536, 1));
    assert_eq!(base.layout(), PixelLayout::Bgr32);
    for (sample, pixel) in (0..=u16::MAX).zip(bytes_of(&base).chunks_exact(4)) {
        // What LibRaw writes with its default gamma (0.45, 4.5) and no auto brightness: the 16-bit curve, shifted by 8.
        let linear = f64::from(sample) / 65_535.0;
        let encoded = if linear < 0.018 {
            4.5 * linear
        } else {
            1.099 * linear.powf(0.45) - 0.099
        };
        let decoded = ((encoded * 65_536.0) as u32 >> 8).min(255);
        assert!(
            u32::from(pixel[0]).abs_diff(decoded) <= 1,
            "sample {sample}: {} and {decoded}",
            pixel[0]
        );
    }
}

#[test]
fn every_extreme_recipe_is_monotonic() {
    for scale in [1.0f32, 8.0] {
        let source = ramp(scale);
        for exposure in [-300, 0, 300] {
            for temperature in [-100, 100] {
                for tint in [-100, 100] {
                    for recovery in [0, 100] {
                        let settings = recipe(exposure, temperature, tint, recovery);
                        let base = bytes_of(&make_base(&source, &settings, 65_536).expect("base"));
                        for channel in 0..3 {
                            let values = base.iter().skip(channel).step_by(4);
                            assert!(values.is_sorted(), "{settings:?}, scale {scale}, channel {channel}");
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn reduction_averages_linear_light() {
    let source = image(2, 1, 1.0, &[[0; 3], [u16::MAX; 3]]);
    let base = make_base(&source, &recipe(0, 0, 0, 0), 1).expect("base");
    assert_eq!((base.width(), base.height()), (1, 1));
    // The value of linear 0.5; the mean of the two encoded values would be 128.
    assert_eq!(bytes_of(&base), [180, 180, 180, 255]);
}

#[test]
fn reduction_keeps_the_partial_blocks_at_the_edges() {
    let pixels = [[10_000; 3], [20_000; 3], [60_000; 3]];
    let base = make_base(&image(3, 1, 1.0, &pixels), &recipe(0, 0, 0, 0), 2).expect("base");
    assert_eq!((base.width(), base.height()), (2, 1));
    assert_eq!(bytes_of(&base), [119, 119, 119, 255, 244, 244, 244, 255]);
}

#[test]
fn large_images_are_filled_on_every_row() {
    // Above the size that is split between threads, at full size and reduced. Every row has its own grey, so a row
    // painted from the wrong place shows.
    let (width, height) = (1024, 1031u16);
    let rows: Vec<u16> = (0..height).map(|y| y * 63).collect();
    let source = LinearImage {
        width,
        height: i32::from(height),
        rgb: rows.iter().flat_map(|&sample| vec![sample; 1024 * 3]).collect(),
        scale: 1.0,
    };
    // The rows of a factor 2 base: the rounded means of two source rows, the last one alone.
    let halves: Vec<u16> = rows
        .chunks(2)
        .map(|pair| {
            let count = u32::try_from(pair.len()).expect("count");
            let total: u32 = pair.iter().map(|&sample| u32::from(sample)).sum();
            u16::try_from((total + count / 2) / count).expect("mean")
        })
        .collect();
    for (max_pixels, size, samples) in [(i64::MAX, (1024, 1031), &rows), (300_000, (512, 516), &halves)] {
        let base = make_base(&source, &recipe(0, 0, 0, 0), max_pixels).expect("base");
        assert_eq!((base.width(), base.height()), size);
        // The same greys side by side in one row, too small to be split.
        let pixels: Vec<[u16; 3]> = samples.iter().map(|&sample| [sample; 3]).collect();
        let row = image(size.1, 1, 1.0, &pixels);
        let expected = bytes_of(&make_base(&row, &recipe(0, 0, 0, 0), i64::MAX).expect("row"));
        let line = usize::try_from(size.0).expect("width") * 4;
        let bytes = bytes_of(&base);
        assert_eq!(bytes.len(), line * samples.len());
        for (y, (painted, pixel)) in bytes.chunks_exact(line).zip(expected.chunks_exact(4)).enumerate() {
            assert!(painted.chunks_exact(4).all(|to| to == pixel), "row {y} at {size:?}");
        }
    }
}

#[test]
fn source_zero_gives_the_neutral_picture_and_values_are_clamped() {
    let off = RawRecipe {
        source: 0,
        ..recipe(100, 50, 50, 50)
    };
    assert_eq!(off.clamped(), RawRecipe::default());
    assert_eq!(grey(GREY_18, 1.0, off), 104);

    let wild = RawRecipe {
        source: 7,
        exposure: i32::MAX,
        temperature: i32::MIN,
        tint: i32::MAX,
        recovery: -5,
        profile: -1,
        camera_profile: None,
        rendering: -1,
        base_exposure: Some(900),
    };
    assert_eq!(wild.clamped(), recipe(300, -100, 100, 0));
}

#[test]
fn damaged_images_are_refused() {
    let good = image(2, 1, 1.0, &[[0; 3], [1; 3]]);
    let damaged = [
        LinearImage {
            width: 0,
            ..good.clone()
        },
        LinearImage {
            height: -1,
            ..good.clone()
        },
        LinearImage {
            width: 3,
            ..good.clone()
        },
        LinearImage {
            scale: 0.0,
            ..good.clone()
        },
        LinearImage {
            scale: f32::NAN,
            ..good.clone()
        },
        LinearImage {
            scale: f32::INFINITY,
            ..good
        },
    ];
    for source in damaged {
        assert_eq!(
            make_base(&source, &recipe(0, 0, 0, 0), 100).err(),
            Some(RawBaseError::InvalidImage),
            "{} x {}, scale {}",
            source.width,
            source.height,
            source.scale
        );
    }
}

#[test]
fn reduced_sensor_data_is_the_mean_of_its_blocks_in_linear_light() {
    let source = image(3, 1, 2.0, &[[10, 20, 30], [20, 40, 60], [7, 8, 9]]);

    let reduced = reduce_linear(&source, 2).expect("reduce").expect("smaller");

    assert_eq!((reduced.width, reduced.height), (2, 1));
    assert_eq!(reduced.rgb, [15, 30, 45, 7, 8, 9]);
    assert_eq!(reduced.scale, 2.0);
    assert_eq!(reduce_linear(&source, 3), Ok(None));
    assert_eq!(
        reduce_linear(&image(3, 1, 1.0, &[[1, 2, 3]]), 1),
        Err(RawBaseError::InvalidImage)
    );
}

/// A look of sensor values only.
fn sensor_look(raw: RawRecipe) -> Look {
    Look { raw, ..Look::default() }
}

/// `picture` (red, green, blue of 16 bits) and `base` (BGRX of 8 bits) are the same picture within one level.
fn assert_within_one_level(picture: &RgbU16, base: &PixelBuffer, context: &str) {
    assert_eq!(
        (picture.width(), picture.height()),
        (base.width(), base.height()),
        "{context}"
    );
    let bytes = bytes_of(base);
    assert_eq!(picture.data().len() / 3, bytes.len() / 4, "{context}");
    for (at, (deep, shallow)) in picture.data().chunks_exact(3).zip(bytes.chunks_exact(4)).enumerate() {
        for (channel, &sample) in deep.iter().enumerate() {
            // 257 is odd: the rounding has no tie.
            let level = (u32::from(sample) + 128) / 257;
            let eight = u32::from(shallow[2 - channel]);
            assert!(
                level.abs_diff(eight) <= 1,
                "{context}: pixel {at}, channel {channel}: {level} and {eight}"
            );
        }
    }
}

#[test]
fn sixteen_bits_agree_with_the_8_bit_base_within_one_level() {
    for (scale, settings) in [
        (1.0, recipe(0, 0, 0, 0)),
        (1.0, recipe(150, 0, 0, 0)),
        (1.0, recipe(-200, 0, 0, 0)),
        (1.0, recipe(0, 60, -40, 0)),
        (1.0, recipe(0, -100, 100, 0)),
        (2.0, recipe(0, 0, 0, 100)),
        (2.0, recipe(-100, 50, 0, 40)),
        (8.0, recipe(300, 100, 100, 100)),
    ] {
        let base = make_base(&ramp(scale), &settings, 65_536).expect("base");
        let picture = make_base16(ramp(scale), &sensor_look(settings)).expect("picture");

        assert_within_one_level(&picture, &base, &format!("{settings:?}, scale {scale}"));
    }
}

#[test]
fn a_gradient_keeps_more_than_256_values_a_channel() {
    let gradient = LinearImage {
        width: 1024,
        height: 1,
        rgb: (0..1024u16).flat_map(|step| [step * 64; 3]).collect(),
        scale: 1.0,
    };

    let picture = make_base16(gradient, &sensor_look(recipe(0, 0, 0, 0))).expect("picture");

    for channel in 0..3 {
        let mut values: Vec<u16> = picture.data().iter().skip(channel).step_by(3).copied().collect();
        values.dedup();
        assert_eq!(values.len(), 1024, "channel {channel}");
    }
}

#[test]
fn a_crop_and_each_turn_give_the_geometry_of_the_8_bit_picture() {
    // Neighbours are at least three levels apart, so a pixel out of place shows.
    let pattern = || LinearImage {
        width: 7,
        height: 5,
        rgb: (0..35u16).flat_map(|at| [8_000 + at * 1_500; 3]).collect(),
        scale: 1.0,
    };
    let crop = CropRecipe {
        ratio_width: 1,
        ratio_height: 1,
        size: 800,
        offset_x: 500,
        offset_y: -500,
    };
    let neutral = recipe(0, 0, 0, 0);
    for crop in [None, Some(crop)] {
        for turns in 0..4 {
            let look = Look {
                crop,
                geometry: Geometry {
                    turns,
                    ..Geometry::default()
                },
                ..sensor_look(neutral)
            };
            let base = make_base(&pattern(), &neutral, i64::MAX).expect("base");
            let shown =
                render_look_owned(Arc::new(base), &look, RenderScale::FULL, &CancelToken::new()).expect("render");

            let picture = make_base16(pattern(), &look).expect("picture");

            assert_within_one_level(&picture, &shown, &format!("crop {crop:?}, turns {turns}"));
        }
    }
}

#[test]
fn only_sensor_values_a_crop_and_quarter_turns_take_16_bits() {
    let raw = EditRecipe {
        raw: recipe(50, 20, -10, 30),
        ..EditRecipe::default()
    };
    let with = |change: &dyn Fn(&mut EditRecipe)| {
        let mut changed = raw.clone();
        change(&mut changed);
        Look::of(&changed)
    };
    let crop = CropRecipe {
        size: 500,
        ..CropRecipe::default()
    };

    assert!(sensor_values_only(&with(&|_| {})));
    assert!(sensor_values_only(&with(&|recipe| recipe.crop = Some(crop))));
    for turns in 1..4 {
        assert!(sensor_values_only(&with(&|recipe| {
            recipe.geometry.turns = turns;
            recipe.crop = Some(crop);
        })));
    }

    let curves = Curves {
        all: PointCurve(vec![(0, 0), (CURVE_UNIT / 2, 7_000), (CURVE_UNIT, CURVE_UNIT)]),
        ..Curves::default()
    };
    let ranged = Mask {
        on: true,
        invert: false,
        shape: Shape::All,
        range: Some(Range {
            invert: false,
            kind: RangeKind::Luma {
                from: 0,
                to: 50,
                soft_from: 0,
                soft_to: 0,
            },
        }),
        tone: MaskTone {
            exposure: 100,
            ..MaskTone::default()
        },
    };
    let spot = Spot {
        mode: SpotMode::Clone,
        target: Point { x: 12_500, y: 50_000 },
        source: Point { x: 25_000, y: 50_000 },
        radius: 3_000,
        feather: 0,
        opacity: 100,
    };
    let develop = |change: &dyn Fn(&mut DevelopTone)| with(&|recipe| change(&mut recipe.develop));
    let lens = |lens: LensRecipe| with(&|recipe| recipe.lens = lens);
    let others = [
        (
            "sensor development off",
            with(&|recipe| recipe.raw = RawRecipe::default()),
        ),
        ("exposure", with(&|recipe| recipe.exposure = 10)),
        ("temperature", with(&|recipe| recipe.temperature = 10)),
        ("tint", with(&|recipe| recipe.tint = 10)),
        ("contrast", with(&|recipe| recipe.contrast = 10)),
        ("highlights", develop(&|tone| tone.highlights = 10)),
        ("shadows", develop(&|tone| tone.shadows = 10)),
        ("whites", develop(&|tone| tone.whites = 10)),
        ("blacks", develop(&|tone| tone.blacks = 10)),
        ("vibrance", develop(&|tone| tone.vibrance = 10)),
        ("saturation", develop(&|tone| tone.saturation = 10)),
        ("tone curve", develop(&|tone| tone.curve = [0, 10, 0])),
        (
            "point curves",
            develop(&|tone| tone.curves = Some(Arc::new(curves.clone()))),
        ),
        (
            "colour mix",
            develop(&|tone| {
                let mut mix = ColorMix::default();
                mix.saturation[0] = 10;
                tone.mix = mix;
            }),
        ),
        (
            "grading",
            develop(&|tone| {
                let mut grading = Grading::default();
                grading.saturation[0] = 10;
                tone.grading = grading;
            }),
        ),
        (
            "grain",
            develop(&|tone| {
                tone.grain = Grain {
                    amount: 10,
                    ..Grain::default()
                };
            }),
        ),
        (
            "presence",
            develop(&|tone| {
                tone.presence = Presence {
                    clarity: 10,
                    ..Presence::default()
                };
            }),
        ),
        (
            "detail",
            develop(&|tone| {
                tone.detail = Detail {
                    noise_color: 10,
                    ..Detail::default()
                };
            }),
        ),
        (
            "vignette",
            develop(&|tone| {
                tone.vignette = Vignette {
                    amount: -20,
                    ..Vignette::default()
                };
            }),
        ),
        ("straighten", with(&|recipe| recipe.geometry.straighten = 100)),
        (
            "perspective",
            with(&|recipe| {
                recipe.geometry.perspective = Perspective {
                    vertical: 100,
                    ..Perspective::default()
                };
            }),
        ),
        (
            "distortion",
            lens(LensRecipe {
                distortion: 10,
                ..LensRecipe::default()
            }),
        ),
        (
            "colour edges",
            lens(LensRecipe {
                ca_red: 10,
                ..LensRecipe::default()
            }),
        ),
        (
            "corner light",
            lens(LensRecipe {
                falloff: 10,
                ..LensRecipe::default()
            }),
        ),
        (
            "defringe",
            lens(LensRecipe {
                defringe: 10,
                ..LensRecipe::default()
            }),
        ),
        (
            "lens database",
            lens(LensRecipe {
                database: 1,
                ..LensRecipe::default()
            }),
        ),
        ("lens profile of the file", with(&|recipe| recipe.raw.profile = 1)),
        (
            "range mask",
            with(&|recipe| {
                recipe.locals = Some(Arc::new(Locals {
                    masks: vec![Arc::new(ranged.clone())],
                    spots: Vec::new(),
                    removals: Vec::new(),
                }));
            }),
        ),
        (
            "spot",
            with(&|recipe| {
                recipe.locals = Some(Arc::new(Locals {
                    masks: Vec::new(),
                    spots: vec![spot],
                    removals: Vec::new(),
                }));
            }),
        ),
    ];
    for (name, look) in others {
        assert!(!sensor_values_only(&look), "{name}");
    }
}

#[test]
fn a_reduction_takes_the_mean_of_the_area_of_each_pixel() {
    let flat = RgbU16::new(7, 5, vec![12_345; 7 * 5 * 3]).expect("picture");
    let reduced = reduce_rgb16(&flat, 3, 2).expect("reduced");
    assert_eq!((reduced.width(), reduced.height()), (3, 2));
    assert_eq!(reduced.data(), [12_345; 3 * 2 * 3]);

    // The middle pixel counts half to each side.
    let ramp = RgbU16::new(3, 1, vec![0, 0, 30_000, 300, 600, 30_300, 600, 1_200, 30_600]).expect("picture");
    let reduced = reduce_rgb16(&ramp, 2, 1).expect("reduced");
    assert_eq!(reduced.data(), [100, 200, 30_100, 500, 1_000, 30_500]);

    let square = RgbU16::new(2, 2, vec![0, 0, 0, 1, 2, 65_535, 1, 2, 65_535, 1, 2, 65_535]).expect("picture");
    assert_eq!(reduce_rgb16(&square, 1, 1).expect("reduced").data(), [1, 2, 49_151]);
}

/// Enough pixels for the rows to be shared between threads, and every row differs.
#[test]
fn a_large_16_bit_picture_is_turned_and_reduced_on_every_row() {
    const WIDTH: usize = 1024;
    const HEIGHT: usize = 1100;
    // Rows are 50 apart and columns 1, so a pixel of another row or column shows.
    let samples: Vec<u16> = (0..HEIGHT)
        .flat_map(|y| (0..WIDTH).flat_map(move |x| [0, 1, 2].map(|channel| (y * 50 + x + channel) as u16)))
        .collect();
    let sensor = || LinearImage {
        width: WIDTH as i32,
        height: HEIGHT as i32,
        rgb: samples.clone(),
        scale: 1.0,
    };
    let mut look = sensor_look(recipe(0, 0, 0, 0));
    let upright = make_base16(sensor(), &look).expect("upright");
    look.geometry.turns = 1;
    let turned = make_base16(sensor(), &look).expect("turned");

    assert_eq!((turned.width(), turned.height()), (HEIGHT as i32, WIDTH as i32));
    let expected: Vec<u16> = (0..WIDTH)
        .flat_map(|y| (0..HEIGHT).map(move |x| ((HEIGHT - 1 - x) * WIDTH + y) * 3))
        .flat_map(|at| upright.data()[at..at + 3].iter().copied())
        .collect();
    // Not `assert_eq!`: a failure would print millions of samples.
    assert!(turned.data() == expected, "a turned row is out of place");

    let full = RgbU16::new(WIDTH as i32, HEIGHT as i32, samples).expect("picture");
    let reduced = reduce_rgb16(&full, WIDTH as i32, (HEIGHT / 2) as i32).expect("reduced");
    // The mean of the rows `2 y` and `2 y + 1`.
    let means: Vec<u16> = (0..HEIGHT / 2)
        .flat_map(|y| (0..WIDTH).flat_map(move |x| [0, 1, 2].map(|channel| (y * 100 + 25 + x + channel) as u16)))
        .collect();
    assert!(reduced.data() == means, "a reduced row is out of place");
}

#[test]
fn a_reduction_never_enlarges() {
    let picture = RgbU16::new(2, 2, vec![0; 12]).expect("picture");
    for (width, height) in [(3, 2), (2, 3), (0, 1), (1, 0)] {
        assert!(
            matches!(reduce_rgb16(&picture, width, height), Err(RawBaseError::InvalidImage)),
            "{width} x {height}"
        );
    }
    assert!(RgbU16::new(2, 2, vec![0; 11]).is_none());
    assert!(RgbU16::new(0, 2, Vec::new()).is_none());
}

#[test]
fn a_blend_of_the_pair_is_between_the_data_and_the_denoised_one() {
    let plain = image(1, 1, 2.0, &[[32_768, 0, 65_535]]);
    let mixed = image(1, 1, 2.0, &[[42_768, 3, 0]]);

    let at = |strength| blend_linear(&plain, &mixed, strength).expect("blend").rgb;

    assert_eq!(at(0), plain.rgb);
    assert_eq!(at(100), mixed.rgb);
    assert_eq!(at(200), mixed.rgb);
    assert_eq!(at(25), [35_268, 1, 49_151]);
    assert_eq!(
        blend_linear(&plain, &mixed, 25).expect("blend").scale.to_bits(),
        2.0_f32.to_bits()
    );
    let wider = image(2, 1, 2.0, &[[0; 3], [0; 3]]);
    assert_eq!(blend_linear(&plain, &wider, 50), Err(RawBaseError::InvalidImage));
}

#[test]
fn a_look_names_the_denoised_picture_only_with_the_sensor_data_and_keeps_16_bits() {
    let base = BlobKey::parse(&"ab".repeat(32)).expect("key");
    let mut edit = EditRecipe {
        raw: recipe(50, 0, 0, 0),
        ai_noise: Some(Arc::new(AiNoise {
            base,
            model: "rawnind".to_owned(),
            version: "1".to_owned(),
            strength: 0,
        })),
        ..EditRecipe::default()
    };

    let look = Look::of(&edit);
    // Kept at 0, where a drag of the strength starts.
    assert_eq!(look.noise, Some(Denoise { base, strength: 0 }));
    assert!(sensor_values_only(&look));

    edit.raw = RawRecipe::default();
    assert_eq!(Look::of(&edit).noise, None);
    assert!(Look::of(&edit).is_neutral());
}

// ------------------------------------------------------------------------------------------------ the camera match

/// Rendering 1 with a camera match of `base` hundredths of an EV.
fn matched(base: i32, recovery: i32) -> RawRecipe {
    RawRecipe {
        rendering: 1,
        base_exposure: Some(base),
        ..recipe(0, 0, 0, recovery)
    }
}

#[test]
fn rendering_zero_ignores_a_camera_match_and_a_match_of_zero_is_the_plain_curve() {
    let plain = bytes_of(&make_base(&ramp(2.0), &recipe(0, 0, 0, 20), i64::MAX).expect("plain"));
    let old = RawRecipe {
        base_exposure: Some(200),
        ..recipe(0, 0, 0, 20)
    };

    for settings in [old, matched(0, 20)] {
        let base = bytes_of(&make_base(&ramp(2.0), &settings, i64::MAX).expect("base"));
        assert!(base == plain, "{settings:?}");
    }
}

#[test]
fn a_camera_match_brightens_shadows_as_exposure_does_and_keeps_highlights_below_white() {
    // Encoded values below the knee: the same as the plain curve with that exposure.
    for sample in [200, 2_000, 4_000] {
        assert_eq!(
            grey(sample, 1.0, matched(166, 0)),
            grey(sample, 1.0, recipe(166, 0, 0, 0)),
            "{sample}"
        );
    }
    let mut last = 0;
    for sample in (0..=u16::MAX).step_by(257) {
        let value = grey(sample, 1.0, matched(166, 0));
        assert!(value >= last, "{sample}: {value} < {last}");
        last = value;
    }
    // 90 % of display white: clipped by the plain gain, not by the shoulder.
    assert_eq!(grey(58_982, 1.0, recipe(166, 0, 0, 0)), 255);
    assert!(grey(58_982, 1.0, matched(166, 0)) < 255);
    assert!(grey(58_982, 1.0, matched(300, 0)) < 255);
    // Display white stays white, and highlight data above it comes back with recovery.
    assert_eq!(grey(32_768, 2.0, matched(166, 0)), 255);
    assert!(grey(40_000, 2.0, matched(166, 100)) < 255);
}

#[test]
fn every_depth_and_size_of_a_matched_base_agrees() {
    for settings in [matched(166, 0), matched(300, 60)] {
        let base = make_base(&ramp(2.0), &settings, i64::MAX).expect("base");
        let deep = make_base16(ramp(2.0), &sensor_look(settings)).expect("picture");
        assert_within_one_level(&deep, &base, &format!("{settings:?}"));
        let flat = image(2, 2, 1.0, &[[30_000; 3]; 4]);
        let reduced = make_base(&flat, &settings, 1).expect("reduced");
        assert_eq!(bytes_of(&reduced)[0], grey(30_000, 1.0, settings));
    }
}

#[test]
fn the_camera_match_is_the_brightness_of_the_jpeg_over_the_neutral_base() {
    let sensor = image(64, 48, 1.0, &[[11_796; 3]; 64 * 48]);
    let neutral = grey(11_796, 1.0, recipe(0, 0, 0, 0));
    let jpeg = |value: u8| {
        let mut picture = PixelBuffer::allocate(32, 24, PixelLayout::Bgr32).expect("jpeg");
        for pixel in picture.bytes_mut().expect("bytes").chunks_exact_mut(4) {
            pixel.copy_from_slice(&[value, value, value, 255]);
        }
        picture
    };
    let linear = |value: u8| ((f64::from(value) / 255.0 + 0.055) / 1.055).powf(2.4);
    let brighter =
        |stops: f64| ((1.055 * (linear(neutral) * stops.exp2()).powf(1.0 / 2.4) - 0.055) * 255.0).round() as u8;

    // The developed picture is as bright as the JPEG: dark, middle and bright scenes, small and large matches.
    for sample in [3_000, 11_796, 26_214] {
        let scene = image(64, 48, 1.0, &[[sample; 3]; 64 * 48]);
        for wanted in [50, 150, 250] {
            let target = grey(sample, 1.0, matched(wanted, 0));
            let found = camera_exposure(&scene, &jpeg(target));
            let got = grey(sample, 1.0, matched(found, 0));
            assert!(
                i32::from(got).abs_diff(i32::from(target)) <= 1,
                "{sample} {wanted}: {found} gives {got}, not {target}"
            );
        }
    }
    // Never darker, and nothing to compare gives nothing.
    assert_eq!(camera_exposure(&sensor, &jpeg(brighter(-1.0))), 0);
    assert_eq!(camera_exposure(&sensor, &jpeg(255)), 0);
    let dim = image(64, 48, 1.0, &[[1_500; 3]; 64 * 48]);
    assert_eq!(camera_exposure(&dim, &jpeg(230)), 300);
}

#[test]
fn a_range_map_of_a_matched_base_does_not_move_with_the_exposure() {
    // A midtone that the camera match lifts into the shoulder.
    let sensor = image(16, 16, 1.0, &[[13_107; 3]; 256]);
    let colour = |settings: RawRecipe| {
        let base = make_base(&sensor, &settings, i64::MAX).expect("base");
        let map = RangeMap::of(&base, &settings).expect("map");
        map.range_color_at(8.0, 8.0, (16, 16))[0]
    };
    let resting = colour(matched(166, 0));
    for exposure in [-100, 100] {
        let moved = colour(RawRecipe {
            exposure,
            ..matched(166, 0)
        });
        assert!(moved.abs_diff(resting) <= 2, "{exposure}: {moved} != {resting}");
    }
}
