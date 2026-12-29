//! Rust-only: output sharpening of exports. No WIC.

use pr_core::edit::export_settings::Sharpening;
use pr_imaging::develop::raw_base::RgbU16;
use pr_imaging::output_sharpen::{sharpen, sharpen16};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

const CHOICES: [Sharpening; 3] = [Sharpening::Screen, Sharpening::MattePaper, Sharpening::GlossyPaper];

/// Left half dark, right half bright, one tint.
fn edge(width: i32, height: i32, layout: PixelLayout) -> PixelBuffer {
    let mut pixels = PixelBuffer::allocate(width, height, layout).expect("allocate");
    let row = usize::try_from(width).expect("width") * 4;
    for (at, pixel) in pixels.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let level = if at % (row / 4) < row / 8 { 60 } else { 180 };
        pixel.copy_from_slice(&[level, level + 10, level + 20, 255]);
    }
    pixels
}

fn row(pixels: &PixelBuffer, y: i32) -> Vec<u8> {
    pixels.get_row(y).expect("row").to_vec()
}

#[test]
fn none_leaves_every_byte() {
    let mut pixels = edge(8, 4, PixelLayout::Bgr32);
    let before = pixels.bytes().expect("bytes").to_vec();

    sharpen(&mut pixels, Sharpening::None).expect("nothing");

    assert_eq!(pixels.bytes().expect("bytes"), before);
}

#[test]
fn an_edge_gets_darker_and_brighter_and_flat_areas_stay() {
    for choice in CHOICES {
        let mut pixels = edge(16, 6, PixelLayout::Bgr32);
        let before = row(&pixels, 0);

        sharpen(&mut pixels, choice).expect("sharpen");

        let after = row(&pixels, 0);
        let green = |bytes: &[u8], x: usize| bytes[x * 4 + 1];
        assert!(green(&after, 7) < green(&before, 7), "{choice:?}");
        assert!(green(&after, 8) > green(&before, 8), "{choice:?}");
        for x in [0, 1, 14, 15] {
            assert_eq!(green(&after, x), green(&before, x), "{choice:?} {x}");
        }
        // The same amount for every channel, the fourth byte untouched, and every row alike.
        for x in [7, 8] {
            let change = |channel: usize| i32::from(after[x * 4 + channel]) - i32::from(before[x * 4 + channel]);
            assert_eq!(
                (change(0), change(1), change(3)),
                (change(2), change(2), 0),
                "{choice:?}"
            );
        }
        for y in 1..6 {
            assert_eq!(row(&pixels, y), after, "{choice:?} row {y}");
        }
    }
}

#[test]
fn paper_is_sharpened_more_than_the_screen_and_matte_more_than_glossy() {
    let overshoot = |choice| {
        let mut pixels = edge(16, 2, PixelLayout::Bgr32);
        sharpen(&mut pixels, choice).expect("sharpen");
        row(&pixels, 0)[8 * 4 + 1]
    };
    let [screen, matte, glossy] = CHOICES.map(overshoot);
    assert!(matte > glossy && glossy > screen, "{screen} {matte} {glossy}");
}

#[test]
fn rows_are_filtered_from_the_values_they_had_before() {
    // Horizontal edge: a filter that read rows it had already changed would not be symmetric about it.
    let mut pixels = PixelBuffer::allocate(3, 12, PixelLayout::Bgr32).expect("allocate");
    for (at, pixel) in pixels.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let level = if at / 3 < 6 { 80 } else { 160 };
        pixel.copy_from_slice(&[level, level, level, 0]);
    }

    sharpen(&mut pixels, Sharpening::MattePaper).expect("sharpen");

    for offset in 0..6 {
        let (dark, bright) = (row(&pixels, 5 - offset)[0], row(&pixels, 6 + offset)[0]);
        assert_eq!(80 - i32::from(dark), i32::from(bright) - 160, "{offset}");
    }
}

#[test]
fn a_premultiplied_channel_never_exceeds_its_alpha_and_tiny_pictures_are_safe() {
    let mut pixels = edge(16, 3, PixelLayout::Pbgra32);
    for pixel in pixels.bytes_mut().expect("bytes").chunks_exact_mut(4) {
        pixel[3] = 200;
    }
    sharpen(&mut pixels, Sharpening::MattePaper).expect("sharpen");
    assert!(
        pixels
            .bytes()
            .expect("bytes")
            .chunks_exact(4)
            .all(|p| p[..3].iter().all(|&c| c <= p[3]))
    );

    for (width, height) in [(1, 1), (2, 1), (1, 7)] {
        let mut tiny = edge(width, height, PixelLayout::Bgr32);
        sharpen(&mut tiny, Sharpening::GlossyPaper).expect("sharpen");
    }
}

#[test]
fn sixteen_bits_are_sharpened_as_eight_bits_are() {
    let mut pixels = edge(16, 4, PixelLayout::Bgr32);
    let samples: Vec<u16> = pixels
        .bytes()
        .expect("bytes")
        .chunks_exact(4)
        .flat_map(|p| [p[2], p[1], p[0]].map(|value| u16::from(value) * 257))
        .collect();
    let mut deep = RgbU16::new(16, 4, samples).expect("picture");

    sharpen(&mut pixels, Sharpening::Screen).expect("sharpen");
    sharpen16(&mut deep, Sharpening::Screen).expect("sharpen");

    for (eight, sixteen) in pixels
        .bytes()
        .expect("bytes")
        .chunks_exact(4)
        .zip(deep.data().chunks_exact(3))
    {
        for (channel, value) in [eight[2], eight[1], eight[0]].into_iter().zip(sixteen) {
            assert!(
                u16::from(channel).abs_diff((value + 128) / 257) <= 1,
                "{channel} {value}"
            );
        }
    }
}
