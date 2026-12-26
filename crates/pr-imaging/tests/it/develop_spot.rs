//! Rust-only (Develop): round spots are cloned and healed, and a source is chosen for them.

use pr_core::sync::CancelToken;
use pr_imaging::develop::render::LookError;
use pr_imaging::develop::spot::{
    MAX_SPOTS, RADIUS_MAX, Spot, SpotMode, SpotPoint, apply_spots, find_source, find_source_avoiding,
};
use pr_imaging::pixels::{PixelBuffer, PixelBufferError, PixelLayout};

/// Size of the test photo: with the largest radius a spot has a radius of 12 pixels.
const WIDTH: i32 = 400;
const HEIGHT: i32 = 300;
const RADIUS: f64 = 12.0;

type Pixel = [u8; 4];

fn image_of(width: i32, height: i32, layout: PixelLayout, pixel: impl Fn(i32, i32) -> Pixel) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(width, height, layout).expect("allocate");
    for y in 0..height {
        let row = buffer.get_row_mut(y).expect("row");
        for (x, to) in (0..).zip(row.chunks_exact_mut(4)) {
            to.copy_from_slice(&pixel(x, y));
        }
    }
    buffer
}

fn image(pixel: impl Fn(i32, i32) -> Pixel) -> PixelBuffer {
    image_of(WIDTH, HEIGHT, PixelLayout::Bgr32, pixel)
}

fn grey(value: i32) -> Pixel {
    let value = u8::try_from(value.clamp(0, 255)).expect("a byte");
    [value, value, value, 255]
}

fn noise(x: i32, y: i32) -> Pixel {
    let byte = |value: i32| u8::try_from(value.rem_euclid(251)).expect("a byte");
    [byte(x * 31 + y * 17), byte(x * 7 + y * 41), byte(x * y), 255]
}

fn pixel(buffer: &PixelBuffer, x: i32, y: i32) -> Pixel {
    let row = buffer.get_row(y).expect("row");
    let start = usize::try_from(x).expect("column") * 4;
    row[start..start + 4].try_into().expect("a pixel")
}

fn distance((x, y): (i32, i32), (cx, cy): (i32, i32)) -> f64 {
    f64::from(x - cx).hypot(f64::from(y - cy))
}

fn point(buffer: &PixelBuffer, (x, y): (i32, i32)) -> SpotPoint {
    SpotPoint::at_pixel(x.into(), y.into(), buffer.width(), buffer.height())
}

fn spot(buffer: &PixelBuffer, mode: SpotMode, target: (i32, i32), source: (i32, i32)) -> Spot {
    Spot {
        radius: RADIUS_MAX,
        ..Spot::new(mode, point(buffer, target), point(buffer, source))
    }
}

fn apply(buffer: &mut PixelBuffer, spots: &[Spot]) {
    apply_spots(buffer, spots, &CancelToken::none()).expect("apply");
}

/// Every pixel of `buffer` is within `tolerance` levels of `expected` in every colour.
fn assert_near(buffer: &PixelBuffer, tolerance: u8, expected: impl Fn(i32, i32) -> Pixel) {
    for y in 0..buffer.height() {
        for x in 0..buffer.width() {
            let (found, wanted) = (pixel(buffer, x, y), expected(x, y));
            let near = found
                .iter()
                .zip(wanted)
                .take(3)
                .all(|(&a, b)| a.abs_diff(b) <= tolerance);
            assert!(near, "at {x},{y}: {found:?}, expected {wanted:?}");
        }
    }
}

#[test]
fn a_point_names_the_middle_of_its_pixel() {
    assert_eq!(
        SpotPoint::at_pixel(200, 180, 400, 300),
        SpotPoint { x: 50_125, y: 60_167 }
    );
}

#[test]
fn a_clone_copies_the_source_bytes_in_its_core_and_nothing_outside_its_disc() {
    let (target, source) = ((100, 100), (250, 180));
    let mut photo = image(noise);
    let clone = spot(&photo, SpotMode::Clone, target, source);

    apply(&mut photo, &[clone]);

    // Feather 25: the core ends at 9 pixels.
    for y in 0..HEIGHT {
        for x in 0..WIDTH {
            let far = distance((x, y), target);
            if far <= RADIUS * 0.75 {
                assert_eq!(pixel(&photo, x, y), noise(x + 150, y + 80), "core at {x},{y}");
            } else if far >= RADIUS {
                assert_eq!(pixel(&photo, x, y), noise(x, y), "outside at {x},{y}");
            }
        }
    }
}

