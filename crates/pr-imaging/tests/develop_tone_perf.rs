//! Timing of the renderer (Rust-only, `docs/LIGHTROOM-PLAN.md` E2; Develop D11). Prints the times; asserts nothing about speed.
//! Run by hand in release: `cargo test --release -p pr-imaging --test develop_tone_perf -- --ignored --nocapture`.

use std::time::Instant;

use pr_imaging::develop::lut::ToneLut;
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
            ..DevelopTone::default()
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

/// Fastest and median of `RUNS` calls of `work`, in milliseconds.
fn measure(mut work: impl FnMut()) -> String {
    const RUNS: usize = 15;
    let mut times: Vec<f64> = (0..RUNS)
        .map(|_| {
            let start = Instant::now();
            work();
            start.elapsed().as_secs_f64() * 1000.0
        })
        .collect();
    times.sort_by(f64::total_cmp);
    format!("min {:5.1}  median {:5.1} ms", times[0], times[RUNS / 2])
}

/// Each stage of [`every_stage`] alone, then together.
fn stages() -> [(&'static str, Look); 6] {
    let all = every_stage();
    let tables = DevelopTone {
        vibrance: 0,
        saturation: 0,
        ..all.develop
    };
    let colour = DevelopTone {
        vibrance: all.develop.vibrance,
        saturation: all.develop.saturation,
        ..DevelopTone::default()
    };
    let shape = |turns, straighten| Look {
        geometry: Geometry { turns, straighten },
        ..Look::default()
    };
    [
        (
            "tables",
            Look {
                tone: all.tone,
                develop: tables,
                ..Look::default()
            },
        ),
        (
            "colour",
            Look {
                develop: colour,
                ..Look::default()
            },
        ),
        ("turn", shape(all.geometry.turns, 0)),
        ("straighten", shape(0, all.geometry.straighten)),
        (
            "unstraightened",
            Look {
                geometry: Geometry {
                    straighten: 0,
                    ..all.geometry
                },
                ..all
            },
        ),
        ("every stage", all),
    ]
}

/// The reduction of a `width` x `height` image to at most `limit` pixels (once per drag), then the moves of the drag.
fn time_drag(width: i32, height: i32, limit: i64, layout: PixelLayout) {
    let source = varied(width, height, layout);
    let start = Instant::now();
    let reduced = shrink(&source, limit).expect("shrink");
    let reducing = start.elapsed();
    let base = reduced.as_ref().unwrap_or(&source);
    println!(
        "{width}x{height} {layout:?} -> {}x{}: reduce {} ms",
        base.width(),
        base.height(),
        reducing.as_millis()
    );
    for (name, look) in stages() {
        let time = measure(|| {
            render_look(base, &look).expect("render").expect("edited");
        });
        println!("    {name:15} {time}");
    }
    let look = every_stage();
    let time = measure(|| {
        std::hint::black_box(ToneLut::from_look(&look.tone, &look.develop));
    });
    println!("    {:15} {time}", "build tables");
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
