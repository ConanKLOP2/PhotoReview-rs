//! Rust-only (Develop): the analysis planes and local contrast.

use pr_core::sync::CancelToken;
use pr_imaging::develop::analysis::{Analysis, AnalysisError};
use pr_imaging::develop::presence::{Clarity, apply_clarity};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

fn image(width: i32, height: i32, layout: PixelLayout, pixel: impl Fn(usize, usize) -> [u8; 4]) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, layout).expect("allocate");
    let across = usize::try_from(width).expect("width");
    for (index, to) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        to.copy_from_slice(&pixel(index % across, index / across));
    }
    buffer
}

fn grey(width: i32, height: i32, level: impl Fn(usize) -> u8) -> PixelBuffer {
    image(width, height, PixelLayout::Bgr32, |x, _| {
        let value = level(x);
        [value, value, value, 255]
    })
}

fn analyse(src: &PixelBuffer) -> Analysis {
    Analysis::of(src, &CancelToken::none()).expect("analysis")
}

fn clarity(src: &PixelBuffer, value: i32) -> PixelBuffer {
    apply_clarity(src, &analyse(src), value, &CancelToken::none())
        .expect("apply")
        .expect("a picture")
}

/// The blue channel of the middle row.
fn middle_row(buffer: &PixelBuffer) -> Vec<u8> {
    let stride = usize::try_from(buffer.stride()).expect("stride");
    let row = usize::try_from(buffer.height() / 2).expect("height");
    let bytes = buffer.bytes().expect("bytes");
    bytes[row * stride..(row + 1) * stride]
        .iter()
        .step_by(4)
        .copied()
        .collect()
}

#[test]
fn a_uniform_picture_is_unchanged() {
    // Larger than the planes, so the area average is used too.
    let src = image(1500, 1000, PixelLayout::Bgr32, |_, _| [30, 120, 200, 7]);
    assert_eq!(analyse(&src).plane_size(), (1024, 683));
    for value in [100, -100] {
        assert_eq!(
            clarity(&src, value).bytes().expect("bytes"),
            src.bytes().expect("bytes")
        );
    }
}

#[test]
fn a_fine_sine_is_strengthened_and_softened() {
    let src = grey(1024, 64, |x| {
        let angle = std::f64::consts::TAU * x as f64 / 8.0;
        (128.0 + 12.75 * angle.sin() + 0.5).floor() as u8
    });
    // Half of peak to peak, away from the ends.
    let amplitude = |value: i32| {
        let row = middle_row(&clarity(&src, value));
        let inner = &row[200..824];
        let low = inner.iter().copied().min().expect("samples");
        let high = inner.iter().copied().max().expect("samples");
        f64::from(high - low) / 2.0
    };

    let stronger = amplitude(100);
    let softer = amplitude(-100);

    assert!((24.9..=27.9).contains(&stronger), "{stronger}");
    assert!((2.7..=4.7).contains(&softer), "{softer}");
}

#[test]
fn a_hard_step_gets_a_halo_of_about_ten_levels() {
    let src = grey(1024, 64, |x| if x < 512 { 51 } else { 204 });

    let row = middle_row(&clarity(&src, 100));

    let low = row.iter().copied().min().expect("samples");
    let high = row.iter().copied().max().expect("samples");
    assert!((40..=42).contains(&low), "{low}");
    assert!((213..=215).contains(&high), "{high}");
}

#[test]
fn single_pixels_lines_and_black_pictures_are_analysed() {
    for (width, height, plane) in [
        (1, 1, (1, 1)),
        (1, 3000, (1, 1024)),
        (3000, 1, (1024, 1)),
        (1, 5, (1, 5)),
    ] {
        let src = image(width, height, PixelLayout::Bgr32, |_, _| [90, 90, 90, 255]);
        let analysis = analyse(&src);
        assert_eq!(analysis.plane_size(), plane);
        assert_eq!(analysis.source_size(), (width, height));
        assert_eq!(analysis.byte_size(), plane.0 * plane.1 * 4);
        assert_eq!(clarity(&src, 100).bytes().expect("bytes"), src.bytes().expect("bytes"));
    }
    let black = image(40, 30, PixelLayout::Bgr32, |_, _| [0, 0, 0, 255]);
    for value in [100, -100] {
        assert_eq!(
            clarity(&black, value).bytes().expect("bytes"),
            black.bytes().expect("bytes")
        );
    }
}

