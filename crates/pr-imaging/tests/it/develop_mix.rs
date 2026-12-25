//! Rust-only (Develop): the colour mixer.

use pr_imaging::develop::ColorMix;
use pr_imaging::develop::mix::MixTable;

#[test]
fn a_neutral_mix_needs_no_table() {
    assert!(MixTable::of(&ColorMix::default()).is_none());
}
