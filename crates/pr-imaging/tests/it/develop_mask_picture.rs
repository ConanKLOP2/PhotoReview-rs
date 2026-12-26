//! Masks that are stored pictures (Rust-only feature): there is no C# test to port.

use std::sync::Arc;

use pr_core::edit::blob_store::{Blob, BlobKey, BlobKind, BlobShape};
use pr_core::edit::local::{Mask, MaskTone, Picture, PictureOrigin, Point, Range, RangeKind, Shape, Stroke};
use pr_core::edit::recipe::{CropRecipe, RawRecipe};
use pr_imaging::develop::mask::{BrushRaster, DetailValue, MaskStage, MaskWeight};
use pr_imaging::develop::range::{RangeMap, RangePlane};
use pr_imaging::develop::render::render_look_local;
use pr_imaging::develop::wide::LocalStage;
use pr_imaging::develop::{Geometry, Look};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

/// A mask picture of `width` x `height` bytes, each what `value` gives for its column and row.
fn blob(width: u32, height: u32, value: impl Fn(u32, u32) -> u8) -> Arc<Blob> {
    let value = &value;
    Arc::new(Blob {
        kind: BlobKind::Mask,
        shape: BlobShape {
            width,
            height,
            source_width: width,
            source_height: height,
        },
        pixels: (0..height).flat_map(|y| (0..width).map(move |x| value(x, y))).collect(),
    })
}

/// The shape of a picture; `name` tells its key from the others.
fn picture(name: u32, pixels: Option<Arc<Blob>>) -> Shape {
    Shape::Picture(Picture {
        key: BlobKey::parse(&format!("{name:064x}")).expect("a key"),
        origin: PictureOrigin::Subject,
        model: "m".to_owned(),
        version: "1".to_owned(),
        frame: (2, 2),
        pixels,
    })
}

fn mask(shape: Shape, invert: bool, range: Option<Range>, tone: MaskTone) -> Arc<Mask> {
    Arc::new(Mask {
        on: true,
        invert,
        shape,
        range,
        tone,
    })
}

fn exposure(value: i32) -> MaskTone {
    MaskTone {
        exposure: value,
        ..MaskTone::default()
    }
}

/// A soft brush stroke across the middle, with `points` of its three points.
fn brush(points: usize) -> Shape {
    let all = [20_000, 50_000, 80_000].map(|x| Point { x, y: 50_000 });
    Shape::Brush {
        strokes: vec![Arc::new(Stroke {
            radius: 20_000,
            hardness: 0,
            flow: 80,
            erase: false,
            points: all[..points].to_vec(),
        })],
    }
}

/// The picture that holds the bytes of the raster of [`brush`] on a 200 x 100 source.
fn brushed() -> Shape {
    let Shape::Brush { strokes } = brush(3) else {
        unreachable!("a brush");
    };
    let mut raster = BrushRaster::new(200, 100).expect("allocate");
    raster.update(&strokes);
    let (width, height) = raster.size();
    let (width, height) = (
        u32::try_from(width).expect("width"),
        u32::try_from(height).expect("height"),
    );
    let bytes = raster.bytes();
    picture(1, Some(blob(width, height, |x, y| bytes[(y * width + x) as usize])))
}

/// Dark grey on the left half, light grey on the right one, 200 x 100.
fn halves() -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(200, 100, PixelLayout::Bgr32).expect("allocate");
    let mut x = 0;
    for pixel in buffer.bytes_mut().expect("bytes").chunks_exact_mut(4) {
        let grey = if x < 100 { 60 } else { 190 };
        pixel.copy_from_slice(&[grey, grey, grey, 255]);
        x = (x + 1) % 200;
    }
    buffer
}

/// Positions over and around a 200 x 100 source.
fn positions() -> impl Iterator<Item = (f64, f64)> {
    (-2..=42).flat_map(|x| (-2..=22).map(move |y| (f64::from(x) * 5.0 + 0.3, f64::from(y) * 5.0 + 0.7)))
}

