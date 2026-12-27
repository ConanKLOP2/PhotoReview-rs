//! Rust-only (Develop): the spots of a look in its picture, and what the plane cache keeps of them and of the masks.

use std::sync::Arc;

use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Shape, Spot, SpotMode};
use pr_core::edit::recipe::EditRecipe;
use pr_core::sync::CancelToken;
use pr_imaging::develop::plane_cache::{PlaneCache, PlaneLease};
use pr_imaging::develop::render::{
    LookError, healed_base, render_look, render_look_cancellable, render_look_owned, render_look_shared,
};
use pr_imaging::develop::spot::{self, apply_spots};
use pr_imaging::develop::{Look, RenderScale};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

const WIDTH: i32 = 400;
const HEIGHT: i32 = 300;
const BYTES: i64 = 400 * 300 * 4;

fn source() -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(WIDTH, HEIGHT, PixelLayout::Bgr32).expect("allocate");
    for (at, byte) in buffer.bytes_mut().expect("bytes").iter_mut().enumerate() {
        *byte = u8::try_from((at * 7 + at / 1600 * 13) % 251).expect("a byte");
    }
    buffer
}

fn bytes(buffer: &PixelBuffer) -> Vec<u8> {
    buffer.bytes().expect("bytes").to_vec()
}

/// A clone of a disc of 12 pixels, from the right of the picture onto the point `x` of its left.
fn clone_to(x: i32) -> Spot {
    Spot {
        mode: SpotMode::Clone,
        target: Point { x, y: 50_000 },
        source: Point { x: 75_000, y: 30_000 },
        radius: 3_000,
        feather: 0,
        opacity: 100,
    }
}

fn recipe(masks: Vec<Arc<Mask>>, spots: Vec<Spot>) -> EditRecipe {
    EditRecipe {
        locals: Some(Arc::new(Locals {
            masks,
            spots,
            removals: Vec::new(),
        })),
        ..EditRecipe::default()
    }
}

fn spots_only() -> Look {
    Look::of(&recipe(Vec::new(), vec![clone_to(25_000)]))
}

fn spots_and_exposure(exposure: i32, x: i32) -> Look {
    Look::of(&EditRecipe {
        exposure,
        ..recipe(Vec::new(), vec![clone_to(x)])
    })
}

fn healed_by_hand(look: &Look) -> PixelBuffer {
    let mut healed = source();
    let spots: Vec<spot::Spot> = look.spots().iter().map(spot::Spot::from).collect();
    apply_spots(&mut healed, &spots, &CancelToken::none()).expect("apply");
    healed
}

fn rendered(source: &PixelBuffer, look: &Look) -> Vec<u8> {
    bytes(&render_look(source, look).expect("render").expect("an edited picture"))
}

#[test]
fn a_look_with_only_spots_heals_and_leaves_its_source_alone() {
    let source = source();
    let before = bytes(&source);
    let look = spots_only();

    assert!(!look.is_neutral());
    assert!(look.without_spots().is_neutral());
    let picture = rendered(&source, &look);

    assert_ne!(picture, before);
    assert_eq!(picture, bytes(&healed_by_hand(&look)));
    assert_eq!(bytes(&source), before);
}

#[test]
fn spots_come_before_noise_reduction_the_analyses_and_the_tone() {
    let mut recipe = EditRecipe {
        exposure: 40,
        ..recipe(Vec::new(), vec![clone_to(25_000)])
    };
    recipe.develop.presence.clarity = 60;
    recipe.develop.detail.noise_luminance = 50;
    let look = Look::of(&recipe);

    let expected = rendered(&healed_by_hand(&look), &look.without_spots());

    assert_eq!(rendered(&source(), &look), expected);
}

#[test]
fn an_owned_render_heals_in_place_only_a_picture_nothing_else_holds() {
    for look in [spots_only(), spots_and_exposure(30, 25_000)] {
        let expected = rendered(&source(), &look);
        let owned = |picture: Arc<PixelBuffer>| {
            render_look_owned(picture, &look, RenderScale::FULL, &CancelToken::none()).expect("render")
        };

        let alone = Arc::new(source());
        let (address, id) = (alone.address().expect("address"), alone.id());
        let in_place = owned(alone);
        assert_eq!(in_place.address().expect("address"), address);
        assert_ne!(in_place.id(), id, "other content, other id");
        assert_eq!(bytes(&in_place), expected);

        let shared = Arc::new(source());
        let copy = owned(Arc::clone(&shared));
        assert_eq!(bytes(&copy), expected);
        assert_eq!(bytes(&shared), bytes(&source()));
    }
}

