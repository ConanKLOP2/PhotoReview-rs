//! Automatic light, colour and white balance (Rust-only): synthetic pictures, the values judged by a real render.

use pr_core::sync::CancelToken;
use pr_imaging::develop::auto::{AutoTone, auto_balance, auto_tone};
use pr_imaging::develop::neutral::WhiteBalance;
use pr_imaging::develop::render::{LookError, render_look};
use pr_imaging::develop::{CropRecipe, DevelopTone, Look, ToneRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

/// A picture of the colour `rgb(x, y)`.
fn picture(width: i32, height: i32, rgb: impl Fn(i32, i32) -> [u8; 3]) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    for y in 0..height {
        let row = buffer.get_row_mut(y).expect("row");
        for (x, pixel) in (0..width).zip(row.chunks_exact_mut(4)) {
            let [red, green, blue] = rgb(x, y);
            pixel.copy_from_slice(&[blue, green, red, 255]);
        }
    }
    buffer
}

fn grey(value: i32) -> [u8; 3] {
    [u8::try_from(value).expect("a level"); 3]
}

/// A grey ramp over the width, from `low` to `high`.
fn ramp(width: i32, height: i32, low: i32, high: i32) -> PixelBuffer {
    picture(width, height, |x, _| grey(low + x * (high - low) / (width - 1)))
}

/// The levels of a well exposed photo at the column `x` of 256: most near the middle, a few from 6 to 250.
fn usual_level(x: i32) -> i32 {
    let place = f64::from(2 * x - 255) / 255.0;
    // Within 6..=250.
    (128.0 + (122.0 * place.abs().powf(1.44)).copysign(place) + 0.5) as i32
}

fn tone_of(buffer: &PixelBuffer, look: &Look) -> AutoTone {
    auto_tone(buffer, look, &CancelToken::none()).expect("auto tone")
}

fn tone(buffer: &PixelBuffer) -> AutoTone {
    tone_of(buffer, &Look::default())
}

fn balance(buffer: &PixelBuffer) -> Option<WhiteBalance> {
    auto_balance(buffer, &Look::default(), &CancelToken::none()).expect("auto balance")
}

fn look_of(tone: AutoTone) -> Look {
    Look {
        tone: ToneRecipe {
            exposure: tone.exposure,
            contrast: tone.contrast,
            ..ToneRecipe::default()
        },
        develop: DevelopTone {
            highlights: tone.highlights,
            shadows: tone.shadows,
            whites: tone.whites,
            blacks: tone.blacks,
            vibrance: tone.vibrance,
            saturation: tone.saturation,
            ..DevelopTone::default()
        },
        ..Look::default()
    }
}

/// The red, green and blue of every pixel.
fn pixels(buffer: &PixelBuffer) -> Vec<[u8; 3]> {
    (0..buffer.height())
        .flat_map(|y| {
            let row = buffer.get_row(y).expect("row");
            row.chunks_exact(4)
                .map(|pixel| [pixel[2], pixel[1], pixel[0]])
                .collect::<Vec<_>>()
        })
        .collect()
}

fn rendered(source: &PixelBuffer, look: &Look) -> Vec<[u8; 3]> {
    render_look(source, look)
        .expect("render")
        .map_or_else(|| pixels(source), |shown| pixels(&shown))
}

/// The mean of the green channel, which is the level of a grey.
fn mean(pixels: &[[u8; 3]]) -> f64 {
    pixels.iter().map(|pixel| f64::from(pixel[1])).sum::<f64>() / pixels.len() as f64
}

#[test]
fn a_dark_ramp_is_brightened_towards_the_middle() {
    let source = ramp(256, 64, 0, 110);
    let found = tone(&source);
    assert!(found.exposure > 0, "{found:?}");
    let before = mean(&pixels(&source));
    let after = mean(&rendered(&source, &look_of(found)));
    assert!((after - 118.0).abs() < (before - 118.0).abs(), "{before} -> {after}");
}

#[test]
fn a_bright_ramp_is_darkened_towards_the_middle() {
    let source = ramp(256, 64, 130, 255);
    let found = tone(&source);
    assert!(found.exposure < 0, "{found:?}");
    let before = mean(&pixels(&source));
    let after = mean(&rendered(&source, &look_of(found)));
    assert!((after - 118.0).abs() < (before - 118.0).abs(), "{before} -> {after}");
}

