//! Tests for the crop of `pr_imaging::develop` (Rust-only feature, `docs/LIGHTROOM-PLAN.md` E7): there is no C# test to port.

use pr_imaging::develop::render::{render_crop, render_edit, render_tone};
use pr_imaging::develop::{CropRecipe, CropRect, ToneRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelBufferError, PixelLayout, apply_orientation};

fn crop(ratio_width: i32, ratio_height: i32, size: i32, offset_x: i32, offset_y: i32) -> CropRecipe {
    CropRecipe {
        ratio_width,
        ratio_height,
        size,
        offset_x,
        offset_y,
    }
}

fn rect(x: i32, y: i32, width: i32, height: i32) -> CropRect {
    CropRect { x, y, width, height }
}

/// A buffer whose pixels walk through many values: `(x * 7 + y * 13 + channel * 31) mod 256`.
fn patterned(width: i32, height: i32, layout: PixelLayout) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, layout).expect("allocate");
    let stride = usize::try_from(buffer.stride()).expect("stride");
    let bytes = buffer.bytes_mut().expect("bytes");
    for (y, row) in bytes.chunks_exact_mut(stride).enumerate() {
        for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
            for (channel, byte) in pixel.iter_mut().enumerate() {
                *byte = u8::try_from((x * 7 + y * 13 + channel * 31) % 256).expect("byte");
            }
        }
    }
    buffer
}

/// The bytes of `area` cut out of `src`, row by row.
fn cut(src: &PixelBuffer, area: CropRect) -> Vec<u8> {
    let left = usize::try_from(area.x).expect("x") * 4;
    let length = usize::try_from(area.width).expect("width") * 4;
    (area.y..area.y + area.height)
        .flat_map(|y| src.get_row(y).expect("row")[left..left + length].to_vec())
        .collect()
}

fn warm() -> ToneRecipe {
    ToneRecipe {
        exposure: 60,
        temperature: 20,
        tint: -10,
        contrast: 15,
    }
}

#[test]
fn full_crop_returns_none() {
    let source = patterned(8, 6, PixelLayout::Bgr32);
    assert_eq!(CropRecipe::default(), crop(0, 0, 1000, 0, 0));
    for whole in [CropRecipe::default(), crop(4, 3, 1000, 1000, -1000)] {
        assert!(whole.rect(8, 6).is_full(8, 6), "{whole:?}");
        assert!(render_crop(&source, &whole).expect("render").is_none(), "{whole:?}");
    }
    assert!(
        render_edit(&source, &ToneRecipe::default(), None)
            .expect("render")
            .is_none()
    );
}

#[test]
fn ratio_takes_the_largest_centred_rectangle() {
    assert_eq!(crop(1, 1, 1000, 0, 0).rect(8, 6), rect(1, 0, 6, 6));
    assert_eq!(crop(16, 9, 1000, 0, 0).rect(100, 100), rect(0, 22, 100, 56));
    assert_eq!(crop(1, 1, 1000, 0, 0).rect(6, 8), rect(0, 1, 6, 6));
}

#[test]
fn offsets_reach_both_edges_on_each_axis() {
    for (offset, position) in [(-1000, 0), (0, 1), (1000, 2)] {
        assert_eq!(crop(1, 1, 1000, offset, 0).rect(8, 6), rect(position, 0, 6, 6));
        assert_eq!(crop(1, 1, 1000, 0, offset).rect(6, 8), rect(0, position, 6, 6));
    }
}

#[test]
fn size_scales_the_rectangle() {
    assert_eq!(crop(0, 0, 500, 0, 0).rect(8, 6), rect(2, 1, 4, 3));
    // One zero term means the image's own ratio.
    assert_eq!(crop(0, 5, 500, 0, 0).rect(8, 6), rect(2, 1, 4, 3));
    assert_eq!(crop(5, 0, 500, 0, 0).rect(8, 6), rect(2, 1, 4, 3));
}

#[test]
fn one_pixel_crop_copies_that_pixel() {
    let source = patterned(8, 6, PixelLayout::Bgr32);
    let tiny = crop(0, 0, 1, 0, 0);
    assert_eq!(tiny.rect(8, 6), rect(3, 2, 1, 1));
    let edited = render_crop(&source, &tiny).expect("render").expect("cropped");
    assert_eq!((edited.width(), edited.height()), (1, 1));
    assert_eq!(edited.bytes().expect("bytes"), &source.get_row(2).expect("row")[12..16]);
}

#[test]
fn extreme_ratios_stay_at_least_one_pixel() {
    assert_eq!(crop(10_000, 1, 1000, 0, 0).rect(100, 100), rect(0, 49, 100, 1));
    assert_eq!(crop(1, 10_000, 1000, 0, 0).rect(100, 100), rect(49, 0, 1, 100));
}