#[test]
fn a_picture_weighs_as_a_brush_raster_with_the_same_bytes() {
    for invert in [false, true] {
        let drawn = MaskWeight::of(&brush(3), invert, 200, 100).expect("allocate");
        let held = MaskWeight::of(&brushed(), invert, 200, 100).expect("allocate");
        for (x, y) in positions() {
            assert_eq!(held.at(x, y), drawn.at(x, y), "{invert} ({x}, {y})");
        }
        assert!(positions().any(|(x, y)| drawn.at(x, y) > 0.5));
        assert!(positions().any(|(x, y)| drawn.at(x, y) < 0.5));
    }
}

#[test]
fn an_inverted_picture_with_a_range_and_detail_acts_as_the_brush_does() {
    let source = halves();
    let kind = RangeKind::Luma {
        from: 60,
        to: 100,
        soft_from: 10,
        soft_to: 10,
    };
    let map = RangeMap::of(&source, &RawRecipe::default()).expect("map");
    let plane: Arc<RangePlane> = Arc::new(map.plane(&kind).expect("plane"));
    let tone = MaskTone {
        noise: 40,
        ..exposure(80)
    };
    let stage = |shape: Shape| {
        let range = Range {
            invert: false,
            kind: kind.clone(),
        };
        MaskStage::default()
            .update_ranged(&[mask(shape, true, Some(range), tone)], 200, 100, &|_| {
                Some(Arc::clone(&plane))
            })
            .expect("stage")
    };
    let (drawn, held) = (stage(brush(3)), stage(brushed()));
    for (x, y) in positions() {
        assert_eq!(held.apply(x, y, [8000; 3]), drawn.apply(x, y, [8000; 3]), "({x}, {y})");
        assert_eq!(
            held.amount_at(DetailValue::Noise, 0, x, y, (0, 100)),
            drawn.amount_at(DetailValue::Noise, 0, x, y, (0, 100)),
        );
    }
    // The light half is selected, away from the stroke, and the dark one is not.
    assert!(held.apply(190.0, 5.0, [8000; 3])[0] > 8000);
    assert_eq!(held.apply(10.0, 5.0, [8000; 3]), [8000; 3]);
}

#[test]
fn a_picture_weighs_the_same_on_a_preview_and_on_the_full_photo() {
    let shape = picture(1, Some(blob(64, 32, |x, y| ((x * 7 + y * 11) % 256) as u8)));
    let preview = MaskWeight::of(&shape, false, 400, 200).expect("allocate");
    let full = MaskWeight::of(&shape, false, 4000, 2000).expect("allocate");
    for step in 0..=50 {
        // The same part of each photo.
        let part = f64::from(step) / 50.0;
        let small = preview.at(part * 400.0 - 0.5, part * 200.0 - 0.5);
        let large = full.at(part * 4000.0 - 0.5, part * 2000.0 - 0.5);
        assert!((small - large).abs() < 1e-9, "{part}: {small} != {large}");
    }
}

#[test]
fn a_picture_of_another_ratio_is_stretched_over_the_source() {
    let shape = picture(1, Some(blob(4, 1, |x, _| (x * 85) as u8)));
    let weight = MaskWeight::of(&shape, false, 400, 400).expect("allocate");
    // The centre of the third of the four columns, at every height.
    for y in [0.0, 199.5, 399.0] {
        assert!(
            (weight.at(249.5, y) - 170.0 / 255.0).abs() < 1e-9,
            "{}",
            weight.at(249.5, y)
        );
    }
}

#[test]
fn a_picture_stays_on_its_place_in_a_turned_and_cropped_photo() {
    let mut source = PixelBuffer::allocate(200, 100, PixelLayout::Bgr32).expect("allocate");
    for pixel in source.bytes_mut().expect("bytes").chunks_exact_mut(4) {
        pixel.copy_from_slice(&[100, 100, 100, 255]);
    }
    // The left half of the source.
    let left = picture(1, Some(blob(20, 10, |x, _| if x < 10 { 255 } else { 0 })));
    let stage = MaskStage::new(&[mask(left, false, None, exposure(-100))], 200, 100).expect("stage");
    let look = Look {
        geometry: Geometry {
            turns: 1,
            ..Geometry::default()
        },
        crop: Some(CropRecipe {
            ratio_width: 1,
            ratio_height: 1,
            size: 1000,
            offset_x: 0,
            offset_y: 0,
        }),
        ..Look::default()
    };
    let shown = render_look_local(&source, &look, &stage)
        .expect("render")
        .expect("painted");
    assert_eq!((shown.width(), shown.height()), (100, 100));
    let bytes = shown.bytes().expect("bytes");
    // Row `r` of the result is column `50 + r` of the source.
    let grey = |row: usize| bytes[(row * 100 + 50) * 4];
    assert!(grey(10) < 100, "{}", grey(10));
    assert_eq!(grey(90), 100);
}

