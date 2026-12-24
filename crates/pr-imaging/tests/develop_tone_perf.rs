//! Timing of the renderer (Rust-only, `docs/LIGHTROOM-PLAN.md` E2; Develop D11). Prints the times; asserts nothing about speed.
//! Run by hand in release: `cargo test --release -p pr-imaging --test develop_tone_perf -- --ignored --nocapture`.

use std::time::Instant;

use pr_imaging::develop::proxy::{LIVE_PIXELS, shrink};
use pr_imaging::develop::render::{render_look, render_tone};
use pr_imaging::develop::{CropRecipe, DevelopTone, Geometry, Look, ToneRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

fn varied(width: i32, height: i32, layout: PixelLayout) -> PixelBuffer {
    let mut source = PixelBuffer::allocate(width, height, layout).expect("allocate");
    for (index, byte) in source.bytes_mut().expect("bytes").iter_mut().enumerate() {
        // Low byte of the index: a cheap, varied pattern (truncation is the point).
        *byte = (index & 0xFF) as u8;
    }
    source
}

fn time(width: i32, height: i32, layout: PixelLayout) {
    let source = varied(width, height, layout);
    let recipe = ToneRecipe {
        exposure: 50,
        temperature: 20,
        tint: -10,
        contrast: 15,
    };
    let start = Instant::now();
    let edited = render_tone(&source, &recipe).expect("render").expect("edited");
    let elapsed = start.elapsed();
    println!(
        "{width}x{height} {layout:?}: {} ms ({} MB)",
        elapsed.as_millis(),
        edited.byte_count() / 1_000_000
    );
}

#[test]
#[ignore = "slow: timing for the PR text, allocates about 360 MB"]
fn tone_render_time_of_a_preview_and_a_45_megapixel_image() {
    time(2048, 1365, PixelLayout::Bgr32);
    time(2048, 1365, PixelLayout::Pbgra32);
    time(8256, 5504, PixelLayout::Bgr32);
    time(8256, 5504, PixelLayout::Pbgra32);
}

/// Every stage at once: light, curve, colour, crop, straighten and a quarter turn.
fn every_stage() -> Look {
    Look {
        tone: ToneRecipe {
            exposure: 50,
            temperature: 20,
            tint: -10,
            contrast: 15,
        },
        develop: DevelopTone {
            highlights: -40,
            shadows: 40,
            whites: 20,
            blacks: -20,
            vibrance: 30,
            saturation: 10,
            curve: [-10, 0, 10],
        },
        geometry: Geometry {
            turns: 1,
            straighten: 120,
        },
        crop: Some(CropRecipe {
            ratio_width: 3,
            ratio_height: 2,
            ..CropRecipe::default()
        }),
    }
}

/// The reduction of a `width` x `height` image to at most `limit` pixels (once per drag), then one move of the drag.
fn time_drag(width: i32, height: i32, limit: i64, layout: PixelLayout) {
    let source = varied(width, height, layout);
    let start = Instant::now();
    let reduced = shrink(&source, limit).expect("shrink");
    let reducing = start.elapsed();
    let base = reduced.as_ref().unwrap_or(&source);
    // A few moves: the first also pays for the threads and pages of a new buffer.
    let moves: Vec<u128> = (0..5)
        .map(|_| {
            let start = Instant::now();
            render_look(base, &every_stage()).expect("render").expect("edited");
            start.elapsed().as_millis()
        })
        .collect();
    println!(
        "{width}x{height} {layout:?} -> {}x{}: reduce {} ms, render {moves:?} ms",
        base.width(),
        base.height(),
        reducing.as_millis()
    );
}

#[test]
#[ignore = "slow: timing for the ADR, allocates about 200 MB"]
fn drag_render_time_of_a_45_megapixel_image_with_every_stage() {
    for limit in [LIVE_PIXELS, LIVE_PIXELS / 2] {
        time_drag(8256, 5504, limit, PixelLayout::Bgr32);
        time_drag(8256, 5504, limit, PixelLayout::Pbgra32);
    }
    // At the limit itself, nothing to reduce: the goal is 16 ms or less.
    time_drag(2449, 1633, LIVE_PIXELS, PixelLayout::Bgr32);
}
