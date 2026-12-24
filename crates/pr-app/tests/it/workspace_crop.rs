//! The geometry of the crop frame (`docs/WORKSPACE-PLAN.md`, W15). Rust-only, no C# counterpart.

use pr_app::input::primitives::RectD;
use pr_app::workspace::crop::{CropPart, dragged, grid_lines};
use pr_core::edit::recipe::CropRect;

const PHOTO: (i32, i32) = (600, 400);

fn rect(x: i32, y: i32, width: i32, height: i32) -> CropRect {
    CropRect { x, y, width, height }
}

fn free(start: CropRect, part: (i8, i8), delta: (f64, f64)) -> CropRect {
    dragged(start, CropPart::at(part.0, part.1), delta, PHOTO, None)
}

#[test]
fn moving_keeps_the_size_and_stops_at_the_borders() {
    let start = rect(100, 100, 200, 100);
    assert_eq!(free(start, (0, 0), (30.0, -20.0)), rect(130, 80, 200, 100));
    assert_eq!(free(start, (0, 0), (9000.0, 9000.0)), rect(400, 300, 200, 100));
    assert_eq!(free(start, (0, 0), (-9000.0, -9000.0)), rect(0, 0, 200, 100));
}

#[test]
fn a_free_edge_moves_alone_and_a_free_corner_moves_its_two_edges() {
    let start = rect(100, 100, 200, 100);
    assert_eq!(free(start, (1, 0), (50.0, 70.0)), rect(100, 100, 250, 100));
    assert_eq!(free(start, (-1, 0), (50.0, 70.0)), rect(150, 100, 150, 100));
    assert_eq!(free(start, (0, -1), (50.0, -40.0)), rect(100, 60, 200, 140));
    assert_eq!(free(start, (0, 1), (50.0, -40.0)), rect(100, 100, 200, 60));
    assert_eq!(free(start, (-1, 1), (-10.0, 20.0)), rect(90, 100, 210, 120));
    assert_eq!(free(start, (1, 1), (9000.0, 9000.0)), rect(100, 100, 500, 300));
}

#[test]
fn an_edge_never_passes_the_opposite_one() {
    let start = rect(100, 100, 200, 100);
    // 2 % of the shorter side stays.
    assert_eq!(free(start, (1, 0), (-9000.0, 0.0)), rect(100, 100, 8, 100));
    assert_eq!(free(start, (-1, -1), (9000.0, 9000.0)), rect(292, 192, 8, 8));
}

#[test]
fn a_locked_corner_keeps_the_ratio_and_the_opposite_corner() {
    let start = rect(100, 100, 200, 100);
    let locked = |part: (i8, i8), delta| dragged(start, CropPart::at(part.0, part.1), delta, PHOTO, Some(2.0));
    assert_eq!(locked((1, 1), (40.0, 0.0)), rect(100, 100, 240, 120));
    assert_eq!(
        locked((1, 1), (0.0, 30.0)),
        rect(100, 100, 260, 130),
        "the longer pull counts"
    );
    assert_eq!(locked((-1, -1), (-40.0, 0.0)), rect(60, 80, 240, 120));
    // The top border is reached before the left one.
    assert_eq!(locked((1, -1), (9000.0, 0.0)), rect(100, 0, 400, 200));
}

#[test]
fn a_locked_edge_grows_around_its_middle() {
    let start = rect(100, 100, 200, 100);
    let locked = |part: (i8, i8), delta| dragged(start, CropPart::at(part.0, part.1), delta, PHOTO, Some(2.0));
    assert_eq!(locked((1, 0), (40.0, 0.0)), rect(100, 90, 240, 120));
    assert_eq!(locked((0, 1), (0.0, 20.0)), rect(80, 100, 240, 120));
    // The middle is 150 from the top border: at most 300 high, but only 200 wide to each side of the middle.
    assert_eq!(locked((0, 1), (0.0, 9000.0)), rect(0, 100, 400, 200));
}

#[test]
fn every_drag_stays_inside_the_photo() {
    let deltas = [-900.0, -33.3, 0.0, 0.4, 71.7, 900.0];
    for size in [PHOTO, (400, 600), (1, 1), (3000, 40)] {
        for start in [
            rect(0, 0, size.0, size.1),
            rect(size.0 / 3, size.1 / 3, (size.0 / 3).max(1), (size.1 / 3).max(1)),
        ] {
            for part in CropPart::ALL {
                for ratio in [None, Some(1.0), Some(1.5), Some(0.2), Some(0.0), Some(f64::NAN)] {
                    for x in deltas {
                        for y in deltas {
                            let kept = dragged(start, part, (x, y), size, ratio);
                            assert!(
                                kept.x >= 0
                                    && kept.y >= 0
                                    && kept.width >= 1
                                    && kept.height >= 1
                                    && kept.x + kept.width <= size.0
                                    && kept.y + kept.height <= size.1,
                                "{size:?} {start:?} {part:?} {ratio:?} {x} {y}: {kept:?}"
                            );
                        }
                    }
                }
            }
        }
    }
}

#[test]
fn a_drag_without_a_number_changes_nothing() {
    let start = rect(100, 100, 200, 100);
    assert_eq!(free(start, (1, 1), (f64::NAN, 0.0)), start);
}

#[test]
fn the_grid_divides_the_photo_into_equal_cells() {
    let photo = RectD {
        x: 10.0,
        y: 20.0,
        width: 400.0,
        height: 200.0,
    };
    let lines: Vec<(f64, f64, f64, f64)> = grid_lines(photo, 4)
        .iter()
        .map(|line| (line.x, line.y, line.width, line.height))
        .collect();
    assert_eq!(
        lines,
        [
            (10.0, 70.0, 400.0, 1.0),
            (10.0, 120.0, 400.0, 1.0),
            (10.0, 170.0, 400.0, 1.0),
            (110.0, 20.0, 1.0, 200.0),
            (210.0, 20.0, 1.0, 200.0),
            (310.0, 20.0, 1.0, 200.0),
        ]
    );
}

#[test]
fn a_grid_needs_a_photo_with_a_size_and_two_cells() {
    let photo = RectD {
        x: 0.0,
        y: 0.0,
        width: 400.0,
        height: 200.0,
    };
    assert!(grid_lines(photo, 0).is_empty());
    assert!(grid_lines(photo, 1).is_empty());
    for broken in [
        RectD { width: 0.0, ..photo },
        RectD { height: -1.0, ..photo },
        RectD {
            width: f64::INFINITY,
            ..photo
        },
        RectD { x: f64::NAN, ..photo },
        RectD { y: f64::NAN, ..photo },
    ] {
        assert!(grid_lines(broken, 4).is_empty(), "{broken:?}");
    }
}
