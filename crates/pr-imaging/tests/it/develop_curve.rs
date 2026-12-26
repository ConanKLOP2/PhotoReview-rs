//! The tone curve (Rust-only).

use std::sync::Arc;

use pr_core::edit::recipe::{EditRecipe, legacy_points};
use pr_imaging::develop::lut::{ToneLut, curve_points, point_curve_samples};
use pr_imaging::develop::wide::{WideLut, wide_of};
use pr_imaging::develop::{Curves, DevelopTone, Look, PointCurve, ToneRecipe};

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

fn curve(points: &[(u16, u16)]) -> PointCurve {
    PointCurve(points.to_vec())
}

fn free(curves: Curves) -> DevelopTone {
    DevelopTone {
        curves: Some(Arc::new(curves)),
        ..DevelopTone::default()
    }
}

fn of_all(points: &[(u16, u16)]) -> DevelopTone {
    free(Curves {
        all: curve(points),
        ..Curves::default()
    })
}

fn tables(develop: &DevelopTone) -> ToneLut {
    ToneLut::from_look(&ToneRecipe::default(), develop)
}

const AT: [usize; 11] = [0, 1, 32, 64, 96, 128, 160, 192, 224, 254, 255];

/// The entries were worked out with the formulas of the older curve alone, outside Rust.
#[test]
fn the_older_curve_keeps_its_tables() {
    for (values, expected, between) in [
        (
            [100, -100, 50],
            [0, 2, 59, 94, 96, 97, 145, 207, 234, 254, 255],
            [(6405, 96), (12845, 216), (40_000, 255)],
        ),
        (
            [-30, 0, 70],
            [0, 1, 26, 55, 89, 128, 174, 213, 236, 254, 255],
            [(6405, 94), (12845, 220), (40_000, 255)],
        ),
    ] {
        let develop = DevelopTone {
            curve: values,
            ..DevelopTone::default()
        };
        let lut = tables(&develop);
        assert_eq!(AT.map(|level| lut.red[level]), expected, "{values:?}");
        assert!(lut.blue == lut.red && lut.green == lut.red);
        let wide = WideLut::from_look(&ToneRecipe::default(), &develop);
        for (level, byte) in (0..=u8::MAX).zip(lut.red) {
            assert_eq!(wide.apply([wide_of(level); 3]), [byte; 3], "{values:?} at {level}");
        }
        for (value, byte) in between {
            assert_eq!(wide.apply([value; 3]), [byte; 3], "{values:?} at wide {value}");
        }
    }
}

#[test]
fn the_points_of_the_older_curve_give_the_older_curve() {
    for low in [-100, 0, 100] {
        for middle in [-100, 0, 100] {
            for high in [-100, 0, 100] {
                let values = [low, middle, high];
                let older = curve_points(values);
                let points = point_curve_samples(&legacy_points(values));
                for (level, (a, b)) in older.into_iter().zip(points).enumerate() {
                    assert!((a - b).abs() * 255.0 <= 1.0, "{values:?} at {level}: {a} {b}");
                }
            }
        }
    }
}

#[test]
fn points_on_the_whole_diagonal_change_nothing() {
    let develop = of_all(&[(0, 0), (5000, 5000), (10_000, 10_000)]);
    assert!(tables(&develop).is_identity());
    let recipe = EditRecipe {
        develop,
        ..EditRecipe::default()
    };
    assert!(Look::of(&recipe).is_neutral());
}

/// Outside its ends a curve is flat, so a diagonal that stops short of them is not the identity.
#[test]
fn a_diagonal_that_does_not_reach_the_ends_is_kept() {
    let develop = of_all(&[(2000, 2000), (8000, 8000)]);
    let lut = tables(&develop);
    assert_eq!((lut.red[0], lut.red[128], lut.red[255]), (51, 128, 204));
    let recipe = EditRecipe {
        develop,
        ..EditRecipe::default()
    };
    assert!(!Look::of(&recipe).is_neutral());
}

#[test]
fn moved_ends_are_flat_outside_the_points() {
    let lut = tables(&of_all(&[(2000, 1200), (8000, 8800)]));
    let shown = [0, 40, 51, 128, 204, 230, 255].map(|level| lut.green[level]);
    assert_eq!(shown, [31, 31, 31, 128, 224, 224, 224]);
}

#[test]
fn a_falling_curve_inverts_the_picture() {
    let lut = tables(&of_all(&[(0, 10_000), (10_000, 0)]));
    for (level, byte) in (0..=u8::MAX).zip(lut.blue) {
        assert_eq!(byte, 255 - level);
    }
}