#[test]
fn the_correction_is_given_unrounded_and_positions_outside_are_moved_to_the_edge() {
    let src = grey(64, 16, |x| if x < 32 { 51 } else { 204 });
    let analysis = analyse(&src);
    let more = Clarity::new(&analysis, 100).expect("clarity");
    let less = Clarity::new(&analysis, -100).expect("clarity");

    let up = more.correction(32.0, 8.0, 204);
    assert!(up > 0.0, "{up}");
    assert!((less.correction(32.0, 8.0, 204) + up * (0.8 / 1.2)).abs() < 1e-3);
    assert_eq!(more.correction(-10.0, -10.0, 51), more.correction(0.0, 0.0, 51));
    assert_eq!(more.correction(500.0, 500.0, 51), more.correction(63.0, 15.0, 51));
    // Black and white are left alone.
    assert_eq!(more.correction(31.0, 8.0, 0), 0.0);
    assert_eq!(more.correction(31.0, 8.0, 255), 0.0);
}

#[test]
fn zero_changes_nothing_and_the_value_is_clamped() {
    let src = grey(64, 16, |x| if x < 32 { 51 } else { 204 });
    let analysis = analyse(&src);
    assert!(Clarity::new(&analysis, 0).is_none());
    assert!(
        apply_clarity(&src, &analysis, 0, &CancelToken::none())
            .expect("apply")
            .is_none()
    );
    for (value, limit) in [(1000, 100), (i32::MIN, -100)] {
        assert_eq!(
            clarity(&src, value).bytes().expect("bytes"),
            clarity(&src, limit).bytes().expect("bytes")
        );
    }
}

#[test]
fn transparent_pixels_count_as_black_and_alpha_is_kept() {
    let clear = image(8, 8, PixelLayout::Pbgra32, |_, _| [200, 200, 200, 0]);
    let black = image(8, 8, PixelLayout::Bgr32, |_, _| [0, 0, 0, 255]);
    let (of_clear, of_black) = (analyse(&clear), analyse(&black));
    let at = |analysis: &Analysis| Clarity::new(analysis, 100).expect("clarity").correction(3.0, 3.0, 100);
    assert_eq!(at(&of_clear), at(&of_black));
    assert_eq!(
        clarity(&clear, 100).bytes().expect("bytes"),
        clear.bytes().expect("bytes")
    );

    let half = image(64, 16, PixelLayout::Pbgra32, |x, _| {
        let value = if x < 32 { 25 } else { 102 };
        [value, value, value, 128]
    });
    let out = clarity(&half, 100);
    let bytes = out.bytes().expect("bytes");
    assert_ne!(bytes, half.bytes().expect("bytes"));
    assert!(
        bytes
            .chunks_exact(4)
            .all(|p| p[3] == 128 && p[..3].iter().all(|&c| c <= 128))
    );
}

#[test]
fn a_canceled_or_disposed_picture_gives_an_error() {
    let mut src = grey(64, 16, |x| x as u8);
    let analysis = analyse(&src);
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(Analysis::of(&src, &cancel).err(), Some(AnalysisError::Canceled));
    assert_eq!(
        apply_clarity(&src, &analysis, 50, &cancel).err(),
        Some(AnalysisError::Canceled)
    );

    src.dispose();
    assert_eq!(
        Analysis::of(&src, &CancelToken::none()).err(),
        Some(AnalysisError::Disposed)
    );
    assert_eq!(
        apply_clarity(&src, &analysis, 50, &CancelToken::none()).err(),
        Some(AnalysisError::Disposed)
    );
}
