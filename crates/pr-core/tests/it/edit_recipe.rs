//! The quick-edit recipe (`docs/LIGHTROOM-PLAN.md`, E1). Rust-only, no C# counterpart.

use std::sync::Arc;

use pr_core::edit::recipe::{
    CURVE_POINTS_MAX, ColorMix, CropRecipe, CropRect, Curves, DevelopTone, EXPOSURE_LIMIT, EditRecipe, Perspective,
    PointCurve, SLIDER_LIMIT, legacy_points,
};

fn crop(ratio_width: i32, ratio_height: i32, size: i32, offset_x: i32, offset_y: i32) -> CropRecipe {
    CropRecipe {
        ratio_width,
        ratio_height,
        size,
        offset_x,
        offset_y,
    }
}

#[test]
fn values_outside_the_range_are_clamped() {
    for (value, sign) in [(i32::MIN, -1), (i32::MAX, 1)] {
        let recipe = EditRecipe {
            exposure: value,
            temperature: value,
            tint: value,
            contrast: value,
            ..EditRecipe::default()
        }
        .clamped();
        assert_eq!(recipe.exposure, sign * EXPOSURE_LIMIT);
        assert_eq!(recipe.temperature, sign * SLIDER_LIMIT);
        assert_eq!(recipe.tint, sign * SLIDER_LIMIT);
        assert_eq!(recipe.contrast, sign * SLIDER_LIMIT);
    }
}

#[test]
fn a_colour_mix_value_is_clamped_before_it_is_narrowed() {
    assert_eq!((ColorMix::level(200), ColorMix::level(-200)), (100, -100));
    let mix = ColorMix {
        hue: [i8::MIN; 8],
        saturation: [i8::MAX; 8],
        luminance: [-100, -1, 0, 1, 99, 100, 101, -101],
    };
    let clamped = mix.clamped();
    assert_eq!(clamped.hue, [-100; 8]);
    assert_eq!(clamped.saturation, [100; 8]);
    assert_eq!(clamped.luminance, [-100, -1, 0, 1, 99, 100, 100, -100]);
}

#[test]
fn crop_values_outside_the_range_are_clamped() {
    assert_eq!(
        crop(i32::MAX, 2, i32::MAX, i32::MIN, i32::MAX).normalized(),
        Some(crop(10_000, 2, 1000, -1000, 1000))
    );
    assert_eq!(crop(3, 2, -5, 0, 0).normalized(), Some(crop(3, 2, 1, 0, 0)));
}

#[test]
fn a_ratio_without_one_term_is_the_photos_own() {
    assert_eq!(crop(0, 5, 500, 7, -7).normalized(), Some(crop(0, 0, 500, 7, -7)));
    assert_eq!(crop(5, -1, 500, 0, 0).normalized(), Some(crop(0, 0, 500, 0, 0)));
}

#[test]
fn the_photos_own_ratio_at_full_size_is_no_crop_wherever_it_is_placed() {
    assert_eq!(crop(0, 0, 1000, 500, -500).normalized(), None);
    assert_eq!(crop(0, 4, 2000, 0, 0).normalized(), None);
    // A chosen ratio stays: whether it cuts anything depends on the photo.
    assert_eq!(crop(3, 2, 1000, 0, 0).normalized(), Some(crop(3, 2, 1000, 0, 0)));
}

#[test]
fn neutral_recipe_is_the_default_after_clamping() {
    assert!(EditRecipe::default().is_neutral());
    let full = EditRecipe {
        crop: Some(CropRecipe::default()),
        ..EditRecipe::default()
    };
    assert!(full.is_neutral());
    for recipe in [
        EditRecipe {
            exposure: 1,
            ..EditRecipe::default()
        },
        EditRecipe {
            tint: -1,
            ..EditRecipe::default()
        },
        EditRecipe {
            crop: Some(crop(0, 0, 999, 0, 0)),
            ..EditRecipe::default()
        },
    ] {
        assert!(!recipe.is_neutral(), "{recipe:?}");
    }
}