#[test]
fn sixteen_points_stay_between_their_neighbours_and_a_seventeenth_is_dropped() {
    // Up and down in turn, 600 apart; the last one at the end of the range.
    let mut points: Vec<(u16, u16)> = (0..16u16)
        .map(|index| (index * 600, if index % 2 == 0 { 2000 } else { 7000 }))
        .collect();
    points[15].0 = 10_000;
    let samples = point_curve_samples(&PointCurve(points.clone()));
    for (level, sample) in (0..=u8::MAX).zip(samples) {
        let input = f32::from(level) / 255.0;
        assert!((0.2 - 1e-6..=0.7 + 1e-6).contains(&sample), "{input}: {sample}");
    }
    // The points at inputs 0 and 0.6 lie on a level; the last one is the end.
    assert!((samples[0] - 0.2).abs() < 1e-6 && (samples[153] - 0.2).abs() < 1e-6);
    assert!((samples[255] - 0.7).abs() < 1e-6);

    let mut more = points.clone();
    more.insert(15, (9500, 0));
    assert_eq!(point_curve_samples(&PointCurve(more)), samples);
}

#[test]
fn a_red_curve_leaves_the_other_tables() {
    let lut = tables(&free(Curves {
        red: curve(&[(0, 0), (5000, 7500), (10_000, 10_000)]),
        ..Curves::default()
    }));
    let identity = ToneLut::identity();
    assert_eq!((lut.blue, lut.green), (identity.blue, identity.green));
    assert_eq!(
        [0, 64, 128, 192, 255].map(|level| lut.red[level]),
        [0, 108, 192, 227, 255]
    );
}

#[test]
fn the_green_and_blue_curves_reach_their_own_channels() {
    let develop = free(Curves {
        green: curve(&[(0, 0), (5000, 7500), (10_000, 10_000)]),
        blue: curve(&[(0, 10_000), (10_000, 0)]),
        ..Curves::default()
    });
    let lut = tables(&develop);
    assert_eq!(lut.red, ToneLut::identity().red);
    assert_eq!(
        [0, 64, 128, 192, 255].map(|level| lut.green[level]),
        [0, 108, 192, 227, 255]
    );
    for (level, byte) in (0..=u8::MAX).zip(lut.blue) {
        assert_eq!(byte, 255 - level);
    }
    let wide = WideLut::from_look(&ToneRecipe::default(), &develop);
    for (level, green) in (0..=u8::MAX).zip(lut.green) {
        assert_eq!(wide.apply([wide_of(level); 3]), [255 - level, green, level], "{level}");
    }
}

#[test]
fn the_curve_of_a_channel_comes_after_the_curve_of_all() {
    let red = curve(&[(0, 0), (5000, 7500), (10_000, 10_000)]);
    let alone = tables(&free(Curves {
        red: red.clone(),
        ..Curves::default()
    }));
    let both = free(Curves {
        all: curve(&[(0, 10_000), (10_000, 0)]),
        red: red.clone(),
        ..Curves::default()
    });
    let lut = tables(&both);
    for (level, (red_byte, blue_byte)) in (0..=u8::MAX).zip(lut.red.into_iter().zip(lut.blue)) {
        assert_eq!(red_byte, alone.red[usize::from(255 - level)], "{level}");
        assert_eq!(blue_byte, 255 - level);
    }
    let wide = WideLut::from_look(&ToneRecipe::default(), &both);
    for (level, byte) in (0..=u8::MAX).zip(lut.red) {
        assert_eq!(wide.apply([wide_of(level); 3])[2], byte, "{level}");
    }

    let older = tables(&DevelopTone {
        curve: [40, -60, 80],
        ..free(Curves {
            red,
            ..Curves::default()
        })
    });
    assert_eq!([64, 128, 192].map(|level| older.red[level]), [128, 174, 238]);
    assert_eq!([64, 128, 192].map(|level| older.blue[level]), [76, 110, 216]);
}

#[test]
fn a_look_drops_the_curves_that_change_nothing() {
    let blue = curve(&[(0, 1000), (10_000, 10_000)]);
    let recipe = EditRecipe {
        develop: free(Curves {
            red: curve(&[(0, 0), (3000, 3000), (10_000, 10_000)]),
            blue: blue.clone(),
            ..Curves::default()
        }),
        ..EditRecipe::default()
    };
    let expected = Curves {
        blue,
        ..Curves::default()
    };
    assert_eq!(Look::of(&recipe).develop.curves.as_deref(), Some(&expected));
}