#[test]
fn a_canceled_owned_render_of_spots_gives_no_picture() {
    let cancel = CancelToken::new();
    cancel.cancel();

    let result = render_look_owned(Arc::new(source()), &spots_only(), RenderScale::FULL, &cancel);

    assert_eq!(result.map(|picture| picture.id()), Err(LookError::Canceled));
}

#[test]
fn under_a_lease_the_healed_picture_is_kept_for_the_same_buffer_and_spots() {
    let source = source();
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let shown = |look: &Look| lease.run(|| rendered(&source, look));

    for exposure in [10, 20, 30] {
        let look = spots_and_exposure(exposure, 25_000);
        assert_eq!(shown(&look), rendered(&source, &look));
    }
    assert_eq!((cache.heals(), cache.healed_bytes()), (1, BYTES));
    let again = || {
        lease.run(|| {
            healed_base(&source, &spots_only(), &CancelToken::none())
                .expect("heal")
                .expect("a healed picture")
                .id()
        })
    };
    assert_eq!(again(), again());
    assert_eq!(cache.heals(), 1);
    assert_eq!(shown(&spots_only()), rendered(&source, &spots_only()));
    assert_eq!(cache.heals(), 1);

    // Other spots, then another buffer.
    shown(&spots_and_exposure(10, 40_000));
    assert_eq!(cache.heals(), 2);
    let other = self::source();
    lease.run(|| rendered(&other, &spots_and_exposure(10, 40_000)));
    assert_eq!((cache.heals(), cache.healed_bytes()), (3, 2 * BYTES));

    cache.clear();
    assert_eq!(cache.healed_bytes(), 0);
    shown(&spots_only());
    assert_eq!(
        (cache.heals(), cache.healed_bytes()),
        (3, 0),
        "a lease of before keeps nothing"
    );
}

#[test]
fn under_a_lease_a_look_with_only_spots_is_given_as_the_kept_picture_itself() {
    let source = source();
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let none = CancelToken::none();
    let shared = |look: &Look| {
        render_look_shared(&source, look, RenderScale::FULL, &none)
            .expect("render")
            .expect("an edited picture")
    };
    let own = |look: &Look| {
        render_look_cancellable(&source, look, RenderScale::FULL, &none)
            .expect("render")
            .expect("an edited picture")
    };
    let look = spots_only();

    let first = lease.run(|| shared(&look));
    let kept = lease
        .run(|| healed_base(&source, &look, &none))
        .expect("heal")
        .expect("a healed picture");
    assert!(Arc::ptr_eq(&first, &kept));
    assert!(Arc::ptr_eq(&lease.run(|| shared(&look)), &first));
    assert_eq!(cache.heals(), 1);

    let copy = lease.run(|| own(&look));
    assert_ne!(copy.id(), kept.id());
    assert_eq!(bytes(&copy), bytes(&first));
    assert_eq!(bytes(&own(&look)), bytes(&first));
    let unleased = shared(&look);
    assert!(!Arc::ptr_eq(&unleased, &first));
    assert_eq!(bytes(&unleased), bytes(&first));

    let before = bytes(&first);
    let exposed_look = spots_and_exposure(30, 25_000);
    let exposed = lease.run(|| shared(&exposed_look));
    assert!(!Arc::ptr_eq(&exposed, &first));
    assert_eq!(bytes(&exposed), bytes(&own(&exposed_look)));
    assert_ne!(bytes(&exposed), before);
    assert_eq!(bytes(&first), before);
    assert_eq!(cache.heals(), 1);

    let cancel = CancelToken::new();
    cancel.cancel();
    let canceled = lease.run(|| render_look_shared(&source, &look, RenderScale::FULL, &cancel));
    assert_eq!(
        canceled.map(|picture| picture.map(|picture| picture.id())),
        Err(LookError::Canceled)
    );
}

