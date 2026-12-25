//! Rust-only (Develop): surface detail as part of a `Look`.

use pr_imaging::develop::render::render_look;
use pr_imaging::develop::{DevelopTone, Look, Presence};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

fn image(width: i32, height: i32, level: impl Fn(usize) -> u8) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    let across = usize::try_from(width).expect("width");
    for (index, to) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let value = level(index % across);
        to.copy_from_slice(&[value, value, value, 255]);
    }
    buffer
}

fn texture(value: i32) -> Look {
    Look {
        develop: DevelopTone {
            presence: Presence {
                texture: value,
                ..Presence::default()
            },
            ..DevelopTone::default()
        },
        ..Look::default()
    }
}

/// Fine stripes, two pixels of each level.
fn stripes(x: usize) -> u8 {
    if x % 4 < 2 { 108 } else { 148 }
}

/// The sum of the distances of the blue values from the middle of the stripes.
fn contrast(buffer: &PixelBuffer) -> u64 {
    buffer
        .bytes()
        .expect("bytes")
        .iter()
        .step_by(4)
        .map(|&value| u64::from(value.abs_diff(128)))
        .sum()
}

#[test]
fn fine_detail_is_strengthened_and_softened() {
    let src = image(1024, 16, stripes);
    let drawn = |value| render_look(&src, &texture(value)).expect("render").expect("a picture");

    assert!(contrast(&drawn(100)) > contrast(&src) * 11 / 10);
    assert!(contrast(&drawn(-100)) < contrast(&src) * 9 / 10);
}

/// The expected levels follow from the two blurs of a picture 1024 long (sigma 0.256 and 1.638) and
/// `k * 4 u (1 - u) * d / (1 + |d| / 0.08)`, `k` 1.5 or -1. Without the soft limit the strong stripes would reach 0
/// and 255 at +100.
#[test]
fn the_drawn_levels_are_those_of_the_formula() {
    for (low, high, value, dark, light) in [
        (108, 148, 100, 94, 162),
        (108, 148, -100, 118, 139),
        (48, 208, 100, 33, 222),
        (48, 208, -100, 58, 198),
    ] {
        let src = image(1024, 16, |x| if x % 4 < 2 { low } else { high });

        let out = render_look(&src, &texture(value)).expect("render").expect("a picture");

        let out = out.bytes().expect("bytes");
        for (x, expected) in [(512, dark), (513, dark), (514, light), (515, light)] {
            let actual: u8 = out[x * 4];
            assert!(
                actual.abs_diff(expected) <= 1,
                "{low}/{high} at {value}, {x}: {actual}, not {expected}"
            );
        }
    }
}

#[test]
fn a_uniform_picture_is_unchanged() {
    let src = image(1024, 16, |_| 137);
    for value in [100, -100] {
        let out = render_look(&src, &texture(value)).expect("render").expect("a picture");

        assert!(out.bytes().expect("bytes") == src.bytes().expect("bytes"), "{value}");
    }
}

#[test]
fn no_value_and_a_small_picture_change_nothing() {
    assert!(
        render_look(&image(1024, 16, stripes), &texture(0))
            .expect("render")
            .is_none()
    );
    assert!(
        render_look(&image(311, 200, stripes), &texture(100))
            .expect("render")
            .is_none()
    );
    assert!(
        render_look(&image(312, 200, stripes), &texture(100))
            .expect("render")
            .is_some()
    );
}
