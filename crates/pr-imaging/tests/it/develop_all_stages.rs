//! Rust-only (Develop): the stages of a `Look` together. There is no C# test to port.

use std::sync::Arc;

use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Shape};
use pr_core::edit::recipe::EditRecipe;
use pr_core::sync::CancelToken;
use pr_imaging::develop::render::{render_look, render_look_cancellable, render_look_owned};
use pr_imaging::develop::{CropRecipe, Geometry, LensRecipe, Look, RenderScale};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

/// Takes one stage out of a recipe.
type Remove = fn(&mut EditRecipe);

/// Blocks of two levels with a little grain, tinted, on which every stage finds something to do.
fn textured() -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(400, 300, PixelLayout::Bgr32).expect("allocate");
    for (index, to) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let (x, y) = (index % 400, index / 400);
        let block = if (x / 16 + y / 16) % 2 == 0 { 90 } else { 160 };
        let level = u8::try_from(block + (x * 7 + y * 13) % 11).expect("level");
        to.copy_from_slice(&[level, level + 10, level + 30, 255]);
    }
    buffer
}

fn mask(from: i32, to: i32, tone: MaskTone) -> Option<Arc<Locals>> {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: Point { x: from, y: 0 },
            to: Point { x: to, y: 0 },
        },
        range: None,
        tone,
    };
    Some(Arc::new(Locals {
        masks: vec![Arc::new(mask)],
        spots: Vec::new(),
        removals: Vec::new(),
    }))
}

/// Lens, mask, haze removal, local contrast, noise reduction, tone, crop and a turn.
fn everything() -> EditRecipe {
    let mut recipe = EditRecipe {
        exposure: -20,
        contrast: 25,
        crop: Some(CropRecipe {
            size: 600,
            offset_x: 300,
            offset_y: -200,
            ..CropRecipe::default()
        }),
        geometry: Geometry {
            turns: 1,
            straighten: 0,
            ..Geometry::default()
        },
        lens: LensRecipe {
            distortion: 70,
            falloff: 60,
            ..LensRecipe::default()
        },
        locals: mask(
            20_000,
            80_000,
            MaskTone {
                exposure: 80,
                saturation: -50,
                ..MaskTone::default()
            },
        ),
        ..EditRecipe::default()
    };
    recipe.develop.presence.clarity = 60;
    recipe.develop.presence.dehaze = 40;
    recipe.develop.detail.noise_luminance = 60;
    recipe.develop.saturation = 20;
    recipe
}

fn rendered(src: &PixelBuffer, look: &Look) -> PixelBuffer {
    render_look(src, look).expect("render").expect("a new picture")
}

fn bytes(buffer: &PixelBuffer) -> &[u8] {
    buffer.bytes().expect("bytes")
}

#[test]
fn every_stage_together_gives_the_same_bytes_on_screen_and_in_an_owned_picture() {
    let src = textured();
    let cancel = CancelToken::none();
    let whole = EditRecipe {
        crop: None,
        geometry: Geometry::default(),
        lens: LensRecipe {
            distortion: 0,
            defringe: 50,
            ..everything().lens
        },
        ..everything()
    };
    // The second keeps the shape of the photo, so an owned picture is painted over itself.
    for look in [Look::of(&everything()), Look::of(&whole)] {
        let screen = render_look_cancellable(&src, &look, RenderScale::FULL, &cancel)
            .expect("render")
            .expect("a new picture");

        let owned = render_look_owned(Arc::new(textured()), &look, RenderScale::FULL, &cancel).expect("render");
        let shared = Arc::new(textured());
        let copied = render_look_owned(Arc::clone(&shared), &look, RenderScale::FULL, &cancel).expect("render");

        assert_eq!((screen.width(), screen.height()), look.size(400, 300));
        assert!(bytes(&owned) == bytes(&screen));
        assert!(bytes(&copied) == bytes(&screen));
        assert!(bytes(&shared) == bytes(&src), "a shared picture is not written");
    }
}

