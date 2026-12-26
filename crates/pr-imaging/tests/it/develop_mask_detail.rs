//! Rust-only (Develop): sharpness, noise and local contrast of a mask. There is no C# test to port.

use std::sync::Arc;

use pr_core::edit::blob_store::{Blob, BlobKey, BlobKind, BlobShape};
use pr_core::edit::local::{Locals, Mask, MaskTone, Picture, PictureOrigin, Point, Shape};
use pr_core::edit::recipe::EditRecipe;
use pr_core::sync::CancelToken;
use pr_imaging::develop::mask::{DetailValue, MaskStage};
use pr_imaging::develop::plane_cache::PlaneCache;
use pr_imaging::develop::render::{render_look, render_look_cancellable, render_look_owned};
use pr_imaging::develop::{Geometry, Look, RenderScale};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

/// Wider than two tiles of the detail stage, so a whole tile lies outside a mask on the left.
const WIDTH: i32 = 600;
const HEIGHT: i32 = 96;
const ACROSS: usize = 600;

/// The global values: sharpening, luminance noise reduction, local contrast.
#[derive(Clone, Copy)]
struct Global(i32, i32, i32);

/// What a mask adds: sharpness, noise, local contrast.
#[derive(Clone, Copy)]
struct Added(i32, i32, i32);

#[derive(Clone, Copy)]
enum Where {
    Everywhere,
    Nowhere,
    /// Columns `0..300`.
    Left,
}

/// Blocks of two levels with a little grain, so that all three values change it.
fn textured() -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(WIDTH, HEIGHT, PixelLayout::Bgr32).expect("allocate");
    for (index, to) in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4).enumerate() {
        let (x, y) = (index % ACROSS, index / ACROSS);
        let block = if (x / 16 + y / 16) % 2 == 0 { 90 } else { 160 };
        let level = u8::try_from(block + (x * 7 + y * 13) % 11).expect("level");
        to.copy_from_slice(&[level, level, level, 255]);
    }
    buffer
}

fn mask(place: Where, Added(sharpness, noise, clarity): Added) -> Arc<Mask> {
    // Two equal ends weigh nothing, so inverted it is everywhere.
    let (from, to, invert) = match place {
        Where::Everywhere => (0, 0, true),
        Where::Nowhere => (0, 0, false),
        Where::Left => (49_999, 50_001, false),
    };
    Arc::new(Mask {
        on: true,
        invert,
        shape: Shape::Linear {
            from: Point { x: from, y: 0 },
            to: Point { x: to, y: 0 },
        },
        range: None,
        tone: MaskTone {
            sharpness,
            noise,
            clarity,
            ..MaskTone::default()
        },
    })
}

fn recipe(Global(sharpen, noise, clarity): Global, masks: Vec<Arc<Mask>>) -> EditRecipe {
    let mut recipe = EditRecipe {
        locals: (!masks.is_empty()).then(|| {
            Arc::new(Locals {
                masks,
                spots: Vec::new(),
                removals: Vec::new(),
            })
        }),
        ..EditRecipe::default()
    };
    recipe.develop.detail.sharpen = sharpen;
    recipe.develop.detail.radius = 10;
    recipe.develop.detail.threshold = 5;
    recipe.develop.detail.noise_luminance = noise;
    recipe.develop.presence.clarity = clarity;
    recipe
}

fn shown(look: &Look) -> Vec<u8> {
    let src = textured();
    let rendered = render_look(&src, look).expect("render");
    rendered.as_ref().unwrap_or(&src).bytes().expect("bytes").to_vec()
}

fn picture(global: Global, masks: Vec<Arc<Mask>>) -> Vec<u8> {
    shown(&Look::of(&recipe(global, masks)))
}

fn source() -> Vec<u8> {
    textured().bytes().expect("bytes").to_vec()
}

/// The bytes of the columns `columns` of every row.
fn columns(bytes: &[u8], columns: std::ops::Range<usize>) -> Vec<u8> {
    bytes
        .chunks_exact(ACROSS * 4)
        .flat_map(|row| row[columns.start * 4..columns.end * 4].to_vec())
        .collect()
}

