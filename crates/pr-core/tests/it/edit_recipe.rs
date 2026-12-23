//! The quick-edit recipe (`docs/LIGHTROOM-PLAN.md`, E1). Rust-only, no C# counterpart.

use pr_core::edit::recipe::{CROP_UNITS, Crop, EXPOSURE_LIMIT, EditRecipe, SLIDER_LIMIT};

fn crop(left: u32, top: u32, width: u32, height: u32) -> Crop {
    Crop {
        left,
        top,
        width,
        height,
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
fn crop_is_clamped_inside_the_frame() {
    assert_eq!(
        crop(90_000, 10, 20_000, 30_000).clamped(),
        Some(crop(80_000, 10, 20_000, 30_000))
    );
    assert_eq!(
        crop(u32::MAX, u32::MAX, u32::MAX, 1).clamped(),
        Some(crop(0, CROP_UNITS - 1, CROP_UNITS, 1))
    );
}

#[test]
fn empty_or_full_frame_crop_is_no_crop() {
    assert_eq!(crop(1, 1, 0, 5).clamped(), None);
    assert_eq!(crop(1, 1, 5, 0).clamped(), None);
    assert_eq!(crop(0, 0, CROP_UNITS, CROP_UNITS).clamped(), None);
    assert_eq!(crop(7, 7, u32::MAX, u32::MAX).clamped(), None);
}

#[test]
fn neutral_recipe_is_the_default_after_clamping() {
    assert!(EditRecipe::default().is_neutral());
    let full = EditRecipe {
        crop: Some(crop(0, 0, CROP_UNITS, CROP_UNITS)),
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
            crop: Some(crop(0, 0, 1, 1)),
            ..EditRecipe::default()
        },
    ] {
        assert!(!recipe.is_neutral(), "{recipe:?}");
    }
}
