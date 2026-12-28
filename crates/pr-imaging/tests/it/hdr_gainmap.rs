//! Rust-only: the gain plane of an HDR JPEG. All pictures are synthetic.

use std::sync::Arc;

use pr_core::edit::blob_store::{Blob, BlobKey, BlobKind, BlobShape};
use pr_core::edit::local::{Locals, Point, Removal, RemovalMade, Spot, SpotMode};
use pr_core::edit::recipe::{CROP_OFFSET_LIMIT, CROP_SIZE_FULL, CropRecipe, Geometry, LensRecipe, RawRecipe};
use pr_core::lens::{LensDatabase, PhotoLens};
use pr_core::sync::CancelToken;
use pr_imaging::develop::raw_base::SensorGains;
use pr_imaging::develop::{DatabaseProfile, LensProfile, Look, ToneRecipe};
use pr_imaging::hdr::gainmap::{DEFAULT_MAX_STOPS, GainError, GainPlane, finish, geometry_only, scene_gain};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::raw_linear::LinearImage;

const UNIT: SensorGains = SensorGains {
    exposure: 1.0,
    rgb: [1.0; 3],
};

/// White times 4 in the rectangle `left..right` x `top..bottom`, half of white elsewhere.
fn picture(width: i32, height: i32, light: (i32, i32, i32, i32)) -> LinearImage {
    let (left, top, right, bottom) = light;
    let mut rgb = Vec::new();
    for y in 0..height {
        for x in 0..width {
            let inside = (left..right).contains(&x) && (top..bottom).contains(&y);
            rgb.extend_from_slice(&[if inside { u16::MAX } else { 8_192 }; 3]);
        }
    }
    LinearImage {
        width,
        height,
        rgb,
        scale: 4.0,
    }
}

fn plane(image: &LinearImage) -> GainPlane {
    scene_gain(image, &UNIT, 0.0, DEFAULT_MAX_STOPS).expect("a plane")
}

fn shaped(plane: &GainPlane, look: &Look) -> GainPlane {
    plane.shaped(look, &CancelToken::none()).expect("shaped")
}

/// The places whose gain is near `value`.
fn places(plane: &GainPlane, value: f32) -> Vec<(i32, i32)> {
    let width = plane.width();
    (0..)
        .zip(plane.gains())
        .filter(|&(_, &gain)| (gain - value).abs() < 0.05)
        .map(|(at, _)| (at % width, at / width))
        .collect()
}

