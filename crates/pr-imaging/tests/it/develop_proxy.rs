//! Rust-only (Develop D11): the reduced copy rendered while a slider is dragged.

use pr_imaging::develop::proxy::{LIVE_PIXELS, shrink};
use pr_imaging::pixels::{PixelBuffer, PixelBufferError, PixelLayout};

fn image(width: i32, height: i32, layout: PixelLayout, pixel: impl Fn(usize, usize) -> [u8; 4]) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, layout).expect("allocate");
    let across = usize::try_from(width).expect("width");
    for (index, to) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        to.copy_from_slice(&pixel(index % across, index / across));
    }
    buffer
}

/// A different value at every position of a small image.
fn ramp(x: usize, y: usize) -> [u8; 4] {
    let byte = |value: usize| u8::try_from(value).expect("a small image");
    [byte(10 * x + y), byte(100 + x + 10 * y), byte(7 * x * y), 255]
}

fn pixels(buffer: &PixelBuffer) -> Vec<[u8; 4]> {
    let bytes = buffer.bytes().expect("bytes");
    bytes.chunks_exact(4).map(|p| [p[0], p[1], p[2], p[3]]).collect()
}

fn shrunk(src: &PixelBuffer, max_pixels: i64) -> PixelBuffer {
    shrink(src, max_pixels).expect("shrink").expect("a copy")
}

#[test]
fn every_block_becomes_its_average() {
    let small = shrunk(&image(4, 4, PixelLayout::Bgr32, ramp), 4);

    assert_eq!((small.width(), small.height()), (2, 2));
    assert_eq!(small.layout(), PixelLayout::Bgr32);
    assert_eq!(
        pixels(&small),
        [
            [6, 106, 2, 255],
            [26, 108, 9, 255],
            [8, 126, 9, 255],
            [28, 128, 44, 255]
        ]
    );
}

#[test]
fn the_blocks_at_the_edges_average_only_what_is_there() {
    // 15 pixels into at most 4: factor 2 would still give 6, factor 3 gives 2x1.
    let small = shrunk(&image(5, 3, PixelLayout::Bgr32, ramp), 4);

    assert_eq!((small.width(), small.height()), (2, 1));
    assert_eq!(pixels(&small), [[11, 111, 7, 255], [36, 114, 25, 255]]);
}

#[test]
fn an_image_within_the_limit_is_not_copied() {
    let src = image(4, 4, PixelLayout::Bgr32, ramp);

    assert!(shrink(&src, 16).expect("shrink").is_none());
    assert!(shrink(&src, LIVE_PIXELS).expect("shrink").is_none());
}

#[test]
fn a_limit_of_nothing_still_gives_one_pixel_and_a_thin_image_stays_whole() {
    let one = shrunk(&image(4, 4, PixelLayout::Bgr32, ramp), 0);
    assert_eq!((one.width(), one.height()), (1, 1));

    let thin = shrunk(&image(1, 9, PixelLayout::Bgr32, |_, _| [7, 8, 9, 255]), 3);
    assert_eq!((thin.width(), thin.height()), (1, 3));
    assert_eq!(pixels(&thin), [[7, 8, 9, 255]; 3]);
}

#[test]
fn a_premultiplied_colour_stays_within_its_alpha() {
    let src = image(2, 2, PixelLayout::Pbgra32, |x, y| {
        let alpha = [[0u8, 1], [128, 255]][y][x];
        [alpha, alpha / 2, alpha, alpha]
    });

    let small = shrunk(&src, 1);

    // (0 + 1 + 128 + 255 + 2) / 4 and (0 + 0 + 64 + 127 + 2) / 4.
    assert_eq!(pixels(&small), [[96, 48, 96, 96]]);
}

#[test]
fn a_large_image_reduced_by_several_threads_matches_the_plain_average() {
    // Above the size that is split between threads, with sides the factor does not divide.
    let (width, height) = (1501, 1003);
    let value = |x: usize, y: usize| u8::try_from((x * 31 + y * 17) % 251).expect("below 251");
    let src = image(width, height, PixelLayout::Bgr32, |x, y| [value(x, y), 1, 2, 255]);

    let small = shrunk(&src, 200_000);

    // 1501 x 1003 / 200000 = 7.5: factor 3, since 2 leaves 751 x 502.
    assert_eq!((small.width(), small.height()), (501, 335));
    for (index, pixel) in pixels(&small).into_iter().enumerate() {
        let (column, row) = (index % 501, index / 501);
        let (mut total, mut count) = (0u32, 0u32);
        for y in row * 3..(row * 3 + 3).min(1003) {
            for x in column * 3..(column * 3 + 3).min(1501) {
                total += u32::from(value(x, y));
                count += 1;
            }
        }
        let expected = u8::try_from((total + count / 2) / count).expect("an average of bytes");
        assert_eq!(pixel, [expected, 1, 2, 255], "at {column},{row}");
    }
}

#[test]
fn a_disposed_image_is_an_error() {
    let mut src = image(4, 4, PixelLayout::Bgr32, ramp);
    src.dispose();

    assert_eq!(
        shrink(&src, 4).map(|copy| copy.is_some()),
        Err(PixelBufferError::Disposed)
    );
}