#[test]
fn a_good_picture_is_left_nearly_as_it_is() {
    let grey_picture = picture(256, 64, |x, _| grey(usual_level(x)));
    let coloured = picture(256, 64, |x, _| {
        let level = usual_level(x);
        let tint = level / 6;
        [level + tint, level, level - tint].map(|value| u8::try_from(value.min(255)).expect("a level"))
    });
    for source in [grey_picture, coloured] {
        let found = tone(&source);
        assert!(found.exposure.abs() <= 10, "{found:?}");
        assert_eq!(
            (found.contrast, found.highlights, found.shadows),
            (0, 0, 0),
            "{found:?}"
        );
        assert!(found.whites.abs() <= 20 && found.blacks.abs() <= 10, "{found:?}");
    }
}

#[test]
fn a_picture_of_one_tone_and_a_transparent_one_give_nothing() {
    let mut transparent = PixelBuffer::allocate(40, 30, PixelLayout::Pbgra32).expect("allocate");
    transparent.bytes_mut().expect("bytes").fill(0);
    let sources = [
        picture(64, 64, |_, _| [0, 0, 0]),
        picture(64, 64, |_, _| [255, 255, 255]),
        picture(64, 64, |_, _| [200, 40, 40]),
        picture(1, 1, |_, _| [90, 90, 90]),
        transparent,
    ];
    for source in &sources {
        assert_eq!(tone(source), AutoTone::default());
        assert_eq!(balance(source), None);
    }
}

#[test]
fn transparent_pixels_are_not_measured() {
    let dark = ramp(256, 64, 0, 110);
    let mut half = PixelBuffer::allocate(512, 64, PixelLayout::Pbgra32).expect("allocate");
    for y in 0..64 {
        let from = dark.get_row(y).expect("row").to_vec();
        let row = half.get_row_mut(y).expect("row");
        row.fill(0);
        row[..from.len()].copy_from_slice(&from);
    }
    assert_eq!(tone(&half), tone(&dark));
}

#[test]
fn a_night_picture_stays_dark() {
    let source = picture(256, 64, |x, y| {
        if x % 32 < 4 && y % 16 < 4 {
            grey(255)
        } else {
            grey(4 + x * 24 / 255)
        }
    });
    let found = tone(&source);
    // A quarter of the brightening and less than half of the shadow lift of a day picture.
    assert!((60..=90).contains(&found.exposure), "{found:?}");
    assert!((1..=30).contains(&found.shadows), "{found:?}");
    assert!(found.whites >= 0, "{found:?}");
    let after = mean(&rendered(&source, &look_of(found)));
    assert!(after < 45.0, "{after}");
}

#[test]
fn snow_stays_bright() {
    let source = ramp(256, 64, 190, 240);
    let found = tone(&source);
    assert_eq!(found.exposure, 0, "{found:?}");
    assert_eq!((found.contrast, found.blacks), (0, 0), "{found:?}");
    let after = mean(&rendered(&source, &look_of(found)));
    assert!(after > 185.0, "{after}");
}

#[test]
fn brightening_does_not_push_the_lamps_to_white() {
    let source = picture(256, 64, |x, y| grey(if y < 2 { 200 } else { x * 90 / 255 }));
    let found = tone(&source);
    // Without the guard against new white it would be above 170.
    assert!((50..=100).contains(&found.exposure), "{found:?}");
    let before = pixels(&source);
    let after = rendered(&source, &look_of(found));
    let clipped = before
        .iter()
        .zip(&after)
        .filter(|(from, to)| from[1] < 254 && to[1] == 255)
        .count();
    assert!(clipped <= before.len() * 5 / 1000, "{clipped} of {found:?}");
}

#[test]
fn snow_with_dark_things_in_it_stays_bright() {
    let source = picture(200, 100, |x, _| {
        grey(if x < 30 { 40 + x % 21 } else { 200 + (x - 30) * 30 / 169 })
    });
    let found = tone(&source);
    assert_eq!(found.exposure, 0, "{found:?}");
    assert_eq!(found.contrast, 0, "{found:?}");
    let mut after = rendered(&source, &look_of(found));
    after.sort_unstable();
    let median = after[after.len() / 2][1];
    assert!(median >= 195, "{median} of {found:?}");
}

