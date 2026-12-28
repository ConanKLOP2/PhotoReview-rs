//! Linear radiance merge of a bracket (`pr_imaging::merge::radiance`, Rust-only) on synthetic pictures.

use pr_core::sync::CancelToken;
use pr_imaging::merge::align::Homography;
use pr_imaging::merge::radiance::{MAX_FRAMES, Merged, Radiance, RadianceError, RadianceOptions, estimate_bytes};
use pr_imaging::merge::warp::CoveredArea;
use pr_imaging::raw_linear::LinearImage;

/// Exposures of -2, 0 and +2 EV; the reference is the middle one and is added first.
const BRACKET: [f64; 3] = [1.0, 0.25, 4.0];

fn image(width: usize, height: usize, mut sample: impl FnMut(usize, usize) -> [u16; 3]) -> LinearImage {
    let mut rgb = Vec::new();
    for y in 0..height {
        for x in 0..width {
            rgb.extend(sample(x, y));
        }
    }
    LinearImage {
        width: width as i32,
        height: height as i32,
        rgb,
        scale: 1.0,
    }
}

/// What the sensor reads of `radiance` (display white 1) at exposure `light`.
fn exposed(radiance: f64, light: f64) -> u16 {
    ((radiance * light).min(1.0) * 65535.0).round() as u16
}

fn shot(width: usize, height: usize, light: f64, scene: impl Fn(usize, usize) -> [f64; 3]) -> LinearImage {
    image(width, height, |x, y| {
        scene(x, y).map(|radiance| exposed(radiance, light))
    })
}

fn flat(value: u16) -> LinearImage {
    image(4, 3, |_, _| [value; 3])
}

/// From 0.004 to 3.5 across the picture, with a different slope in every channel.
fn ramp(x: usize, y: usize) -> [f64; 3] {
    let t = ((x * 7 + y * 3) % 97) as f64 / 96.0;
    let value = 0.004 * (875.0_f64).powf(t);
    [value, (value * 0.5).max(0.004), (value * 0.8).max(0.004)]
}

fn whole(width: usize, height: usize) -> CoveredArea {
    CoveredArea {
        x: 0,
        y: 0,
        width,
        height,
    }
}

fn options(reduce_moving: bool, threads: usize) -> RadianceOptions {
    RadianceOptions { reduce_moving, threads }
}

fn merge(area: CoveredArea, frames: &[(&LinearImage, f64)], options: RadianceOptions) -> Merged {
    let cancel = CancelToken::new();
    let mut radiance = Radiance::new(area, frames[0].1, options).expect("a merge");
    for &(frame, light) in frames {
        radiance.add(frame, 0, None, light, &cancel).expect("a frame");
    }
    radiance.finish().expect("a picture")
}

/// The linear value of one sample of the result, display white 1.
fn value(merged: &Merged, x: usize, y: usize, channel: usize) -> f64 {
    let sample = merged.rgb[(y * merged.width + x) * 3 + channel];
    f64::from(sample) / 65535.0 * f64::from(merged.max_log2).exp2()
}

fn assert_scene(merged: &Merged, scene: impl Fn(usize, usize) -> [f64; 3]) {
    for y in 0..merged.height {
        for x in 0..merged.width {
            for (channel, expected) in scene(x, y).into_iter().enumerate() {
                let found = value(merged, x, y, channel);
                assert!(
                    (found - expected).abs() <= expected * 0.02,
                    "{x},{y},{channel}: {found} instead of {expected}"
                );
            }
        }
    }
}

#[test]
fn bracket_gives_the_radiance_of_the_scene() {
    let frames = BRACKET.map(|light| shot(97, 61, light, ramp));
    let merged = merge(
        whole(97, 61),
        &[(&frames[0], 1.0), (&frames[1], 0.25), (&frames[2], 4.0)],
        options(false, 0),
    );
    assert_eq!((merged.width, merged.height), (97, 61));
    assert_eq!(merged.rgb.iter().max(), Some(&u16::MAX));
    // The brightest value of the scene is 3.5: log2 of it.
    assert!(
        (f64::from(merged.max_log2) - 1.807_354_9).abs() < 0.01,
        "{}",
        merged.max_log2
    );
    assert_scene(&merged, ramp);
}

