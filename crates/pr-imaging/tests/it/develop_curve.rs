//! The tone curve (Rust-only).

use pr_imaging::develop::lut::curve_points;

#[test]
fn a_neutral_curve_is_the_identity() {
    let points = curve_points([0; 3]);
    for (level, point) in (0..=u8::MAX).zip(points) {
        assert!((point - f32::from(level) / 255.0).abs() < 1e-4, "{level}: {point}");
    }
}
