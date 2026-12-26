//! Guided upright: values from drawn lines (Rust-only). The lines are those of a picture made with known values, so the
//! solver has to find them again; the margins and the refused sets were checked with a separate script of the same
//! formulas.

use pr_imaging::develop::upright::{GuideError, GuideLine, Upright, solve};
use pr_imaging::develop::{Geometry, LensRecipe, Look, Perspective};

const WIDTH: i32 = 600;
const HEIGHT: i32 = 400;

/// Ends of a line as shares of the picture across and down.
type Share = ((f64, f64), (f64, f64));

const UPRIGHTS: [Share; 2] = [((0.2, 0.15), (0.2, 0.85)), ((0.8, 0.15), (0.8, 0.85))];
const LEVELS: [Share; 2] = [((0.15, 0.2), (0.85, 0.2)), ((0.15, 0.8), (0.85, 0.8))];

fn four() -> Vec<Share> {
    [UPRIGHTS, LEVELS].concat()
}

fn tilted(turns: i32, straighten: i32, vertical: i16, horizontal: i16, focal: i16, aspect: i8) -> Geometry {
    Geometry {
        turns,
        straighten,
        perspective: Perspective {
            vertical,
            horizontal,
            focal,
            aspect,
            ..Perspective::default()
        },
    }
}

fn look_of(geometry: Geometry, distortion: i8) -> Look {
    Look {
        geometry,
        lens: LensRecipe {
            distortion,
            ..LensRecipe::default()
        },
        ..Look::default()
    }
}

/// Where lines that are straight along the axes of the picture of `truth` lie in the photo.
fn drawn(truth: &Look, shares: &[Share]) -> Vec<GuideLine> {
    let (width, height) = truth.size(WIDTH, HEIGHT);
    let at =
        |(x, y): (f64, f64)| truth.source_point(x * f64::from(width - 1), y * f64::from(height - 1), WIDTH, HEIGHT);
    shares
        .iter()
        .map(|&(from, to)| GuideLine {
            from: at(from),
            to: at(to),
        })
        .collect()
}

/// The look the solver sees: `truth` without the values it looks for.
fn unsolved(truth: &Look) -> Look {
    let geometry = tilted(truth.geometry.turns, 0, 0, 0, 0, truth.geometry.perspective.aspect);
    Look {
        geometry,
        ..truth.clone()
    }
}

fn found(truth: &Look, lines: &[GuideLine]) -> Upright {
    solve(lines, &unsolved(truth), WIDTH, HEIGHT).unwrap_or_else(|error| panic!("{error:?} for {:?}", truth.geometry))
}

/// The degrees each line is off the nearer axis in the picture with the found values.
fn worst_off(truth: &Look, values: Upright, lines: &[GuideLine]) -> f64 {
    let geometry = tilted(
        truth.geometry.turns,
        values.straighten,
        values.vertical,
        values.horizontal,
        values.focal,
        truth.geometry.perspective.aspect,
    );
    let applied = Look {
        geometry,
        ..truth.clone()
    };
    lines
        .iter()
        .map(|line| {
            let (x0, y0) = applied.shown_point(line.from.0, line.from.1, WIDTH, HEIGHT);
            let (x1, y1) = applied.shown_point(line.to.0, line.to.1, WIDTH, HEIGHT);
            let angle = (x1 - x0).abs().atan2((y1 - y0).abs()).to_degrees();
            angle.min(90.0 - angle)
        })
        .fold(0.0, f64::max)
}

fn near(value: i32, expected: i32, margin: i32) -> bool {
    value.abs_diff(expected) <= margin.unsigned_abs()
}

/// Two lines leave one value open: the smallest tilt is taken, which is a little off the one of the picture.
#[test]
fn two_verticals_give_the_vertical_tilt_and_the_angle() {
    let truth = look_of(tilted(0, 300, 1200, 0, 0, 0), 0);
    let lines = drawn(&truth, &UPRIGHTS);
    let values = found(&truth, &lines);

    assert!(near(values.vertical.into(), 1200, 50), "{values:?}");
    assert!(near(values.horizontal.into(), 0, 100), "{values:?}");
    assert!(near(values.straighten, 300, 20), "{values:?}");
    assert!(worst_off(&truth, values, &lines) < 0.1, "{values:?}");
}