#[test]
fn a_mask_of_weight_one_gives_the_picture_of_the_summed_global_value() {
    let cases = [
        ("sharpness", Global(40, 0, 0), Added(30, 0, 0), Global(70, 0, 0)),
        ("less sharpness", Global(40, 0, 0), Added(-15, 0, 0), Global(25, 0, 0)),
        ("sharpness alone", Global(0, 0, 0), Added(60, 0, 0), Global(60, 0, 0)),
        ("noise", Global(0, 30, 0), Added(0, 50, 0), Global(0, 80, 0)),
        ("less noise", Global(0, 30, 0), Added(0, -15, 0), Global(0, 15, 0)),
        ("noise alone", Global(0, 0, 0), Added(0, 80, 0), Global(0, 80, 0)),
        ("local contrast", Global(0, 0, 20), Added(0, 0, 30), Global(0, 0, 50)),
        ("other sign", Global(0, 0, 20), Added(0, 0, -60), Global(0, 0, -40)),
        (
            "local contrast alone",
            Global(0, 0, 0),
            Added(0, 0, 40),
            Global(0, 0, 40),
        ),
        ("all three", Global(20, 20, 20), Added(30, 30, 30), Global(50, 50, 50)),
    ];
    for (name, global, added, summed) in cases {
        let masked = picture(global, vec![mask(Where::Everywhere, added)]);

        assert!(masked == picture(summed, Vec::new()), "{name}");
        assert!(masked != picture(global, Vec::new()), "{name} changes the picture");
    }
}

#[test]
fn a_mask_of_weight_zero_changes_nothing() {
    let added = Added(80, 80, 80);
    for global in [Global(0, 0, 0), Global(40, 30, 20)] {
        let masked = picture(global, vec![mask(Where::Nowhere, added)]);

        assert!(masked == picture(global, Vec::new()));
    }
}

#[test]
fn a_global_value_a_mask_cancels_leaves_the_photo_as_it_is() {
    for (global, added) in [
        (Global(50, 0, 0), Added(-50, 0, 0)),
        (Global(0, 50, 0), Added(0, -50, 0)),
        (Global(0, 0, 50), Added(0, 0, -50)),
        (Global(50, 50, 50), Added(-50, -50, -50)),
        // Past 0 sharpening and noise reduction stay off.
        (Global(20, 20, 0), Added(-90, -90, 0)),
    ] {
        assert!(picture(global, vec![mask(Where::Everywhere, added)]) == source());
    }
}

#[test]
fn a_mask_alone_works_inside_its_place_only() {
    // The noise filter reads two pixels around each window of two around a pixel.
    for (name, added, global, margin) in [
        ("sharpness", Added(80, 0, 0), Global(80, 0, 0), 0),
        ("noise", Added(0, 80, 0), Global(0, 80, 0), 2),
        ("local contrast", Added(0, 0, 60), Global(0, 0, 60), 0),
    ] {
        let masked = picture(Global(0, 0, 0), vec![mask(Where::Left, added)]);
        let everywhere = picture(global, Vec::new());
        let inside = 0..300 - margin;
        let outside = 300 + margin..ACROSS;

        assert!(
            columns(&everywhere, inside.clone()) != columns(&source(), inside.clone()),
            "{name}"
        );
        assert!(
            columns(&masked, inside.clone()) == columns(&everywhere, inside),
            "{name} inside"
        );
        assert!(
            columns(&masked, outside.clone()) == columns(&source(), outside),
            "{name} outside"
        );
    }
}

#[test]
fn a_mask_stays_on_its_place_when_the_photo_is_turned() {
    let turned = |global: Global, masks: Vec<Arc<Mask>>| {
        let mut recipe = recipe(global, masks);
        recipe.geometry = Geometry {
            turns: 1,
            straighten: 0,
            ..Geometry::default()
        };
        Look::of(&recipe)
    };
    let look = turned(Global(0, 0, 0), vec![mask(Where::Left, Added(80, 0, 0))]);
    let masked = shown(&look);
    let everywhere = shown(&turned(Global(80, 0, 0), Vec::new()));
    let plain = shown(&turned(Global(0, 0, 0), Vec::new()));

    let across = usize::try_from(HEIGHT).expect("height");
    for (index, pixel) in masked.chunks_exact(4).enumerate() {
        let (x, y) = ((index % across) as f64, (index / across) as f64);
        let (column, _) = look.source_point(x, y, WIDTH, HEIGHT);
        let expected = if column < 299.5 { &everywhere } else { &plain };
        assert_eq!(pixel, &expected[index * 4..index * 4 + 4], "source column {column}");
    }
}

/// A mask that paints makes the noise reduction a stage of its own on the upright photo, before the photo is turned.
#[test]
fn noise_taken_before_the_other_stages_stays_on_its_place_when_the_photo_is_turned() {
    // It weighs nothing, so it changes no pixel; the references carry it to take the same way.
    let mut painting = mask(Where::Nowhere, Added(0, 0, 0));
    Arc::make_mut(&mut painting).tone.exposure = 50;
    let turned = |global: Global, mut masks: Vec<Arc<Mask>>| {
        masks.push(Arc::clone(&painting));
        let mut recipe = recipe(global, masks);
        recipe.geometry = Geometry {
            turns: 1,
            straighten: 0,
            ..Geometry::default()
        };
        Look::of(&recipe)
    };
    let look = turned(Global(0, 0, 0), vec![mask(Where::Left, Added(0, 80, 0))]);
    let masked = shown(&look);
    let everywhere = shown(&turned(Global(0, 80, 0), Vec::new()));
    let plain = shown(&turned(Global(0, 0, 0), Vec::new()));
    assert!(everywhere != plain);

    let across = usize::try_from(HEIGHT).expect("height");
    for (index, pixel) in masked.chunks_exact(4).enumerate() {
        let (x, y) = ((index % across) as f64, (index / across) as f64);
        let (column, _) = look.source_point(x, y, WIDTH, HEIGHT);
        // The noise filter reads two pixels around each window of two around a pixel.
        let expected = if column < 297.5 {
            &everywhere
        } else if column > 301.5 {
            &plain
        } else {
            continue;
        };
        assert_eq!(pixel, &expected[index * 4..index * 4 + 4], "source column {column}");
    }
}

