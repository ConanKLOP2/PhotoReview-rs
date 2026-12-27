//! Rust-only (Develop): local contrast as part of a `Look`, and the cache of its planes.

use std::sync::Arc;

use pr_core::edit::local::{Locals, Mask, MaskTone, Range, RangeKind, Shape};
use pr_core::edit::recipe::RawRecipe;
use pr_core::sync::CancelToken;
use pr_imaging::develop::analysis::Analysis;
use pr_imaging::develop::plane_cache::PlaneCache;
use pr_imaging::develop::presence::apply_clarity;
use pr_imaging::develop::proxy::shrink;
use pr_imaging::develop::render::{
    LookError, render_look, render_look_cancellable, render_look_local, render_look_owned,
};
use pr_imaging::develop::wide::LocalStage;
use pr_imaging::develop::{CropRecipe, Detail, DevelopTone, Geometry, Look, Presence, RenderScale, ToneRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

fn image(width: i32, height: i32, pixel: impl Fn(usize, usize) -> u8) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    let across = usize::try_from(width).expect("width");
    for (index, to) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let value = pixel(index % across, index / across);
        to.copy_from_slice(&[value, value, value, 255]);
    }
    buffer
}

/// Blocks of two levels with a little grain, so that both clarity and noise reduction change it.
fn textured(width: i32, height: i32) -> PixelBuffer {
    image(width, height, |x, y| {
        let block = if (x / 16 + y / 16) % 2 == 0 { 90 } else { 160 };
        let grain = (x * 7 + y * 13) % 11;
        u8::try_from(block + grain).expect("level")
    })
}

fn bytes(buffer: &PixelBuffer) -> &[u8] {
    buffer.bytes().expect("bytes")
}

fn clarity(value: i32) -> Look {
    Look {
        develop: DevelopTone {
            presence: Presence {
                clarity: value,
                ..Presence::default()
            },
            ..DevelopTone::default()
        },
        ..Look::default()
    }
}

const NOISE: Detail = Detail {
    sharpen: 0,
    radius: 0,
    threshold: 0,
    noise_luminance: 60,
    noise_color: 40,
};

/// Clarity with noise reduction, sharpening and a tone.
fn busy(value: i32) -> Look {
    let mut look = clarity(value);
    look.tone = ToneRecipe {
        exposure: 30,
        ..ToneRecipe::default()
    };
    look.develop.detail = Detail { sharpen: 50, ..NOISE };
    look
}

fn rendered(src: &PixelBuffer, look: &Look) -> PixelBuffer {
    render_look(src, look).expect("render").expect("a picture")
}

fn largest_difference(one: &PixelBuffer, other: &PixelBuffer) -> u8 {
    assert_eq!((one.width(), one.height()), (other.width(), other.height()));
    bytes(one)
        .iter()
        .zip(bytes(other))
        .map(|(a, b)| a.abs_diff(*b))
        .max()
        .unwrap_or(0)
}

#[test]
fn zero_clarity_changes_nothing_and_analyses_nothing() {
    let src = textured(128, 96);
    let cache = Arc::new(PlaneCache::default());
    let tone = Look {
        tone: ToneRecipe {
            exposure: 50,
            ..ToneRecipe::default()
        },
        ..Look::default()
    };

    cache.lease().run(|| {
        assert!(render_look(&src, &clarity(0)).expect("render").is_none());
        rendered(&src, &tone);
    });

    assert_eq!((cache.held(), cache.made()), (0, 0));
}

#[test]
fn a_look_with_clarity_alone_draws_what_the_presence_stage_draws() {
    let src = textured(320, 200);
    let analysis = Analysis::of(&src, &CancelToken::none()).expect("analysis");
    for value in [-100, 60] {
        let stage = apply_clarity(&src, &analysis, value, &CancelToken::none())
            .expect("apply")
            .expect("a picture");
        let look = rendered(&src, &clarity(value));

        assert!(largest_difference(&look, &stage) <= 1, "{value}");
        assert!(largest_difference(&look, &src) > 1, "{value}");
    }
}