#[test]
fn the_healed_pictures_of_two_buffers_are_kept_together() {
    // The original and the preview a slider renders while the original is on screen.
    let (original, preview, third) = (source(), source(), source());
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let shown = |picture: &PixelBuffer, look: &Look| lease.run(|| rendered(picture, look));
    let look = spots_only();

    shown(&original, &look);
    shown(&preview, &look);
    shown(&original, &look);
    assert_eq!((cache.heals(), cache.healed_bytes()), (2, 2 * BYTES));

    // A third buffer takes the place of the one used longest ago.
    shown(&third, &look);
    shown(&original, &look);
    assert_eq!((cache.heals(), cache.healed_bytes()), (3, 2 * BYTES));
    shown(&preview, &look);
    assert_eq!(cache.heals(), 4);

    // Other spots free both.
    shown(&original, &spots_and_exposure(10, 40_000));
    assert_eq!((cache.heals(), cache.healed_bytes()), (5, BYTES));
}

fn mask(exposure: i32, x: i32) -> Arc<Mask> {
    Arc::new(Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: Point { x, y: 0 },
            to: Point { x: 100_000, y: 0 },
        },
        range: None,
        tone: MaskTone {
            exposure,
            ..MaskTone::default()
        },
    })
}

#[test]
fn under_a_lease_only_the_table_of_a_changed_mask_is_built_again() {
    let source = source();
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let check = |first: i32, x: i32, exposure: i32, tables: u64| {
        let look = Look::of(&EditRecipe {
            exposure,
            ..recipe(vec![mask(first, x), mask(-50, 0)], Vec::new())
        });
        assert_eq!(lease.run(|| rendered(&source, &look)), rendered(&source, &look));
        assert_eq!(cache.tables_built(), tables, "{first} {x} {exposure}");
    };

    check(50, 0, 0, 2);
    check(50, 0, 25, 2);
    check(50, 10_000, 25, 2);
    check(70, 10_000, 25, 3);
}

/// A spot of 12 pixels whose target and source overlap the ones of [`clone_to`] at 25 000.
fn over(mode: SpotMode, target: i32, source: i32) -> Spot {
    Spot {
        mode,
        target: Point { x: target, y: 52_000 },
        source: Point { x: source, y: 50_000 },
        radius: 3_000,
        feather: 25,
        opacity: 100,
    }
}

#[test]
fn spots_added_at_the_end_are_applied_to_the_kept_picture_with_the_same_bytes() {
    let source = source();
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let spots = [
        clone_to(25_000),
        over(SpotMode::Heal, 27_000, 25_500),
        over(SpotMode::Clone, 29_000, 26_000),
        over(SpotMode::Heal, 26_000, 28_000),
    ];
    let look = |count: usize| Look::of(&recipe(Vec::new(), spots[..count].to_vec()));

    // One spot at a time, then two at once.
    for (count, grown) in [(1, 0), (2, 1), (4, 2)] {
        let shown = lease.run(|| rendered(&source, &look(count)));
        assert_eq!(shown, rendered(&source, &look(count)), "{count}");
        assert_eq!(shown, bytes(&healed_by_hand(&look(count))), "{count}");
        assert_eq!(cache.grown_heals(), grown, "{count}");
    }
    assert_eq!(cache.heals(), 3);
    let (two, four) = (look(2), look(4));
    assert_eq!(four.healing().tail_of(&two.healing()), Some(&four.spots()[2..]));
    assert_eq!(two.healing().tail_of(&four.healing()), None);
}

#[test]
fn a_changed_or_removed_spot_heals_from_the_source() {
    let source = source();
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let second = over(SpotMode::Heal, 27_000, 25_500);
    let first = Look::of(&recipe(Vec::new(), vec![clone_to(25_000), second]));
    lease.run(|| rendered(&source, &first));

    // The first spot changed under a new one, then the last one taken back.
    let changed = vec![clone_to(26_000), second, over(SpotMode::Clone, 29_000, 26_000)];
    for spots in [changed, vec![clone_to(26_000), second]] {
        let look = Look::of(&recipe(Vec::new(), spots));
        assert_eq!(look.healing().tail_of(&first.healing()), None);
        assert_eq!(lease.run(|| rendered(&source, &look)), rendered(&source, &look));
    }
    assert_eq!((cache.heals(), cache.grown_heals()), (3, 0));
}

