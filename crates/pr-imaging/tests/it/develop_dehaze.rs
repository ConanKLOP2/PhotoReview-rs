//! Rust-only (Develop): haze removal. The expected levels follow from an air light of 230 and a transmission of 0.62:
//! `230 + (I - 230) / (1 - s (1 - 0.62))`, or for a negative strength `I + (230 - I) * (0.3 + 0.3 * 0.38)`.

use std::sync::Arc;

use pr_core::sync::CancelToken;
use pr_imaging::develop::analysis::Haze;
use pr_imaging::develop::plane_cache::PlaneCache;
use pr_imaging::develop::render::{render_look, render_look_cancellable, render_look_owned};
use pr_imaging::develop::{Detail, DevelopTone, Look, Presence, RenderScale};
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

/// A field of 92 with single pixels of 212, which the dark channel does not see, and from column 200 on the haze
/// itself, 230.
fn hazy(x: usize, y: usize) -> u8 {
    if x >= 200 {
        230
    } else if x % 20 == 0 && y % 20 == 0 {
        212
    } else {
        92
    }
}

fn presence(presence: Presence) -> Look {
    Look {
        develop: DevelopTone {
            presence,
            ..DevelopTone::default()
        },
        ..Look::default()
    }
}

fn dehaze(value: i32) -> Look {
    presence(Presence {
        dehaze: value,
        ..Presence::default()
    })
}

fn bytes(buffer: &PixelBuffer) -> &[u8] {
    buffer.bytes().expect("bytes")
}

fn rendered(src: &PixelBuffer, look: &Look) -> PixelBuffer {
    render_look(src, look).expect("render").expect("a picture")
}

fn level(buffer: &PixelBuffer, x: usize, y: usize) -> u8 {
    let stride = usize::try_from(buffer.stride()).expect("stride");
    bytes(buffer)[y * stride + x * 4]
}

fn assert_near(actual: u8, expected: u8, within: u8, what: &str) {
    assert!(actual.abs_diff(expected) <= within, "{what}: {actual}, not {expected}");
}

#[test]
fn haze_is_taken_away_or_added_by_the_air_light_and_the_transmission() {
    let src = image(256, 256, hazy);
    let haze = Haze::of(&src, &CancelToken::none()).expect("analysis");
    for air in haze.air() {
        assert!((air - 230.0 / 255.0).abs() < 1e-3, "{air}");
    }

    for (value, field, dot) in [(100, 7, 201), (50, 60, 0), (-100, 149, 0)] {
        let out = rendered(&src, &dehaze(value));

        assert_near(level(&out, 50, 50), field, 2, "field");
        if dot != 0 {
            assert_near(level(&out, 40, 40), dot, 2, "dot");
        }
        assert_eq!(level(&out, 240, 100), 230, "the air light stays at {value}");
    }
}

#[test]
fn a_black_frame_does_not_leave_haze_along_the_picture() {
    let src = image(256, 256, |x, y| if (32..224).contains(&y) { hazy(x, y) } else { 0 });

    let out = rendered(&src, &dehaze(100));

    for y in [32, 33, 128, 223] {
        assert_near(level(&out, 50, y), 7, 2, "beside the frame");
    }
    assert_eq!(level(&out, 50, 0), 0);
    assert_eq!(level(&out, 50, 255), 0);

    // The same picture turned on its side, with the bars left and right.
    let src = image(256, 256, |x, y| if (32..224).contains(&x) { hazy(y, x) } else { 0 });

    let out = rendered(&src, &dehaze(100));

    for x in [32, 33, 128, 223] {
        assert_near(level(&out, x, 50), 7, 2, "beside the frame");
    }
    assert_eq!(level(&out, 0, 50), 0);
    assert_eq!(level(&out, 255, 50), 0);

    // A dark edge of the picture itself does not hide the bars.
    let src = image(256, 256, |x, y| {
        if x >= 3 && (32..224).contains(&y) {
            hazy(x, y)
        } else {
            0
        }
    });

    let out = rendered(&src, &dehaze(100));

    for y in [32, 33, 128, 223] {
        assert_near(level(&out, 50, y), 7, 2, "beside the frame");
    }
}

