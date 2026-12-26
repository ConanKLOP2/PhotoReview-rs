//! Film grain (Rust-only). The pinned values come from a separate script of the same formulas.

use std::sync::Arc;

use pr_core::sync::CancelToken;
use pr_imaging::develop::render::{LookError, render_crop, render_look, render_look_cancellable, render_look_owned};
use pr_imaging::develop::{CropRecipe, DevelopTone, Geometry, Grain, Look, RenderScale, ToneRecipe, Vignette};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

fn grain(amount: i8, seed: i32) -> Grain {
    Grain {
        amount,
        seed,
        ..Grain::default()
    }
}

fn grained(grain: Grain) -> Look {
    Look {
        develop: DevelopTone {
            grain,
            ..DevelopTone::default()
        },
        ..Look::default()
    }
}

fn flat(width: i32, height: i32) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    buffer.bytes_mut().expect("bytes").fill(128);
    buffer
}

/// Coloured pixels; with `Pbgra32` of every kind of alpha.
fn varied(width: i32, height: i32, layout: PixelLayout) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, layout).expect("allocate");
    for (index, pixel) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let byte = |step: usize| u8::try_from((index * step) % 256).expect("below 256");
        let alpha = [255, 0, 128][index % 3];
        pixel.copy_from_slice(&match layout {
            // Premultiplied: no colour above the alpha.
            PixelLayout::Pbgra32 => [byte(7).min(alpha), byte(11).min(alpha), byte(13).min(alpha), alpha],
            PixelLayout::Bgr32 => [byte(7), byte(11), byte(13), alpha],
        });
    }
    buffer
}

fn bytes(buffer: &PixelBuffer) -> Vec<u8> {
    buffer.bytes().expect("bytes").to_vec()
}

fn rendered(source: &PixelBuffer, look: &Look) -> PixelBuffer {
    render_look(source, look).expect("render").expect("changed")
}

/// The first channel of the pixel `(x, y)`.
fn blue(buffer: &PixelBuffer, x: i32, y: i32) -> u8 {
    buffer.get_row(y).expect("row")[usize::try_from(x).expect("column") * 4]
}

/// Mean and standard deviation of the first channel.
fn spread(buffer: &PixelBuffer) -> (f64, f64) {
    let values: Vec<f64> = bytes(buffer).chunks_exact(4).map(|pixel| f64::from(pixel[0])).collect();
    let count = values.len() as f64;
    let mean = values.iter().sum::<f64>() / count;
    let square = values.iter().map(|value| (value - mean).powi(2)).sum::<f64>() / count;
    (mean, square.sqrt())
}

#[test]
fn the_noise_follows_the_formula() {
    let small = rendered(&flat(64, 48), &grained(grain(100, 7)));
    for ((x, y), expected) in [
        ((0, 0), 118),
        ((1, 0), 146),
        ((0, 1), 122),
        ((17, 29), 122),
        ((63, 47), 102),
    ] {
        assert_eq!(blue(&small, x, y), expected, "({x}, {y})");
    }

    // Cells of several pixels, between their lattice points.
    let large = Grain {
        size: 75,
        ..grain(100, 7)
    };
    let wide = rendered(&flat(8256, 8), &grained(large));
    for ((x, y), expected) in [
        ((100, 3), 134),
        ((101, 3), 138),
        ((102, 3), 142),
        ((4000, 0), 107),
        ((8255, 7), 115),
    ] {
        assert_eq!(blue(&wide, x, y), expected, "({x}, {y})");
    }
    // Each channel moves alike.
    for pixel in bytes(&wide).chunks_exact(4) {
        assert!(
            pixel[0] == pixel[1] && pixel[1] == pixel[2] && pixel[3] == 128,
            "{pixel:?}"
        );
    }
}

#[test]
fn the_mean_stays_and_the_deviation_grows_with_the_amount() {
    let source = flat(256, 192);
    for seed in [7, 8] {
        for (amount, expected) in [(25, 4.58), (50, 9.14), (100, 18.28)] {
            let (mean, deviation) = spread(&rendered(&source, &grained(grain(amount, seed))));
            assert!((mean - 128.0).abs() < 0.5, "{amount}: mean {mean}");
            assert!(
                (deviation - expected).abs() < 0.05 * expected,
                "{amount}: deviation {deviation}"
            );
        }
    }
}

#[test]
fn a_reduced_buffer_shows_the_grain_as_strong_as_the_reduced_full_picture() {
    let full = rendered(&flat(1024, 1024), &grained(grain(100, 7)));
    let mut reduced = flat(256, 256);
    let from = bytes(&full);
    for (index, pixel) in reduced.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let (x, y) = (index % 256, index / 256);
        let sum: u32 = (0..16)
            .map(|at| u32::from(from[((y * 4 + at / 4) * 1024 + x * 4 + at % 4) * 4]))
            .sum();
        pixel[0] = u8::try_from((sum + 8) / 16).expect("mean");
    }
    let scale = RenderScale::of((256, 256), (1024, 1024));
    let drawn = render_look_cancellable(&flat(256, 256), &grained(grain(100, 7)), scale, &CancelToken::none())
        .expect("render")
        .expect("changed");

    let (expected, deviation) = (spread(&reduced).1, spread(&drawn).1);

    assert!(
        (deviation - expected).abs() < 0.1 * expected,
        "{deviation} for {expected}"
    );
}