#[test]
fn a_reshaped_picture_denoised_over_itself_is_the_one_denoised_in_a_copy() {
    let cancel = CancelToken::none();
    let base = || {
        let mut recipe = EditRecipe::default();
        recipe.develop.presence.clarity = 60;
        recipe.develop.detail.noise_luminance = 60;
        recipe.develop.detail.noise_color = 40;
        recipe
    };
    let shapes: [(&str, Remove); 4] = [
        ("crop", |recipe| {
            recipe.crop = Some(CropRecipe {
                size: 600,
                offset_x: 300,
                offset_y: -200,
                ..CropRecipe::default()
            });
        }),
        ("turn", |recipe| recipe.geometry.turns = 1),
        ("straighten", |recipe| recipe.geometry.straighten = 300),
        ("lens warp", |recipe| recipe.lens.distortion = 70),
    ];
    for (name, reshape) in shapes {
        let mut recipe = base();
        reshape(&mut recipe);
        let look = Look::of(&recipe);
        let src = textured();
        let expected = rendered(&src, &look);

        let owned = render_look_owned(Arc::new(textured()), &look, RenderScale::FULL, &cancel).expect("render");
        let shared = Arc::new(textured());
        let copied = render_look_owned(Arc::clone(&shared), &look, RenderScale::FULL, &cancel).expect("render");

        assert!(bytes(&owned) == bytes(&expected), "{name}");
        assert!(bytes(&copied) == bytes(&expected), "{name}");
        assert!(bytes(&shared) == bytes(&src), "{name}: a shared picture is not written");
    }
}

#[test]
fn every_stage_has_its_part_in_the_picture_of_all() {
    let src = textured();
    let all = rendered(&src, &Look::of(&everything()));
    let without: [(&str, Remove); 8] = [
        ("distortion", |recipe| recipe.lens.distortion = 0),
        ("corner light", |recipe| recipe.lens.falloff = 0),
        ("mask", |recipe| recipe.locals = None),
        ("clarity", |recipe| recipe.develop.presence.clarity = 0),
        ("haze removal", |recipe| recipe.develop.presence.dehaze = 0),
        ("tone", |recipe| recipe.exposure = 0),
        ("crop", |recipe| recipe.crop = None),
        ("turn", |recipe| recipe.geometry.turns = 0),
    ];
    for (name, remove) in without {
        let mut recipe = everything();
        remove(&mut recipe);

        assert!(bytes(&rendered(&src, &Look::of(&recipe))) != bytes(&all), "{name}");
    }
}

#[test]
fn a_crop_and_a_turn_cut_what_all_other_stages_paint_on_the_whole_photo() {
    let src = textured();
    let mut recipe = everything();
    // Bent pixels are sampled before they are painted.
    recipe.lens.distortion = 0;
    let shape = Look {
        crop: recipe.crop,
        geometry: recipe.geometry,
        ..Look::default()
    };
    let whole = Look::of(&EditRecipe {
        crop: None,
        geometry: Geometry::default(),
        ..recipe.clone()
    });

    let expected = rendered(&rendered(&src, &whole), &shape);
    let actual = rendered(&src, &Look::of(&recipe));

    assert_eq!((actual.width(), actual.height()), (expected.width(), expected.height()));
    assert!(bytes(&actual) == bytes(&expected));
}

#[test]
fn a_mask_stays_on_what_the_photo_shows_when_the_photo_is_bent() {
    let (width, height) = (200, 120);
    let mut src = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
    src.bytes_mut().expect("bytes").fill(60);
    let tone = MaskTone {
        exposure: 200,
        ..MaskTone::default()
    };
    let mask_only = Look::of(&EditRecipe {
        locals: mask(0, 30_000, tone),
        ..EditRecipe::default()
    });
    // The level by the column of the photo.
    let unbent = rendered(&src, &mask_only);
    let levels: Vec<f64> = bytes(&unbent)[..200 * 4]
        .chunks_exact(4)
        .map(|pixel| f64::from(pixel[0]))
        .collect();
    let level_at = |x: f64| {
        let x = x.clamp(0.0, 199.0);
        let left = x.floor() as usize;
        let right = (left + 1).min(199);
        levels[left] + (levels[right] - levels[left]) * (x - x.floor())
    };
    let straight = Look {
        crop: Some(CropRecipe {
            size: 900,
            ..CropRecipe::default()
        }),
        geometry: Geometry {
            turns: 1,
            straighten: 0,
            ..Geometry::default()
        },
        ..mask_only
    };
    let bent = Look {
        lens: LensRecipe {
            distortion: 100,
            ..LensRecipe::default()
        },
        ..straight.clone()
    };

    let shown = rendered(&src, &bent);

    let stride = usize::try_from(shown.stride()).expect("stride");
    let mut moved = 0.0_f64;
    for (y, row) in bytes(&shown).chunks_exact(stride).enumerate() {
        for (x, pixel) in row.chunks_exact(4).enumerate() {
            let expected = level_at(bent.source_point(x as f64, y as f64, width, height).0);
            assert!(
                (f64::from(pixel[0]) - expected).abs() <= 2.0,
                "({x}, {y}): {} for {expected}",
                pixel[0]
            );
            let unmoved = level_at(straight.source_point(x as f64, y as f64, width, height).0);
            moved = moved.max((expected - unmoved).abs());
        }
    }
    assert!(moved > 3.0, "the bend moves the mask on the screen: {moved}");
}
