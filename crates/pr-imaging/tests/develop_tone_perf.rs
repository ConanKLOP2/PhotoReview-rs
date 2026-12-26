//! Timing of the renderer (Rust-only, `docs/LIGHTROOM-PLAN.md` E2; Develop D11). Prints the times; asserts nothing about speed.
//! Run by hand in release: `cargo test --release -p pr-imaging --test develop_tone_perf -- --ignored --nocapture`.

use std::sync::Arc;
use std::time::Instant;

use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Range, RangeKind, Shape, Spot, SpotMode, Stroke};
use pr_imaging::develop::lut::ToneLut;
use pr_imaging::develop::plane_cache::PlaneCache;
use pr_imaging::develop::proxy::{LIVE_PIXELS, shrink};
use pr_imaging::develop::render::{render_look, render_tone};
use pr_imaging::develop::{
    COLOR_BANDS, ColorMix, CropRecipe, Detail, DevelopTone, Geometry, Grain, LensRecipe, Look, Perspective, Presence,
    RawRecipe, ToneRecipe, Vignette,
};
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
            ..Geometry::default()
        },
        crop: Some(CropRecipe {
            ratio_width: 3,
            ratio_height: 2,
            ..CropRecipe::default()
        }),
        lens: LensRecipe::default(),
        raw: RawRecipe::default(),
        noise: None,
        locals: None,
        profile: None,
        database: None,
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
fn stages() -> [(&'static str, Look); 7] {
    let all = every_stage();
    let tables = DevelopTone {
        vibrance: 0,
        saturation: 0,
        ..all.develop.clone()
    };
    let colour = DevelopTone {
        vibrance: all.develop.vibrance,
        saturation: all.develop.saturation,
        ..DevelopTone::default()
    };
    let shape = |turns, straighten| Look {
        geometry: Geometry {
            turns,
            straighten,
            ..Geometry::default()
        },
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
            "lens",
            Look {
                lens: LensRecipe {
                    distortion: 50,
                    ca_red: 50,
                    falloff: 50,
                    defringe: 50,
                    ..LensRecipe::default()
                },
                ..Look::default()
            },
        ),
        (
            "unstraightened",
            Look {
                geometry: Geometry {
                    straighten: 0,
                    ..all.geometry
                },
                ..all.clone()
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

/// The detail, colour mix and vignette stages, each alone and all with the tone.
fn neighbourhood_stages() -> [(&'static str, Look); 7] {
    let sharpen = Detail {
        sharpen: 100,
        ..Detail::default()
    };
    let noise_luminance = Detail {
        noise_luminance: 50,
        ..Detail::default()
    };
    let noise_color = Detail {
        noise_color: 50,
        ..Detail::default()
    };
    let detail = Detail {
        sharpen: 100,
        noise_luminance: 50,
        noise_color: 50,
        ..Detail::default()
    };
    let mix = ColorMix {
        hue: [30; COLOR_BANDS],
        saturation: [30; COLOR_BANDS],
        luminance: [30; COLOR_BANDS],
    };
    let vignette = Vignette {
        amount: -50,
        ..Vignette::default()
    };
    let only = |develop: DevelopTone| Look {
        develop,
        ..Look::default()
    };
    let with_detail = |detail| {
        only(DevelopTone {
            detail,
            ..DevelopTone::default()
        })
    };
    [
        ("sharpen", with_detail(sharpen)),
        ("noise luminance", with_detail(noise_luminance)),
        ("noise colour", with_detail(noise_color)),
        ("all detail", with_detail(detail)),
        (
            "colour mix",
            only(DevelopTone {
                mix,
                ..DevelopTone::default()
            }),
        ),
        (
            "vignette",
            only(DevelopTone {
                vignette,
                ..DevelopTone::default()
            }),
        ),
        (
            "all with tone",
            Look {
                tone: every_stage().tone,
                develop: DevelopTone {
                    mix,
                    detail,
                    vignette,
                    ..DevelopTone::default()
                },
                ..Look::default()
            },
        ),
    ]
}

#[test]
#[ignore = "slow: timing for the PR text, allocates about 360 MB"]
fn render_time_of_the_detail_mix_and_vignette_stages_at_4_and_45_megapixels() {
    for (width, height) in [(2449, 1633), (8256, 5504)] {
        let source = varied(width, height, PixelLayout::Bgr32);
        println!("{width}x{height}:");
        for (name, look) in neighbourhood_stages() {
            // A stage that changes nothing gives no picture: the time is then that of planning it.
            let time = measure(|| {
                std::hint::black_box(render_look(&source, &look).expect("render"));
            });
            println!("    {name:15} {time}");
        }
    }
}

/// Film grain alone and with every other stage.
#[test]
#[ignore = "slow: timing for the PR text, allocates about 360 MB"]
fn render_time_of_film_grain_at_2_and_45_megapixels() {
    let grained = |mut look: Look| {
        look.develop.grain = Grain {
            amount: 50,
            seed: 7,
            ..Grain::default()
        };
        look
    };
    for (width, height) in [(1732, 1155), (8256, 5504)] {
        let source = varied(width, height, PixelLayout::Bgr32);
        println!("{width}x{height}:");
        for (name, look) in [
            ("tone", every_stage()),
            ("tone and grain", grained(every_stage())),
            ("grain", grained(Look::default())),
        ] {
            let time = measure(|| {
                std::hint::black_box(render_look(&source, &look).expect("render"));
            });
            println!("    {name:15} {time}");
        }
    }
}

/// Local contrast alone, straightened, and with every other stage: `cold` analyses at each render, `cached` finds the
/// planes, as a move of another slider does.
#[test]
#[ignore = "slow: timing for the PR text, allocates about 360 MB"]
fn render_time_of_local_contrast_cold_and_cached() {
    let clarity = |mut look: Look| {
        look.develop.presence = Presence {
            clarity: 50,
            ..Presence::default()
        };
        look
    };
    let straightened = Look {
        geometry: Geometry {
            turns: 0,
            straighten: 120,
            ..Geometry::default()
        },
        ..Look::default()
    };
    let looks = [
        ("clarity", clarity(Look::default())),
        ("straightened", clarity(straightened)),
        ("every stage", clarity(every_stage())),
    ];
    for (width, height) in [(2048, 1365), (2449, 1633), (8256, 5504)] {
        let source = varied(width, height, PixelLayout::Bgr32);
        println!("{width}x{height}:");
        for (name, look) in &looks {
            let render = || {
                std::hint::black_box(render_look(&source, look).expect("render"));
            };
            println!("    {name:15} cold   {}", measure(render));
            let cache = Arc::new(PlaneCache::default());
            let lease = cache.lease();
            lease.run(render);
            println!("    {name:15} cached {}", measure(|| lease.run(render)));
        }
    }
}

/// Haze removal and surface detail on a drag copy of about 2 megapixels and on a whole 45-megapixel picture: the tone
/// alone, then each value analysed at every render (`cold`) and found in the cache (`cached`). The stop rule of surface
/// detail: it is not shipped if it adds more than 15 ms to a drag at 2 megapixels.
#[test]
#[ignore = "slow: timing for the ADR, allocates about 600 MB"]
fn render_time_of_haze_removal_and_surface_detail_cold_and_cached() {
    let with = |dehaze, texture| {
        let mut look = Look {
            tone: every_stage().tone,
            ..Look::default()
        };
        look.develop.presence = Presence {
            dehaze,
            texture,
            ..Presence::default()
        };
        look
    };
    let looks = [
        ("tone only", with(0, 0)),
        ("haze removal", with(50, 0)),
        ("surface detail", with(0, 50)),
        ("both", with(50, 50)),
    ];
    for (width, height) in [(1732, 1155), (2449, 1633), (8256, 5504)] {
        let source = varied(width, height, PixelLayout::Bgr32);
        println!("{width}x{height}:");
        for (name, look) in &looks {
            let render = || {
                std::hint::black_box(render_look(&source, look).expect("render"));
            };
            println!("    {name:15} cold   {}", measure(render));
            let cache = Arc::new(PlaneCache::default());
            let lease = cache.lease();
            lease.run(render);
            println!("    {name:15} cached {}", measure(|| lease.run(render)));
        }
    }
}

/// `count` radial masks spread over the picture, each with its own exposure; the first one has `first` added.
fn masked(count: i32, first: i32) -> Look {
    let masks = (0..count)
        .map(|index| {
            Arc::new(Mask {
                on: true,
                invert: false,
                shape: Shape::Radial {
                    center: Point {
                        x: 10_000 + 11_000 * index,
                        y: 50_000,
                    },
                    rx: 20_000,
                    ry: 15_000,
                    angle: 3_000,
                    feather: 50,
                },
                range: None,
                tone: MaskTone {
                    exposure: 20 + 10 * index + if index == 0 { first } else { 0 },
                    shadows: 30,
                    ..MaskTone::default()
                },
            })
        })
        .collect();
    Look {
        locals: Some(Arc::new(Locals {
            masks,
            spots: Vec::new(),
            removals: Vec::new(),
        })),
        ..Look::default()
    }
}

/// Masks on a drag copy of about 2 and 4 megapixels and on a whole 45-megapixel picture: `first` render with nothing
/// kept, `cached` with the tables of the render before, `moving` while a slider of one mask moves (one table a render).
#[test]
#[ignore = "slow: timing for the ADR, allocates about 600 MB"]
fn render_time_of_1_3_and_8_masks() {
    for (width, height) in [(1732, 1155), (2449, 1633), (8256, 5504)] {
        let source = varied(width, height, PixelLayout::Bgr32);
        println!("{width}x{height}:");
        for count in [1, 3, 8] {
            let render = |look: &Look| {
                std::hint::black_box(render_look(&source, look).expect("render"));
            };
            let look = masked(count, 0);
            println!("    {count} masks first  {}", measure(|| render(&look)));
            let cache = Arc::new(PlaneCache::default());
            let lease = cache.lease();
            lease.run(|| render(&look));
            println!("    {count} masks cached {}", measure(|| lease.run(|| render(&look))));
            let mut value = 0;
            let moving = measure(|| {
                value += 1;
                lease.run(|| render(&masked(count, value)));
            });
            println!("    {count} masks moving {moving}");
        }
    }
}

/// The most and largest spots a photo may have: `first` heals them, `cached` finds the healed picture.
#[test]
#[ignore = "slow: timing for the ADR, allocates about 600 MB"]
fn render_time_of_64_healed_spots() {
    let spots = (0..64)
        .map(|index| {
            let target = Point {
                x: 6_000 + 12_000 * (index % 8),
                y: 6_000 + 12_000 * (index / 8),
            };
            Spot {
                mode: SpotMode::Heal,
                target,
                source: Point {
                    x: target.x + 6_000,
                    y: target.y,
                },
                radius: 3_000,
                feather: 25,
                opacity: 100,
            }
        })
        .collect();
    let look = Look {
        tone: every_stage().tone,
        locals: Some(Arc::new(Locals {
            masks: Vec::new(),
            spots,
            removals: Vec::new(),
        })),
        ..Look::default()
    };
    for (width, height) in [(1732, 1155), (2449, 1633), (8256, 5504)] {
        let source = varied(width, height, PixelLayout::Bgr32);
        let render = || {
            std::hint::black_box(render_look(&source, &look).expect("render"));
        };
        println!("{width}x{height}:");
        println!("    first  {}", measure(render));
        let cache = Arc::new(PlaneCache::default());
        let lease = cache.lease();
        lease.run(render);
        println!("    cached {}", measure(|| lease.run(render)));
    }
}

/// What sharpness, noise and local contrast of 1 and 8 masks add to a whole 45-megapixel picture, against the same
/// values of the whole photo.
#[test]
#[ignore = "slow: timing for the ADR, allocates about 600 MB"]
fn render_time_of_detail_masks() {
    let source = varied(8256, 5504, PixelLayout::Bgr32);
    let render = |look: &Look| {
        std::hint::black_box(render_look(&source, look).expect("render"));
    };
    let mut global = Look::default();
    global.develop.detail = Detail {
        sharpen: 50,
        noise_luminance: 40,
        ..Detail::default()
    };
    global.develop.presence.clarity = 40;
    println!("global values  {}", measure(|| render(&global)));
    for count in [1, 8] {
        let mut look = masked(count, 0);
        let mut locals = look.locals.as_deref().cloned().expect("masks");
        for mask in &mut locals.masks {
            Arc::make_mut(mask).tone = MaskTone {
                sharpness: 50,
                noise: 40,
                clarity: 40,
                ..MaskTone::default()
            };
        }
        look.locals = Some(Arc::new(locals));
        println!("{count} masks alone  {}", measure(|| render(&look)));
    }
}

/// Stroke `index` of `strokes`, with `points` points.
fn stroke(index: i32, strokes: i32, points: i32) -> Arc<Stroke> {
    let points = (0..points)
        .map(|step| Point {
            x: 2_000 + 950 * step,
            y: 3_000 + 94_000 * index / strokes + 500 * (step % 2),
        })
        .collect();
    Arc::new(Stroke {
        radius: 3_000,
        hardness: 50,
        flow: 80,
        erase: index % 5 == 4,
        points,
    })
}

/// A brush mask of `strokes`.
fn painted(strokes: &[Arc<Stroke>], exposure: i32) -> Look {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::Brush {
            strokes: strokes.to_vec(),
        },
        range: None,
        tone: MaskTone {
            exposure,
            shadows: 30,
            ..MaskTone::default()
        },
    };
    Look {
        locals: Some(Arc::new(Locals {
            masks: vec![Arc::new(mask)],
            spots: Vec::new(),
            removals: Vec::new(),
        })),
        ..Look::default()
    }
}

/// A brush mask of 500 points and one of the most points a photo may have: `first`, `cached`, `moving` as for the other
/// masks, and `painting` while the last stroke gets a point a render and the others stay the same objects, as in the app.
#[test]
#[ignore = "slow: timing for the ADR, allocates about 600 MB"]
fn render_time_of_a_brush_mask() {
    for (width, height) in [(1732, 1155), (2449, 1633), (8256, 5504)] {
        let source = varied(width, height, PixelLayout::Bgr32);
        println!("{width}x{height}:");
        let render = |look: &Look| {
            std::hint::black_box(render_look(&source, look).expect("render"));
        };
        for count in [5, 80] {
            let mut strokes: Vec<Arc<Stroke>> = (0..count).map(|index| stroke(index, count, 100)).collect();
            strokes.pop();
            strokes.push(stroke(count - 1, count, 50));
            let look = painted(&strokes, 20);
            println!("    {count} strokes first    {}", measure(|| render(&look)));
            let cache = Arc::new(PlaneCache::default());
            let lease = cache.lease();
            lease.run(|| render(&look));
            println!(
                "    {count} strokes cached   {}",
                measure(|| lease.run(|| render(&look)))
            );
            let mut exposure = 20;
            let moving = measure(|| {
                exposure += 1;
                lease.run(|| render(&painted(&strokes, exposure)));
            });
            println!("    {count} strokes moving   {moving}");
            let mut last = 50;
            let painting = measure(|| {
                last += 1;
                strokes.pop();
                strokes.push(stroke(count - 1, count, last));
                lease.run(|| render(&painted(&strokes, 20)));
            });
            println!("    {count} strokes painting {painting}");
        }
    }
}

/// Masks limited by brightness or by colour at about 2 and 45 megapixels: `first` makes the map and the planes, `drag`
/// finds them while a tone slider moves.
#[test]
#[ignore = "slow: timing for the ADR, allocates about 600 MB"]
fn render_time_of_1_and_8_range_masks() {
    let color = RangeKind::Color {
        tolerance: 30,
        colors: vec![[200, 100, 50], [40, 90, 160]],
    };
    for (width, height) in [(1732, 1155), (8256, 5504)] {
        let source = varied(width, height, PixelLayout::Bgr32);
        println!("{width}x{height}:");
        for (name, kind) in [("luma", RangeKind::default_luma()), ("colour", color.clone())] {
            for count in [1, 8] {
                let mut look = masked(count, 0);
                let mut locals = look.locals.as_deref().cloned().expect("masks");
                for mask in &mut locals.masks {
                    Arc::make_mut(mask).range = Some(Range {
                        invert: false,
                        kind: kind.clone(),
                    });
                }
                look.locals = Some(Arc::new(locals));
                let render = |look: &Look| {
                    std::hint::black_box(render_look(&source, look).expect("render"));
                };
                println!("    {count} {name} masks first {}", measure(|| render(&look)));
                let cache = Arc::new(PlaneCache::default());
                let lease = cache.lease();
                lease.run(|| render(&look));
                let mut dragged = look.clone();
                let drag = measure(|| {
                    dragged.tone.exposure += 1;
                    lease.run(|| render(&dragged));
                });
                println!("    {count} {name} masks drag  {drag}");
            }
        }
    }
}

/// A 2 and a 45 megapixel photo, straightened alone and with a perspective on top.
#[test]
#[ignore = "slow: timing for the ADR, allocates about 360 MB"]
fn render_time_of_a_2_and_a_45_megapixel_image_with_and_without_perspective() {
    let straight = Geometry {
        straighten: 120,
        ..Geometry::default()
    };
    let tilted = Geometry {
        perspective: Perspective {
            vertical: 1000,
            horizontal: -500,
            ..Perspective::default()
        },
        ..straight
    };
    for (width, height) in [(1732, 1155), (8256, 5504)] {
        let source = varied(width, height, PixelLayout::Bgr32);
        for (name, geometry) in [("straighten", straight), ("perspective", tilted)] {
            let look = Look {
                geometry,
                ..Look::default()
            };
            let time = measure(|| {
                render_look(&source, &look).expect("render").expect("edited");
            });
            println!("{width}x{height} {name:12} {time}");
        }
    }
}
