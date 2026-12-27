//! Rust-only (Develop): the patches of removed objects in a look.

use std::sync::Arc;

use pr_core::abstractions::FileSystem;
use pr_core::edit::blob_store::{Blob, BlobKey, BlobKind, BlobShape, BlobStore};
use pr_core::edit::local::{Locals, Point, Removal, RemovalMade, Spot, SpotMode};
use pr_core::edit::local_store::{GetError, LocalStore};
use pr_core::edit::recipe::{EditRecipe, RawRecipe};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::sync::CancelToken;
use pr_imaging::develop::plane_cache::PlaneCache;
use pr_imaging::develop::raw_base::{make_base, sensor_values_only};
use pr_imaging::develop::render::{
    LookError, healed_base, render_look, render_look_cancellable, render_look_owned, render_look_shared,
};
use pr_imaging::develop::spot::{self, apply_spots};
use pr_imaging::develop::{Look, RenderScale};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::raw_linear::LinearImage;
use pr_test_support::TempRoot;

const WIDTH: i32 = 400;
const HEIGHT: i32 = 300;
/// The patch of [`middle`], as large as its rectangle of the picture: one patch pixel is one picture pixel.
const LEFT: i32 = 40;
const TOP: i32 = 30;
const PATCH_WIDTH: u32 = 64;
const PATCH_HEIGHT: u32 = 60;
const COLOUR: [u8; 3] = [200, 100, 50];

fn picture(byte: impl Fn(usize) -> u8) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(WIDTH, HEIGHT, PixelLayout::Bgr32).expect("allocate");
    for (at, value) in buffer.bytes_mut().expect("bytes").iter_mut().enumerate() {
        *value = byte(at);
    }
    buffer
}

fn source() -> PixelBuffer {
    picture(|at| u8::try_from((at * 7 + at / 1600 * 13) % 251).expect("a byte"))
}

fn bytes(buffer: &PixelBuffer) -> Vec<u8> {
    buffer.bytes().expect("bytes").to_vec()
}

fn offset(x: i32, y: i32) -> usize {
    usize::try_from((y * WIDTH + x) * 4).expect("inside the picture")
}

/// The pixel `(x, y)` of `buffer` without its fourth byte.
fn colour_at(buffer: &PixelBuffer, x: i32, y: i32) -> [u8; 3] {
    let at = offset(x, y);
    let bytes = buffer.bytes().expect("bytes");
    [bytes[at], bytes[at + 1], bytes[at + 2]]
}

/// `buffer` with `COLOUR` in the pixels `xs` x `ys`.
fn filled(mut buffer: PixelBuffer, xs: std::ops::Range<i32>, ys: std::ops::Range<i32>) -> PixelBuffer {
    let data = buffer.bytes_mut().expect("bytes");
    for y in ys {
        for x in xs.clone() {
            let at = offset(x, y);
            data[at..at + 3].copy_from_slice(&COLOUR);
        }
    }
    buffer
}

fn blob(pixel: impl Fn(i32, i32) -> [u8; 4]) -> Arc<Blob> {
    sized_blob(PATCH_WIDTH, PATCH_HEIGHT, pixel)
}

fn sized_blob(width: u32, height: u32, pixel: impl Fn(i32, i32) -> [u8; 4]) -> Arc<Blob> {
    let mut pixels = Vec::new();
    for y in 0..i32::try_from(height).expect("a height") {
        for x in 0..i32::try_from(width).expect("a width") {
            pixels.extend_from_slice(&pixel(x, y));
        }
    }
    Arc::new(Blob {
        kind: BlobKind::Patch,
        shape: BlobShape {
            width,
            height,
            source_width: 400,
            source_height: 300,
        },
        pixels,
    })
}

/// The hole of a patch, in its own pixels.
fn in_hole(x: i32, y: i32) -> bool {
    (8..56).contains(&x) && (8..52).contains(&y)
}

/// `COLOUR` in the hole, nothing around it.
fn hole_patch() -> Arc<Blob> {
    let [blue, green, red] = COLOUR;
    blob(|x, y| {
        if in_hole(x, y) {
            [blue, green, red, 255]
        } else {
            [0, 0, 0, 0]
        }
    })
}

fn full_patch() -> Arc<Blob> {
    let [blue, green, red] = COLOUR;
    blob(|_, _| [blue, green, red, 255])
}

/// A removal whose 64 x 60 pixels of the 400 x 300 picture start at `(left, top)`; `top` is a multiple of 3.
fn removal(left: i32, top: i32, pixels: Arc<Blob>) -> Removal {
    let at = |x: i32, y: i32| Point {
        x: x * 250,
        y: y * 1_000 / 3,
    };
    Removal {
        on: true,
        strokes: Vec::new(),
        patch: BlobKey::parse(&"1".repeat(64)).expect("a key"),
        pixels: Some(pixels),
        area: (at(left, top), at(left + 64, top + 60)),
        opacity: 100,
        feather: 0,
        raw: RawRecipe::default(),
        made: RemovalMade::default(),
    }
}