#[test]
fn a_spot_changed_again_and_again_keeps_the_picture_of_the_spots_before_it() {
    let source = source();
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let (first, second) = (clone_to(25_000), over(SpotMode::Heal, 27_000, 25_500));
    let held = |x: i32| over(SpotMode::Clone, x, 26_000);
    let check = |spots: &[Spot], heals: u64, grown: u64| {
        let look = Look::of(&recipe(Vec::new(), spots.to_vec()));
        let shown = lease.run(|| rendered(&source, &look));
        assert!(shown == bytes(&healed_by_hand(&look)), "{spots:?}");
        assert_eq!((cache.heals(), cache.grown_heals()), (heals, grown), "{spots:?}");
    };

    check(&[first, second, held(29_000)], 1, 0);
    // The first change makes the picture of the two spots before it; the next ones start from it.
    check(&[first, second, held(30_000)], 2, 0);
    check(&[first, second, held(31_000)], 3, 1);
    check(&[first, second, held(32_000)], 4, 2);
    assert_eq!(cache.healed_bytes(), 2 * BYTES, "never more than two pictures");
    // Taken back: the kept start is the picture.
    check(&[first, second], 4, 2);
    // An earlier spot changed: another start, then that one again.
    let moved = |x: i32| over(SpotMode::Heal, x, 25_500);
    check(&[first, moved(27_500), held(32_000)], 5, 2);
    check(&[first, moved(28_000), held(32_000)], 6, 3);
    check(&[first, moved(28_000), held(32_000), clone_to(30_000)], 7, 4);
    assert_eq!(cache.healed_bytes(), 2 * BYTES);
}

#[test]
fn a_reader_takes_the_kept_healed_pictures_and_changes_none() {
    let source = source();
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let none = CancelToken::none();
    let heal = |lease: &PlaneLease, look: &Look| {
        lease
            .run(|| healed_base(&source, look, &none))
            .expect("heal")
            .expect("a healed picture")
    };
    let spots = [clone_to(25_000), over(SpotMode::Heal, 27_000, 25_500)];
    let look = |spots: &[Spot]| Look::of(&recipe(Vec::new(), spots.to_vec()));
    let first = look(&spots);
    let kept = heal(&lease, &first);
    let counts = || (cache.heals(), cache.grown_heals(), cache.healed_bytes());
    let before = counts();
    let reader = cache.reader();

    assert!(Arc::ptr_eq(&heal(&reader, &first), &kept));

    // One more spot, a changed last one, fewer and others.
    let longer = look(&[spots[0], spots[1], over(SpotMode::Clone, 29_000, 26_000)]);
    let changed = look(&[spots[0], over(SpotMode::Heal, 28_000, 25_500)]);
    let fewer = look(&spots[..1]);
    let other = look(&[clone_to(40_000)]);
    for asked in [&longer, &changed, &fewer, &other] {
        let healed = heal(&reader, asked);
        assert!(!Arc::ptr_eq(&healed, &kept));
        assert_eq!(bytes(&healed), bytes(&healed_by_hand(asked)));
        assert_eq!(counts(), before);
    }
    assert!(Arc::ptr_eq(&heal(&lease, &first), &kept));
    assert_eq!(counts(), before);
    // The same look and the longer one; a lease counts no read.
    assert_eq!(cache.healed_reads(), 2);

    let stale = cache.reader();
    cache.clear();
    let again = heal(&cache.lease(), &first);
    let healed = heal(&stale, &first);
    assert!(!Arc::ptr_eq(&healed, &again));
    assert_eq!(bytes(&healed), bytes(&healed_by_hand(&first)));
    assert_eq!(cache.healed_reads(), 2);
}

#[test]
fn a_reader_does_not_change_which_buffer_is_evicted_next() {
    let (oldest, newest, third) = (source(), source(), source());
    let cache = Arc::new(PlaneCache::default());
    let lease = cache.lease();
    let shown = |picture: &PixelBuffer| lease.run(|| rendered(picture, &spots_only()));

    shown(&oldest);
    shown(&newest);
    cache
        .reader()
        .run(|| healed_base(&oldest, &spots_only(), &CancelToken::none()))
        .expect("heal");
    shown(&third);
    shown(&newest);
    assert_eq!(cache.heals(), 3, "the buffer read is still the one used longest ago");
    shown(&oldest);
    assert_eq!(cache.heals(), 4);
}
