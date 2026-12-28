//! Rust-only: the tiles of the upscaling model, with fake models.

use pr_ai::upscale::{CORE, EnlargeError, INPUT_SIDE, MAX_PIXELS, OUTPUT_SIDE, Source, enlarge, target_size};
use pr_core::sync::CancelToken;

/// The reach of the fake model that looks around: what the real network sees.
const CONTEXT: usize = 34;

/// Rows of B, G, R, X with values that differ from pixel to pixel and channel to channel.
fn picture(width: usize, height: usize) -> Vec<u8> {
    (0..width * height * 4)
        .map(|at| {
            let (pixel, channel) = (at / 4, at % 4);
            let (x, y) = (pixel % width, pixel / width);
            u8::try_from((x * 7 + y * 13 + channel * 71 + x * y) % 251).expect("a byte")
        })
        .collect()
}

/// Each answered pixel is what `value` says of the input position (x / 4, y / 4).
fn answer(input: &[f32], value: impl Fn(&[f32], usize, usize) -> f32) -> Vec<f32> {
    assert_eq!(input.len(), 3 * INPUT_SIDE * INPUT_SIDE);
    let mut out = Vec::with_capacity(3 * OUTPUT_SIDE * OUTPUT_SIDE);
    for plane in input.chunks_exact(INPUT_SIDE * INPUT_SIDE) {
        for y in 0..OUTPUT_SIDE {
            for x in 0..OUTPUT_SIDE {
                out.push(value(plane, x / 4, y / 4));
            }
        }
    }
    out
}

fn nearest(input: &[f32]) -> Vec<f32> {
    answer(input, |plane, x, y| plane[y * INPUT_SIDE + x])
}

fn enlarged(
    pixels: &[u8],
    (width, height): (usize, usize),
    factor: usize,
    premultiplied: bool,
    model: &dyn Fn(&[f32]) -> Vec<f32>,
) -> (Vec<u8>, Vec<(usize, usize)>) {
    let source = Source {
        pixels,
        width: u32::try_from(width).expect("width"),
        height: u32::try_from(height).expect("height"),
        premultiplied,
    };
    let mut target = vec![0; width * height * factor * factor * 4];
    let mut steps = Vec::new();
    enlarge::<()>(
        &source,
        u32::try_from(factor).expect("factor"),
        &mut target,
        &CancelToken::new(),
        &mut |input| Ok(model(&input)),
        &mut |done, total| steps.push((done, total)),
    )
    .expect("enlarged");
    (target, steps)
}

#[test]
fn a_nearest_neighbour_model_gives_the_exact_enlargement_of_odd_sizes() {
    for (width, height) in [(1, 1), (5, 3), (CORE + 1, 7), (3, CORE + 3)] {
        let pixels = picture(width, height);
        for factor in [2, 4] {
            let (target, steps) = enlarged(&pixels, (width, height), factor, false, &nearest);
            for y in 0..height * factor {
                for x in 0..width * factor {
                    let from = (y / factor * width + x / factor) * 4;
                    let at = (y * width * factor + x) * 4;
                    assert_eq!(
                        target[at..at + 3],
                        pixels[from..from + 3],
                        "{width}x{height} x{factor} at {x},{y}"
                    );
                    assert_eq!(target[at + 3], 255);
                }
            }
            let tiles = width.div_ceil(CORE) * height.div_ceil(CORE);
            assert_eq!(steps, (1..=tiles).map(|done| (done, tiles)).collect::<Vec<_>>());
        }
    }
}

#[test]
fn a_model_that_looks_34_pixels_around_shows_no_seams() {
    let (width, height) = (2 * CORE + 20, CORE + 20);
    let pixels = picture(width, height);
    let around = |input: &[f32]| {
        answer(input, |plane, x, y| {
            let left = plane[y * INPUT_SIDE + x.saturating_sub(CONTEXT)];
            let right = plane[y * INPUT_SIDE + (x + CONTEXT).min(INPUT_SIDE - 1)];
            0.5 * (left + right)
        })
    };

    let (target, _) = enlarged(&pixels, (width, height), 4, false, &around);

    // The same sum over the whole picture, its edge pixels repeated.
    for y in 0..height {
        for x in 0..width {
            for channel in 0..3 {
                let value = |at: usize| f32::from(pixels[(y * width + at) * 4 + channel]) / 255.0;
                let sum = 0.5 * (value(x.saturating_sub(CONTEXT)) + value((x + CONTEXT).min(width - 1)));
                let expected = (sum * 255.0 + 0.5) as u8;
                let at = (y * 4 * width * 4 + x * 4) * 4;
                assert_eq!(target[at + channel], expected, "{x},{y} channel {channel}");
            }
        }
    }
}