/// Every edge of `kept` is where `wanted` has it, up to a thousandth of the side and the rounding to pixels.
fn assert_near(kept: CropRect, wanted: CropRect, (width, height): (i32, i32)) {
    let near = |a: i32, b: i32, side: i32| (a - b).abs() <= side / 1000 + 2;
    assert!(
        near(kept.x, wanted.x, width)
            && near(kept.x + kept.width, wanted.x + wanted.width, width)
            && near(kept.y, wanted.y, height)
            && near(kept.y + kept.height, wanted.y + wanted.height, height),
        "{width}x{height}: {kept:?} for {wanted:?}"
    );
}

#[test]
fn a_rectangle_becomes_the_crop_that_keeps_it() {
    // Both orientations, a panorama and a small photo.
    for size in [(6000, 4000), (4000, 6000), (12000, 1500), (301, 200)] {
        let (width, height) = size;
        for (left, top, right, bottom) in [(0, 0, 50, 50), (10, 20, 90, 45), (33, 5, 40, 95), (70, 70, 100, 100)] {
            let rect = CropRect {
                x: width * left / 100,
                y: height * top / 100,
                width: width * (right - left) / 100,
                height: height * (bottom - top) / 100,
            };
            let crop = CropRecipe::from_rect(rect, width, height, None);
            assert_eq!(crop.normalized(), Some(crop), "inside the ranges");
            assert_near(crop.rect(width, height), rect, size);
        }
    }
}

#[test]
fn a_rectangle_of_a_known_ratio_keeps_the_terms() {
    for (across, down) in [(1, 1), (3, 2), (2, 3), (16, 9), (5, 4)] {
        for size in [(6000, 4000), (4000, 6000)] {
            let recipe = crop(across, down, 437, -350, 820);
            let rect = recipe.rect(size.0, size.1);
            let read = CropRecipe::from_rect(rect, size.0, size.1, Some((across, down)));
            assert_eq!((read.ratio_width, read.ratio_height), (across, down));
            assert_near(read.rect(size.0, size.1), rect, size);
        }
    }
    let own = CropRecipe::from_rect(crop(0, 0, 500, 0, 0).rect(6000, 4000), 6000, 4000, Some((0, 0)));
    assert_eq!(own, crop(0, 0, 500, 0, 0));
}

#[test]
fn a_rectangle_of_the_whole_photo_is_no_crop() {
    for (width, height) in [(6000, 4000), (1, 1), (4000, 4000)] {
        let whole = CropRect {
            x: 0,
            y: 0,
            width,
            height,
        };
        for ratio in [None, Some((0, 0)), Some((width, height))] {
            assert_eq!(CropRecipe::from_rect(whole, width, height, ratio).normalized(), None);
        }
    }
}

#[test]
fn a_rectangle_outside_the_photo_is_brought_inside() {
    let outside = CropRect {
        x: 900,
        y: -50,
        width: 400,
        height: 0,
    };
    let kept = CropRecipe::from_rect(outside, 1000, 800, None).rect(1000, 800);
    assert!(kept.width >= 1 && kept.height >= 1);
    assert!(kept.x >= 0 && kept.y >= 0 && kept.x + kept.width <= 1000 && kept.y + kept.height <= 800);
}

fn points(points: &[(u16, u16)]) -> PointCurve {
    PointCurve(points.to_vec())
}

#[test]
fn a_point_curve_is_sorted_clamped_and_thinned() {
    for (given, kept) in [
        (vec![(12_000, 5), (0, u16::MAX)], vec![(0, 10_000), (10_000, 5)]),
        (
            vec![(0, 0), (39, 100), (40, 200), (10_000, 10_000)],
            vec![(0, 0), (40, 200), (10_000, 10_000)],
        ),
        // Of two points with one input the first stays.
        (
            vec![(5000, 1), (5000, 2), (10_000, 10_000)],
            vec![(5000, 1), (10_000, 10_000)],
        ),
        (vec![(5000, 2000)], vec![]),
        (vec![(5000, 2000), (5010, 9000)], vec![]),
        (vec![(10_000, 10_000), (0, 0)], vec![]),
        (vec![], vec![]),
    ] {
        assert_eq!(points(&given).normalized(), PointCurve(kept), "{given:?}");
    }
}

