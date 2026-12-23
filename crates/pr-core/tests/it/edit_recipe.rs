//! The quick-edit recipe (`docs/LIGHTROOM-PLAN.md`, E1). Rust-only, no C# counterpart.

use pr_core::edit::recipe::{CropRecipe, EXPOSURE_LIMIT, EditRecipe, SLIDER_LIMIT};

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
            crop: None,
        }
        .clamped();
        assert_eq!(recipe.exposure, sign * EXPOSURE_LIMIT);
        assert_eq!(recipe.temperature, sign * SLIDER_LIMIT);
        assert_eq!(recipe.tint, sign * SLIDER_LIMIT);
        assert_eq!(recipe.contrast, sign * SLIDER_LIMIT);
    }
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
