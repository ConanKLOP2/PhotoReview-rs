//! Highlights, shadows, whites and blacks in the tone tables (Rust-only).

use pr_imaging::develop::lut::ToneLut;
use pr_imaging::develop::{DevelopTone, ToneRecipe};

#[test]
fn neutral_light_values_leave_the_tables_of_the_tone_as_they_are() {
    for exposure in [0, 75, -150] {
        let tone = ToneRecipe {
            exposure,
            contrast: 20,
            ..ToneRecipe::default()
        };
        assert_eq!(
            ToneLut::from_look(&tone, &DevelopTone::default()),
            ToneLut::from_recipe(&tone)
        );
    }
}