#[test]
fn crop_and_turn_keep_the_clarity_of_the_whole_photo() {
    let src = textured(640, 400);
    let whole = rendered(&src, &clarity(100));
    let crop = CropRecipe {
        size: 500,
        offset_x: 400,
        offset_y: -300,
        ..CropRecipe::default()
    };
    let rect = crop.rect(640, 400);
    let cut = rendered(
        &src,
        &Look {
            crop: Some(crop),
            ..clarity(100)
        },
    );
    let turned = rendered(
        &src,
        &Look {
            geometry: Geometry {
                turns: 1,
                straighten: 0,
                ..Geometry::default()
            },
            ..clarity(100)
        },
    );

    let at = |buffer: &PixelBuffer, x: i32, y: i32| {
        let start = usize::try_from(y * buffer.stride() + x * 4).expect("offset");
        bytes(buffer)[start]
    };
    for y in 0..rect.height {
        for x in 0..rect.width {
            assert_eq!(at(&cut, x, y), at(&whole, rect.x + x, rect.y + y), "{x},{y}");
        }
    }
    assert_eq!((turned.width(), turned.height()), (400, 640));
    for y in 0..640 {
        for x in 0..400 {
            assert_eq!(at(&turned, x, y), at(&whole, y, 399 - x), "{x},{y}");
        }
    }
}

#[test]
fn screen_and_export_give_the_same_bytes() {
    let src = textured(300, 220);
    let look = busy(70);
    let cancel = CancelToken::none();
    let screen = render_look_cancellable(&src, &look, RenderScale::FULL, &cancel)
        .expect("render")
        .expect("a picture");

    let alone = Arc::new(textured(300, 220));
    let painted_over = render_look_owned(alone, &look, RenderScale::FULL, &cancel).expect("render");
    let shared = Arc::new(textured(300, 220));
    let copied = render_look_owned(Arc::clone(&shared), &look, RenderScale::FULL, &cancel).expect("render");

    assert!(bytes(&screen) == bytes(&painted_over));
    assert!(bytes(&screen) == bytes(&copied));
    assert!(bytes(&shared) == bytes(&src), "a shared picture is not written");
}

#[test]
fn the_planes_and_the_pixels_of_clarity_are_those_after_noise_reduction() {
    let src = textured(300, 220);
    let noise = Look {
        develop: DevelopTone {
            detail: NOISE,
            ..DevelopTone::default()
        },
        ..Look::default()
    };
    let mut both = clarity(80);
    both.develop.detail = NOISE;

    let denoised = rendered(&src, &noise);
    let one_after_the_other = rendered(&denoised, &clarity(80));

    assert!(bytes(&denoised) != bytes(&src));
    assert!(bytes(&rendered(&src, &both)) == bytes(&one_after_the_other));
}

#[test]
fn a_local_stage_that_changes_nothing_leaves_clarity_as_it_is() {
    struct Same;
    impl LocalStage for Same {
        fn apply(&self, _x: f64, _y: f64, bgr: [u16; 3]) -> [u16; 3] {
            bgr
        }
    }
    let src = textured(200, 150);

    let local = render_look_local(&src, &clarity(50), &Same)
        .expect("render")
        .expect("a picture");

    assert!(bytes(&local) == bytes(&rendered(&src, &clarity(50))));
}

#[test]
fn clarity_before_or_after_a_quarter_size_reduction_looks_the_same() {
    let level = |x: usize, _: usize| {
        let ramp = 60 + x * 100 / 4095;
        let wave = x % 256;
        let wave = wave.min(255 - wave) / 4;
        let step = if x >= 2048 { 50 } else { 0 };
        u8::try_from(ramp + wave + step).expect("level")
    };
    let src = image(4096, 256, level);
    let small = shrink(&src, 1024 * 64).expect("shrink").expect("smaller");
    assert_eq!((small.width(), small.height()), (1024, 64));

    for value in [-100, 100] {
        let after = shrink(&rendered(&src, &clarity(value)), 1024 * 64)
            .expect("shrink")
            .expect("smaller");
        let before = rendered(&small, &clarity(value));

        assert!(largest_difference(&after, &before) <= 4, "{value}");
        let total: u64 = bytes(&after)
            .iter()
            .zip(bytes(&before))
            .map(|(a, b)| u64::from(a.abs_diff(*b)))
            .sum();
        assert!(total <= bytes(&after).len() as u64, "{value}: mean above 1");
    }
}

#[test]
fn a_cache_hit_draws_what_a_cold_render_draws() {
    let src = textured(400, 300);
    let cold = rendered(&src, &busy(60));
    let cache = Arc::new(PlaneCache::default());

    let first = cache.lease().run(|| rendered(&src, &busy(60)));
    let second = cache.lease().run(|| rendered(&src, &busy(60)));

    assert_eq!((cache.held(), cache.made()), (1, 1));
    assert!(bytes(&first) == bytes(&cold));
    assert!(bytes(&second) == bytes(&cold));

    // Another tone or strength reads the same planes, other noise values do not.
    cache.lease().run(|| rendered(&src, &clarity(-40)));
    assert_eq!(cache.made(), 2, "no noise reduction before these planes");
    cache.lease().run(|| rendered(&src, &clarity(90)));
    assert_eq!(cache.made(), 2);
    let mut louder = busy(60);
    louder.develop.detail.noise_luminance = 90;
    cache.lease().run(|| rendered(&src, &louder));
    assert_eq!(cache.made(), 3);
}

