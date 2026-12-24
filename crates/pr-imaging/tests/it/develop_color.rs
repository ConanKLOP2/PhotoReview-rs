//! Saturation and vibrance (Rust-only).

use pr_imaging::develop::DevelopTone;
use pr_imaging::develop::color::ColorTable;

#[test]
fn neutral_colour_values_build_no_table() {
    assert!(ColorTable::of(&DevelopTone::default()).is_none());
}