#[test]
fn thread_count_and_frame_order_do_not_change_the_picture() {
    let frames = BRACKET.map(|light| shot(97, 61, light, ramp));
    let straight = [(&frames[0], 1.0), (&frames[1], 0.25), (&frames[2], 4.0)];
    let one = merge(whole(97, 61), &straight, options(true, 1));
    let many = merge(whole(97, 61), &straight, options(true, 7));
    assert_eq!(one, many);
    let turned_round = [(&frames[0], 1.0), (&frames[2], 4.0), (&frames[1], 0.25)];
    let other = merge(whole(97, 61), &turned_round, options(true, 0));
    assert!(one.rgb.iter().zip(&other.rgb).all(|(a, b)| a.abs_diff(*b) <= 1));
}

#[test]
fn equal_exposures_give_the_input() {
    let frame = shot(31, 17, 1.0, |x, y| ramp(x, y).map(|radiance| radiance * 0.25));
    let merged = merge(whole(31, 17), &[(&frame, 1.0), (&frame, 1.0)], options(false, 1));
    for (index, &sample) in frame.rgb.iter().enumerate() {
        let found = f64::from(merged.rgb[index]) / 65535.0 * f64::from(merged.max_log2).exp2();
        assert!((found - f64::from(sample) / 65535.0).abs() < 4e-5, "{index}");
    }
}

#[test]
fn clipped_everywhere_takes_the_darkest_frame() {
    let white = flat(u16::MAX);
    for order in [[1.0, 0.25, 4.0], [1.0, 4.0, 0.25]] {
        let frames = order.map(|light| (&white, light));
        let merged = merge(whole(4, 3), &frames, options(true, 1));
        // 1 / 0.25 = 4.
        assert!((merged.max_log2 - 2.0).abs() < 1e-5, "{}", merged.max_log2);
        assert!(merged.rgb.iter().all(|&sample| sample == u16::MAX));
    }
}

#[test]
fn black_everywhere_takes_the_brightest_frame() {
    let (middle, dark, bright) = (flat(30), flat(50), flat(100));
    for frames in [
        [(&middle, 1.0), (&dark, 0.25), (&bright, 4.0)],
        [(&middle, 1.0), (&bright, 4.0), (&dark, 0.25)],
    ] {
        let merged = merge(whole(4, 3), &frames, options(false, 1));
        // log2(100 / 65535 / 4).
        assert!((merged.max_log2 + 11.356_1).abs() < 1e-3, "{}", merged.max_log2);
        assert!(merged.rgb.iter().all(|&sample| sample == u16::MAX));
    }
}

#[test]
fn all_zero_stays_zero() {
    let black = flat(0);
    let merged = merge(whole(4, 3), &[(&black, 1.0), (&black, 4.0)], options(false, 1));
    assert!(merged.rgb.iter().all(|&sample| sample == 0));
    assert_eq!(merged.max_log2, 0.0);
}

#[test]
fn a_fully_clipped_frame_adds_nothing() {
    let scene = |x: usize, y: usize| ramp(x, y).map(|radiance| radiance * 0.25);
    let reference = shot(40, 20, 1.0, scene);
    let white = image(40, 20, |_, _| [u16::MAX; 3]);
    let merged = merge(whole(40, 20), &[(&reference, 1.0), (&white, 4.0)], options(false, 1));
    assert_scene(&merged, scene);
}

#[test]
fn one_clipped_channel_drops_the_whole_pixel() {
    // The sensor is cut before the colour matrix: with a clipped red the bright frame's green and blue are wrong.
    let dark = image(4, 3, |_, _| [16_000, 8_000, 6_000]);
    let bright = image(4, 3, |_, _| [u16::MAX, 40_000, 30_000]);
    let merged = merge(whole(4, 3), &[(&dark, 1.0), (&bright, 4.0)], options(false, 1));
    assert_scene(&merged, |_, _| [16_000.0, 8_000.0, 6_000.0].map(|code| code / 65535.0));
}

