//! Rust-only: grid and filmstrip geometry (ADR-D-2026-12-24).

use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::workspace::strip::{GridGeometry, GridKey, StripGeometry};

const KEYS: [GridKey; 6] = [
    GridKey::Left,
    GridKey::Right,
    GridKey::Up,
    GridKey::Down,
    GridKey::PageUp,
    GridKey::PageDown,
];

fn size(width: f64, height: f64) -> SizeD {
    SizeD { width, height }
}

fn point(x: f64, y: f64) -> PointD {
    PointD { x, y }
}

/// 4 columns of 100 with a 10 margin, 2.5 rows high.
fn grid(count: usize) -> GridGeometry {
    GridGeometry::new(size(420.0, 250.0), count, 100.0)
}

#[test]
fn an_empty_grid_has_nothing() {
    let g = grid(0);
    assert_eq!(g.visible(0.0), 0..0);
    assert_eq!(g.hit(point(50.0, 50.0), 0.0), None);
    assert_eq!(g.reveal(3, 500.0), 0.0);
    assert_eq!(g.max_scroll(), 0.0);
    assert!(KEYS.iter().all(|&key| g.step(0, key) == 0));
}

#[test]
fn a_grid_of_one_photo_stays_on_it() {
    let g = grid(1);
    assert_eq!(g.columns(), 4);
    assert_eq!(g.visible(0.0), 0..1);
    assert_eq!(
        g.cell(0, 0.0),
        RectD {
            x: 10.0,
            y: 0.0,
            width: 100.0,
            height: 100.0
        }
    );
    assert_eq!(g.hit(point(10.0, 0.0), 0.0), Some(0));
    assert_eq!(g.hit(point(9.0, 0.0), 0.0), None);
    assert_eq!(g.hit(point(150.0, 0.0), 0.0), None);
    assert!(KEYS.iter().all(|&key| g.step(0, key) == 0));
}

#[test]
fn a_large_grid_asks_only_for_cells_in_view() {
    let g = grid(5000);
    assert_eq!(g.max_scroll(), 1250.0 * 100.0 - 250.0);
    assert_eq!(g.visible(0.0), 0..12);
    assert_eq!(g.visible(50_080.0), 2000..2016);
    assert_eq!(g.visible(g.max_scroll()), 4988..5000);
    for scroll in [0.0, 50_080.0, g.max_scroll()] {
        for i in g.visible(scroll) {
            let cell = g.cell(i, scroll);
            assert!(cell.bottom() > 0.0 && cell.y < 250.0, "{i} @{scroll}");
            let middle = point(cell.x + 50.0, cell.y.max(0.0) + 1.0);
            assert_eq!(g.hit(middle, scroll), Some(i), "{i} @{scroll}");
        }
    }
    assert_eq!(g.hit(point(50.0, 250.0), 0.0), None, "below the area");
}

#[test]
fn row_and_page_steps_stop_at_the_ends() {
    // Rows 0..=3, the last one holds 12 and 13 only.
    let g = grid(14);
    assert_eq!(g.step(5, GridKey::Up), -4);
    assert_eq!(g.step(5, GridKey::Down), 4);
    assert_eq!(g.step(1, GridKey::Up), 0);
    assert_eq!(g.step(11, GridKey::Down), 2, "a short last row gives its last photo");
    assert_eq!(g.step(12, GridKey::Down), 0);
    assert_eq!(g.step(0, GridKey::Left), 0);
    assert_eq!(g.step(13, GridKey::Right), 0);
    assert_eq!(g.step(3, GridKey::Right), 1);
    // A page is 2 whole rows.
    assert_eq!(g.step(1, GridKey::PageDown), 8);
    assert_eq!(g.step(9, GridKey::PageDown), 4);
    assert_eq!(g.step(13, GridKey::PageDown), 0);
    assert_eq!(g.step(13, GridKey::PageUp), -8);
    assert_eq!(g.step(6, GridKey::PageUp), -4);
    assert_eq!(g.step(2, GridKey::PageUp), 0);
}

#[test]
fn reveal_scrolls_as_little_as_possible() {
    let g = grid(40);
    assert_eq!(g.reveal(20, 0.0), 350.0, "from below");
    assert_eq!(g.reveal(4, 350.0), 100.0, "from above");
    assert_eq!(g.reveal(8, 100.0), 100.0, "already visible");
    assert_eq!(g.reveal(999, 0.0), g.max_scroll());
    let low = GridGeometry::new(size(420.0, 40.0), 40, 100.0);
    assert_eq!(low.reveal(8, 0.0), 200.0, "the top of a cell higher than the area");
}

#[test]
fn degenerate_sizes_do_not_panic() {
    for (width, height, cell) in [(0.0, 0.0, 100.0), (f64::NAN, f64::NAN, f64::NAN), (300.0, 300.0, 0.0)] {
        let g = GridGeometry::new(size(width, height), 10, cell);
        assert!(g.columns() >= 1);
        g.visible(f64::NAN);
        g.hit(point(1.0, 1.0), f64::NAN);
        g.reveal(9, f64::NAN);
        g.step(5, GridKey::PageDown);
        let s = StripGeometry::new(size(width, height), 10, cell);
        s.visible(f64::NAN);
        s.hit(point(1.0, 1.0), f64::NAN);
        s.reveal(9, f64::NAN);
        s.step(5, GridKey::PageDown);
    }
}

#[test]
fn the_filmstrip_is_one_scrolled_row() {
    let s = StripGeometry::new(size(450.0, 92.0), 100, 100.0);
    assert_eq!(s.visible(0.0), 0..5);
    assert_eq!(s.visible(250.0), 2..7);
    assert_eq!(s.max_scroll(), 9550.0);
    assert_eq!(s.visible(s.max_scroll()), 95..100);
    assert_eq!(s.hit(point(0.0, 0.0), 250.0), Some(2));
    assert_eq!(s.hit(point(60.0, 91.0), 250.0), Some(3));
    assert_eq!(s.hit(point(60.0, 92.0), 250.0), None);
    assert_eq!(
        s.cell(3, 250.0),
        RectD {
            x: 50.0,
            y: 0.0,
            width: 100.0,
            height: 100.0
        }
    );
    assert_eq!(s.reveal(10, 0.0), 650.0);
    assert_eq!(s.reveal(1, 650.0), 100.0);
    assert_eq!(s.step(10, GridKey::Up), 0);
    assert_eq!(s.step(10, GridKey::Down), 0);
    assert_eq!(s.step(10, GridKey::PageDown), 4);
    assert_eq!(s.step(2, GridKey::PageUp), -2);
    assert_eq!(s.step(99, GridKey::Right), 0);
    assert_eq!(StripGeometry::new(size(450.0, 92.0), 0, 100.0).visible(0.0), 0..0);
}

#[test]
fn a_photo_is_shown_when_the_middle_of_its_cell_is_on_screen() {
    let g = grid(40);
    assert_eq!(g.content_height(), 1000.0);
    // Row 2 ends below the area of 250: its middle is at the edge, then just inside.
    assert!(!g.shows(8, 0.0));
    assert!(g.shows(8, 1.0));
    assert!(g.shows(0, 50.0), "the middle is on the top edge");
    assert!(!g.shows(0, 51.0));
    assert!(!g.shows(40, 750.0), "no such photo");
    assert!(!grid(0).shows(0, 0.0));
}