#[test]
fn out_of_range_values_are_clamped() {
    let wild = crop(i32::MIN, i32::MAX, i32::MIN, i32::MAX, i32::MIN);
    assert_eq!(wild.clamped(), crop(0, 10_000, 1, 1000, -1000));
    assert_eq!(wild.rect(8, 6), rect(7, 0, 1, 1));
    assert_eq!(crop(0, 0, i32::MAX, 0, 0).rect(8, 6), rect(0, 0, 8, 6));
}

#[test]
fn degenerate_and_huge_dimensions_do_not_overflow() {
    assert_eq!(CropRecipe::default().rect(0, -5), rect(0, 0, 1, 1));
    let area = crop(0, 0, 999, 1000, 1000).rect(i32::MAX, i32::MAX);
    assert_eq!((area.width, area.height), (2_145_336_163, 2_145_336_163));
    assert_eq!((area.x, area.y), (i32::MAX - 2_145_336_163, i32::MAX - 2_145_336_163));
}

#[test]
fn crop_copies_the_rows_of_the_rectangle() {
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let source = patterned(12, 10, layout);
        let before = source.bytes().expect("bytes").to_vec();
        let id = source.id();
        let part = crop(0, 0, 500, 500, 500);
        let area = part.rect(12, 10);
        assert_eq!(area, rect(4, 3, 6, 5));
        let edited = render_crop(&source, &part).expect("render").expect("cropped");
        assert_eq!((edited.width(), edited.height(), edited.layout()), (6, 5, layout));
        assert_eq!(edited.bytes().expect("bytes"), cut(&source, area).as_slice());
        assert_eq!(source.bytes().expect("bytes"), before.as_slice());
        assert_eq!(source.id(), id);
        assert_ne!(edited.id(), id);
    }
}

#[test]
fn crop_after_orientation_uses_the_upright_image() {
    let upright = apply_orientation(patterned(8, 4, PixelLayout::Bgr32), 6).expect("rotate");
    assert_eq!((upright.width(), upright.height()), (4, 8));
    let edited = render_crop(&upright, &crop(0, 0, 500, -1000, -1000))
        .expect("render")
        .expect("cropped");
    assert_eq!((edited.width(), edited.height()), (2, 4));
    assert_eq!(
        edited.bytes().expect("bytes"),
        cut(&upright, rect(0, 0, 2, 4)).as_slice()
    );
}

#[test]
fn render_edit_equals_crop_then_tone() {
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let source = patterned(13, 9, layout);
        let part = crop(1, 1, 700, 300, -300);
        let cropped = render_crop(&source, &part).expect("render").expect("cropped");
        let expected = render_tone(&cropped, &warm()).expect("render").expect("toned");
        let both = render_edit(&source, &warm(), Some(&part))
            .expect("render")
            .expect("edited");
        assert_eq!((both.width(), both.height()), (expected.width(), expected.height()));
        assert_eq!(
            both.bytes().expect("bytes"),
            expected.bytes().expect("bytes"),
            "{layout:?}"
        );

        let tone_only = render_edit(&source, &warm(), None).expect("render").expect("edited");
        let toned = render_tone(&source, &warm()).expect("render").expect("toned");
        assert_eq!(
            tone_only.bytes().expect("bytes"),
            toned.bytes().expect("bytes"),
            "{layout:?}"
        );
    }
}

#[test]
fn a_big_crop_is_the_same_on_several_threads() {
    // 1260 x 990 pixels is above the threshold that splits the work between threads.
    let source = patterned(1400, 1100, PixelLayout::Bgr32);
    let part = crop(0, 0, 900, 1000, 1000);
    let area = part.rect(1400, 1100);
    assert_eq!(area, rect(140, 110, 1260, 990));
    let cropped = render_crop(&source, &part).expect("render").expect("cropped");
    assert_eq!(cropped.bytes().expect("bytes"), cut(&source, area).as_slice());
    // The same rows toned one at a time (each far below the threshold).
    let toned = render_edit(&source, &warm(), Some(&part))
        .expect("render")
        .expect("edited");
    for y in 0..area.height {
        let mut row = PixelBuffer::allocate(area.width, 1, PixelLayout::Bgr32).expect("allocate");
        row.bytes_mut()
            .expect("bytes")
            .copy_from_slice(cropped.get_row(y).expect("row"));
        let expected = render_tone(&row, &warm()).expect("render").expect("toned");
        assert_eq!(
            toned.get_row(y).expect("row"),
            expected.bytes().expect("bytes"),
            "row {y}"
        );
    }
}

#[test]
fn a_disposed_source_is_an_error() {
    let mut source = patterned(8, 6, PixelLayout::Bgr32);
    source.dispose();
    assert_eq!(
        render_crop(&source, &crop(1, 1, 1000, 0, 0)).expect_err("disposed"),
        PixelBufferError::Disposed
    );
}
