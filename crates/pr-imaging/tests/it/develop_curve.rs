//! The tone curve (Rust-only).

use pr_imaging::develop::lut::{ToneLut, curve_points};
use pr_imaging::develop::{DevelopTone, ToneRecipe};

/// The graph between two of its levels, `input` in `0..1`.
fn read(points: &[f32; 256], input: f32) -> f32 {
    let place = input * 255.0;
    let below = place.floor();
    let index = below as usize;
    points[index] + (points[index + 1] - points[index]) * (place - below)
}

#[test]
fn a_neutral_curve_is_the_identity() {
    let points = curve_points([0; 3]);
    for (level, point) in (0..=u8::MAX).zip(points) {
        assert!((point - f32::from(level) / 255.0).abs() < 1e-4, "{level}: {point}");
    }
}

#[test]
fn the_curve_passes_its_points_and_keeps_both_ends() {
    const VALUES: [i32; 5] = [-100, -37, 0, 55, 100];
    for low in VALUES {
        for middle in VALUES {
            for high in VALUES {
                let curve = [low, middle, high];
                let points = curve_points(curve);
                assert!(points[0].abs() < 1e-6 && (points[255] - 1.0).abs() < 1e-6, "{curve:?}");
                for (input, value) in [0.25f32, 0.5, 0.75].into_iter().zip(curve) {
                    let expected = input + 0.12 * value as f32 / 100.0;
                    let actual = read(&points, input);
                    assert!((actual - expected).abs() < 1e-4, "{curve:?} at {input}: {actual}");
                }
                assert!(points.windows(2).all(|pair| pair[0] <= pair[1]), "{curve:?}");
            }
        }
    }
}

#[test]
fn the_tables_are_the_graph() {
    let curve = [40, -60, 80];
    let develop = DevelopTone {
        curve,
        ..DevelopTone::default()
    };
    let lut = ToneLut::from_look(&ToneRecipe::default(), &develop);
    let graph = curve_points(curve).map(|point| (point * 255.0).round() as u8);
    assert_eq!(lut.blue, graph);
    assert_eq!(lut.green, graph);
    assert_eq!(lut.red, graph);
}

#[test]
fn curve_values_outside_their_range_are_clamped() {
    assert_eq!(curve_points([i32::MAX; 3]), curve_points([100; 3]));
    assert_eq!(curve_points([i32::MIN; 3]), curve_points([-100; 3]));
}
