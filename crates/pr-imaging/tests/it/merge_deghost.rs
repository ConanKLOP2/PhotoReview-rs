//! Reducing of moving things in blended exposures (`pr_imaging::merge`, Rust-only) on synthetic pictures. The expected
//! numbers were checked against a separate numpy implementation of the same blend.

use pr_core::sync::CancelToken;
use pr_imaging::merge::align::Homography;
use pr_imaging::merge::deghost::{QUARTER, block_means, moving};
use pr_imaging::merge::fusion::{FuseError, FuseFrame, FuseOptions, Fusion, fuse};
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

/// Grey checks under a slight tint.
fn scene(x: usize, y: usize) -> [u8; 3] {
    let value = 90 + ((x / 16 + y / 16) % 2) as u8 * 40;
    [value, value + 10, value + 20]
}

/// The same scene with a shorter exposure.
fn dim(x: usize, y: usize) -> [u8; 3] {
    scene(x, y).map(|value| ((u16::from(value) * 3 + 2) / 5) as u8)
}

/// A square of 24 x 24 pixels with its corner at `corner`.
fn in_square(x: usize, y: usize, corner: (usize, usize)) -> bool {
    (corner.0..corner.0 + 24).contains(&x) && (corner.1..corner.1 + 24).contains(&y)
}

fn with_square(width: usize, height: usize, corner: (usize, usize)) -> PixelBuffer {
    picture(width, height, |x, y| {
        if in_square(x, y, corner) {
            [200, 120, 100]
        } else {
            dim(x, y)
        }
    })
}

fn blend(pictures: &[&PixelBuffer], strip_rows: usize, deghost: bool) -> Fusion {
    let frames: Vec<FuseFrame<'_>> = pictures
        .iter()
        .map(|&pixels| FuseFrame {
            pixels,
            homography: Homography::IDENTITY,
        })
        .collect();
    let options = FuseOptions {
        strip_rows,
        threads: 1,
        deghost,
    };
    fuse(&frames, &options, &CancelToken::new(), &mut |_, _| {}).expect("a picture")
}

fn bytes(fusion: &Fusion) -> &[u8] {
    fusion.pixels.bytes().unwrap()
}

fn largest_difference(a: &Fusion, b: &Fusion) -> u8 {
    assert_eq!(a.area, b.area);
    bytes(a)
        .iter()
        .zip(bytes(b))
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap_or(0)
}

/// The block means of a picture and how many there are per row.
fn means(pixels: &PixelBuffer) -> (Vec<[u8; 3]>, usize) {
    let (width, height) = (pixels.width() as usize, pixels.height() as usize);
    let blocks = width.div_ceil(QUARTER);
    let mut out = vec![[0; 3]; blocks * height.div_ceil(QUARTER)];
    block_means(pixels.bytes().unwrap(), width, &mut out);
    (out, blocks)
}

fn marked(reference: &[[u8; 3]], frame: &[[u8; 3]], width: usize) -> usize {
    moving(reference, frame, width)
        .unwrap()
        .iter()
        .filter(|&&mark| mark)
        .count()
}

#[test]
fn a_square_in_one_other_frame_disappears() {
    let reference = picture(128, 96, scene);
    let dark = picture(128, 96, dim);
    let square = with_square(128, 96, (48, 32));
    // The number of the frame with the square does not matter.
    let cases: [(&[&PixelBuffer], &[&PixelBuffer]); 3] = [
        (&[&reference, &square], &[&reference, &dark]),
        (&[&reference, &dark, &square], &[&reference, &dark, &dark]),
        (&[&reference, &square, &dark], &[&reference, &dark, &dark]),
    ];
    for (frames, without) in cases {
        let clean = blend(without, 512, false);
        let off = largest_difference(&blend(frames, 512, false), &clean);
        assert!(off > 60, "{off}");
        let on = largest_difference(&blend(frames, 512, true), &clean);
        assert!(on <= 6, "{on}");
    }
}

#[test]
fn a_pure_exposure_change_marks_nothing() {
    let shade = |x: usize, y: usize| (20 + x * 180 / 159 + y * 30 / 119 + (x / 12 + y / 10) % 2 * 20) as u8;
    let reference = picture(160, 120, |x, y| [shade(x, y); 3]);
    let changes: [fn(u8) -> u8; 3] = [
        |value| ((u16::from(value) * 2 + 2) / 5) as u8,
        |value| value.saturating_mul(2),
        |value| ((f64::from(value) * 255.0).sqrt() + 0.5) as u8,
    ];
    let (from, width) = means(&reference);
    for change in changes {
        let other = picture(160, 120, |x, y| [change(shade(x, y)); 3]);
        assert_eq!(marked(&from, &means(&other).0, width), 0);
        let on = blend(&[&reference, &other], 512, true);
        let off = blend(&[&reference, &other], 512, false);
        assert!(bytes(&on) == bytes(&off));
    }
}

#[test]
fn a_saturated_colour_that_clips_in_one_channel_is_not_movement() {
    let patch = |x: usize, y: usize| {
        if (60..100).contains(&x) && (40..80).contains(&y) {
            [60, 80, 230]
        } else {
            [(60 + x * 120 / 159) as u8; 3]
        }
    };
    let reference = picture(160, 120, patch);
    let longer = picture(160, 120, |x, y| patch(x, y).map(|value| value.saturating_mul(2)));
    let (from, width) = means(&reference);
    assert_eq!(marked(&from, &means(&longer).0, width), 0);
    let on = blend(&[&reference, &longer], 512, true);
    assert!(bytes(&on) == bytes(&blend(&[&reference, &longer], 512, false)));
}

