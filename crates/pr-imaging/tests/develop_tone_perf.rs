//! Timing of the tone renderer (Rust-only, `docs/LIGHTROOM-PLAN.md` E2). Prints the times; asserts nothing about speed.
//! Run by hand in release: `cargo test --release -p pr-imaging --test develop_tone_perf -- --ignored --nocapture`.

use std::time::Instant;

use pr_imaging::develop::ToneRecipe;
use pr_imaging::develop::render::render_tone;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

fn time(width: i32, height: i32, layout: PixelLayout) {
    let mut source = PixelBuffer::allocate(width, height, layout).expect("allocate");
    for (index, byte) in source.bytes_mut().expect("bytes").iter_mut().enumerate() {
        // Low byte of the index: a cheap, varied pattern (truncation is the point).
        *byte = (index & 0xFF) as u8;
    }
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
