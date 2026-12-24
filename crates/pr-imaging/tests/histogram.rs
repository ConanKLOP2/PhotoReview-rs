//! Rust-only (workspace plan W13): the histogram over hand-made buffers. Every byte of a buffer is written, because
//! allocation leaves it uninitialised.

use pr_core::sync::CancelToken;
use pr_imaging::histogram::{BINS, Histogram, HistogramError, MAX_SAMPLES, compute_histogram, sample_step};
use pr_imaging::pixels::{PixelBuffer, PixelBufferError, PixelLayout};

/// A buffer filled with one pixel, given as B, G, R, X/A.
fn solid(width: i32, height: i32, layout: PixelLayout, pixel: [u8; 4]) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, layout).unwrap();
    for target in buffer.bytes_mut().unwrap().chunks_exact_mut(4) {
        target.copy_from_slice(&pixel);
    }
    buffer
}

fn histogram(buffer: &PixelBuffer) -> Histogram {
    compute_histogram(buffer, &CancelToken::new()).unwrap()
}

/// The non-empty bins as `(value, count)`.
fn filled(bins: &[u32; BINS]) -> Vec<(usize, u32)> {
    bins.iter()
        .enumerate()
        .filter(|(_, count)| **count != 0)
        .map(|(value, count)| (value, *count))
        .collect()
}

#[test]
fn solid_colour_fills_one_bin_per_channel() {
    // (B, G, R), luma
    let cases: [([u8; 3], usize); 5] = [
        ([0, 0, 255], 54),
        ([0, 255, 0], 182),
        ([255, 0, 0], 19),
        ([255, 255, 255], 255),
        ([0, 0, 0], 0),
    ];
    for ([b, g, r], luma) in cases {
        let result = histogram(&solid(4, 3, PixelLayout::Bgr32, [b, g, r, 255]));
        assert_eq!(result.samples, 12);
        assert_eq!(filled(&result.red), [(usize::from(r), 12)]);
        assert_eq!(filled(&result.green), [(usize::from(g), 12)]);
        assert_eq!(filled(&result.blue), [(usize::from(b), 12)]);
        assert_eq!(filled(&result.luma), [(luma, 12)]);
    }
}

#[test]
fn bgr32_ignores_the_fourth_byte() {
    let result = histogram(&solid(2, 2, PixelLayout::Bgr32, [10, 20, 30, 0]));
    assert_eq!(result.samples, 4);
    assert_eq!(filled(&result.red), [(30, 4)]);
}

#[test]
fn pbgra32_skips_transparent_and_unpremultiplies() {
    let mut buffer = PixelBuffer::allocate(3, 1, PixelLayout::Pbgra32).unwrap();
    buffer
        .get_row_mut(0)
        .unwrap()
        .copy_from_slice(&[9, 9, 9, 0, 0, 64, 128, 128, 1, 2, 3, 255]);
    let result = histogram(&buffer);
    assert_eq!(result.samples, 2);
    assert_eq!(filled(&result.red), [(3, 1), (255, 1)]);
    assert_eq!(filled(&result.green), [(2, 1), (127, 1)]);
    assert_eq!(filled(&result.blue), [(0, 1), (1, 1)]);
}

#[test]
fn each_row_is_read_by_its_stride() {
    let mut buffer = PixelBuffer::allocate(5, 3, PixelLayout::Bgr32).unwrap();
    for (y, red) in [(0, 10_u8), (1, 20), (2, 30)] {
        for pixel in buffer.get_row_mut(y).unwrap().chunks_exact_mut(4) {
            pixel.copy_from_slice(&[0, 0, red, 255]);
        }
    }
    assert_eq!(filled(&histogram(&buffer).red), [(10, 5), (20, 5), (30, 5)]);
}

#[test]
fn one_pixel_wide_and_one_pixel_high() {
    for (width, height) in [(1, 7), (7, 1)] {
        let result = histogram(&solid(width, height, PixelLayout::Bgr32, [1, 2, 3, 255]));
        assert_eq!(result.samples, 7);
        assert_eq!(filled(&result.blue), [(1, 7)]);
    }
}

#[test]
fn sample_step_stays_under_the_limit() {
    assert_eq!(sample_step(1, 1), 1);
    assert_eq!(sample_step(1000, 1000), 1);
    assert_eq!(sample_step(1001, 1000), 2);
    assert_eq!(sample_step(8192, 5464), 7);
    assert_eq!(sample_step(1, 2_000_000), 2);
    assert_eq!(sample_step(500_000_000, 1), 500);
    let sizes = [
        (1001, 1000),
        (8192, 5464),
        (1, 2_000_000),
        (500_000_000, 1),
        (i32::MAX, i32::MAX),
    ];
    for (width, height) in sizes {
        let step = sample_step(width, height) as u64;
        let count = |s: u64| (width as u64).div_ceil(s) * (height as u64).div_ceil(s);
        assert!(count(step) <= MAX_SAMPLES, "{width}x{height}");
        assert!(count(step - 1) > MAX_SAMPLES, "{width}x{height}");
    }
}

#[test]
fn large_image_is_sampled() {
    let result = histogram(&solid(1200, 1000, PixelLayout::Bgr32, [5, 5, 5, 255]));
    assert_eq!(result.samples, 600 * 500);
    assert!(u64::from(result.samples) <= MAX_SAMPLES);
    assert_eq!(filled(&result.luma), [(5, 600 * 500)]);
}

#[test]
fn canceled_token_stops() {
    let buffer = solid(2, 2, PixelLayout::Bgr32, [0, 0, 0, 255]);
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(compute_histogram(&buffer, &cancel), Err(HistogramError::Canceled));
}

#[test]
fn disposed_buffer_is_an_error() {
    let mut buffer = solid(2, 2, PixelLayout::Bgr32, [0, 0, 0, 255]);
    buffer.dispose();
    assert_eq!(
        compute_histogram(&buffer, &CancelToken::new()),
        Err(HistogramError::Pixels(PixelBufferError::Disposed))
    );
}
