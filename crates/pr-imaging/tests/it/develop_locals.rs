//! The masks of a recipe in the picture of its `Look` (Rust-only feature): there is no C# test to port.

use std::sync::Arc;

use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Shape, Stroke};
use pr_core::edit::recipe::{CropRecipe, EditRecipe};
use pr_core::sync::CancelToken;
use pr_imaging::develop::color::{ColorTable, apply_color};
use pr_imaging::develop::mask::MaskStage;
use pr_imaging::develop::render::{render_look, render_look_local, render_look_owned};
use pr_imaging::develop::{DevelopTone, Look, RenderScale};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

const WIDTH: i32 = 64;
const HEIGHT: i32 = 32;

/// Every pixel blue 40, green 120, red 200; its grey is 131.
fn source() -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(WIDTH, HEIGHT, PixelLayout::Bgr32).expect("allocate");
    for pixel in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4) {
        pixel.copy_from_slice(&[40, 120, 200, 255]);
    }
    buffer
}

/// Full on the left, nothing from the middle of the picture on.
fn left_mask(tone: MaskTone) -> Mask {
    Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: Point { x: 20_000, y: 0 },
            to: Point { x: 50_000, y: 0 },
        },
        range: None,
        tone,
    }
}

fn recipe(mask: Mask) -> EditRecipe {
    EditRecipe {
        locals: Some(Arc::new(Locals {
            masks: vec![Arc::new(mask)],
            spots: Vec::new(),
            removals: Vec::new(),
        })),
        ..EditRecipe::default()
    }
}

fn brighter() -> MaskTone {
    MaskTone {
        exposure: 100,
        ..MaskTone::default()
    }
}

fn row(buffer: &PixelBuffer) -> Vec<[u8; 4]> {
    let bytes = buffer.bytes().expect("bytes");
    bytes[..usize::try_from(buffer.width()).expect("width") * 4]
        .chunks_exact(4)
        .map(|pixel| [pixel[0], pixel[1], pixel[2], pixel[3]])
        .collect()
}

#[test]
fn a_look_has_the_masks_only_when_one_of_them_changes_something() {
    let off = Mask {
        on: false,
        ..left_mask(brighter())
    };
    for nothing in [off, left_mask(MaskTone::default())] {
        let look = Look::of(&recipe(nothing));
        assert_eq!(look.locals, None);
        assert!(look.is_neutral());
        assert!(render_look(&source(), &look).expect("render").is_none());
    }
    let look = Look::of(&recipe(left_mask(brighter())));
    assert!(!look.is_neutral());
    assert!(!look.reshapes());
}

#[test]
fn a_mask_alone_is_rendered_as_its_stage_renders_it() {
    let src = source();
    let mask = left_mask(brighter());
    let look = Look::of(&recipe(mask.clone()));

    let shown = render_look(&src, &look).expect("render").expect("a picture");

    let stage = MaskStage::new(&[Arc::new(mask)], WIDTH, HEIGHT).expect("allocate");
    let expected = render_look_local(&src, &Look::default(), &stage)
        .expect("render")
        .expect("a picture");
    assert_eq!(shown.bytes().expect("bytes"), expected.bytes().expect("bytes"));
    let pixels = row(&shown);
    assert!(pixels[0][2] > 200, "{:?}", pixels[0]);
    assert_eq!(pixels[63], [40, 120, 200, 255]);
}

#[test]
fn a_picture_painted_over_itself_is_the_copied_one() {
    let look = Look::of(&recipe(left_mask(brighter())));
    let expected = render_look(&source(), &look).expect("render").expect("a picture");

    let owned = render_look_owned(Arc::new(source()), &look, RenderScale::FULL, &CancelToken::none()).expect("render");

    assert_eq!(owned.bytes().expect("bytes"), expected.bytes().expect("bytes"));
}

#[test]
fn a_mask_stays_on_the_photo_when_it_is_cropped() {
    let mut edited = recipe(left_mask(brighter()));
    let whole = render_look(&source(), &Look::of(&edited))
        .expect("render")
        .expect("a picture");
    edited.crop = Some(CropRecipe {
        size: 500,
        offset_x: -1000,
        offset_y: -1000,
        ..CropRecipe::default()
    });

    let cropped = render_look(&source(), &Look::of(&edited))
        .expect("render")
        .expect("a picture");

    assert_eq!((cropped.width(), cropped.height()), (32, 16));
    assert_eq!(row(&cropped), row(&whole)[..32]);
}

#[test]
fn a_mask_saturation_is_added_to_the_colour_of_its_pixels_only() {
    let grey = MaskTone {
        saturation: -100,
        ..MaskTone::default()
    };

    let shown = render_look(&source(), &Look::of(&recipe(left_mask(grey))))
        .expect("render")
        .expect("a picture");

    let pixels = row(&shown);
    assert_eq!(pixels[0], [131, 131, 131, 255]);
    assert_eq!(pixels[63], [40, 120, 200, 255]);
}

#[test]
fn the_colour_of_one_pixel_is_that_of_the_table() {
    for (saturation, vibrance) in [(0, 0), (-100, 0), (37, -55), (100, 100)] {
        let develop = DevelopTone {
            saturation,
            vibrance,
            ..DevelopTone::default()
        };
        for bgr in [[40, 120, 200], [0, 0, 0], [255, 0, 128], [90, 91, 92]] {
            let expected = ColorTable::of(&develop).map_or(bgr, |table| table.apply(bgr));
            assert_eq!(
                apply_color(saturation, vibrance, bgr),
                expected,
                "{saturation} {vibrance} {bgr:?}"
            );
        }
    }
}

#[test]
fn a_brush_mask_read_from_its_stored_form_is_rendered_where_it_was_painted() {
    let stroke = Stroke {
        radius: 10_000,
        hardness: 100,
        flow: 100,
        erase: false,
        points: vec![Point { x: 25_000, y: 50_000 }],
    };
    let painted = Mask {
        shape: Shape::Brush {
            strokes: vec![Arc::new(stroke)],
        },
        ..left_mask(brighter())
    };
    let stored = Locals {
        masks: vec![Arc::new(painted)],
        spots: Vec::new(),
        removals: Vec::new(),
    }
    .encode()
    .expect("encode");
    let look = Look::of(&EditRecipe {
        locals: Some(Arc::new(Locals::decode(stored.as_bytes()).expect("decode"))),
        ..EditRecipe::default()
    });

    let rendered = render_look(&source(), &look).expect("render").expect("painted");

    let full = render_look(&source(), &Look::of(&recipe(left_mask(brighter()))))
        .expect("render")
        .expect("painted");
    let pixel = |buffer: &PixelBuffer, x: usize| {
        let at = (16 * 64 + x) * 4;
        buffer.bytes().expect("bytes")[at..at + 4].to_vec()
    };
    // The dot is at (15.5, 15.5) with a radius of 6.4 pixels.
    assert_eq!(pixel(&rendered, 16), pixel(&full, 4));
    assert_eq!(pixel(&rendered, 60), [40, 120, 200, 255]);
    assert_ne!(pixel(&rendered, 16), [40, 120, 200, 255]);
}