/// Bars of 20 and 56 lines are not those of a thumbnail: the black is analysed, and the haze next to it stays.
#[test]
fn black_of_unequal_width_is_not_taken_for_a_frame() {
    let src = image(256, 256, |x, y| if (20..200).contains(&y) { hazy(x, y) } else { 0 });

    let out = rendered(&src, &dehaze(100));

    for (y, expected) in [(100, 7), (21, 47), (190, 28)] {
        assert_near(level(&out, 50, y), expected, 2, "beside the black");
    }
}

/// Black on both axes surrounds a subject, whatever its share: one level of it more or less hardly matters.
#[test]
fn a_dark_surrounding_is_not_taken_for_a_frame() {
    for (from, to, ground, lifted) in [(108, 148, 6, 82), (108, 148, 7, 83), (78, 178, 6, 82), (78, 178, 7, 83)] {
        let square = |at: usize| (from..to).contains(&at);
        let src = image(256, 256, |x, y| if square(x) && square(y) { 255 } else { ground });

        let out = rendered(&src, &dehaze(-100));

        assert_near(level(&out, 10, 10), lifted, 1, "far from the square");
    }
}

#[test]
fn black_white_and_one_pixel_wide_pictures_have_a_result() {
    let black = image(64, 48, |_, _| 0);
    assert!(bytes(&rendered(&black, &dehaze(100))) == bytes(&black));
    // The air light is at least half of white, and nothing of it is in the way.
    assert_near(level(&rendered(&black, &dehaze(-100)), 10, 10), 38, 1, "black");

    let white = image(64, 48, |_, _| 255);
    for value in [100, -100] {
        assert!(bytes(&rendered(&white, &dehaze(value))) == bytes(&white), "{value}");
    }

    for (width, height) in [(1, 64), (64, 1), (1, 1)] {
        let line = image(width, height, |_, _| 92);
        let out = rendered(&line, &dehaze(100));
        for pixel in bytes(&out).chunks_exact(4) {
            assert_near(pixel[0], 15, 1, "one pixel wide");
        }
    }
}

#[test]
fn no_haze_removal_changes_nothing_and_analyses_nothing() {
    let src = image(64, 48, hazy);
    let cache = Arc::new(PlaneCache::default());

    cache
        .lease()
        .run(|| assert!(render_look(&src, &dehaze(0)).expect("render").is_none()));

    assert_eq!((cache.held(), cache.made()), (0, 0));
}

#[test]
fn every_presence_value_gives_the_same_bytes_from_the_cache_on_screen_and_in_an_export() {
    let pixel = |x: usize, y: usize| hazy(x, y) / 2 + u8::try_from((x * 7 + y * 13) % 90).expect("grain");
    let src = image(400, 256, pixel);
    let mut look = presence(Presence {
        clarity: 40,
        dehaze: 60,
        texture: 50,
    });
    look.develop.detail = Detail {
        sharpen: 40,
        noise_luminance: 30,
        ..Detail::default()
    };
    let cold = rendered(&src, &look);
    let cache = Arc::new(PlaneCache::default());

    let first = cache.lease().run(|| rendered(&src, &look));
    let second = cache.lease().run(|| rendered(&src, &look));

    assert_eq!((cache.held(), cache.made()), (3, 3));
    assert!(bytes(&first) == bytes(&cold));
    assert!(bytes(&second) == bytes(&cold));
    let cancel = CancelToken::none();
    let screen = render_look_cancellable(&src, &look, RenderScale::FULL, &cancel)
        .expect("render")
        .expect("a picture");
    let painted_over =
        render_look_owned(Arc::new(image(400, 256, pixel)), &look, RenderScale::FULL, &cancel).expect("render");
    assert!(bytes(&screen) == bytes(&cold));
    assert!(bytes(&painted_over) == bytes(&cold));
}