#[test]
fn the_feather_and_the_opacity_blend_the_source_in() {
    let photo = || image(|x, _| grey(if x < 200 { 100 } else { 200 }));
    let mut feathered = photo();
    let soft = Spot {
        feather: 100,
        ..spot(&feathered, SpotMode::Clone, (100, 100), (300, 100))
    };
    apply(&mut feathered, &[soft]);
    let along: Vec<u8> = (100..=112).map(|x| pixel(&feathered, x, 100)[0]).collect();
    assert_eq!((along[0], along[6], along[12]), (200, 150, 100));
    assert!(along.windows(2).all(|pair| pair[0] >= pair[1]), "{along:?}");

    let mut thin = photo();
    let half = Spot {
        opacity: 50,
        ..spot(&thin, SpotMode::Clone, (100, 100), (300, 100))
    };
    apply(&mut thin, &[half]);
    assert_eq!(pixel(&thin, 100, 100), grey(150));
}

#[test]
fn a_dark_dot_on_flat_grey_heals_flat() {
    let target = (100, 100);
    let mut photo = image(|x, y| grey(if distance((x, y), target) <= 5.0 { 10 } else { 120 }));
    let heal = spot(&photo, SpotMode::Heal, target, (160, 130));

    apply(&mut photo, &[heal]);

    assert_near(&photo, 1, |_, _| grey(120));
}

#[test]
fn a_dot_on_a_ramp_heals_within_one_level_up_to_the_rim() {
    let target = (200, 150);
    let ramp = |x: i32, _: i32| grey(x / 2);
    let mut photo = image(|x, y| {
        if distance((x, y), target) <= 4.0 {
            grey(0)
        } else {
            ramp(x, y)
        }
    });
    let heal = spot(&photo, SpotMode::Heal, target, (140, 90));

    apply(&mut photo, &[heal]);

    assert_near(&photo, 1, ramp);
}

#[test]
fn a_heal_follows_surroundings_that_the_source_does_not_have() {
    // Flat source, sloped target: the correction itself has to be the slope.
    let scene = |x: i32, _: i32| grey(if x < 200 { 90 } else { x - 140 });
    for feather in [0, 25] {
        let mut photo = image(scene);
        let heal = Spot {
            feather,
            ..spot(&photo, SpotMode::Heal, (300, 150), (100, 150))
        };

        apply(&mut photo, &[heal]);

        assert_near(&photo, 1, scene);
    }
}

#[test]
fn spots_in_the_corners_heal_flat() {
    let corners = [(0, 0), (WIDTH - 1, 0), (0, HEIGHT - 1), (WIDTH - 1, HEIGHT - 1)];
    let dotted = |x: i32, y: i32| {
        let dirty = corners.iter().any(|&corner| distance((x, y), corner) <= 4.0);
        grey(if dirty { 10 } else { 120 })
    };
    let mut photo = image(dotted);
    let spots = corners.map(|corner| spot(&photo, SpotMode::Heal, corner, (200, 150)));

    apply(&mut photo, &spots);

    assert_near(&photo, 1, |_, _| grey(120));
}

#[test]
fn a_large_spot_averages_boxes_of_border_pixels() {
    // A radius of 48 pixels, so every border sample is the mean of a box of 3 x 3. The source is flat, the target sloped.
    let scene = |x: i32, _: i32| grey(if x < 800 { 90 } else { x - 1040 });
    let mut photo = image_of(1600, 1200, PixelLayout::Bgr32, scene);
    let heal = spot(&photo, SpotMode::Heal, (1200, 600), (400, 600));

    apply(&mut photo, &[heal]);

    assert_near(&photo, 1, scene);
}

#[test]
fn a_border_box_at_the_edge_of_the_photo_reads_target_and_source_at_the_same_places() {
    // Left of the source column, below the target, the photo is bright. No pixel of the target disc has its source there,
    // so only a box that reaches over the left edge could see it.
    let scene = |x: i32, y: i32| grey(if x < 200 && y >= 600 { 250 } else { 100 });
    let mut photo = image_of(1600, 1200, PixelLayout::Bgr32, scene);
    let heal = spot(&photo, SpotMode::Heal, (0, 300), (200, 900));

    apply(&mut photo, &[heal]);

    assert_near(&photo, 1, scene);
}

