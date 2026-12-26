//! Rust-only: the tiled noise reduction (`ai::noise`) with fake models, and the mixing of its stored picture
//! (`ai::base_file`).

use pr_core::sync::CancelToken;
use pr_imaging::ai::StepError;
use pr_imaging::ai::base_file::{BaseInfo, PREFIX_LEN, SourceMark, mix_rows};
use pr_imaging::ai::noise::{DenoiseError, denoise};
use pr_imaging::raw_linear::{HighlightMode, LinearImage};

fn image(width: usize, height: usize, scale: f32, sample: impl Fn(usize, usize, usize) -> usize) -> LinearImage {
    let mut rgb = Vec::with_capacity(width * height * 3);
    for y in 0..height {
        for x in 0..width {
            rgb.extend((0..3).map(|c| u16::try_from(sample(x, y, c)).expect("a sample")));
        }
    }
    LinearImage {
        width: i32::try_from(width).expect("width"),
        height: i32::try_from(height).expect("height"),
        rgb,
        scale,
    }
}

fn pattern(width: usize, height: usize) -> LinearImage {
    image(width, height, 1.7, |x, y, c| (x * 37 + y * 101 + c * 5_000) % 30_000)
}

struct Stored {
    samples: Vec<u16>,
    scale: f32,
    calls: usize,
}

fn run(source: &LinearImage, model: &dyn Fn(Vec<f32>) -> Vec<f32>) -> Stored {
    let mut samples = Vec::new();
    let mut calls = 0;
    let scale = denoise::<()>(
        source,
        &CancelToken::new(),
        &mut |data, _| {
            calls += 1;
            Ok(model(data))
        },
        &mut |rows| {
            samples.extend_from_slice(rows);
            Ok(())
        },
    )
    .expect("denoised");
    Stored { samples, scale, calls }
}

/// The stored picture as samples of `source`: mixed into black, which nothing fades.
fn restored(source: &LinearImage, stored: &Stored) -> Vec<u16> {
    let mut black = LinearImage {
        rgb: vec![0; source.rgb.len()],
        ..source.clone()
    };
    mix_rows(&mut black, 0, &stored.samples, stored.scale, 100).expect("mixed");
    black.rgb
}

fn worst(a: &[u16], b: &[u16]) -> u16 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).map(|(a, b)| a.abs_diff(*b)).max().unwrap_or(0)
}

#[test]
fn an_identity_model_gives_the_input_back() {
    let source = pattern(600, 530);
    let stored = run(&source, &|data| data);
    assert_eq!(stored.calls, 4);
    assert!(worst(&restored(&source, &stored), &source.rgb) <= 1);
}

#[test]
fn the_scale_of_the_answer_is_undone() {
    let source = pattern(600, 530);
    let stored = run(&source, &|data| data.iter().map(|v| v * 160_000.0).collect());
    assert!(worst(&restored(&source, &stored), &source.rgb) <= 1);
}

#[test]
fn a_picture_smaller_than_a_tile_is_one_request() {
    let source = pattern(37, 21);
    let stored = run(&source, &|data| data);
    assert_eq!(stored.calls, 1);
    assert_eq!(stored.samples.len(), 37 * 21 * 3);
    assert!(worst(&restored(&source, &stored), &source.rgb) <= 1);
}

#[test]
fn tiles_that_answer_differently_leave_no_seam_on_a_ramp() {
    // Two tiles; the one from x = 448 starts brighter and answers 2 % higher.
    let source = image(960, 16, 1.0, |x, _, _| 10_000 + 20 * x);
    let stored = run(&source, &|data| {
        let factor = if data[0] > 0.2 { 1.02 } else { 1.0 };
        data.iter().map(|v| v * factor).collect()
    });
    let row: Vec<u16> = restored(&source, &stored)[..960 * 3]
        .iter()
        .step_by(3)
        .copied()
        .collect();
    for (x, pair) in row.windows(2).enumerate() {
        let step = i32::from(pair[1]) - i32::from(pair[0]);
        assert!((15..=30).contains(&step), "{x}: {step}");
    }
}