#[test]
fn a_large_moving_thing_leaves_the_still_rest_alone() {
    let across = |x: usize, _: usize| (60 + x * 120 / 159) as u8;
    let down = |_: usize, y: usize| (60 + y * 120 / 119) as u8;
    let shades: [fn(usize, usize) -> u8; 2] = [across, down];
    for (number, shade) in shades.into_iter().enumerate() {
        let still = picture(160, 120, |x, y| [shade(x, y); 3]);
        // A bright thing over the left quarter.
        let thing = picture(160, 120, |x, y| [if x < 40 { 230 } else { shade(x, y) }; 3]);
        // The thing is in the other frame, or in the first one only; the latter is checked across alone.
        let mut cases = vec![(&still, &thing)];
        if number == 0 {
            cases.push((&thing, &still));
        }
        for (reference, frame) in cases {
            let (from, width) = means(reference);
            let marks = moving(&from, &means(frame).0, width).unwrap();
            for (at, &mark) in marks.iter().enumerate() {
                // Ten blocks of the thing, and two more that the growth reaches.
                let column = at % width;
                if !(10..12).contains(&column) {
                    assert_eq!(mark, column < 10, "shade {number}, block {column} {}", at / width);
                }
            }
        }
        // Clipped in the first frame only, the thing itself cannot be judged and must not mark anything else.
        let clipped = picture(160, 120, |x, y| [if x < 40 { 255 } else { shade(x, y) }; 3]);
        let (from, width) = means(&clipped);
        assert_eq!(marked(&from, &means(&still).0, width), 0, "shade {number}");
    }
}

#[test]
fn edges_one_pixel_off_mark_less_than_one_percent() {
    let tiles = |x: usize, y: usize| [if (x / 26 + y / 22) % 2 == 0 { 20 } else { 230 }; 3];
    let (reference, width) = means(&picture(160, 120, tiles));
    for (dx, dy) in [(1, 0), (0, 1), (1, 1)] {
        for back in [false, true] {
            let other = picture(160, 120, |x, y| {
                if back {
                    tiles(x + dx, y + dy)
                } else {
                    tiles(x.saturating_sub(dx), y.saturating_sub(dy))
                }
            });
            let count = marked(&reference, &means(&other).0, width);
            assert!(count * 100 < reference.len(), "{dx} {dy} {back}: {count}");
        }
    }
}

#[test]
fn a_block_is_marked_past_the_threshold_and_grown_by_two() {
    let reference = [[100; 3]; 144];
    let with = |at: usize, colour: [u8; 3]| {
        let mut frame = reference;
        frame[at] = colour;
        moving(&reference, &frame, 12).unwrap()
    };
    let square: Vec<bool> = (0..144)
        .map(|at| (3..8).contains(&(at % 12)) && (3..8).contains(&(at / 12)))
        .collect();
    for value in [126, 74] {
        assert_eq!(with(5 * 12 + 5, [value; 3]), square);
        // One channel is enough.
        for channel in 0..3 {
            let mut colour = [100; 3];
            colour[channel] = value;
            assert_eq!(with(5 * 12 + 5, colour), square, "channel {channel}");
        }
    }
    for value in [125, 75] {
        assert!(!with(5 * 12 + 5, [value; 3]).contains(&true));
    }
    // The growth stops at the edges of the picture.
    assert_eq!(with(0, [200; 3]).iter().filter(|&&mark| mark).count(), 9);
}

#[test]
fn nothing_is_marked_where_the_first_frame_is_clipped() {
    for (level, expected) in [(5, 0), (6, 25), (249, 25), (250, 0)] {
        let reference = [[level; 3]; 144];
        let mut frame = reference;
        frame[5 * 12 + 5] = [if level < 128 { 200 } else { 20 }; 3];
        assert_eq!(marked(&reference, &frame, 12), expected, "reference {level}");
    }
}

#[test]
fn blocks_at_the_edges_average_the_pixels_they_have() {
    let (blocks, width) = means(&picture(6, 5, |x, y| [(x * 10 + y) as u8; 3]));
    assert_eq!(width, 2);
    assert_eq!(blocks, [17, 47, 19, 49].map(|value| [value; 3]));
}

#[test]
fn strips_do_not_move_the_marks() {
    let reference = picture(128, 430, scene);
    // The square lies across the end of the second strip of 64 rows.
    let square = with_square(128, 430, (48, 116));
    let whole = blend(&[&reference, &square], usize::MAX, true);
    assert!(largest_difference(&whole, &blend(&[&reference, &square], usize::MAX, false)) > 60);
    for strip_rows in [64, 200] {
        assert!(bytes(&blend(&[&reference, &square], strip_rows, true)) == bytes(&whole));
    }
}

#[test]
fn the_marks_are_one_more_pass_that_can_be_canceled() {
    let source = picture(96, 430, scene);
    let frames = [FuseFrame {
        pixels: &source,
        homography: Homography::IDENTITY,
    }; 2];
    let options = FuseOptions {
        strip_rows: 64,
        threads: 1,
        deghost: true,
    };
    // 430 rows are 7 strips, gone through three times; 22 is never reached.
    for stop_after in [3, 7, 8, 22] {
        let cancel = CancelToken::new();
        let mut steps = Vec::new();
        let result = fuse(&frames, &options, &cancel, &mut |done, total| {
            steps.push((done, total));
            if done == stop_after {
                cancel.cancel();
            }
        });
        let last = stop_after.min(21);
        assert_eq!(steps, (1..=last).map(|done| (done, 21)).collect::<Vec<_>>());
        assert_eq!(result.err(), (stop_after < 22).then_some(FuseError::Canceled));
    }
}