#[test]
fn known_gains_come_out_of_a_synthetic_picture() {
    let plane = plane(&picture(16, 8, (0, 0, 4, 4)));
    assert_eq!((plane.width(), plane.height()), (4, 2));
    assert_eq!(places(&plane, 4.0), [(0, 0)]);
    assert_eq!(places(&plane, 1.0).len(), 7);

    let map = finish(&plane);
    assert!((map.max_log2 - 2.0).abs() < 1e-4, "{}", map.max_log2);
    assert_eq!((map.width, map.height), (4, 2));
    assert_eq!(map.gray, [255, 0, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn the_tone_exposure_and_the_limit_count() {
    let image = picture(4, 4, (0, 0, 4, 4));
    let raised = scene_gain(&image, &UNIT, 0.5, DEFAULT_MAX_STOPS).expect("a plane");
    assert!((finish(&raised).max_log2 - 2.5).abs() < 1e-4);
    let cut = scene_gain(&image, &UNIT, 3.0, DEFAULT_MAX_STOPS).expect("a plane");
    assert!((finish(&cut).max_log2 - 3.0).abs() < 1e-4);
}

#[test]
fn no_highlight_above_white_gives_a_maximum_of_zero() {
    let map = finish(&plane(&picture(8, 8, (0, 0, 0, 0))));
    assert_eq!(map.max_log2, 0.0);
    assert_eq!(map.gray, [0; 4]);
}

#[test]
fn odd_and_single_pixel_sizes_round_up() {
    let one = plane(&picture(1, 1, (0, 0, 1, 1)));
    assert_eq!((one.width(), one.height()), (1, 1));
    assert_eq!(places(&one, 4.0), [(0, 0)]);
    let odd = plane(&picture(5, 7, (0, 0, 5, 7)));
    assert_eq!((odd.width(), odd.height()), (2, 2));
    assert_eq!(places(&odd, 4.0).len(), 4);
}

#[test]
fn data_that_does_not_fill_the_size_is_refused() {
    let mut image = picture(4, 4, (0, 0, 0, 0));
    image.rgb.pop();
    assert_eq!(scene_gain(&image, &UNIT, 0.0, DEFAULT_MAX_STOPS), Err(GainError::Size));
}

#[test]
fn a_quarter_turn_and_a_crop_keep_the_light_in_place() {
    let plane = plane(&picture(32, 16, (0, 0, 4, 4)));
    assert_eq!((plane.width(), plane.height()), (8, 4));

    let turned = shaped(
        &plane,
        &Look {
            geometry: Geometry {
                turns: 1,
                ..Geometry::default()
            },
            ..Look::default()
        },
    );
    assert_eq!((turned.width(), turned.height()), (4, 8));
    // Clockwise: the top left corner goes to the top right.
    assert_eq!(places(&turned, 4.0), [(3, 0)]);

    let crop = |offset: i32| Look {
        crop: Some(CropRecipe {
            ratio_width: 0,
            ratio_height: 0,
            size: CROP_SIZE_FULL / 2,
            offset_x: offset,
            offset_y: offset,
        }),
        ..Look::default()
    };
    let kept = shaped(&plane, &crop(-CROP_OFFSET_LIMIT));
    assert_eq!((kept.width(), kept.height()), (4, 2));
    assert_eq!(places(&kept, 4.0), [(0, 0)]);
    assert!(places(&shaped(&plane, &crop(CROP_OFFSET_LIMIT)), 4.0).is_empty());
}

#[test]
fn corner_light_and_tone_do_not_touch_the_plane() {
    let plane = plane(&picture(32, 32, (0, 0, 32, 32)));
    let look = Look {
        tone: ToneRecipe {
            exposure: -200,
            ..ToneRecipe::default()
        },
        lens: LensRecipe {
            falloff: -100,
            ..LensRecipe::default()
        },
        raw: RawRecipe {
            source: 1,
            profile: 1,
            ..RawRecipe::default()
        },
        profile: Some(Arc::new(LensProfile {
            warp: None,
            vignette: Some([-0.5, 0.0, 0.0, 0.0, 0.0]),
            vignette_after_warp: false,
        })),
        ..Look::default()
    };
    let only = geometry_only(&look);
    assert_eq!(only.tone, ToneRecipe::default());
    assert_eq!(only.lens, LensRecipe::default());
    assert_eq!(only.profile.as_deref().and_then(|profile| profile.vignette), None);
    assert_eq!(shaped(&plane, &look), plane);
    // Also through the renderer, which a turn makes it use.
    let turned = shaped(
        &plane,
        &Look {
            geometry: Geometry {
                turns: 2,
                ..Geometry::default()
            },
            ..look
        },
    );
    assert_eq!(places(&turned, 4.0).len(), 64);
}

/// A removal over `area` (in stored units, the same across and down) with a `side` x `side` patch that has alpha at
/// the pixels `covered`.
fn removal(area: (i32, i32), side: u32, covered: &[(u32, u32)], opacity: i32) -> Look {
    let mut pixels = Vec::new();
    for y in 0..side {
        for x in 0..side {
            let alpha = if covered.contains(&(x, y)) { u8::MAX } else { 0 };
            pixels.extend_from_slice(&[0, 0, 0, alpha]);
        }
    }
    let removal = Removal {
        on: true,
        strokes: Vec::new(),
        patch: BlobKey::parse(&"1".repeat(64)).expect("a key"),
        pixels: Some(Arc::new(Blob {
            kind: BlobKind::Patch,
            shape: BlobShape {
                width: side,
                height: side,
                source_width: 32,
                source_height: 32,
            },
            pixels,
        })),
        area: (Point { x: area.0, y: area.0 }, Point { x: area.1, y: area.1 }),
        opacity,
        feather: 0,
        raw: RawRecipe::default(),
        made: RemovalMade::default(),
    };
    Look {
        locals: Some(Arc::new(Locals {
            masks: Vec::new(),
            spots: Vec::new(),
            removals: vec![Arc::new(removal)],
        })),
        ..Look::default()
    }
}

#[test]
fn a_removed_light_leaves_the_gain_of_its_surroundings() {
    let plane = plane(&picture(32, 32, (8, 8, 16, 16)));
    assert_eq!(places(&plane, 4.0).len(), 4);
    let look = removal((25_000, 50_000), 1, &[(0, 0)], 100);
    assert_eq!(places(&shaped(&plane, &look), 1.0).len(), 64);
}

#[test]
fn a_light_in_the_area_of_a_removal_but_not_under_its_patch_keeps_its_gain() {
    let mut image = picture(32, 32, (8, 8, 16, 16));
    for y in 24..28 {
        image.rgb[(y * 32 + 24) * 3..(y * 32 + 28) * 3].fill(u16::MAX);
    }
    let plane = plane(&image);
    assert_eq!(places(&plane, 4.0).len(), 5);
    // The area is the whole picture; only the patch pixel over the first light has alpha.
    let look = removal((0, 100_000), 4, &[(1, 1)], 100);
    let filled = shaped(&plane, &look);
    assert_eq!(places(&filled, 4.0), [(6, 6)]);
    assert_eq!(places(&filled, 1.0).len(), 63);
    // Half the opacity leaves half of the object, and of its gain.
    let half = shaped(&plane, &removal((0, 100_000), 4, &[(1, 1)], 50));
    assert_eq!(places(&half, 2.5).len(), 4);
}

#[test]
fn separate_removed_parts_take_each_its_own_surroundings() {
    let plane = plane(&picture(32, 32, (0, 0, 16, 32)));
    assert_eq!(places(&plane, 4.0).len(), 32);
    // One dust spot in the light half, one in the dark half.
    let look = removal((0, 100_000), 8, &[(1, 1), (6, 6)], 100);
    assert_eq!(shaped(&plane, &look), plane);
}

#[test]
fn a_spot_moves_the_gain_with_the_pixels() {
    let plane = plane(&picture(32, 32, (8, 8, 12, 12)));
    assert_eq!(places(&plane, 4.0), [(2, 2)]);
    // Over the light, copied from a dark place.
    let look = Look {
        locals: Some(Arc::new(Locals {
            masks: Vec::new(),
            spots: vec![Spot {
                mode: SpotMode::Clone,
                target: Point { x: 31_250, y: 31_250 },
                source: Point { x: 81_250, y: 81_250 },
                radius: 3_000,
                feather: 0,
                opacity: 100,
            }],
            removals: Vec::new(),
        })),
        ..Look::default()
    };
    assert_eq!(places(&shaped(&plane, &look), 1.0).len(), 64);
}

#[test]
fn the_corner_light_of_the_lens_database_does_not_touch_the_plane() {
    let mut database = LensDatabase::default();
    database
        .add_document(
            r#"<lensdatabase><lens><maker>Acme</maker><model>Zoom</model><mount>Acme A</mount><cropfactor>1.5</cropfactor>
            <aspect-ratio>4:3</aspect-ratio><calibration>
            <vignetting model="pa" focal="20" aperture="4" distance="1000" k1="-0.3" k2="0" k3="0"/>
            </calibration></lens></lensdatabase>"#,
        )
        .expect("a readable document");
    let photo = PhotoLens {
        focal_length: Some(20.0),
        aperture: Some(4.0),
        ..PhotoLens::default()
    };
    let look = Look {
        lens: LensRecipe {
            database: 1,
            ..LensRecipe::default()
        },
        database: Some(DatabaseProfile(
            database.lenses()[0].profile(1.5, &photo).expect("a profile"),
        )),
        ..Look::default()
    };
    assert!(look.database_profile().is_some_and(|profile| profile.has_vignetting()));
    let only = geometry_only(&look);
    assert!(only.database_profile().is_some_and(|profile| !profile.has_vignetting()));

    let plane = plane(&picture(32, 32, (0, 0, 32, 32)));
    // A turn makes it use the renderer.
    let turned = shaped(
        &plane,
        &Look {
            geometry: Geometry {
                turns: 2,
                ..Geometry::default()
            },
            ..look
        },
    );
    assert_eq!(places(&turned, 4.0).len(), 64);
}

#[test]
fn a_watermark_has_no_gain_below_it() {
    let mut plane = plane(&picture(16, 16, (0, 0, 16, 16)));
    let mut overlay = PixelBuffer::allocate(2, 2, PixelLayout::Pbgra32).expect("an overlay");
    let bytes = overlay.bytes_mut().expect("bytes");
    bytes.fill(0);
    // One opaque pixel, at (1, 0) of the overlay: (9, 4) of the picture.
    bytes[7] = 255;
    plane.clear_under(&overlay, (8, 4), (16, 16)).expect("cleared");
    assert_eq!(places(&plane, 1.0), [(2, 1)]);
    assert_eq!(places(&plane, 4.0).len(), 15);
}
