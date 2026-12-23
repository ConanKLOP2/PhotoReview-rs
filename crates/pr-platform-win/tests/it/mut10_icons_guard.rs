//! `host/icons.rs` `load` and `load_from` guard the same predicate `cx <= 0 || cy <= 0`, so `||` to `&&` in `load` is an equivalent mutant (`load` no longer has its own guard).
//! This test only records the four sign classes (it passes under the mutant, by design).
#![cfg(windows)]

use pr_platform_win::host::icons::{load, load_from};

#[test]
fn load_gives_zero_in_all_three_non_positive_classes() {
    for (cx, cy) in [
        (0, 0),
        (0, 16),
        (16, 0),
        (-1, 16),
        (16, -1),
        (i32::MIN, i32::MAX),
        (i32::MAX, i32::MIN),
    ] {
        assert_eq!(load(cx, cy), 0, "load({cx}, {cy})");
        assert_eq!(load_from(0, cx, cy), 0, "load_from(0, {cx}, {cy})");
    }
}