fn middle() -> Removal {
    removal(LEFT, TOP, hole_patch())
}

/// What [`middle`] makes of `buffer`.
fn patched(buffer: PixelBuffer) -> PixelBuffer {
    filled(buffer, 48..96, 38..82)
}

/// A clone of a disc of 12 pixels from the middle of the hole of [`middle`].
fn spot_from_the_hole() -> Spot {
    Spot {
        mode: SpotMode::Clone,
        target: Point { x: 75_000, y: 66_667 },
        source: Point { x: 18_000, y: 20_000 },
        radius: 3_000,
        feather: 0,
        opacity: 100,
    }
}

fn recipe(removals: Vec<Removal>, spots: Vec<Spot>) -> EditRecipe {
    EditRecipe {
        locals: Some(Arc::new(Locals {
            masks: Vec::new(),
            spots,
            removals: removals.into_iter().map(Arc::new).collect(),
        })),
        ..EditRecipe::default()
    }
}

fn look(removals: Vec<Removal>) -> Look {
    Look::of(&recipe(removals, Vec::new()))
}

fn rendered(source: &PixelBuffer, look: &Look) -> PixelBuffer {
    render_look(source, look).expect("render").expect("an edited picture")
}

#[test]
fn a_patch_is_drawn_where_it_has_alpha_and_nothing_else_changes() {
    let source = source();

    let picture = rendered(&source, &look(vec![middle()]));

    assert_eq!(bytes(&picture), bytes(&patched(self::source())));
    assert_eq!(bytes(&source), bytes(&self::source()));
}

#[test]
fn a_spot_on_top_of_a_patch_reads_the_patched_picture() {
    let look = Look::of(&recipe(vec![middle()], vec![spot_from_the_hole()]));
    let mut expected = patched(source());
    let spots: Vec<spot::Spot> = look.spots().iter().map(spot::Spot::from).collect();
    apply_spots(&mut expected, &spots, &CancelToken::none()).expect("apply");

    assert_eq!(colour_at(&expected, 300, 200), COLOUR);
    assert_eq!(bytes(&rendered(&source(), &look)), bytes(&expected));
    let healed = healed_base(&source(), &look, &CancelToken::none())
        .expect("heal")
        .expect("a healed picture");
    assert_eq!(bytes(&healed), bytes(&expected));
}

#[test]
fn a_spot_added_after_a_patch_is_applied_to_the_kept_picture() {
    let source = source();
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let second = Spot {
        target: Point { x: 50_000, y: 33_333 },
        source: Point { x: 75_000, y: 66_667 },
        ..spot_from_the_hole()
    };
    let one = Look::of(&recipe(vec![middle()], vec![spot_from_the_hole()]));
    let two = Look::of(&recipe(vec![middle()], vec![spot_from_the_hole(), second]));
    lease.run(|| rendered(&source, &one));

    let grown = lease.run(|| rendered(&source, &two));

    assert_eq!(bytes(&grown), bytes(&rendered(&source, &two)));
    assert_eq!((cache.heals(), cache.grown_heals()), (2, 1));
}

#[test]
fn the_view_and_the_export_draw_the_same_patch() {
    let look = Look::of(&EditRecipe {
        exposure: 30,
        ..recipe(vec![middle()], Vec::new())
    });
    let expected = bytes(&rendered(&source(), &look));
    let cancel = CancelToken::none();
    let lease = Arc::new(PlaneCache::default()).lease();
    let view = lease.run(|| {
        render_look_cancellable(&source(), &look, RenderScale::FULL, &cancel)
            .expect("render")
            .expect("an edited picture")
    });
    let owned = |picture: Arc<PixelBuffer>| {
        bytes(&render_look_owned(picture, &look, RenderScale::FULL, &cancel).expect("render"))
    };
    let shared = Arc::new(source());

    assert_eq!(bytes(&view), expected);
    assert_eq!(owned(Arc::new(source())), expected);
    assert_eq!(owned(Arc::clone(&shared)), expected);
    assert_eq!(bytes(&shared), bytes(&source()));
}

#[test]
fn a_canceled_render_of_a_removal_gives_no_picture() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let look = look(vec![middle()]);

    let owned = render_look_owned(Arc::new(source()), &look, RenderScale::FULL, &cancel);
    let borrowed = render_look_cancellable(&source(), &look, RenderScale::FULL, &cancel);
    let healed = healed_base(&source(), &look, &cancel);

    assert_eq!(owned.map(|picture| picture.id()), Err(LookError::Canceled));
    assert!(matches!(borrowed, Err(LookError::Canceled)));
    assert!(matches!(healed, Err(LookError::Canceled)));
}