#[test]
fn a_seed_gives_the_same_bytes_on_one_and_many_threads_and_another_seed_others() {
    // The whole picture is split between threads, the crop of it is not.
    let source = varied(1280, 1024, PixelLayout::Bgr32);
    let look = grained(grain(60, 5));
    let crop = CropRecipe {
        size: 500,
        offset_x: 300,
        offset_y: -400,
        ..CropRecipe::default()
    };
    let whole = rendered(&source, &look);

    let cropped = rendered(
        &source,
        &Look {
            crop: Some(crop),
            ..look.clone()
        },
    );

    let expected = render_crop(&whole, &crop).expect("crop").expect("cropped");
    assert_eq!(bytes(&cropped), bytes(&expected));
    assert_eq!(bytes(&whole), bytes(&rendered(&source, &look)));
    assert_ne!(bytes(&whole), bytes(&rendered(&source, &grained(grain(60, 6)))));
}

#[test]
fn a_quarter_turn_keeps_the_grain_on_the_same_pixel_of_the_photo() {
    let source = varied(96, 64, PixelLayout::Bgr32);
    let turned = |turns| Look {
        geometry: Geometry {
            turns,
            straighten: 0,
            ..Geometry::default()
        },
        ..Look::default()
    };
    for turns in 1..4 {
        let look = Look {
            develop: grained(grain(70, 9)).develop,
            ..turned(turns)
        };
        let expected = rendered(&rendered(&source, &grained(grain(70, 9))), &turned(turns));
        assert_eq!(bytes(&rendered(&source, &look)), bytes(&expected), "{turns}");
    }
}

#[test]
fn grain_alone_is_drawn_over_the_picture_itself_as_into_a_copy() {
    for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
        let source = varied(64, 48, layout);
        let look = grained(grain(80, 3));
        let expected = bytes(&rendered(&source, &look));
        let owned = |src| render_look_owned(src, &look, RenderScale::FULL, &CancelToken::none()).expect("render");

        let in_place = owned(Arc::new(varied(64, 48, layout)));
        let shared = Arc::new(varied(64, 48, layout));
        let copied = owned(Arc::clone(&shared));
        let exported = render_look_cancellable(&source, &look, RenderScale::FULL, &CancelToken::none())
            .expect("render")
            .expect("changed");

        assert_eq!(bytes(&in_place), expected, "{layout:?}");
        assert_eq!(bytes(&copied), expected, "{layout:?}");
        assert_eq!(bytes(&exported), expected, "{layout:?}");
        assert_eq!(bytes(&shared), bytes(&source), "a shared picture is never written");
        assert_ne!(expected, bytes(&source));
    }
}

#[test]
fn a_transparent_pixel_stays_and_no_colour_rises_above_its_alpha() {
    let source = varied(64, 48, PixelLayout::Pbgra32);
    let drawn = bytes(&rendered(&source, &grained(grain(100, 3))));
    for (from, to) in bytes(&source).chunks_exact(4).zip(drawn.chunks_exact(4)) {
        assert_eq!(to[3], from[3]);
        if from[3] == 0 {
            assert_eq!(to, from);
        } else {
            assert!(to[..3].iter().all(|&colour| colour <= to[3]), "{to:?}");
        }
    }
}

#[test]
fn grain_follows_the_vignette() {
    let source = varied(96, 64, PixelLayout::Bgr32);
    let vignette = Look {
        develop: DevelopTone {
            vignette: Vignette {
                amount: -80,
                ..Vignette::default()
            },
            ..DevelopTone::default()
        },
        ..Look::default()
    };
    let mut both = vignette.clone();
    both.develop.grain = grain(80, 3);

    let expected = rendered(&rendered(&source, &vignette), &grained(grain(80, 3)));

    assert_eq!(bytes(&rendered(&source, &both)), bytes(&expected));
}

#[test]
fn no_amount_and_no_scale_draw_nothing() {
    let source = varied(64, 48, PixelLayout::Bgr32);
    let idle = Grain {
        size: 40,
        roughness: 20,
        seed: 4,
        ..Grain::default()
    };
    assert!(render_look(&source, &grained(idle)).expect("render").is_none());

    let off =
        |look: &Look| render_look_cancellable(&source, look, RenderScale::OFF, &CancelToken::none()).expect("render");
    assert!(off(&grained(grain(50, 4))).is_none());
    let toned = Look {
        tone: ToneRecipe {
            exposure: 30,
            ..ToneRecipe::default()
        },
        ..Look::default()
    };
    let mut both = toned.clone();
    both.develop.grain = grain(50, 4);
    assert_eq!(
        off(&both).map(|buffer| bytes(&buffer)),
        Some(bytes(&rendered(&source, &toned)))
    );
}

#[test]
fn a_canceled_render_gives_no_picture() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let look = grained(grain(50, 4));

    let result = render_look_cancellable(&flat(64, 48), &look, RenderScale::FULL, &cancel);

    assert_eq!(result.err(), Some(LookError::Canceled));
}
