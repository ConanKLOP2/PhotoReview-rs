//! Blending of the exposure fusion (`pr_imaging::merge`, Rust-only) on synthetic pictures.

use pr_core::sync::CancelToken;
use pr_imaging::merge::align::Homography;
use pr_imaging::merge::fusion::{FuseError, FuseFrame, FuseOptions, Fusion, fuse};
use pr_imaging::merge::warp::{CoveredArea, covered_area};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

fn picture(width: usize, height: usize, mut colour: impl FnMut(usize, usize) -> [u8; 3]) -> PixelBuffer {
    let mut pixels = PixelBuffer::allocate(width as i32, height as i32, PixelLayout::Bgr32).unwrap();
    for y in 0..height {
        for (x, pixel) in pixels.get_row_mut(y as i32).unwrap().chunks_exact_mut(4).enumerate() {
            let [b, g, r] = colour(x, y);
            pixel.copy_from_slice(&[b, g, r, 255]);
        }
    }
    pixels
}

/// A repeatable pattern with edges and colour; `seed` changes it.
fn pattern(x: usize, y: usize, seed: usize) -> [u8; 3] {
    let block = (x / 7 * 31 + y / 5 * 17 + seed * 53) % 256;
    let fine = (x * 13 + y * 7 + seed) % 32;
    [
        (block % 200 + fine) as u8,
        ((block * 3 + y) % 220 + fine) as u8,
        ((x + y * 2 + seed * 40) % 256) as u8,
    ]
}

fn shift(x: f64, y: f64) -> Homography {
    Homography::new([1.0, 0.0, x, 0.0, 1.0, y, 0.0, 0.0, 1.0])
}

fn frame(pixels: &PixelBuffer, homography: Homography) -> FuseFrame<'_> {
    FuseFrame { pixels, homography }
}

