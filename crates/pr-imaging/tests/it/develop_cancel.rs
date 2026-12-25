//! Rust-only (Develop): a render stops when its token is canceled, and no partly filled picture comes out.

use std::sync::Arc;

use pr_core::sync::CancelToken;
use pr_imaging::develop::render::{
    LookError, PARALLEL_MIN_PIXELS, render_look, render_look_cancellable, render_look_owned,
};
use pr_imaging::develop::{CropRecipe, Geometry, Look, RenderScale, ToneRecipe};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

/// Below and above the size that is split between threads.
const SIZES: [(i32, i32); 2] = [(96, 64), (1280, 1024)];

fn source((width, height): (i32, i32)) -> PixelBuffer {
    let mut pixels = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    for (byte, value) in pixels.bytes_mut().expect("bytes").iter_mut().zip((0..=250_u8).cycle()) {
        *byte = value;
    }
    pixels
}

/// Each way through the renderer, and the look that changes nothing.
fn looks() -> [(&'static str, Look); 5] {
    let none = Look::default();
    [
        ("neutral", none.clone()),
        (
            "tone",
            Look {
                tone: ToneRecipe {
                    exposure: 100,
                    ..ToneRecipe::default()
                },
                ..none.clone()
            },
        ),
        (
            "crop",
            Look {
                crop: Some(CropRecipe {
                    size: 500,
                    ..CropRecipe::default()
                }),
                ..none.clone()
            },
        ),
        (
            "straighten",
            Look {
                geometry: Geometry {
                    straighten: 300,
                    ..Geometry::default()
                },
                ..none.clone()
            },
        ),
        (
            "turn",
            Look {
                geometry: Geometry {
                    turns: 1,
                    ..Geometry::default()
                },
                ..none
            },
        ),
    ]
}

#[test]
fn a_canceled_render_gives_no_picture() {
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(i64::from(SIZES[0].0) * i64::from(SIZES[0].1) < PARALLEL_MIN_PIXELS);
    assert!(i64::from(SIZES[1].0) * i64::from(SIZES[1].1) >= PARALLEL_MIN_PIXELS);
    for size in SIZES {
        let source = source(size);
        for (name, look) in looks() {
            let result = render_look_cancellable(&source, &look, RenderScale::FULL, &cancel);
            assert!(matches!(result, Err(LookError::Canceled)), "{name} at {size:?}");
        }
    }
}

#[test]
fn a_canceled_render_of_an_owned_picture_gives_no_picture() {
    let cancel = CancelToken::new();
    cancel.cancel();
    for size in SIZES {
        for (name, look) in looks() {
            let result = render_look_owned(Arc::new(source(size)), &look, RenderScale::FULL, &cancel);
            assert!(matches!(result, Err(LookError::Canceled)), "{name} at {size:?}");
        }
    }
}

#[test]
fn a_live_token_gives_the_bytes_of_the_plain_render() {
    let bytes = |picture: Option<PixelBuffer>| {
        picture.map(|picture| {
            (
                picture.width(),
                picture.height(),
                picture.bytes().expect("bytes").to_vec(),
            )
        })
    };
    for size in SIZES {
        let source = source(size);
        for (name, look) in looks() {
            let plain = render_look(&source, &look).expect("render");
            let cancellable =
                render_look_cancellable(&source, &look, RenderScale::FULL, &CancelToken::new()).expect("render");
            assert!(bytes(plain) == bytes(cancellable), "{name} at {size:?}");
        }
    }
}
