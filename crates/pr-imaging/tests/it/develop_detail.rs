//! Rust-only (Develop): noise reduction and sharpening.

use pr_imaging::develop::detail::DetailPlan;
use pr_imaging::develop::{Detail, RenderScale};

#[test]
fn a_neutral_detail_needs_no_plan() {
    assert!(DetailPlan::of(&Detail::default(), RenderScale::FULL).is_none());
}