fn blend(frames: &[FuseFrame<'_>], strip_rows: usize, threads: usize) -> Fusion {
    let options = FuseOptions {
        strip_rows,
        threads,
        deghost: false,
    };
    fuse(frames, &options, &CancelToken::new(), &mut |_, _| {}).expect("a picture")
}

fn bytes(fusion: &Fusion) -> &[u8] {
    fusion.pixels.bytes().unwrap()
}

#[test]
fn identical_frames_give_the_input() {
    let source = picture(83, 97, |x, y| pattern(x, y, 1));
    let frames = [frame(&source, Homography::IDENTITY); 3];
    let result = blend(&frames, 512, 1);
    assert_eq!(
        result.area,
        CoveredArea {
            x: 0,
            y: 0,
            width: 83,
            height: 97
        }
    );
    assert_eq!(result.pixels.layout(), PixelLayout::Bgr32);
    let input = source.bytes().unwrap();
    assert_eq!(bytes(&result).len(), input.len());
    for (at, (&out, &expected)) in bytes(&result).iter().zip(input).enumerate() {
        assert!(out.abs_diff(expected) <= 1, "byte {at}: {out} for {expected}");
    }
}

#[test]
fn a_dark_flat_frame_barely_counts_against_a_mid_grey_one() {
    let dark = picture(40, 24, |_, _| [20; 3]);
    let middle = picture(40, 24, |_, _| [128; 3]);
    let result = blend(
        &[frame(&dark, Homography::IDENTITY), frame(&middle, Homography::IDENTITY)],
        512,
        1,
    );
    // The weights are 1.13e-6 and 1.01e-4, so the value is 126.8.
    for pixel in bytes(&result).chunks_exact(4) {
        assert_eq!(pixel, [127, 127, 127, 255]);
    }
}

/// Blue, green and red at (x, y).
fn at(fusion: &Fusion, x: usize, y: usize) -> [u8; 3] {
    let start = (y * fusion.area.width + x) * 4;
    let pixel = &bytes(fusion)[start..start + 3];
    [pixel[0], pixel[1], pixel[2]]
}

fn assert_near(out: [u8; 3], expected: [u8; 3]) {
    let near = out
        .iter()
        .zip(expected)
        .all(|(&out, expected)| out.abs_diff(expected) <= 1);
    assert!(near, "{out:?} for {expected:?}");
}

// The expected values of the next three tests come from a separate numpy implementation of the same blend.

#[test]
fn a_seam_between_the_weights_is_blended_over_the_pyramid() {
    let left = picture(64, 64, |x, _| [if x < 32 { 128 } else { 250 }; 3]);
    let right = picture(64, 64, |x, _| [if x < 32 { 20 } else { 128 }; 3]);
    let result = blend(
        &[frame(&left, Homography::IDENTITY), frame(&right, Homography::IDENTITY)],
        512,
        1,
    );
    // A weighted mean of single pixels stays within 127..=129 all along the row.
    for (x, value) in [(0, 106), (31, 102), (32, 218), (63, 219)] {
        assert_near(at(&result, x, 32), [value; 3]);
    }
}

#[test]
fn a_frame_with_contrast_outweighs_a_flat_one() {
    let checks = picture(40, 24, |x, y| [if (x + y) % 2 == 0 { 118 } else { 138 }; 3]);
    let flat = picture(40, 24, |_, _| [128; 3]);
    let result = blend(
        &[frame(&checks, Homography::IDENTITY), frame(&flat, Homography::IDENTITY)],
        512,
        1,
    );
    // Without the contrast term these are 123 and 133.
    assert_near(at(&result, 10, 10), [118; 3]);
    assert_near(at(&result, 11, 10), [138; 3]);
}

#[test]
fn a_saturated_frame_outweighs_a_grey_one() {
    let colour = picture(40, 24, |_, _| [98, 128, 158]);
    let grey = picture(40, 24, |_, _| [128; 3]);
    let result = blend(
        &[frame(&colour, Homography::IDENTITY), frame(&grey, Homography::IDENTITY)],
        512,
        1,
    );
    // Without the saturation term this is [116, 128, 140].
    assert_near(at(&result, 10, 10), [102, 128, 154]);
}

#[test]
fn a_shifted_frame_is_laid_over_the_first_one() {
    let first = picture(60, 50, |x, y| pattern(x, y, 2));
    // What the first frame shows at (x, y) is at (x + 5, y - 3) in the second.
    let second = picture(60, 50, |x, y| pattern(x.saturating_sub(5), y + 3, 2));
    let result = blend(
        &[frame(&first, Homography::IDENTITY), frame(&second, shift(5.0, -3.0))],
        512,
        2,
    );
    assert_eq!(
        result.area,
        CoveredArea {
            x: 0,
            y: 3,
            width: 55,
            height: 47
        }
    );
    for (y, row) in bytes(&result).chunks_exact(55 * 4).enumerate() {
        for (x, pixel) in row.chunks_exact(4).enumerate() {
            for (channel, (&out, expected)) in pixel.iter().zip(pattern(x, y + 3, 2)).enumerate() {
                assert!(
                    out.abs_diff(expected) <= 1,
                    "({x}, {y}) channel {channel}: {out} for {expected}"
                );
            }
        }
    }
}

fn three_exposures() -> [PixelBuffer; 3] {
    [1, 2, 3].map(|seed| {
        picture(96, 430, |x, y| {
            pattern(x, y, seed).map(|value| (usize::from(value) * seed / 3 + y / 9) as u8)
        })
    })
}

fn moved(sources: &[PixelBuffer; 3]) -> [FuseFrame<'_>; 3] {
    [
        frame(&sources[0], Homography::IDENTITY),
        frame(&sources[1], shift(1.25, -2.5)),
        frame(
            &sources[2],
            Homography::new([1.001, 0.002, -0.7, -0.002, 0.999, 1.3, 0.000_01, 0.0, 1.0]),
        ),
    ]
}

#[test]
fn strips_give_the_bytes_of_the_whole_frame() {
    let sources = three_exposures();
    let frames = moved(&sources);
    let whole = blend(&frames, usize::MAX, 1);
    assert!(whole.area.height > 3 * 128, "{:?}", whole.area);
    for strip_rows in [64, 128, 200] {
        let strips = blend(&frames, strip_rows, 1);
        assert_eq!(strips.area, whole.area);
        assert!(bytes(&strips) == bytes(&whole), "strips of {strip_rows} rows differ");
    }
}

#[test]
fn the_number_of_threads_does_not_change_a_byte() {
    let sources = three_exposures();
    let frames = moved(&sources);
    let one = blend(&frames, 128, 1);
    let four = blend(&frames, 128, 4);
    assert!(bytes(&one) == bytes(&four));
}

#[test]
fn a_cancel_stops_before_the_next_strip_of_either_pass() {
    let sources = three_exposures();
    let frames = [
        frame(&sources[0], Homography::IDENTITY),
        frame(&sources[1], Homography::IDENTITY),
    ];
    let options = FuseOptions {
        strip_rows: 64,
        threads: 1,
        deghost: false,
    };
    // 430 rows are 7 strips, gone through twice.
    for stop_after in [1, 8, 14] {
        let cancel = CancelToken::new();
        let mut steps = Vec::new();
        let result = fuse(&frames, &options, &cancel, &mut |done, total| {
            steps.push((done, total));
            if done == stop_after {
                cancel.cancel();
            }
        });
        assert_eq!(result.err(), Some(FuseError::Canceled));
        assert_eq!(steps, (1..=stop_after).map(|done| (done, 14)).collect::<Vec<_>>());
    }
}

#[test]
fn too_few_frames_or_no_common_part_is_refused() {
    let source = picture(32, 32, |x, y| pattern(x, y, 0));
    let run =
        |frames: &[FuseFrame<'_>]| fuse(frames, &FuseOptions::default(), &CancelToken::new(), &mut |_, _| {}).err();
    assert_eq!(
        run(&[frame(&source, Homography::IDENTITY)]),
        Some(FuseError::TooFewFrames)
    );
    let apart = [frame(&source, Homography::IDENTITY), frame(&source, shift(100.0, 0.0))];
    assert_eq!(run(&apart), Some(FuseError::NoOverlap));
}

#[test]
fn the_covered_area_is_what_every_frame_reaches() {
    let same = (Homography::IDENTITY, 11, 11);
    let area = |other: Homography| covered_area(11, 11, &[same, (other, 11, 11)]).expect("an area");
    let rectangle = |x, y, width, height| CoveredArea { x, y, width, height };
    assert_eq!(area(Homography::IDENTITY), rectangle(0, 0, 11, 11));
    assert_eq!(area(shift(0.5, 0.0)), rectangle(0, 0, 10, 11));
    assert_eq!(area(shift(-2.0, 4.0)), rectangle(2, 0, 9, 7));
    // Twice as large about the first pixel: only up to (5, 5) lands inside.
    let double = Homography::new([2.0, 0.0, 0.0, 0.0, 2.0, 0.0, 0.0, 0.0, 1.0]);
    assert_eq!(area(double), rectangle(0, 0, 6, 6));
}
