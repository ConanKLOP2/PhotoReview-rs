//! Rust-only (Develop): the analysis planes and local contrast.

use pr_core::sync::CancelToken;
use pr_imaging::develop::analysis::{Analysis, AnalysisError, luma};
use pr_imaging::develop::presence::{Clarity, apply_clarity};
use pr_imaging::develop::render::premultiply;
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

/// The blue channel of the middle column.
fn middle_column(buffer: &PixelBuffer) -> Vec<u8> {
    let stride = usize::try_from(buffer.stride()).expect("stride");
    let column = usize::try_from(buffer.width() / 2).expect("width");
    let bytes = buffer.bytes().expect("bytes");
    bytes.chunks_exact(stride).map(|row| row[column * 4]).collect()
}

/// Level 51 before `edge` and 204 from it on, counted down the rows when `down`, else across.
fn step(width: i32, height: i32, edge: usize, down: bool) -> PixelBuffer {
    image(width, height, PixelLayout::Bgr32, |x, y| {
        let at = if down { y } else { x };
        let value = if at < edge { 51 } else { 204 };
        [value, value, value, 255]
    })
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
fn the_base_is_read_at_the_same_place_in_a_picture_larger_than_its_plane() {
    let row = middle_row(&clarity(&step(1024, 64, 512, false), 100));
    let column = middle_column(&clarity(&step(64, 1024, 512, true), 100));
    assert_eq!(column, row);

    // Three times as large: the planes are the same, and pixel 3k + 1 lies exactly on sample k.
    let wide = middle_row(&clarity(&step(3072, 192, 1536, false), 100));
    let tall = middle_column(&clarity(&step(192, 3072, 1536, true), 100));
    for line in [wide, tall] {
        let on_samples: Vec<u8> = line.iter().skip(1).step_by(3).copied().collect();
        assert_eq!(on_samples, row);
    }

    // Between samples: pixels 1534 and 1537 lie on samples 511 and 512 of the edge, 1535 a third of the way between. At a
    // fixed luma the correction is linear in the base, so it is a third of the way too.
    for down in [false, true] {
        let (width, height) = if down { (192, 3072) } else { (3072, 192) };
        let analysis = analyse(&step(width, height, 1536, down));
        let clarity = Clarity::new(&analysis, 100).expect("clarity");
        let at = |along: f32| {
            let (x, y) = if down { (97.0, along) } else { (along, 97.0) };
            clarity.correction(x, y, 51)
        };
        let (first, between, second) = (at(1534.0), at(1535.0), at(1537.0));
        assert!((first - second).abs() > 1.0, "{first} {second}");
        assert!(
            (between - (first * 2.0 / 3.0 + second / 3.0)).abs() < 1e-3,
            "{first} {between} {second}"
        );
    }
}

#[test]
fn a_picture_shared_between_threads_gets_each_pixel_its_own_correction() {
    let level = |x: usize, y: usize| ((x / 5 * 37 + y / 3 * 11) % 251) as u8;
    let src = image(1500, 1000, PixelLayout::Bgr32, |x, y| {
        let value = level(x, y);
        [value, value, value, 255]
    });
    let analysis = analyse(&src);
    let one = Clarity::new(&analysis, 100).expect("clarity");
    let expected = image(1500, 1000, PixelLayout::Bgr32, |x, y| {
        let old = level(x, y);
        let delta = one.correction(x as f32, y as f32, luma(old, old, old));
        let value = (f32::from(old) + delta).round().clamp(0.0, 255.0) as u8;
        [value, value, value, 255]
    });

    let out = clarity(&src, 100);

    assert!(out.bytes().expect("bytes") == expected.bytes().expect("bytes"));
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

    // Levels 25 and 102 under alpha 128 are the straight levels 50 and 203.
    let split = |layout, low: u8, high: u8| {
        image(64, 16, layout, move |x, _| {
            let value = if x < 32 { low } else { high };
            [value, value, value, 128]
        })
    };
    let out = clarity(&split(PixelLayout::Pbgra32, 25, 102), 100);
    let straight = clarity(&split(PixelLayout::Bgr32, 50, 203), 100);
    let expected: Vec<u8> = straight
        .bytes()
        .expect("bytes")
        .chunks_exact(4)
        .flat_map(|p| {
            [
                premultiply(p[0], 128),
                premultiply(p[1], 128),
                premultiply(p[2], 128),
                p[3],
            ]
        })
        .collect();
    assert_eq!(out.bytes().expect("bytes"), expected.as_slice());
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