#[test]
fn a_photo_with_only_such_masks_is_the_same_owned_as_copied() {
    let look = Look::of(&recipe(Global(0, 0, 0), vec![mask(Where::Left, Added(60, 60, 60))]));
    let cancel = CancelToken::none();

    let owned = render_look_owned(Arc::new(textured()), &look, RenderScale::FULL, &cancel).expect("render");

    let copied = shown(&look);
    assert!(copied != source());
    assert!(owned.bytes().expect("bytes") == copied);
}

#[test]
fn a_thumbnail_leaves_the_detail_of_a_mask_out() {
    let look = Look::of(&recipe(
        Global(0, 0, 0),
        vec![mask(Where::Everywhere, Added(80, 80, 0))],
    ));
    let src = textured();

    let rendered = render_look_cancellable(&src, &look, RenderScale::OFF, &CancelToken::none()).expect("render");

    assert!(rendered.is_none_or(|rendered| rendered.bytes().expect("bytes") == source()));
}

#[test]
fn kept_planes_are_not_used_after_the_noise_of_a_mask_changed() {
    let look = |noise: i32| {
        Look::of(&recipe(
            Global(0, 0, 60),
            vec![mask(Where::Everywhere, Added(0, noise, 0))],
        ))
    };
    let src = textured();
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let kept = |look: &Look| lease.run(|| render_look(&src, look).expect("render").expect("a picture"));

    for noise in [20, 90] {
        let cached = kept(&look(noise));

        assert!(cached.bytes().expect("bytes") == shown(&look(noise)), "noise {noise}");
    }
}

#[test]
fn kept_planes_are_not_used_after_the_pixels_of_a_mask_picture_were_loaded() {
    let look = |pixels: Option<Arc<Blob>>| {
        let shape = Shape::Picture(Picture {
            key: BlobKey::parse(&"1".repeat(64)).expect("a key"),
            origin: PictureOrigin::Subject,
            model: "m".to_owned(),
            version: "1".to_owned(),
            frame: (2, 2),
            pixels,
        });
        let mask = Arc::new(Mask {
            on: true,
            invert: false,
            shape,
            range: None,
            tone: MaskTone {
                noise: 90,
                ..MaskTone::default()
            },
        });
        Look::of(&recipe(Global(0, 0, 60), vec![mask]))
    };
    let everywhere = Arc::new(Blob {
        kind: BlobKind::Mask,
        shape: BlobShape {
            width: 2,
            height: 2,
            source_width: 2,
            source_height: 2,
        },
        pixels: vec![255; 4],
    });
    let (unloaded, loaded) = (look(None), look(Some(everywhere)));
    assert!(shown(&unloaded) != shown(&loaded));
    let src = textured();
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let kept = |look: &Look| lease.run(|| render_look(&src, look).expect("render").expect("a picture"));

    for look in [&unloaded, &loaded] {
        assert!(kept(look).bytes().expect("bytes") == shown(look));
    }
}

#[test]
fn an_amount_is_the_global_value_plus_the_masks_by_their_weight() {
    let added = mask(Where::Left, Added(30, -80, 0));
    let stage = MaskStage::new(&[added], WIDTH, HEIGHT).expect("allocate");

    assert!(!stage.is_empty() && !stage.paints());
    assert!(stage.asks(DetailValue::Sharpness) && stage.raises(DetailValue::Sharpness));
    assert!(stage.asks(DetailValue::Noise) && !stage.raises(DetailValue::Noise));
    assert!(!stage.asks(DetailValue::Clarity));
    let amount = |value, global, x| stage.amount_at(value, global, x, 0.0, (0, 150));
    assert_eq!(amount(DetailValue::Sharpness, 140, 0.0), 150);
    assert_eq!(amount(DetailValue::Sharpness, 40, 0.0), 70);
    assert_eq!(amount(DetailValue::Sharpness, 40, 599.0), 40);
    assert_eq!(amount(DetailValue::Noise, 30, 0.0), 0);
}