#[test]
fn values_outside_their_range_are_clamped_before_use() {
    let photo = || image(noise);
    let points = photo();
    let base = spot(&points, SpotMode::Clone, (100, 100), (250, 180));
    for (feather, opacity, kept_feather, kept_opacity) in [(-5, 1000, 0, 100), (500, -7, 100, 1)] {
        let wild = Spot {
            radius: i32::MAX,
            feather,
            opacity,
            ..base
        };
        let kept = Spot {
            radius: RADIUS_MAX,
            feather: kept_feather,
            opacity: kept_opacity,
            ..base
        };
        assert_eq!(wild.clamped(), kept);

        let (mut raw, mut clamped) = (photo(), photo());
        apply(&mut raw, &[wild]);
        apply(&mut clamped, &[kept]);

        assert_near(&raw, 0, |x, y| pixel(&clamped, x, y));
    }

    let across = image(|x, _| grey(x / 2));
    assert_eq!(
        find_source(&across, point(&across, (200, 150)), i32::MAX),
        Ok(Some(point(&across, (200, 180))))
    );
}

#[test]
fn a_later_spot_reads_the_result_of_an_earlier_one() {
    let mut photo = image(noise);
    let first = spot(&photo, SpotMode::Clone, (100, 100), (300, 200));
    let second = spot(&photo, SpotMode::Clone, (100, 200), (100, 100));

    apply(&mut photo, &[first, second]);

    assert_eq!(pixel(&photo, 100, 200), noise(300, 200));
}

#[test]
fn a_source_that_overlaps_the_target_is_read_before_it_is_written() {
    let mut photo = image(noise);
    let shifted = spot(&photo, SpotMode::Clone, (100, 100), (96, 100));

    apply(&mut photo, &[shifted]);

    for x in 92..=108 {
        assert_eq!(pixel(&photo, x, 100), noise(x - 4, 100), "at {x}");
    }
}

#[test]
fn a_spot_larger_than_a_tiny_image_stays_inside_it() {
    for (width, height) in [(1, 1), (2, 1), (1, 3), (3, 2)] {
        let flat = |_: i32, _: i32| grey(77);
        let mut photo = image_of(width, height, PixelLayout::Bgr32, flat);
        for mode in [SpotMode::Heal, SpotMode::Clone] {
            let over = spot(&photo, mode, (0, 0), (width - 1, height - 1));
            apply(&mut photo, &[over]);
        }

        assert_near(&photo, 0, flat);
        assert_eq!(find_source(&photo, point(&photo, (0, 0)), RADIUS_MAX), Ok(None));
    }
}

#[test]
fn a_spot_outside_the_photo_changes_nothing() {
    let mut photo = image(noise);
    let outside = Spot::new(
        SpotMode::Heal,
        SpotPoint { x: -50_000, y: 200_000 },
        point(&photo, (100, 100)),
    );

    apply(&mut photo, &[outside; MAX_SPOTS]);

    assert_near(&photo, 0, noise);
}

#[test]
fn a_healed_premultiplied_colour_stays_within_its_alpha() {
    // The source is much brighter than its surroundings, so the correction pushes the colour up.
    let scene = |x: i32, y: i32| {
        if distance((x, y), (300, 150)) <= 5.0 {
            [200, 200, 200, 200]
        } else {
            let value = if x < 200 { 200 } else { 0 };
            [value, value, value, 200]
        }
    };
    let mut photo = image_of(WIDTH, HEIGHT, PixelLayout::Pbgra32, scene);
    let heal = spot(&photo, SpotMode::Heal, (100, 150), (300, 150));

    apply(&mut photo, &[heal]);

    assert_eq!(pixel(&photo, 100, 150), [200, 200, 200, 200]);
}

