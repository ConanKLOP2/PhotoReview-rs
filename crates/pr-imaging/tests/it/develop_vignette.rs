//! Rust-only (Develop): the vignette.

use pr_imaging::develop::Vignette;
use pr_imaging::develop::vignette::VignetteMap;

#[test]
fn a_neutral_vignette_needs_no_map() {
    assert!(VignetteMap::of(&Vignette::default(), 96, 64).is_none());
}
