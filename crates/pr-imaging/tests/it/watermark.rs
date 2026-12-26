//! Rust-only (Lightroom E5): placement and compositing of the watermark overlay. No WIC, no DirectWrite.

use pr_core::edit::export_settings::{Watermark, WatermarkAnchor, WatermarkSource};
use pr_imaging::develop::raw_base::RgbU16;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::watermark::{composite, margin_pixels, origin, picture_size, stamp, stamp16, text_em};

fn filled(width: i32, height: i32, pixel: [u8; 4]) -> PixelBuffer {
    let mut pixels = PixelBuffer::allocate(width, height, PixelLayout::Pbgra32).expect("allocate");
    for target in pixels.bytes_mut().expect("bytes").chunks_exact_mut(4) {
        target.copy_from_slice(&pixel);
    }
    pixels
}

fn pixel(pixels: &PixelBuffer, x: usize, y: i32) -> [u8; 4] {
    let row = pixels.get_row(y).expect("row");
    row[x * 4..x * 4 + 4].try_into().expect("four bytes")
}

#[test]
fn the_nine_anchors_on_a_landscape_and_a_portrait_picture() {
    // 3 percent of the shorter side, 300, for both.
    for (picture, expected) in [
        (
            (400, 300),
            [
                (9, 9),
                (180, 9),
                (351, 9),
                (9, 140),
                (180, 140),
                (351, 140),
                (9, 271),
                (180, 271),
                (351, 271),
            ],
        ),
        (
            (300, 400),
            [
                (9, 9),
                (130, 9),
                (251, 9),
                (9, 190),
                (130, 190),
                (251, 190),
                (9, 371),
                (130, 371),
                (251, 371),
            ],
        ),
    ] {
        let margin = margin_pixels(picture.0, picture.1, 3);
        assert_eq!(margin, 9);
        let found = WatermarkAnchor::ALL.map(|anchor| origin(anchor, picture, (40, 20), margin));
        assert_eq!(found, expected, "{picture:?}");
    }
}

#[test]
fn a_tiny_picture_has_no_margin_without_room_and_the_overlay_hangs_over() {
    assert_eq!(margin_pixels(3, 3, 20), 1);
    assert_eq!(margin_pixels(1, 1, 20), 0);
    assert_eq!(margin_pixels(2, 900, 20), 0);
    // Half on each side leaves nothing between them.
    assert_eq!(margin_pixels(4, 4, 50), 0);
    assert_eq!(origin(WatermarkAnchor::BottomRight, (4, 3), (10, 8), 0), (-6, -5));
    assert_eq!(origin(WatermarkAnchor::Center, (4, 3), (10, 8), 0), (-3, -2));
}

#[test]
fn a_text_is_a_share_of_the_shorter_side_and_never_unreadably_small() {
    assert_eq!(text_em(400, 300, 4), 12.0);
    assert_eq!(text_em(300, 400, 4), 12.0);
    assert_eq!(text_em(40, 30, 4), 6.0);
}

#[test]
fn a_picture_keeps_its_shape_and_fits_between_the_margins() {
    assert_eq!(picture_size(400, 300, 20, 3, (200, 100)), (60, 30));
    assert_eq!(picture_size(400, 300, 100, 3, (100, 400)), (71, 282));
    assert_eq!(picture_size(300, 400, 100, 10, (400, 100)), (240, 60));
    assert_eq!(picture_size(4, 3, 20, 3, (1, 1000)), (1, 3));
    assert_eq!(picture_size(1, 1, 1, 0, (5000, 1)), (1, 1));
}

#[test]
fn the_overlay_is_drawn_over_the_picture_at_its_opacity() {
    for (opacity, solid, half) in [
        (1, [99, 100, 102, 7], [101, 199, 249, 7]),
        (60, [40, 117, 193, 7], [108, 140, 194, 7]),
        (100, [0, 128, 255, 7], [114, 100, 157, 7]),
    ] {
        let mut picture = filled(1, 1, [100, 100, 100, 7]);
        composite(&mut picture, &filled(1, 1, [0, 128, 255, 255]), 0, 0, opacity).expect("composite");
        assert_eq!(pixel(&picture, 0, 0), solid, "{opacity}");

        let mut picture = filled(1, 1, [100, 200, 250, 7]);
        composite(&mut picture, &filled(1, 1, [64, 0, 32, 128]), 0, 0, opacity).expect("composite");
        assert_eq!(pixel(&picture, 0, 0), half, "{opacity}");
    }
}

#[test]
fn a_colour_never_passes_255() {
    let mut picture = filled(1, 1, [255, 255, 255, 0]);

    composite(&mut picture, &filled(1, 1, [255, 255, 255, 100]), 0, 0, 100).expect("composite");

    assert_eq!(pixel(&picture, 0, 0), [255, 255, 255, 0]);
}

#[test]
fn only_the_part_of_the_overlay_on_the_picture_is_drawn() {
    let overlay = filled(3, 3, [200, 200, 200, 255]);
    for (x, y, drawn) in [
        (-2, -1, vec![(0, 0), (0, 1)]),
        (3, 2, vec![(3, 2)]),
        (
            1,
            0,
            vec![(1, 0), (2, 0), (3, 0), (1, 1), (2, 1), (3, 1), (1, 2), (2, 2), (3, 2)],
        ),
        (4, 0, vec![]),
        (0, -3, vec![]),
        (i32::MIN, i32::MAX, vec![]),
    ] {
        let mut picture = filled(4, 3, [10, 10, 10, 255]);
        composite(&mut picture, &overlay, x, y, 100).expect("composite");
        for row in 0..3 {
            for column in 0..4 {
                let expected = if drawn.contains(&(column, row)) { 200 } else { 10 };
                assert_eq!(
                    pixel(&picture, column, row),
                    [expected, expected, expected, 255],
                    "{x},{y}: {column},{row}"
                );
            }
        }
    }
}

#[test]
fn a_stamp_goes_to_the_anchor_of_the_watermark_and_gives_a_new_id() {
    let mut picture = filled(100, 50, [0, 0, 0, 255]);
    let before = picture.id();
    let mark = Watermark {
        source: WatermarkSource::Image {
            path: "a.png".to_owned(),
        },
        anchor: WatermarkAnchor::BottomRight,
        size: 20,
        opacity: 100,
        margin: 4,
    };

    stamp(&mut picture, &filled(1, 1, [255, 255, 255, 255]), &mark).expect("stamp");

    assert_ne!(picture.id(), before);
    // 4 percent of 50 is 2.
    assert_eq!(pixel(&picture, 97, 47), [255, 255, 255, 255]);
    let marked = picture
        .bytes()
        .expect("bytes")
        .chunks_exact(4)
        .filter(|pixel| pixel[0] != 0);
    assert_eq!(marked.count(), 1);
}

#[test]
fn on_16_bits_the_overlay_counts_times_257() {
    let mut picture = RgbU16::new(2, 1, [1_000, 2_000, 3_000].repeat(2)).expect("picture");
    // Blue 10, green 20, red 30, alpha 128, at half opacity.
    let overlay = filled(1, 1, [10, 20, 30, 128]);
    let mark = Watermark {
        source: WatermarkSource::Image {
            path: "a.png".to_owned(),
        },
        anchor: WatermarkAnchor::TopLeft,
        size: 20,
        opacity: 50,
        margin: 0,
    };

    stamp16(&mut picture, &overlay, &mark).expect("stamp");

    assert_eq!(picture.data(), [4_604, 4_068, 3_532, 1_000, 2_000, 3_000]);
}