#[test]
fn patches_past_the_corners_are_cut_at_the_picture() {
    let look = look(vec![removal(-32, -30, full_patch()), removal(368, 270, full_patch())]);
    let expected = filled(filled(source(), 0..32, 0..30), 368..400, 270..300);

    assert_eq!(bytes(&rendered(&source(), &look)), bytes(&expected));
}

#[test]
fn opacity_and_feather_blend_the_patch() {
    let grey = picture(|at| if at % 4 == 3 { 255 } else { 100 });
    let patch = || blob(|x, y| [200, 200, 200, if in_hole(x, y) { 255 } else { 0 }]);
    let shown = |opacity: i32, feather: i32| {
        let removal = Removal {
            opacity,
            feather,
            ..removal(LEFT, TOP, patch())
        };
        rendered(&grey, &look(vec![removal]))
    };

    let half = shown(50, 0);
    assert_eq!(colour_at(&half, 72, 60), [150; 3]);
    assert_eq!(colour_at(&half, 48, 60), [150; 3]);
    // A ramp of 16 steps: half of 50 percent of half the shorter side of 60, and one.
    let soft = shown(100, 50);
    assert_eq!(colour_at(&soft, 48, 60), [106; 3]);
    assert_eq!(colour_at(&soft, 49, 60), [113; 3]);
    assert_eq!(colour_at(&soft, 72, 60), [200; 3]);
    assert_eq!(colour_at(&soft, 47, 60), [100; 3]);
}

#[test]
fn feather_does_not_fade_towards_the_border_of_the_picture() {
    let grey = picture(|at| if at % 4 == 3 { 255 } else { 100 });
    let patch = blob(|_, _| [200, 200, 200, 255]);
    let removal = Removal {
        feather: 90,
        ..removal(-32, -30, patch)
    };

    let picture = rendered(&grey, &look(vec![removal]));

    assert_eq!(colour_at(&picture, 0, 0), [200; 3]);
    assert_eq!(colour_at(&picture, 31, 29), [104; 3]);
}

/// A sensor picture whose light rises to the right and downwards and stays below half of white.
fn sensor() -> LinearImage {
    let mut rgb = Vec::new();
    for y in 0..300_u16 {
        for x in 0..400_u16 {
            let value = 6_000 + x * 30 + y * 20;
            rgb.extend_from_slice(&[value, (u32::from(value) * 3 / 4) as u16, value / 2]);
        }
    }
    LinearImage {
        width: WIDTH,
        height: HEIGHT,
        rgb,
        scale: 1.0,
    }
}

/// The largest difference from the developed picture of `now` after a patch holding that of `then`, made for
/// `made_for`, is drawn over it.
fn farthest_from_developed(then: RawRecipe, made_for: RawRecipe, now: RawRecipe) -> Option<u8> {
    let base = |raw: &RawRecipe| make_base(&sensor(), raw, i64::MAX).expect("base");
    let (before, after) = (base(&then), base(&now));
    let patch = blob(|x, y| {
        let [blue, green, red] = colour_at(&before, LEFT + x, TOP + y);
        [blue, green, red, if in_hole(x, y) { 255 } else { 0 }]
    });
    let removal = Removal {
        raw: made_for,
        ..removal(LEFT, TOP, patch)
    };
    let look = Look::of(&EditRecipe {
        raw: now,
        ..recipe(vec![removal], Vec::new())
    });
    let picture = rendered(&after, &look);
    let pairs = bytes(&picture).into_iter().zip(bytes(&after));
    pairs.map(|(drawn, developed)| drawn.abs_diff(developed)).max()
}

#[test]
fn a_patch_follows_a_raw_exposure_moved_by_one_ev() {
    let raw = |exposure: i32| RawRecipe {
        source: 1,
        exposure,
        ..RawRecipe::default()
    };

    let followed = farthest_from_developed(raw(0), raw(0), raw(100));
    assert!(followed <= Some(2), "{followed:?}");
    // Without the gain the hole stays as dark as it was.
    let kept = farthest_from_developed(raw(0), raw(100), raw(100));
    assert!(kept > Some(20), "{kept:?}");
}

#[test]
fn a_patch_follows_a_raw_white_balance_with_a_gain_per_channel() {
    let raw = |temperature: i32, tint: i32| RawRecipe {
        source: 1,
        temperature,
        tint,
        ..RawRecipe::default()
    };

    // One gain for all channels would leave 10, the gains in the wrong order 23.
    let followed = farthest_from_developed(raw(0, 0), raw(0, 0), raw(60, 40));
    assert!(followed <= Some(2), "{followed:?}");
    let kept = farthest_from_developed(raw(0, 0), raw(60, 40), raw(60, 40));
    assert!(kept > Some(8), "{kept:?}");
}