#[test]
fn a_render_without_a_lease_does_not_push_out_the_picture_of_a_drag() {
    let (rest, reduced, thumbnail) = (textured(400, 300), textured(200, 150), textured(80, 60));
    let cache = Arc::new(PlaneCache::default());
    let drawn = |src: &PixelBuffer| cache.lease().run(|| rendered(src, &clarity(30)));

    drawn(&rest);
    drawn(&reduced);
    rendered(&thumbnail, &clarity(30));
    drawn(&rest);
    drawn(&reduced);

    assert_eq!((cache.held(), cache.made()), (2, 2));
}

#[test]
fn the_set_used_longest_ago_makes_room_for_a_third() {
    let (first, second, third) = (textured(64, 48), textured(64, 48), textured(64, 48));
    let cache = Arc::new(PlaneCache::default());
    let drawn = |src: &PixelBuffer| {
        cache.lease().run(|| rendered(src, &clarity(30)));
        cache.made()
    };

    assert_eq!(drawn(&first), 1);
    assert_eq!(drawn(&second), 2);
    assert_eq!(drawn(&first), 2);
    assert_eq!(drawn(&third), 3);
    assert_eq!(cache.held(), 2);
    assert_eq!(drawn(&first), 3, "kept");
    assert_eq!(drawn(&second), 4, "dropped");
}

#[test]
fn clear_frees_the_planes_and_an_older_lease_keeps_nothing() {
    let src = textured(64, 48);
    let cache = Arc::new(PlaneCache::default());
    let older = cache.lease();
    older.run(|| rendered(&src, &clarity(30)));
    assert_eq!(cache.held(), 1);

    cache.clear();
    assert_eq!(cache.held(), 0);
    older.run(|| rendered(&src, &clarity(30)));

    assert_eq!((cache.held(), cache.made()), (0, 1));
}

/// Opaque, clear and half-clear pixels, no colour above its alpha.
fn translucent(width: i32, height: i32) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Pbgra32).expect("allocate");
    let across = usize::try_from(width).expect("width");
    for (index, to) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let (x, y) = (index % across, index / across);
        let block = if (x / 16 + y / 16) % 2 == 0 { 90 } else { 160 };
        let level = u8::try_from(block + (x * 7 + y * 13) % 11).expect("level");
        let alpha = [255, 255, 200, 0][(x / 40) % 4];
        let level = level.min(alpha);
        to.copy_from_slice(&[level, level / 2, level, alpha]);
    }
    buffer
}

/// One mask over the whole photo.
fn mask_everywhere(range: Option<Range>, tone: MaskTone) -> Option<Arc<Locals>> {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::All,
        range,
        tone,
    };
    Some(Arc::new(Locals {
        masks: vec![Arc::new(mask)],
        spots: Vec::new(),
        removals: Vec::new(),
    }))
}

/// A mask that paints and adds `noise` to the noise reduction.
fn noisy_mask(range: Option<Range>, noise: i32) -> Option<Arc<Locals>> {
    let tone = MaskTone {
        exposure: 40,
        noise,
        ..MaskTone::default()
    };
    mask_everywhere(range, tone)
}

fn with_noise(mut look: Look, luminance: i32, color: i32) -> Look {
    look.develop.detail = Detail {
        noise_luminance: luminance,
        noise_color: color,
        ..NOISE
    };
    look
}

#[test]
fn one_denoised_picture_serves_every_exposure_of_a_drag() {
    let mut dehaze = Look::default();
    dehaze.develop.presence.dehaze = 50;
    let mut texture = Look::default();
    texture.develop.presence.texture = 60;
    let masked = Look {
        locals: noisy_mask(None, 50),
        ..Look::default()
    };
    let turned = Look {
        geometry: Geometry {
            turns: 1,
            ..Geometry::default()
        },
        ..clarity(60)
    };
    let cropped = Look {
        crop: Some(CropRecipe {
            size: 600,
            ..CropRecipe::default()
        }),
        ..clarity(60)
    };
    let locals = [clarity(60), dehaze, texture, masked, turned, cropped];
    for src in [textured(320, 220), translucent(320, 220)] {
        for (number, local) in locals.iter().enumerate() {
            for (luminance, color) in [(60, 0), (0, 40), (60, 40)] {
                let cache = Arc::new(PlaneCache::default());
                let lease = cache.lease();
                // The first look comes again after others drew over the same kept picture.
                for exposure in [-50, 0, 40, -50] {
                    let mut look = with_noise(local.clone(), luminance, color);
                    look.tone.exposure = exposure;

                    let kept = lease.run(|| rendered(&src, &look));

                    let what = (src.layout(), number, luminance, color, exposure);
                    assert!(bytes(&kept) == bytes(&rendered(&src, &look)), "{what:?}");
                }
                assert_eq!(cache.denoised_made(), 1, "{number} {luminance} {color}");
            }
        }
    }
}

