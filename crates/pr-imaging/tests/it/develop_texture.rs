//! Rust-only (Develop): surface detail as part of a `Look`, of the whole photo and of a mask.

use std::sync::Arc;

use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Shape};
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

#[derive(Clone, Copy)]
enum Where {
    Everywhere,
    Nowhere,
    Left,
}

/// The global surface detail `global` and a mask that adds `added` at `place`.
fn masked(global: i32, place: Where, added: i32) -> Look {
    // Two equal ends weigh nothing, so inverted it is everywhere.
    let (from, to, invert) = match place {
        Where::Everywhere => (0, 0, true),
        Where::Nowhere => (0, 0, false),
        Where::Left => (49_999, 50_001, false),
    };
    let mask = Arc::new(Mask {
        on: true,
        invert,
        shape: Shape::Linear {
            from: Point { x: from, y: 0 },
            to: Point { x: to, y: 0 },
        },
        range: None,
        tone: MaskTone {
            texture: added,
            ..MaskTone::default()
        },
    });
    Look {
        locals: Some(Arc::new(Locals {
            masks: vec![mask],
            spots: Vec::new(),
            removals: Vec::new(),
        })),
        ..texture(global)
    }
}

fn shown(src: &PixelBuffer, look: &Look) -> Vec<u8> {
    let rendered = render_look(src, look).expect("render");
    rendered.as_ref().unwrap_or(src).bytes().expect("bytes").to_vec()
}

#[test]
fn a_mask_of_weight_one_gives_the_picture_of_the_summed_and_clamped_global_value() {
    let src = image(1024, 16, stripes);
    for (global, added, summed) in [
        (0, 60, 60),
        (0, -70, -70),
        (20, 30, 50),
        (70, 70, 100),
        (-70, -70, -100),
    ] {
        let picture = shown(&src, &masked(global, Where::Everywhere, added));

        assert!(picture == shown(&src, &texture(summed)), "{global} and {added}");
        assert!(
            picture != shown(&src, &texture(0)),
            "{global} and {added} change the picture"
        );
    }
    assert!(shown(&src, &masked(50, Where::Everywhere, -50)) == shown(&src, &texture(0)));
}

#[test]
fn a_mask_of_weight_zero_changes_no_byte() {
    let src = image(1024, 16, stripes);
    for global in [0, 40] {
        assert!(shown(&src, &masked(global, Where::Nowhere, -100)) == shown(&src, &texture(global)));
    }
}

/// Above a megapixel the rows are painted in bands by several threads.
#[test]
fn masked_surface_detail_does_not_depend_on_the_bands() {
    let large = image(1536, 720, stripes);
    let small = image(1536, 8, stripes);
    let look = masked(0, Where::Left, -100);

    let large_shown = shown(&large, &look);
    let small_shown = shown(&small, &look);

    assert!(small_shown != small.bytes().expect("bytes"));
    let row = &small_shown[..1536 * 4];
    assert!(large_shown.chunks_exact(1536 * 4).all(|other| other == row));
}

#[test]
fn softening_takes_out_faint_texture_and_keeps_most_of_a_strong_edge() {
    let faint = image(1024, 16, |x| if x % 4 < 2 { 127 } else { 129 });
    let edge = image(1024, 16, |x| if x < 512 { 78 } else { 178 });
    let look = masked(0, Where::Everywhere, -100);

    let softened = shown(&faint, &look);
    let total = |bytes: &[u8]| -> u64 {
        bytes[100 * 4..900 * 4]
            .iter()
            .step_by(4)
            .map(|&value| u64::from(value.abs_diff(128)))
            .sum()
    };
    assert!(total(&softened) * 2 < total(faint.bytes().expect("bytes")));

    // The two pixels at the edge move by about 11 levels each, those from 5 away not at all.
    let kept = shown(&edge, &look);
    let level = |x: usize| kept[x * 4];
    assert!(level(512) - level(511) >= 76, "{} {}", level(511), level(512));
    for (x, expected) in [(100, 78), (506, 78), (517, 178), (900, 178)] {
        assert!(level(x).abs_diff(expected) < 2, "{x}: {}", level(x));
    }
}

#[test]
fn a_small_preview_leaves_the_surface_detail_of_a_mask_out() {
    let small = image(311, 200, stripes);
    let large = image(312, 200, stripes);
    let look = masked(0, Where::Everywhere, -100);

    assert!(shown(&small, &look) == small.bytes().expect("bytes"));
    assert!(shown(&large, &look) != large.bytes().expect("bytes"));
}