#[test]
fn a_smaller_patch_is_stretched_into_its_rectangle() {
    let grey = picture(|at| if at % 4 == 3 { 255 } else { 100 });
    // Half as wide and twice as high as its rectangle; the pixels without alpha are white and must give no colour.
    let patch = sized_blob(32, 120, |x, y| {
        if (4..28).contains(&x) && (16..104).contains(&y) {
            let byte = |value: i32| u8::try_from(value).expect("a byte");
            [byte(8 * x), byte(2 * y), 40, 255]
        } else {
            [255, 255, 255, 0]
        }
    });

    let picture = rendered(&grey, &look(vec![removal(LEFT, TOP, patch)]));

    for ((x, y), expected) in [
        ((47, 60), [83, 105, 85]),
        ((48, 60), [49, 116, 55]),
        ((49, 60), [34, 121, 40]),
        ((72, 60), [126, 121, 40]),
        ((95, 60), [187, 116, 55]),
        ((96, 60), [129, 105, 85]),
        ((97, 60), [100, 100, 100]),
        ((72, 37), [100, 100, 100]),
        ((72, 38), [126, 33, 40]),
        ((72, 81), [126, 205, 40]),
        ((72, 82), [100, 100, 100]),
    ] {
        assert_eq!(colour_at(&picture, x, y), expected, "({x}, {y})");
    }
}

#[test]
fn under_a_lease_the_healed_picture_is_kept_for_the_same_removals() {
    let source = source();
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let shown = |exposure: i32, opacity: i32, feather: i32| {
        let removal = Removal {
            opacity,
            feather,
            ..middle()
        };
        let look = Look::of(&EditRecipe {
            exposure,
            ..recipe(vec![removal], Vec::new())
        });
        lease.run(|| bytes(&rendered(&source, &look)))
    };

    shown(10, 100, 0);
    shown(20, 100, 0);
    assert_eq!(cache.heals(), 1);
    shown(20, 50, 0);
    assert_eq!(cache.heals(), 2);
    shown(20, 50, 30);
    assert_eq!(cache.heals(), 3);
    shown(30, 50, 30);
    assert_eq!(cache.heals(), 3);
}

#[test]
fn under_a_lease_a_look_with_only_a_removal_is_given_as_the_kept_picture_itself() {
    let source = source();
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let none = CancelToken::none();
    let look = look(vec![middle()]);
    let shared = || {
        lease
            .run(|| render_look_shared(&source, &look, RenderScale::FULL, &none))
            .expect("render")
            .expect("an edited picture")
    };

    let first = shared();
    let kept = lease
        .run(|| healed_base(&source, &look, &none))
        .expect("heal")
        .expect("a healed picture");

    assert!(Arc::ptr_eq(&first, &kept));
    assert!(Arc::ptr_eq(&shared(), &first));
    assert_eq!(cache.heals(), 1);
    assert_eq!(bytes(&first), bytes(&rendered(&source, &look)));
}

#[test]
fn only_a_removal_that_is_on_keeps_a_look_from_being_neutral() {
    let off = Removal { on: false, ..middle() };
    let on = look(vec![middle()]);
    let developed = |removals: Vec<Removal>| {
        Look::of(&EditRecipe {
            raw: RawRecipe {
                source: 1,
                exposure: 50,
                ..RawRecipe::default()
            },
            ..recipe(removals, Vec::new())
        })
    };

    assert!(look(vec![off.clone()]).is_neutral());
    assert!(!on.is_neutral());
    assert!(!on.healing().is_empty());
    assert!(on.without_spots().is_neutral());
    assert!(sensor_values_only(&developed(vec![off])));
    assert!(!sensor_values_only(&developed(vec![middle()])));
}

#[test]
fn a_missing_patch_gives_no_content_to_render() {
    let root = TempRoot::new("patch-missing");
    let files: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
    let locals_store = LocalStore::new(Arc::clone(&files), root.join("edit-locals"));
    let blobs = BlobStore::new(files, root.join("edit-blobs"));
    let patch = hole_patch();
    let stored = blobs.put(&patch).expect("put the patch");
    let removal = Removal {
        patch: stored,
        ..middle()
    };
    let locals = Locals {
        masks: Vec::new(),
        spots: Vec::new(),
        removals: vec![Arc::new(removal.clone())],
    };
    let key = locals_store.put_with(&blobs, &locals).expect("put");
    std::fs::remove_file(blobs.path(stored)).expect("remove the patch");

    assert!(matches!(locals_store.get_with(&blobs, key), Err(GetError::Missing)));
    // Content without its pixels, which the store never gives, draws nothing.
    let unloaded = look(vec![Removal {
        pixels: None,
        ..removal
    }]);
    assert!(unloaded.healing().is_empty());
    assert!(render_look(&source(), &unloaded).expect("render").is_none());
}