#[test]
fn two_times_averages_the_blocks_of_the_model() {
    // Every other column of the answer is white, the rest black: each 2 x 2 block is half of white.
    let stripes = |_: &[f32]| {
        (0..3 * OUTPUT_SIDE * OUTPUT_SIDE)
            .map(|at| if at % 2 == 0 { 0.0 } else { 1.0 })
            .collect()
    };
    let (target, _) = enlarged(&picture(2, 2), (2, 2), 2, false, &stripes);
    assert!(
        target.chunks_exact(4).all(|pixel| pixel == [128, 128, 128, 255]),
        "{target:?}"
    );
}

#[test]
fn a_premultiplied_picture_keeps_its_alpha_and_no_colour_exceeds_it() {
    let pixels = [10, 20, 30, 40, 200, 100, 0, 200];
    let white = |_: &[f32]| vec![1.0; 3 * OUTPUT_SIDE * OUTPUT_SIDE];
    let (target, _) = enlarged(&pixels, (2, 1), 2, true, &white);
    assert_eq!(target[..8], [40, 40, 40, 40, 40, 40, 40, 40]);
    assert_eq!(target[8..16], [200, 200, 200, 200, 200, 200, 200, 200]);
}

fn outcome(answer: Vec<f32>) -> Result<(), EnlargeError<&'static str>> {
    let pixels = picture(2, 2);
    let source = Source {
        pixels: &pixels,
        width: 2,
        height: 2,
        premultiplied: false,
    };
    enlarge(
        &source,
        2,
        &mut [0; 64],
        &CancelToken::new(),
        &mut |_| Ok(answer.clone()),
        &mut |_, _| {},
    )
}

#[test]
fn an_answer_that_is_not_finite_or_not_a_tile_is_refused() {
    let length = 3 * OUTPUT_SIDE * OUTPUT_SIDE;
    for bad in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        assert_eq!(outcome(vec![bad; length]), Err(EnlargeError::NotFinite), "{bad}");
    }
    assert_eq!(outcome(vec![0.0; length - 1]), Err(EnlargeError::Answer));
}

#[test]
fn an_error_of_the_model_a_cancel_and_a_wrong_target_end_the_work() {
    let pixels = picture(CORE + 1, 1);
    let source = Source {
        pixels: &pixels,
        width: u32::try_from(CORE + 1).expect("width"),
        height: 1,
        premultiplied: false,
    };
    let mut target = vec![0; (CORE + 1) * 4 * 4];
    let cancel = CancelToken::new();
    let mut calls = 0;
    let failed = enlarge(
        &source,
        2,
        &mut target,
        &cancel,
        &mut |_| Err::<Vec<f32>, _>("broken"),
        &mut |_, _| {},
    );
    assert_eq!(failed, Err(EnlargeError::Model("broken")));

    let canceled = enlarge::<()>(
        &source,
        2,
        &mut target,
        &cancel,
        &mut |input| {
            calls += 1;
            cancel.cancel();
            Ok(nearest(&input))
        },
        &mut |_, _| {},
    );
    assert_eq!((canceled, calls), (Err(EnlargeError::Canceled), 1));

    let short = enlarge::<()>(
        &source,
        4,
        &mut target,
        &CancelToken::new(),
        &mut |input| Ok(nearest(&input)),
        &mut |_, _| {},
    );
    assert_eq!(short, Err(EnlargeError::Size));
}

#[test]
fn sizes_are_checked_up_to_400_megapixels() {
    assert_eq!(target_size(3, 5, 2), Some((6, 10)));
    assert_eq!(target_size(3, 5, 4), Some((12, 20)));
    assert_eq!(MAX_PIXELS, 400_000_000);
    assert_eq!(target_size(5000, 5000, 4), Some((20_000, 20_000)));
    assert_eq!(target_size(5001, 5000, 4), None);
    assert_eq!(target_size(16_383, 1, 4), Some((65_532, 4)));
    assert_eq!(target_size(16_384, 1, 4), None);
    assert_eq!(target_size(u32::MAX, u32::MAX, 4), None);
    for (width, height, factor) in [(0, 5, 2), (5, 0, 2), (5, 5, 1), (5, 5, 3)] {
        assert_eq!(target_size(width, height, factor), None, "{width} {height} {factor}");
    }
}