#[test]
fn the_scale_of_a_frame_multiplies_its_values() {
    let scaled = |light: f64, scale: f32| {
        let mut frame = shot(97, 61, light, |x, y| {
            ramp(x, y).map(|radiance| radiance / f64::from(scale))
        });
        frame.scale = scale;
        frame
    };
    // Scales that differ between the frames are taken out again.
    let frames = [scaled(1.0, 1.0), scaled(0.25, 2.0), scaled(4.0, 1.5)];
    let merged = merge(
        whole(97, 61),
        &[(&frames[0], 1.0), (&frames[1], 0.25), (&frames[2], 4.0)],
        options(false, 0),
    );
    assert_scene(&merged, ramp);
    // The same samples at scale 2 are a picture twice as bright: one more stop.
    let plain = shot(97, 61, 1.0, |x, y| ramp(x, y).map(|radiance| radiance * 0.25));
    let mut doubled = plain.clone();
    doubled.scale = 2.0;
    let once = merge(whole(97, 61), &[(&plain, 1.0), (&plain, 1.0)], options(false, 1));
    let twice = merge(whole(97, 61), &[(&doubled, 1.0), (&doubled, 1.0)], options(false, 1));
    assert_eq!(once.rgb, twice.rgb);
    assert!((twice.max_log2 - once.max_log2 - 1.0).abs() < 1e-5);
}

#[test]
fn a_shifted_frame_is_sampled_where_the_homography_says() {
    let reference = shot(60, 40, 1.0, ramp);
    let bright = shot(60, 40, 4.0, ramp);
    let cancel = CancelToken::new();
    // `shifted` holds the reference pixel (x, y) at (x + 5, y + 3), so the area ends 5 and 3 pixels early.
    let area = whole(55, 37);
    let mut radiance = Radiance::new(area, 1.0, options(false, 0)).unwrap();
    radiance.add(&reference, 0, None, 1.0, &cancel).unwrap();
    let shift = Homography::new([1.0, 0.0, 5.0, 0.0, 1.0, 3.0, 0.0, 0.0, 1.0]);
    let shifted = shot(60, 40, 0.25, |x, y| ramp(x.saturating_sub(5), y.saturating_sub(3)));
    radiance.add(&shifted, 0, Some(shift), 0.25, &cancel).unwrap();
    radiance.add(&bright, 0, None, 4.0, &cancel).unwrap();
    assert_scene(&radiance.finish().unwrap(), ramp);
}

#[test]
fn a_frame_that_does_not_reach_adds_nothing() {
    let scene = |x: usize, y: usize| ramp(x, y).map(|radiance| radiance * 0.25);
    let reference = shot(40, 20, 1.0, scene);
    let other = image(40, 20, |_, _| [40_000; 3]);
    let cancel = CancelToken::new();
    let mut radiance = Radiance::new(whole(40, 20), 1.0, options(false, 1)).unwrap();
    radiance.add(&reference, 0, None, 1.0, &cancel).unwrap();
    let away = Homography::new([1.0, 0.0, 500.0, 0.0, 1.0, -500.0, 0.0, 0.0, 1.0]);
    radiance.add(&other, 0, Some(away), 1.0, &cancel).unwrap();
    assert_scene(&radiance.finish().unwrap(), scene);
}

#[test]
fn a_moving_object_is_left_out_on_request() {
    let inside = |x: usize, y: usize| (4..8).contains(&x) && (2..6).contains(&y);
    let still = shot(16, 8, 1.0, |_, _| [0.2; 3]);
    let bright = shot(16, 8, 4.0, |_, _| [0.2; 3]);
    let moving = shot(16, 8, 0.25, |x, y| [if inside(x, y) { 0.6 } else { 0.2 }; 3]);
    let frames = [(&still, 1.0), (&moving, 0.25), (&bright, 4.0)];
    let with = merge(whole(16, 8), &frames, options(true, 1));
    assert_scene(&with, |_, _| [0.2; 3]);
    let without = merge(whole(16, 8), &frames, options(false, 1));
    assert!(value(&without, 5, 3, 0) > 0.28, "{}", value(&without, 5, 3, 0));
    assert!((value(&without, 1, 1, 0) - 0.2).abs() < 0.004);
}

#[test]
fn quarter_turns_are_folded_into_the_sampling() {
    let (width, height) = (12, 7);
    let scene = |x: usize, y: usize| [0.01 + 0.02 * x as f64, 0.01 + 0.05 * y as f64, 0.3];
    for turn in 0..4_u8 {
        // Stored so that `turn` clockwise quarters show the scene.
        let (stored_width, stored_height) = if turn % 2 == 0 {
            (width, height)
        } else {
            (height, width)
        };
        let stored = |light: f64| {
            shot(stored_width, stored_height, light, |x, y| {
                let (u, v) = match turn {
                    0 => (x, y),
                    1 => (stored_height - 1 - y, x),
                    2 => (stored_width - 1 - x, stored_height - 1 - y),
                    _ => (y, stored_width - 1 - x),
                };
                scene(u, v)
            })
        };
        let cancel = CancelToken::new();
        let mut radiance = Radiance::new(whole(width, height), 1.0, options(true, 1)).unwrap();
        radiance.add(&stored(1.0), turn, None, 1.0, &cancel).unwrap();
        radiance.add(&stored(2.0), turn, None, 2.0, &cancel).unwrap();
        assert_scene(&radiance.finish().unwrap(), scene);
    }
}

