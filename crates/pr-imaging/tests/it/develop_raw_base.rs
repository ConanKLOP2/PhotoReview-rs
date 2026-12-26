//! Tests for `pr_imaging::develop::raw_base` (Rust-only feature): there is no C# test to port.

use pr_imaging::develop::raw_base::{RawBaseError, RawRecipe, make_base, reduce_linear};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::raw_linear::LinearImage;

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
