//! Rust-only (Develop): which lines of the mask and spot overlay are drawn at all.

use pr_app::input::primitives::{PointD, RectD};
use pr_app::workspace::panels::mask_overlay::line_reaches;

#[test]
fn only_a_line_far_from_the_area_is_left_out() {
    let area = RectD {
        x: 100.0,
        y: 50.0,
        width: 200.0,
        height: 100.0,
    };
    let reaches = |from: (f64, f64), to: (f64, f64)| {
        let point = |(x, y)| PointD { x, y };
        line_reaches(area, point(from), point(to), 1.5)
    };

    assert!(reaches((150.0, 60.0), (160.0, 60.0)), "inside");
    assert!(reaches((0.0, 100.0), (400.0, 100.0)), "across");
    assert!(reaches((99.0, 40.0), (99.0, 49.0)), "a dot reaches in at a corner");
    assert!(
        reaches((301.0, 151.0), (310.0, 160.0)),
        "a dot reaches in at the far corner"
    );
    assert!(!reaches((80.0, 60.0), (98.0, 60.0)), "left");
    assert!(!reaches((302.0, 60.0), (320.0, 60.0)), "right");
    assert!(!reaches((150.0, 10.0), (160.0, 48.0)), "above");
    assert!(!reaches((150.0, 152.0), (160.0, 170.0)), "below");
}