#[test]
fn the_denoised_picture_is_made_again_for_other_noise_scale_or_source() {
    let (first, second) = (textured(320, 220), textured(320, 220));
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let half = RenderScale::of((160, 110), (320, 220));
    let drawn = |src: &PixelBuffer, (luminance, color, mask): (i32, i32, i32), scale: RenderScale| {
        let mut look = with_noise(clarity(30), luminance, color);
        look.locals = noisy_mask(None, mask);
        let render = || {
            render_look_cancellable(src, &look, scale, &CancelToken::none())
                .expect("render")
                .expect("a picture")
        };
        let kept = lease.run(render);
        assert!(bytes(&kept) == bytes(&render()), "{luminance} {color} {mask} {scale:?}");
        cache.denoised_made()
    };
    let full = RenderScale::FULL;

    assert_eq!(drawn(&first, (60, 40, 20), full), 1);
    assert_eq!(drawn(&first, (60, 40, 20), full), 1);
    assert_eq!(drawn(&first, (80, 40, 20), full), 2);
    assert_eq!(drawn(&first, (80, 70, 20), full), 3);
    assert_eq!(drawn(&first, (60, 40, 20), full), 4, "one picture is kept");
    assert_eq!(drawn(&first, (60, 40, 20), half), 5);
    assert_eq!(drawn(&first, (60, 40, 50), half), 6);
    assert_eq!(drawn(&second, (60, 40, 50), half), 7);
}

/// The range of a mask is taken with the development of the source, so it says where the noise reduction of the mask
/// works.
#[test]
fn the_denoised_picture_is_made_again_for_another_development_under_a_range() {
    let src = textured(320, 220);
    let range = Range {
        invert: false,
        kind: RangeKind::Luma {
            from: 50,
            to: 100,
            soft_from: 10,
            soft_to: 10,
        },
    };
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    for (made, temperature) in [(1, 0), (2, 80)] {
        let look = Look {
            raw: RawRecipe {
                source: 1,
                temperature,
                ..RawRecipe::default()
            },
            locals: noisy_mask(Some(range.clone()), 60),
            ..Look::default()
        };

        let kept = lease.run(|| rendered(&src, &look));

        assert!(bytes(&kept) == bytes(&rendered(&src, &look)), "{temperature}");
        assert_eq!(cache.denoised_made(), made);
    }
}

#[test]
fn only_a_picture_as_small_as_that_of_a_drag_is_kept_denoised() {
    let look = with_noise(
        Look {
            locals: noisy_mask(None, 0),
            ..Look::default()
        },
        60,
        0,
    );
    // 4,000,000 pixels and 2,000 more.
    for (height, made) in [(2000, 1), (2001, 0)] {
        let src = textured(2000, height);
        let cache = Arc::new(PlaneCache::default());

        let leased = cache.lease().run(|| rendered(&src, &look));

        assert!(bytes(&leased) == bytes(&rendered(&src, &look)), "{height}");
        assert_eq!(cache.denoised_made(), made, "{height}");
    }
}

#[test]
fn an_older_lease_keeps_no_denoised_picture_after_clear() {
    let src = textured(96, 64);
    let look = busy(30);
    let cache = Arc::new(PlaneCache::default());
    let older = cache.lease();
    older.run(|| rendered(&src, &look));
    assert_eq!(cache.denoised_made(), 1);

    cache.clear();
    let after = older.run(|| rendered(&src, &look));
    assert_eq!(cache.denoised_made(), 1);
    cache.lease().run(|| rendered(&src, &look));

    assert_eq!(cache.denoised_made(), 2, "the picture of before was freed");
    assert!(bytes(&after) == bytes(&rendered(&src, &look)));
}

#[test]
fn a_canceled_render_keeps_no_denoised_picture() {
    let src = textured(96, 64);
    let look = busy(30);
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let canceled = CancelToken::new();
    canceled.cancel();

    let result = lease.run(|| render_look_cancellable(&src, &look, RenderScale::FULL, &canceled));

    assert!(matches!(result, Err(LookError::Canceled)));
    assert_eq!(cache.denoised_made(), 0);
    let next = lease.run(|| rendered(&src, &look));
    assert!(bytes(&next) == bytes(&rendered(&src, &look)));
    assert_eq!(cache.denoised_made(), 1);
}