#[test]
fn an_area_inside_the_reference_and_single_pixels_work() {
    let frames = BRACKET.map(|light| shot(20, 10, light, ramp));
    let area = CoveredArea {
        x: 3,
        y: 2,
        width: 9,
        height: 5,
    };
    let merged = merge(
        area,
        &[(&frames[0], 1.0), (&frames[1], 0.25), (&frames[2], 4.0)],
        options(false, 0),
    );
    assert_scene(&merged, |x, y| ramp(x + 3, y + 2));
    let pixel = shot(1, 1, 1.0, |_, _| [0.5; 3]);
    let one = merge(whole(1, 1), &[(&pixel, 1.0), (&pixel, 1.0)], options(true, 4));
    assert_scene(&one, |_, _| [0.5; 3]);
}

#[test]
fn a_canceled_merge_gives_no_picture() {
    let frame = flat(1000);
    let cancel = CancelToken::new();
    let mut radiance = Radiance::new(whole(4, 3), 1.0, options(false, 1)).unwrap();
    radiance.add(&frame, 0, None, 1.0, &cancel).unwrap();
    radiance.add(&frame, 0, None, 1.0, &cancel).unwrap();
    cancel.cancel();
    assert_eq!(
        radiance.add(&frame, 0, None, 1.0, &cancel),
        Err(RadianceError::Canceled)
    );
    // A new token does not revive the merge, although it already has enough frames.
    assert_eq!(
        radiance.add(&frame, 0, None, 1.0, &CancelToken::new()),
        Err(RadianceError::Canceled)
    );
    assert_eq!(radiance.finish(), Err(RadianceError::Canceled));
}

#[test]
fn memory_estimate_covers_the_buffers_and_the_result() {
    let area = whole(100, 50);
    // 24 bytes of sums and weights and 6 of the result per pixel.
    assert_eq!(estimate_bytes(area), 150_000);
    let radiance = Radiance::new(area, 1.0, options(false, 1)).unwrap();
    assert_eq!(radiance.held_bytes(), 120_000);
    let with_luma = Radiance::new(area, 1.0, options(true, 1)).unwrap();
    assert_eq!(with_luma.held_bytes(), 140_000);
    let huge = whole(1 << 30, 1 << 30);
    assert_eq!(
        Radiance::new(huge, 1.0, options(false, 1)).err(),
        Some(RadianceError::OutOfMemory)
    );
}

#[test]
fn bad_input_and_wrong_frame_counts_are_errors() {
    let frame = flat(1000);
    let cancel = CancelToken::new();
    let new = || Radiance::new(whole(4, 3), 1.0, options(false, 1)).unwrap();
    assert_eq!(
        Radiance::new(whole(0, 3), 1.0, options(false, 1)).err(),
        Some(RadianceError::InvalidInput)
    );
    assert_eq!(
        Radiance::new(whole(4, 3), 0.0, options(false, 1)).err(),
        Some(RadianceError::InvalidInput)
    );
    for light in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        assert_eq!(
            new().add(&frame, 0, None, light, &cancel),
            Err(RadianceError::InvalidInput)
        );
    }
    let mut damaged = frame.clone();
    damaged.rgb.pop();
    assert_eq!(
        new().add(&damaged, 0, None, 1.0, &cancel),
        Err(RadianceError::InvalidInput)
    );
    let mut radiance = new();
    radiance.add(&frame, 0, None, 1.0, &cancel).unwrap();
    assert_eq!(radiance.finish(), Err(RadianceError::FrameCount));
    let mut full = new();
    for _ in 0..MAX_FRAMES {
        full.add(&frame, 0, None, 1.0, &cancel).unwrap();
    }
    assert_eq!(full.add(&frame, 0, None, 1.0, &cancel), Err(RadianceError::FrameCount));
}