#[test]
fn only_sixteen_points_are_kept_and_the_last_one_is_among_them() {
    let given: Vec<(u16, u16)> = (0..17).map(|index| (index * 100, index * 10)).collect();

    let kept = PointCurve(given.clone()).normalized().0;

    assert_eq!(kept.len(), CURVE_POINTS_MAX);
    assert_eq!(kept[..15], given[..15]);
    assert_eq!(kept[15], (1600, 160));
    assert_eq!(PointCurve(given[..16].to_vec()).normalized().0, given[..16]);
}

#[test]
fn a_curve_of_all_channels_takes_the_place_of_the_older_one() {
    let with = |curves: Curves| {
        DevelopTone {
            curve: [1, 2, 3],
            curves: Some(Arc::new(curves)),
            ..DevelopTone::default()
        }
        .clamped()
    };
    let line = points(&[(0, 100), (10_000, 10_000)]);

    let all = with(Curves {
        all: line.clone(),
        ..Curves::default()
    });
    assert_eq!(all.curve, [0; 3]);
    let red = with(Curves {
        red: line,
        ..Curves::default()
    });
    assert_eq!(red.curve, [1, 2, 3]);
}

#[test]
fn a_normal_curve_stays_shared_and_empty_ones_are_none() {
    let held = Arc::new(Curves {
        green: points(&[(0, 100), (10_000, 10_000)]),
        ..Curves::default()
    });
    let tone = DevelopTone {
        curves: Some(Arc::clone(&held)),
        ..DevelopTone::default()
    };
    let kept = tone.clamped().curves.expect("curves");
    assert!(Arc::ptr_eq(&kept, &held));

    let nothing = DevelopTone {
        curves: Some(Arc::new(Curves {
            blue: points(&[(0, 0), (10_000, 10_000)]),
            ..Curves::default()
        })),
        ..DevelopTone::default()
    };
    assert_eq!(nothing.clamped(), DevelopTone::default());
}

#[test]
fn the_older_curve_as_points() {
    assert_eq!(
        legacy_points([100, -50, i32::MAX]),
        points(&[(0, 0), (2500, 3700), (5000, 4400), (7500, 8700), (10_000, 10_000)])
    );
}

#[test]
fn a_curve_is_the_identity_only_on_the_whole_diagonal() {
    assert!(PointCurve::default().is_identity());
    assert!(points(&[(0, 0), (3000, 3000), (10_000, 10_000)]).is_identity());
    assert!(!points(&[(2000, 2000), (10_000, 10_000)]).is_identity());
    assert!(!points(&[(0, 0), (8000, 8000)]).is_identity());
    assert!(!points(&[(0, 0), (3000, 3001), (10_000, 10_000)]).is_identity());
}

#[test]
fn a_perspective_keeps_nothing_that_means_nothing() {
    let lost = Perspective {
        focal: 200,
        offset_x: 5,
        offset_y: -5,
        ..Perspective::default()
    };
    assert_eq!(lost.clamped(), Perspective::default());
    assert!(lost.is_neutral());

    // Without an angle there is no focal length, but an aspect alone leaves room for the offsets.
    let stretched = Perspective { aspect: 10, ..lost };
    assert_eq!(stretched.clamped(), Perspective { focal: 0, ..stretched });
}

#[test]
fn a_turned_perspective_swaps_the_angles_and_the_offsets() {
    let values = Perspective {
        vertical: 100,
        horizontal: 200,
        focal: 300,
        aspect: 40,
        scale: 5,
        offset_x: 6,
        offset_y: 7,
    };
    let once = Perspective {
        vertical: 200,
        horizontal: -100,
        aspect: -40,
        offset_x: -7,
        offset_y: 6,
        ..values
    };

    assert_eq!(values.turned(0), values);
    assert_eq!(values.turned(1), once);
    assert_eq!(values.turned(-3), once);
    assert_eq!(values.turned(2), once.turned(1));
    assert_eq!(values.turned(4), values);
}