/// Half a ground of the level `ground`, half a grey thing on it.
fn on_ground(ground: i32) -> PixelBuffer {
    picture(256, 64, |x, _| {
        grey(if x < 128 { ground } else { 100 + (x - 128) * 20 / 127 })
    })
}

#[test]
fn a_white_and_an_off_white_ground_stay_white() {
    for level in [255, 249, 245, 240] {
        let source = on_ground(level);
        let found = tone(&source);
        assert_eq!(found.exposure, 0, "{level}: {found:?}");
        assert!(found.contrast >= 0, "{level}: {found:?}");
        let after = rendered(&source, &look_of(found));
        let ground = pixels(&source)
            .iter()
            .zip(&after)
            .filter(|(from, _)| i32::from(from[1]) == level)
            .map(|(_, to)| to[1])
            .min()
            .expect("ground pixels");
        assert!(i32::from(ground) >= level.min(245), "{ground} of {level}: {found:?}");
    }
}

#[test]
fn the_darkening_fades_in_below_a_white_ground() {
    // Lights that lose detail beside a ground of the level `level`.
    let exposure = |level: i32| {
        tone(&picture(256, 64, |x, _| {
            grey(match x {
                0..120 => level,
                120..132 => 252,
                _ => 100 + (x - 132) * 20 / 123,
            })
        }))
        .exposure
    };
    let (light_grey, between, white) = (exposure(235), exposure(238), exposure(240));
    assert!(
        light_grey < between && between < white,
        "{light_grey} {between} {white}"
    );
    assert_eq!(white, 0);
}

#[test]
fn haze_stays_haze() {
    let source = ramp(256, 64, 130, 210);
    let found = tone(&source);
    assert!(found.contrast <= 10, "{found:?}");
    assert!(found.whites.abs() <= 20 && found.blacks.abs() <= 20, "{found:?}");
    let before = mean(&pixels(&source));
    let after = mean(&rendered(&source, &look_of(found)));
    assert!((after - before).abs() < 10.0, "{before} -> {after} of {found:?}");
}

#[test]
fn each_slider_moves_in_its_direction() {
    let found = tone(&on_ground(255));
    assert!(found.highlights < 0, "{found:?}");
    let dark = picture(256, 64, |x, _| {
        grey(if x < 100 {
            10 + x * 25 / 99
        } else {
            60 + (x - 100) * 180 / 155
        })
    });
    let found = tone(&dark);
    assert!(found.shadows > 0, "{found:?}");
    let harsh = picture(256, 64, |x, _| {
        grey(if x < 128 {
            20 + x * 30 / 127
        } else {
            190 + (x - 128) * 50 / 127
        })
    });
    let found = tone(&harsh);
    assert!(found.contrast < 0, "{found:?}");
    let found = tone(&ramp(256, 64, 130, 255));
    assert!(found.contrast > 0, "{found:?}");
    let pale = picture(256, 64, |x, _| {
        let level = usual_level(x);
        let tint = level / 6;
        [level + tint, level, level - tint].map(|value| u8::try_from(value.min(255)).expect("a level"))
    });
    let found = tone(&pale);
    assert!(found.vibrance > 0, "{found:?}");
    assert_eq!(found.saturation, 0, "{found:?}");
    let found = tone(&picture(256, 64, |x, _| grey(usual_level(x))));
    assert_eq!((found.vibrance, found.saturation), (0, 0), "{found:?}");
}

#[test]
fn whites_and_blacks_bring_the_end_points_to_their_levels() {
    let source = picture(256, 64, |x, _| grey(15 + (usual_level(x) - 6) * 220 / 244));
    let found = tone(&source);
    assert!(found.whites > 0 && found.blacks < 0, "{found:?}");
    let mut after = rendered(&source, &look_of(found));
    after.sort_unstable();
    // The 0.3rd and the 99.7th percentile.
    let low = after[(after.len() * 3).div_ceil(1000) - 1][1];
    let high = after[(after.len() * 997).div_ceil(1000) - 1][1];
    assert!((2..=8).contains(&low), "{low} of {found:?}");
    assert!((247..=253).contains(&high), "{high} of {found:?}");
}