#[test]
fn the_one_gain_is_taken_from_the_whole_picture_not_the_probe_tile() {
    // The brighter tile is asked first and answers 2 % higher than the other: its gain alone would darken the result.
    let source = image(960, 16, 1.0, |x, _, _| 10_000 + 20 * x);
    let stored = run(&source, &|data| {
        let factor = if data[0] > 0.2 { 1.02 } else { 1.0 };
        data.iter().map(|v| v * factor).collect()
    });
    let mean = |samples: &[u16]| samples.iter().map(|&v| f64::from(v)).sum::<f64>() / samples.len() as f64;
    // About 145 apart without the correction.
    let apart = mean(&restored(&source, &stored)) - mean(&source.rgb);
    assert!(apart.abs() <= 2.0, "{apart}");
}

#[test]
fn a_cancel_and_an_unusable_answer_end_the_work() {
    let source = pattern(37, 21);
    let fail = |cancel: &CancelToken, answer: &dyn Fn(Vec<f32>) -> Vec<f32>| {
        denoise::<()>(&source, cancel, &mut |data, _| Ok(answer(data)), &mut |_| {
            panic!("no row may be given")
        })
        .expect_err("refused")
    };
    let canceled = CancelToken::new();
    canceled.cancel();
    assert_eq!(fail(&canceled, &|data| data), DenoiseError::Step(StepError::Canceled));
    let token = CancelToken::new();
    assert_eq!(fail(&token, &|_| vec![0.0; 3]), DenoiseError::Step(StepError::Shape));
    assert_eq!(
        fail(&token, &|data| vec![f32::NAN; data.len()]),
        DenoiseError::Step(StepError::NotFinite)
    );
}

#[test]
fn strength_0_leaves_every_sample() {
    let source = pattern(8, 4);
    let mut mixed = source.clone();
    mix_rows(&mut mixed, 0, &vec![60_000; source.rgb.len()], 3.0, 0).expect("mixed");
    assert_eq!(mixed, source);
}

#[test]
fn the_original_comes_back_towards_display_white() {
    // Black is stored; at 95 % of white half of it shows, at white and above none of it.
    let mut mixed = image(3, 1, 2.0, |x, _, _| [31_130, 32_768, 50_000][x]);
    mix_rows(&mut mixed, 0, &[0; 9], 2.0, 100).expect("mixed");
    assert_eq!(
        mixed.rgb,
        [15_573, 15_573, 15_573, 32_768, 32_768, 32_768, 50_000, 50_000, 50_000]
    );
}

#[test]
fn the_prefix_is_read_back_and_a_cut_picture_is_refused() {
    let info = BaseInfo {
        scale: 1.25,
        highlight: HighlightMode::Blend,
        source: SourceMark::of(&pattern(8, 4)),
    };
    let bytes = info.encode();
    assert_eq!(BaseInfo::parse(&bytes), Some(info));
    assert_eq!(BaseInfo::parse(&bytes[..PREFIX_LEN - 1]), None);
    let mut other = bytes;
    other[5] = 2;
    assert_eq!(BaseInfo::parse(&other), None);

    let source = pattern(8, 4);
    let mut mixed = source.clone();
    // A part of a row, and a row below the picture.
    assert_eq!(mix_rows(&mut mixed, 0, &[0; 23], 1.0, 100), Err(StepError::Shape));
    assert_eq!(mix_rows(&mut mixed, 4, &[0; 24], 1.0, 100), Err(StepError::Shape));
    assert_eq!(mixed, source);
}

#[test]
fn the_mark_fits_the_same_data_and_no_other_photo() {
    let photo = image(64, 48, 2.0, |x, y, c| 1_000 + x * 300 + y * 200 + c * 50);
    let mark = SourceMark::of(&photo);
    assert!(mark.fits(&SourceMark::of(&photo)));

    // One cell of 4 x 3 pixels a fifth brighter.
    let mut moved = photo.clone();
    for y in 0..3 {
        for value in &mut moved.rgb[y * 64 * 3..y * 64 * 3 + 4 * 3] {
            *value += *value / 5;
        }
    }
    assert!(!mark.fits(&SourceMark::of(&moved)));

    // The same samples on another scale are other light.
    let mut brighter = photo.clone();
    brighter.scale = 2.5;
    assert!(!mark.fits(&SourceMark::of(&brighter)));
}