#[test]
fn a_canceled_or_disposed_image_gives_an_error() {
    let cancel = CancelToken::new();
    cancel.cancel();
    let mut photo = image(noise);
    let clone = spot(&photo, SpotMode::Clone, (100, 100), (300, 200));
    assert_eq!(apply_spots(&mut photo, &[clone], &cancel), Err(LookError::Canceled));
    assert_near(&photo, 0, noise);

    photo.dispose();
    let disposed = Err(LookError::Pixels(PixelBufferError::Disposed));
    assert_eq!(apply_spots(&mut photo, &[clone], &CancelToken::none()), disposed);
    assert_eq!(
        find_source(&photo, clone.target, RADIUS_MAX),
        Err(PixelBufferError::Disposed)
    );
}

#[test]
fn the_source_whose_surroundings_match_is_chosen() {
    let found = |photo: &PixelBuffer, target| find_source(photo, point(photo, target), RADIUS_MAX).expect("search");

    // Only straight up or down has the same colours; the first of them, at 2.5 radii, is below.
    let across = image(|x, _| grey(x / 2));
    assert_eq!(found(&across, (200, 150)), Some(point(&across, (200, 180))));

    // Only straight left or right; the first of them is to the right.
    let down = image(|_, y| grey(y / 2));
    assert_eq!(found(&down, (200, 150)), Some(point(&down, (230, 150))));

    // In a corner the candidate still lies wholly inside the photo.
    assert_eq!(found(&across, (0, 0)), Some(point(&across, (15, 36))));
}

#[test]
fn a_candidate_that_holds_another_blemish_loses() {
    // Both dots are 5 pixels wide; the second lies in the middle of the first candidate, whose ring is clean.
    let photo = image(|x, y| {
        let dirty = distance((x, y), (200, 150)) <= 5.0 || distance((x, y), (230, 150)) <= 5.0;
        grey(if dirty { 10 } else { 120 })
    });

    let found = find_source(&photo, point(&photo, (200, 150)), RADIUS_MAX);

    // The next candidate's ring reaches the second dot; the one at 45 degrees is clean.
    assert_eq!(found, Ok(Some(point(&photo, (221, 171)))));
}

#[test]
fn flat_and_evenly_sloped_surroundings_keep_the_order_of_the_candidates() {
    let found = |photo: &PixelBuffer| find_source(photo, point(photo, (200, 150)), RADIUS_MAX).expect("search");

    let flat = image(|_, _| grey(120));
    assert_eq!(found(&flat), Some(point(&flat, (230, 150))));

    let sloped = image(|x, y| grey((x + y) / 3));
    assert_eq!(found(&sloped), Some(point(&sloped, (179, 171))));
}

#[test]
fn an_edge_or_a_highlight_under_the_target_is_followed() {
    let found = |photo: &PixelBuffer| find_source(photo, point(photo, (200, 150)), RADIUS_MAX).expect("search");

    // Along the edge, 5 pixels below the click: a source wholly on one side would erase it.
    let edge = image(|_, y| grey(if y < 155 { 60 } else { 180 }));
    assert_eq!(found(&edge), Some(point(&edge, (230, 150))));

    let band = image(|_, y| grey(120 + (60.0 * (-(f64::from(y - 150) / 16.0).powi(2)).exp()).round() as i32));
    assert_eq!(found(&band), Some(point(&band, (230, 150))));
}

#[test]
fn a_candidate_that_overlaps_a_disc_to_avoid_is_skipped() {
    let photo = image(|_, _| grey(120));
    let target = point(&photo, (200, 150));
    let search = |avoid: &[(SpotPoint, i32)]| find_source_avoiding(&photo, target, RADIUS_MAX, avoid).expect("search");

    assert_eq!(search(&[]), Some(point(&photo, (230, 150))));
    // The first three candidates come within two radii of the avoided centre.
    assert_eq!(
        search(&[(point(&photo, (230, 150)), RADIUS_MAX)]),
        Some(point(&photo, (211, 178)))
    );

    // A disc on every candidate.
    let mut everywhere = Vec::new();
    for far in [2.5, 3.25, 4.0] {
        for direction in 0..16 {
            let angle = std::f64::consts::TAU * f64::from(direction) / 16.0;
            let place = |middle: i32, part: f64| middle + (far * RADIUS * part).round() as i32;
            everywhere.push((
                point(&photo, (place(200, angle.cos()), place(150, angle.sin()))),
                RADIUS_MAX,
            ));
        }
    }
    assert_eq!(search(&everywhere), None);
}