#[test]
fn two_horizontals_give_the_horizontal_tilt_and_the_angle() {
    let truth = look_of(tilted(0, -250, 0, -900, 0, 0), 0);
    let lines = drawn(&truth, &LEVELS);
    let values = found(&truth, &lines);

    assert!(near(values.horizontal.into(), -900, 50), "{values:?}");
    assert!(near(values.vertical.into(), 0, 100), "{values:?}");
    assert!(near(values.straighten, -250, 20), "{values:?}");
    assert!(worst_off(&truth, values, &lines) < 0.1, "{values:?}");
}

#[test]
fn four_lines_give_every_value() {
    for (straighten, vertical, horizontal, focal) in [(200, 1500, -800, 200), (-500, -1000, 1200, 0)] {
        let truth = look_of(tilted(0, straighten, vertical, horizontal, focal, 0), 0);
        let lines = drawn(&truth, &four());
        let values = found(&truth, &lines);

        assert!(near(values.vertical.into(), vertical.into(), 10), "{values:?}");
        assert!(near(values.horizontal.into(), horizontal.into(), 10), "{values:?}");
        assert!(near(values.straighten, straighten, 10), "{values:?}");
        let focal = if focal == 0 { 125 } else { focal };
        assert!(near(values.focal.into(), focal.into(), 10), "{values:?}");
        assert!(worst_off(&truth, values, &lines) < 0.1, "{values:?}");
    }
}

#[test]
fn the_lines_come_out_straight_with_an_aspect_a_lens_and_quarter_turns() {
    for turns in 0..4 {
        for aspect in [-100, 0, 100] {
            for distortion in [-60, 0, 60] {
                let truth = look_of(tilted(turns, 300, 1200, -800, 0, aspect), distortion);
                let lines = drawn(&truth, &four());
                let values = found(&truth, &lines);

                let off = worst_off(&truth, values, &lines);
                assert!(
                    off < 0.1,
                    "turns {turns}, aspect {aspect}, lens {distortion}: {off} with {values:?}"
                );
                assert!(near(values.vertical.into(), 1200, 10), "{values:?}");
                assert!(near(values.horizontal.into(), -800, 10), "{values:?}");
            }
        }
    }
}

#[test]
fn one_vertical_and_one_horizontal_of_a_turned_photo_only_straighten() {
    for (straighten, shares) in [(400, [UPRIGHTS[0], LEVELS[1]]), (-700, [UPRIGHTS[1], LEVELS[0]])] {
        let truth = look_of(tilted(0, straighten, 0, 0, 0, 0), 0);
        let values = found(&truth, &drawn(&truth, &shares));

        assert!(near(values.straighten, straighten, 10), "{values:?}");
        assert!(near(values.vertical.into(), 0, 10), "{values:?}");
        assert!(near(values.horizontal.into(), 0, 10), "{values:?}");
    }
}

/// One vertical and one horizontal line that only a tilt straightens: many tilts do, and the smallest is taken, not one
/// further along.
#[test]
fn one_vertical_and_one_horizontal_of_a_tilted_photo_take_the_smallest_tilt() {
    let cases = [
        (
            [line(382.0, 60.0, 368.0, 340.0), line(75.0, 81.0, 525.0, 29.0)],
            (1030, 2157, -458),
        ),
        (
            [line(375.0, 60.0, 341.0, 340.0), line(75.0, 85.0, 525.0, 112.0)],
            (603, 1264, -765),
        ),
        (
            [
                line(152.346, 100.427, 175.660, 350.808),
                line(87.181, 139.075, 492.240, 124.293),
            ],
            (-1040, 60, 209),
        ),
    ];
    for (lines, (vertical, horizontal, straighten)) in cases {
        let values =
            solve(&lines, &Look::default(), WIDTH, HEIGHT).unwrap_or_else(|error| panic!("{error:?} for {lines:?}"));

        assert!(near(values.vertical.into(), vertical, 10), "{values:?}");
        assert!(near(values.horizontal.into(), horizontal, 10), "{values:?}");
        assert!(near(values.straighten, straighten, 10), "{values:?}");
    }
}