#[test]
fn a_tone_slider_takes_the_pixels_over_without_another_plane() {
    let pixels = blob(64, 32, |x, _| x as u8);
    let shape = picture(1, Some(Arc::clone(&pixels)));
    let first = MaskStage::new(&[mask(shape.clone(), false, None, exposure(50))], 200, 100).expect("stage");
    let second = first
        .update(&[mask(shape, false, None, exposure(60))], 200, 100)
        .expect("stage");
    assert_eq!((second.cost().tables, second.cost().weights), (1, 0));
    assert_eq!(second.cost().drawing, 0);
    assert_eq!(second.raster_bytes(), 64 * 32);
    // This test, and the mask and the weight of each of the two stages: none of them copied it.
    assert_eq!(Arc::strong_count(&pixels), 5);
}

#[test]
fn a_picture_without_its_pixels_acts_nowhere_until_they_are_loaded() {
    let short = Arc::new(Blob {
        pixels: vec![255; 3],
        ..Blob::clone(&blob(2, 2, |_, _| 255))
    });
    let patch = Arc::new(Blob {
        kind: BlobKind::Patch,
        ..Blob::clone(&blob(2, 2, |_, _| 255))
    });
    for pixels in [None, Some(short), Some(patch)] {
        for invert in [false, true] {
            let weight = MaskWeight::of(&picture(1, pixels.clone()), invert, 200, 100).expect("allocate");
            assert_eq!(weight.at(100.0, 50.0), 0.0, "{invert}");
        }
    }
    let unloaded = [mask(picture(1, None), false, None, exposure(100))];
    let loaded = [mask(
        picture(1, Some(blob(2, 2, |_, _| 255))),
        false,
        None,
        exposure(100),
    )];
    let first = MaskStage::new(&unloaded, 200, 100).expect("stage");
    assert_eq!(first.apply(100.0, 50.0, [8000; 3]), [8000; 3]);
    assert_eq!(first.raster_bytes(), 0);
    let second = first.update(&loaded, 200, 100).expect("stage");
    assert!(second.apply(100.0, 50.0, [8000; 3])[0] > 8000);
}

#[test]
fn pixels_that_two_masks_share_are_counted_once() {
    let shared = blob(64, 32, |_, _| 255);
    let two = |first: &Arc<Blob>, second: &Arc<Blob>| {
        let masks = [
            mask(picture(1, Some(Arc::clone(first))), false, None, exposure(50)),
            mask(picture(2, Some(Arc::clone(second))), true, None, exposure(-50)),
        ];
        MaskStage::new(&masks, 200, 100).expect("stage").raster_bytes()
    };
    assert_eq!(two(&shared, &shared), 64 * 32);
    assert_eq!(two(&shared, &blob(64, 32, |_, _| 255)), 2 * 64 * 32);
}

#[test]
fn pictures_leave_the_painted_brush_only_the_room_that_is_left() {
    const PLANE: usize = 2048 * 2048;
    let masks = |points: usize| -> Vec<Arc<Mask>> {
        let mut masks: Vec<Arc<Mask>> = (1..=7)
            .map(|name| {
                let shape = picture(name, Some(blob(2048, 2048, |_, _| 0)));
                mask(shape, false, None, exposure(50))
            })
            .collect();
        masks.push(mask(brush(points), false, None, exposure(-50)));
        masks
    };
    let first = MaskStage::new(&masks(2), 2048, 2048).expect("stage");
    assert_eq!(first.raster_bytes(), 8 * PLANE);
    // Drawing on would keep three planes, ten in all: the brush keeps its weights only.
    let second = first.update(&masks(3), 2048, 2048).expect("stage");
    assert_eq!(second.raster_bytes(), 8 * PLANE);
}