/// The grey level of the 8 x 8 block at `(x, y)`: many levels from 40 to 200, edges everywhere.
fn block(x: i32, y: i32) -> i32 {
    40 + (x / 8 * 37 + y / 8 * 91) % 17 * 10
}

/// Grey blocks under a light that multiplies red by `red` and blue by `blue` in linear light.
fn cast_blocks(red: f64, blue: f64) -> PixelBuffer {
    picture(256, 128, |x, y| {
        let level = u8::try_from(block(x, y)).expect("a level");
        [lit(level, red), level, lit(level, blue)]
    })
}

fn to_linear(level: u8) -> f64 {
    let value = f64::from(level) / 255.0;
    if value <= 0.040_45 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// The level of `level` under `gain`; the gains of the tests keep it below 255.
fn lit(level: u8, gain: f64) -> u8 {
    let linear = to_linear(level) * gain;
    let value = if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    // Within 0..=255 after the clamp.
    (value * 255.0).round().clamp(0.0, 255.0) as u8
}

/// The angle in degrees between grey and the mean colour of the pixels in linear light.
fn cast_angle(pixels: &[[u8; 3]]) -> f64 {
    let mut sum = [0.0f64; 3];
    for pixel in pixels {
        for (total, &value) in sum.iter_mut().zip(pixel) {
            *total += to_linear(value);
        }
    }
    let length = sum.iter().map(|value| value * value).sum::<f64>().sqrt();
    (sum.iter().sum::<f64>() / (length * 3.0f64.sqrt()))
        .clamp(-1.0, 1.0)
        .acos()
        .to_degrees()
}

/// The cast of `source` after the white balance found for it, and the sliders.
fn balanced(source: &PixelBuffer) -> (f64, WhiteBalance) {
    let found = balance(source).expect("a balance");
    let look = Look {
        tone: ToneRecipe {
            temperature: found.temperature,
            tint: found.tint,
            ..ToneRecipe::default()
        },
        ..Look::default()
    };
    (cast_angle(&rendered(source, &look)), found)
}

#[test]
fn a_cast_on_a_textured_picture_is_taken_away_in_both_directions() {
    // Towards red, towards blue, and a strong one towards blue (16 degrees), which gets the whole share.
    for (red, blue, sign, left) in [(1.25, 0.8, -1, 4.0), (0.8, 1.25, 1, 4.0), (0.68, 1.42, 1, 4.5)] {
        let source = cast_blocks(red, blue);
        let before = cast_angle(&pixels(&source));
        let (after, found) = balanced(&source);
        assert!(before > 8.0, "{before}");
        assert!(after < left, "{before} -> {after} by {found:?}");
        assert_eq!(found.temperature.signum(), sign, "{found:?}");
    }
}

#[test]
fn clipped_lamps_do_not_change_the_balance() {
    let mut source = cast_blocks(1.25, 0.8);
    for (left, top) in [(40, 30), (180, 30), (40, 90), (180, 90)] {
        for y in top..top + 16 {
            let row = source.get_row_mut(y).expect("row");
            row[left * 4..(left + 16) * 4].fill(255);
        }
    }
    let found = balance(&source).expect("a balance");
    // With the edges of the lamps it would be zero.
    assert!((-48..=-40).contains(&found.temperature), "{found:?}");
    assert!(found.tint.abs() <= 4, "{found:?}");
}

#[test]
fn the_tint_stays_small_under_pink_or_green_light() {
    for (gain, tint) in [(1.35, -30), (0.74, 30)] {
        let found = balance(&cast_blocks(gain, gain)).expect("a balance");
        assert_eq!(found.tint, tint, "{gain}: {found:?}");
        assert!(found.temperature.abs() <= 3, "{gain}: {found:?}");
    }
}

#[test]
fn strong_edges_weigh_more_than_many_faint_ones() {
    // Three quarters of faint reddish checks, one quarter of strong grey blocks, all under a light towards blue.
    let source = picture(256, 128, |x, y| {
        let faint = [if (x / 4 + y / 4) % 2 == 0 { 110 } else { 130 }, 110, 110];
        let colour = if x < 192 { faint } else { [block(x, y); 3] };
        let [red, green, blue] = colour.map(|value| u8::try_from(value).expect("a level"));
        [lit(red, 0.8), green, lit(blue, 1.25)]
    });
    let found = balance(&source).expect("a balance");
    // With the plain mean of the gradients the checks would decide: temperature -9, tint at its limit.
    // Few edges agree here, so the move of the colours is limited.
    assert!((42..=48).contains(&found.temperature), "{found:?}");
    assert!(found.tint.abs() <= 5, "{found:?}");
}

#[test]
fn a_strong_cast_towards_red_is_taken_away_only_partly() {
    let source = cast_blocks(1.35, 0.7);
    let (after, found) = balanced(&source);
    // With the whole share about 3 degrees would be left.
    assert!((5.0..8.0).contains(&after), "{after} by {found:?}");
}

#[test]
fn a_cast_beyond_the_limit_is_left_alone() {
    assert_eq!(balance(&cast_blocks(0.5, 1.7)), None);
}

#[test]
fn a_grey_picture_gets_zero_values() {
    let zero = Some(WhiteBalance {
        temperature: 0,
        tint: 0,
    });
    assert_eq!(balance(&cast_blocks(1.0, 1.0)), zero);
    assert_eq!(balance(&cast_blocks(1.02, 0.98)), zero);
}

#[test]
fn a_sunset_ramp_with_a_skyline_stays() {
    let source = picture(256, 128, |x, y| {
        if y >= 90 + x / 16 * 13 % 30 {
            [15, 10, 8]
        } else {
            let share = f64::from(y) / 128.0;
            [235.0 - 30.0 * share, 100.0 + 80.0 * share, 40.0 + 30.0 * share].map(|value| value.round() as u8)
        }
    });
    assert_eq!(balance(&source), None);
}

#[test]
fn a_sunset_with_a_clipped_sun_stays() {
    let source = picture(256, 128, |x, y| {
        if y >= 90 + x / 16 * 13 % 30 {
            [15, 10, 8]
        } else if (x - 128).pow(2) + (y - 55).pow(2) <= 30 * 30 {
            [255, 240, 180]
        } else {
            let share = f64::from(y) / 128.0;
            [235.0 - 30.0 * share, 100.0 + 80.0 * share, 40.0 + 30.0 * share].map(|value| value.round() as u8)
        }
    });
    assert_eq!(balance(&source), None);
}

#[test]
fn a_picture_without_edges_gives_no_balance() {
    for card in [[140, 128, 112], [230, 190, 180]] {
        assert_eq!(balance(&picture(64, 64, |_, _| card)), None, "{card:?}");
    }
}

/// Grey from `low` up by `rise` over 256 columns, with squares of 4 pixels that are `detail` lighter.
fn faded(low: i32, rise: i32, detail: i32) -> PixelBuffer {
    picture(256, 64, |x, y| {
        grey(low + x * rise / 255 + if (x / 4 + y / 4) % 2 == 0 { 0 } else { detail })
    })
}

#[test]
fn a_faded_textured_picture_gets_a_dark_point() {
    // The second one would be taken for haze by its levels alone.
    for (source, most) in [(faded(70, 100, 30), 31), (faded(90, 100, 20), 53)] {
        let found = tone(&source);
        // More than the usual limits of 40.
        assert!(found.blacks < -40, "{found:?}");
        assert!(found.whites > 20 && found.contrast > 10, "{found:?}");
        let mut after = rendered(&source, &look_of(found));
        after.sort_unstable();
        let low = after[(after.len() * 3).div_ceil(1000) - 1][1];
        assert!(low <= most, "{low} of {found:?}");
    }
}

#[test]
fn a_detailed_picture_with_a_wide_range_is_not_faded() {
    // A high black point, but up to white.
    let found = tone(&faded(70, 155, 30));
    assert!(found.blacks >= -40 && found.whites <= 40, "{found:?}");
}

#[test]
fn fog_with_a_few_detailed_things_keeps_its_look() {
    // Detail in a quarter of the frame only.
    let source = picture(256, 64, |x, y| {
        let level = 130 + x * 80 / 255;
        grey(if x < 64 && (x / 4 + y / 4) % 2 == 1 {
            level - 30
        } else {
            level
        })
    });
    let found = tone(&source);
    assert!(found.contrast <= 10, "{found:?}");
    assert!(found.whites.abs() <= 20 && found.blacks.abs() <= 20, "{found:?}");
    let before = mean(&pixels(&source));
    let after = mean(&rendered(&source, &look_of(found)));
    assert!((after - before).abs() < 10.0, "{before} -> {after} of {found:?}");
}

#[test]
fn a_large_picture_gives_the_answer_of_its_reduced_copy() {
    // Large enough to be reduced by several threads; the small one is measured as it is.
    let colour = |x: i32, y: i32| {
        let level = block(x, y);
        [level + 12, level + 4, level].map(|value| u8::try_from(value).expect("a level"))
    };
    let large = picture(2048, 512, |x, y| colour(x / 4, y / 4));
    let small = picture(512, 128, colour);
    assert_eq!(tone(&large), tone(&small));
    assert!(balance(&small).is_some());
    assert_eq!(balance(&large), balance(&small));
}

#[test]
fn the_crop_counts_and_the_current_values_do_not() {
    let source = picture(512, 64, |x, _| {
        grey(if x < 256 { x * 110 / 255 } else { usual_level(x - 256) })
    });
    let whole = tone(&source);
    let left = Look {
        crop: Some(CropRecipe {
            ratio_width: 4,
            ratio_height: 1,
            offset_x: -1000,
            ..CropRecipe::default()
        }),
        ..Look::default()
    };
    let cropped = tone_of(&source, &left);
    assert_eq!(cropped, tone(&ramp(256, 64, 0, 110)));
    assert_ne!(cropped, whole);

    let mut edited = look_of(whole);
    edited.tone.exposure = 150;
    edited.tone.temperature = -40;
    edited.develop.highlights = -80;
    assert_eq!(tone_of(&source, &edited), whole);
}

/// The mean of `max - min` of the pixels, 1 is full.
fn chroma(pixels: &[[u8; 3]]) -> f64 {
    let spread: u32 = pixels
        .iter()
        .map(|&[red, green, blue]| u32::from(red.max(green).max(blue) - red.min(green).min(blue)))
        .sum();
    f64::from(spread) / (pixels.len() as f64 * 255.0)
}

/// The pixels below 250 in every channel that the render brings to 254 or above in one.
fn new_white(before: &[[u8; 3]], after: &[[u8; 3]]) -> usize {
    before
        .iter()
        .zip(after)
        .filter(|(from, to)| from.iter().all(|&value| value < 250) && to.iter().any(|&value| value >= 254))
        .count()
}

/// The level at `per_mille` of the green channel.
fn level_at(pixels: &[[u8; 3]], per_mille: usize) -> i32 {
    let mut levels: Vec<u8> = pixels.iter().map(|pixel| pixel[1]).collect();
    levels.sort_unstable();
    i32::from(levels[(levels.len() * per_mille).div_ceil(1000) - 1])
}

#[test]
fn a_bright_airy_picture_keeps_its_light() {
    let source = ramp(256, 64, 110, 244);
    let found = tone(&source);
    assert_eq!(found.exposure, 0, "{found:?}");
    let before = pixels(&source);
    let after = rendered(&source, &look_of(found));
    assert!(level_at(&after, 500) >= level_at(&before, 500) - 12, "{found:?}");
    assert!(level_at(&after, 995) >= level_at(&before, 995) - 5, "{found:?}");
}

#[test]
fn lost_lights_are_darkened_a_little_and_stay_light() {
    let source = ramp(256, 64, 130, 255);
    let found = tone(&source);
    assert!((-35..0).contains(&found.exposure), "{found:?}");
    let after = rendered(&source, &look_of(found));
    assert!(level_at(&after, 995) >= 245, "{found:?}");
}

#[test]
fn a_coloured_picture_gets_little_more_colour() {
    let source = picture(256, 64, |x, y| {
        if y % 2 == 0 {
            grey(usual_level(x))
        } else {
            let level = 50 + x * 150 / 255;
            [level + 30, level, level - 30].map(|value| u8::try_from(value).expect("a level"))
        }
    });
    let found = tone(&source);
    assert!((1..=15).contains(&found.vibrance), "{found:?}");
    assert_eq!(found.saturation, 0, "{found:?}");
    let gain = chroma(&rendered(&source, &look_of(found))) / chroma(&pixels(&source));
    assert!((1.04..=1.12).contains(&gain), "{gain} by {found:?}");
}

#[test]
fn a_muted_scene_stays_muted() {
    let source = picture(256, 64, |x, y| {
        let level = 20 + (usual_level(x) - 6) * 200 / 244;
        let tint = if y % 2 == 0 { 6 } else { -6 };
        [level + tint, level, level - tint].map(|value| u8::try_from(value).expect("a level"))
    });
    let found = tone(&source);
    assert!((1..=8).contains(&found.vibrance), "{found:?}");
}

#[test]
fn colour_and_whites_together_clip_nothing_new_to_speak_of() {
    let source = picture(256, 64, |x, _| {
        let level = usual_level(x);
        let tint = level / 6;
        [level + tint, level, level - tint].map(|value| u8::try_from(value.min(255)).expect("a level"))
    });
    let found = tone(&source);
    let before = pixels(&source);
    let clipped = new_white(&before, &rendered(&source, &look_of(found)));
    assert!(clipped <= before.len() * 3 / 1000, "{clipped} by {found:?}");
}

#[test]
fn a_mild_warm_mood_keeps_at_least_half_of_it() {
    let source = cast_blocks(1.1, 0.92);
    let before = cast_angle(&pixels(&source));
    let (after, found) = balanced(&source);
    assert!(found.temperature < 0, "{found:?}");
    assert!(after >= before / 2.0, "{before} -> {after} by {found:?}");
}

#[test]
fn a_cast_of_ten_degrees_moves_the_colours_only_so_far() {
    let found = balance(&cast_blocks(1.25, 0.8)).expect("a balance");
    // The whole share would be -51.
    assert!((-46..=-42).contains(&found.temperature), "{found:?}");
}

#[test]
fn a_full_range_needs_no_contrast() {
    // Narrow quartiles, but tones down to 5 and up to 246.
    let source = picture(256, 64, |x, _| {
        grey(match x {
            0..8 => 5,
            248.. => 246,
            _ => 100 + (x - 8) * 60 / 239,
        })
    });
    let found = tone(&source);
    assert_eq!(found.contrast, 0, "{found:?}");
}

#[test]
fn a_good_coloured_picture_changes_hardly_at_all() {
    let source = picture(256, 64, |x, y| {
        let level = 40 + (usual_level(x) - 6) * 210 / 244;
        let tint = if y % 2 == 0 { -26 } else { 26 };
        [level + tint, level, level - tint].map(|value| u8::try_from(value.clamp(0, 255)).expect("a level"))
    });
    let found = tone(&source);
    let before = pixels(&source);
    let after = rendered(&source, &look_of(found));
    let changed: u32 = before
        .iter()
        .flatten()
        .zip(after.iter().flatten())
        .map(|(&from, &to)| u32::from(from.abs_diff(to)))
        .sum();
    let mean_change = f64::from(changed) / (before.len() as f64 * 3.0);
    assert!(mean_change <= 6.0, "{mean_change} by {found:?}");
}

#[test]
fn the_darkening_grows_step_by_step_with_the_lost_lights() {
    // Columns at 252: each is 0.4 % of the picture.
    let exposures: Vec<i32> = (3..=12)
        .map(|lost| {
            tone(&picture(256, 64, |x, _| {
                grey(if x >= 256 - lost { 252 } else { 100 + x * 140 / 255 })
            }))
            .exposure
        })
        .collect();
    assert_eq!(
        (exposures.first(), exposures.last()),
        (Some(&0), Some(&-35)),
        "{exposures:?}"
    );
    assert!(
        exposures.windows(2).all(|pair| (0..=8).contains(&(pair[0] - pair[1]))),
        "{exposures:?}"
    );
}

#[test]
fn the_balance_grows_without_a_jump_with_the_cast() {
    // Past the angle from which the move of the colours is no longer limited, towards red and towards blue.
    for towards_red in [true, false] {
        let temperatures: Vec<i32> = (0..=45)
            .map(|step| {
                let gain = 1.0 + f64::from(step) / 100.0;
                let red = if towards_red { gain } else { 1.0 / gain };
                balance(&cast_blocks(red, 1.0 / red)).expect("a balance").temperature
            })
            .collect();
        assert!(
            temperatures.windows(2).all(|pair| (pair[0] - pair[1]).abs() <= 8),
            "{temperatures:?}"
        );
    }
}

/// The exposure of a detailed picture whose darkest column of cells is at `low`, the rest from `low + 50` to
/// `low + 110`, with detail in the first `columns` of its 16 columns of cells.
fn textured_exposure(low: i32, columns: i32) -> i32 {
    tone(&picture(256, 64, |x, y| {
        let base = if x < 8 { low } else { low + 50 + (x - 8) * 60 / 247 };
        let detail = if x < columns * 16 && (x / 4 + y / 4) % 2 == 1 {
            20
        } else {
            0
        };
        grey(base + detail)
    }))
    .exposure
}

#[test]
fn the_darkening_of_a_faded_picture_comes_in_with_the_black_point() {
    let exposures: Vec<i32> = (62..=82).map(|low| textured_exposure(low, 16)).collect();
    assert_eq!(exposures[0], 0, "{exposures:?}");
    assert!(exposures[20] < -40, "{exposures:?}");
    assert!(
        exposures.windows(2).all(|pair| (pair[0] - pair[1]).abs() <= 12),
        "{exposures:?}"
    );
}

#[test]
fn the_darkening_of_a_faded_picture_comes_in_with_the_detail() {
    // 56 %, 62.5 % and 100 % of the cells.
    let (below, above, all) = (
        textured_exposure(82, 9),
        textured_exposure(82, 10),
        textured_exposure(82, 16),
    );
    assert_eq!(below, 0);
    assert!((-12..0).contains(&above), "{above}");
    assert!(all < -40, "{all}");
}

/// Dark, middle and light bands, with the last `lost` columns at 252: each is 0.4 % of the picture.
fn bands(lost: i32) -> PixelBuffer {
    picture(256, 64, |x, _| {
        grey(match x {
            _ if x >= 256 - lost => 252,
            0..70 => 20 + x * 70 / 69,
            70..140 => 140 + (x - 70) * 60 / 69,
            _ => 200 + (x - 140) * 48 / 115,
        })
    })
}

#[test]
fn highlights_do_not_darken_a_picture_that_loses_nothing() {
    let source = bands(0);
    let found = tone(&source);
    assert_eq!(found.exposure, 0, "{found:?}");
    let before = pixels(&source);
    let after = rendered(&source, &look_of(found));
    assert!(level_at(&after, 500) >= level_at(&before, 500) - 14, "{found:?}");
}

#[test]
fn highlights_grow_into_a_darkening_with_the_lost_lights() {
    // 5 columns are 1.95 % of the picture, 6 are 2.34 %: just below and just above the share that counts as lost.
    let median = |lost: i32| {
        let source = bands(lost);
        level_at(&rendered(&source, &look_of(tone(&source))), 500)
    };
    let (below, above) = (median(5), median(6));
    assert!((below - above).abs() <= 4, "{below} -> {above}");
}

#[test]
fn a_darkening_is_taken_back_until_the_lights_stay_light() {
    // The contrast changes with the exposure, so the first answer is not enough.
    let source = picture(256, 64, |x, _| {
        grey(match x {
            0..120 => 235,
            120..132 => 252,
            _ => 100 + (x - 132) * 20 / 123,
        })
    });
    let found = tone(&source);
    assert!(found.exposure < 0, "{found:?}");
    let after = rendered(&source, &look_of(found));
    assert!(level_at(&after, 995) >= 245, "{found:?}");
}

#[test]
fn a_few_nearly_white_lamps_do_not_keep_a_dark_picture_dark() {
    // Most of it very dark, with two columns (0.4 %) just below white.
    let source = picture(512, 32, |x, _| {
        if x >= 510 {
            grey(253)
        } else {
            let light = -0.04 * (1.0 - (f64::from(x) + 0.5) / 510.0).ln();
            [lit(255, light).min(249); 3]
        }
    });
    let found = tone(&source);
    assert!(found.exposure > 100, "{found:?}");
}

#[test]
fn a_canceled_token_gives_no_answer() {
    let source = ramp(64, 64, 0, 200);
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(auto_tone(&source, &Look::default(), &cancel), Err(LookError::Canceled));
    assert_eq!(
        auto_balance(&source, &Look::default(), &cancel),
        Err(LookError::Canceled)
    );
}