#[test]
fn only_the_aspect_of_the_geometry_counts_and_the_same_input_gives_the_same_values() {
    let truth = look_of(tilted(1, 300, 1200, -800, 0, 40), 0);
    let lines = drawn(&truth, &four());
    let values = found(&truth, &lines);

    assert_eq!(solve(&lines, &truth, WIDTH, HEIGHT), Ok(values));
    assert_eq!(found(&truth, &lines), values);
}

fn line(x0: f64, y0: f64, x1: f64, y1: f64) -> GuideLine {
    GuideLine {
        from: (x0, y0),
        to: (x1, y1),
    }
}

fn refused(lines: &[GuideLine]) -> Option<GuideError> {
    solve(lines, &Look::default(), WIDTH, HEIGHT).err()
}

#[test]
fn input_that_names_no_lines_is_refused() {
    let left = line(120.0, 60.0, 120.0, 340.0);
    let right = line(480.0, 60.0, 480.0, 340.0);

    assert_eq!(refused(&[]), Some(GuideError::TooFew));
    assert_eq!(refused(&[left]), Some(GuideError::TooFew));
    assert_eq!(refused(&[left, right, left, right, left]), Some(GuideError::TooMany));
    // 5 % of the long side is 30 pixels.
    let short = line(300.0, 100.0, 300.0, 129.0);
    assert_eq!(refused(&[left, short]), Some(GuideError::TooShort));
    assert_eq!(
        refused(&[line(10.0, 10.0, 10.0, 10.0), right]),
        Some(GuideError::TooShort)
    );
    // 1 % of the long side is 6 pixels.
    assert_eq!(refused(&[left, left]), Some(GuideError::Duplicate));
    let close = line(124.0, 63.0, 116.0, 337.0);
    assert_eq!(refused(&[left, right, close]), Some(GuideError::Duplicate));
    let backwards = line(120.0, 340.0, 120.0, 60.0);
    assert_eq!(refused(&[left, backwards]), Some(GuideError::Duplicate));
    let beside = line(127.0, 60.0, 127.0, 340.0);
    assert_ne!(refused(&[left, beside]), Some(GuideError::Duplicate));
}

#[test]
fn numbers_that_are_no_position_are_refused() {
    let right = line(480.0, 60.0, 480.0, 340.0);
    for value in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY, f64::MAX, -1e9] {
        for bad in [line(value, 60.0, 120.0, 340.0), line(120.0, 60.0, 120.0, value)] {
            assert_eq!(refused(&[bad, right]), Some(GuideError::NotFinite), "{value}");
        }
    }
    let lines = [line(120.0, 60.0, 120.0, 340.0), right];
    for (width, height) in [(0, HEIGHT), (WIDTH, 0), (-1, -1)] {
        assert_eq!(
            solve(&lines, &Look::default(), width, height),
            Err(GuideError::NotFinite)
        );
    }
}

#[test]
fn lines_that_no_values_bring_to_their_axes_are_refused() {
    let middle_leans = [
        line(120.0, 60.0, 120.0, 340.0),
        line(300.0, 60.0, 350.0, 340.0),
        line(480.0, 60.0, 480.0, 340.0),
    ];
    assert_eq!(refused(&middle_leans), Some(GuideError::Inconsistent));
    let middle_slopes = [
        line(100.0, 100.0, 500.0, 100.0),
        line(100.0, 200.0, 500.0, 260.0),
        line(100.0, 300.0, 500.0, 300.0),
    ];
    assert_eq!(refused(&middle_slopes), Some(GuideError::Inconsistent));
}

#[test]
fn lines_that_ask_for_more_than_the_sliders_give_are_refused() {
    // Both 25 degrees off: more than the straighten angle reaches.
    let leaning = [line(150.0, 50.0, 289.9, 350.0), line(350.0, 50.0, 489.9, 350.0)];
    assert_eq!(refused(&leaning), Some(GuideError::OutOfRange));
    // They meet just below the photo.
    let converging = [line(150.0, 60.0, 290.0, 340.0), line(450.0, 60.0, 310.0, 340.0)];
    assert_eq!(refused(&converging), Some(GuideError::OutOfRange));
}
