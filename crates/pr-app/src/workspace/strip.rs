//! Rust-only (no C# counterpart): the geometry of the thumbnail grid and the one-row filmstrip (ADR-D-2026-12-24).
//! Coordinates are relative to the top left corner of the area; cells are square; only visible cells are asked for.

use std::ops::Range;

use crate::input::primitives::{PointD, RectD, SizeD};

use super::covers;

/// Keys that move the selection.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GridKey {
    Left,
    Right,
    Up,
    Down,
    PageUp,
    PageDown,
}

fn length(value: f64) -> f64 {
    if value.is_finite() { value.max(0.0) } else { 0.0 }
}

fn cell_size(value: f64) -> f64 {
    if value.is_finite() { value.max(1.0) } else { 1.0 }
}

fn offset(scroll: f64) -> f64 {
    if scroll.is_nan() { 0.0 } else { scroll }
}

/// How many whole cells fit into `extent`, at least 1. The float to integer `as` saturates.
fn fitting(extent: f64, cell: f64) -> usize {
    ((extent / cell).floor() as usize).max(1)
}

fn relative(from: usize, to: usize) -> i32 {
    let distance = i32::try_from(from.abs_diff(to)).unwrap_or(i32::MAX);
    if to >= from { distance } else { -distance }
}

/// The smallest change of `scroll` that shows `start..start + size` in a view of `view`.
fn revealed(start: f64, size: f64, scroll: f64, view: f64, max_scroll: f64) -> f64 {
    let mut result = offset(scroll);
    if start + size > result + view {
        result = start + size - view;
    }
    // Checked second: in a view smaller than a cell the start of the cell wins.
    if start < result {
        result = start;
    }
    result.clamp(0.0, max_scroll)
}

/// Rows of square cells, centred horizontally, scrolled vertically.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridGeometry {
    area: SizeD,
    count: usize,
    cell: f64,
}

impl GridGeometry {
    pub fn new(area: SizeD, count: usize, cell: f64) -> Self {
        Self {
            area: SizeD {
                width: length(area.width),
                height: length(area.height),
            },
            count,
            cell: cell_size(cell),
        }
    }

    /// Cells in a row, at least 1.
    pub fn columns(&self) -> usize {
        fitting(self.area.width, self.cell)
    }

    fn rows(&self) -> usize {
        self.count.div_ceil(self.columns())
    }

    fn margin(&self) -> f64 {
        ((self.area.width - self.columns() as f64 * self.cell) / 2.0).max(0.0)
    }

    /// Height of all rows.
    pub fn content_height(&self) -> f64 {
        self.rows() as f64 * self.cell
    }

    pub fn max_scroll(&self) -> f64 {
        (self.content_height() - self.area.height).max(0.0)
    }

    /// Photo `i` is on screen: the vertical centre of its cell lies in the area.
    pub fn shows(&self, i: usize, scroll: f64) -> bool {
        if i >= self.count || self.area.width <= 0.0 {
            return false;
        }
        let cell = self.cell(i, scroll);
        (0.0..self.area.height).contains(&(cell.y + cell.height / 2.0))
    }

    pub fn cell(&self, i: usize, scroll: f64) -> RectD {
        let columns = self.columns();
        RectD {
            x: self.margin() + (i % columns) as f64 * self.cell,
            y: (i / columns) as f64 * self.cell - offset(scroll),
            width: self.cell,
            height: self.cell,
        }
    }

    /// The photos whose cells touch the area.
    pub fn visible(&self, scroll: f64) -> Range<usize> {
        if self.count == 0 || self.area.height <= 0.0 {
            return 0..0;
        }
        let scroll = offset(scroll);
        let columns = self.columns();
        let first = (scroll / self.cell).floor() as usize;
        let end = ((scroll + self.area.height) / self.cell).ceil() as usize;
        first.saturating_mul(columns).min(self.count)..end.saturating_mul(columns).min(self.count)
    }

    pub fn hit(&self, p: PointD, scroll: f64) -> Option<usize> {
        let area = RectD {
            x: 0.0,
            y: 0.0,
            width: self.area.width,
            height: self.area.height,
        };
        let x = p.x - self.margin();
        let y = p.y + offset(scroll);
        if !covers(area, p) || x < 0.0 || y < 0.0 {
            return None;
        }
        let column = (x / self.cell).floor() as usize;
        if column >= self.columns() {
            return None;
        }
        let row = (y / self.cell).floor() as usize;
        let i = row.saturating_mul(self.columns()).saturating_add(column);
        (i < self.count).then_some(i)
    }

    /// The scroll offset that shows photo `i`.
    pub fn reveal(&self, i: usize, scroll: f64) -> f64 {
        let Some(last) = self.count.checked_sub(1) else {
            return 0.0;
        };
        let row = i.min(last) / self.columns();
        revealed(
            row as f64 * self.cell,
            self.cell,
            scroll,
            self.area.height,
            self.max_scroll(),
        )
    }

    /// How far the selection at `i` moves for `key`: a relative step that stays inside the list.
    pub fn step(&self, i: usize, key: GridKey) -> i32 {
        let Some(last) = self.count.checked_sub(1) else {
            return 0;
        };
        let i = i.min(last);
        let columns = self.columns();
        let (row, column) = (i / columns, i % columns);
        let last_row = last / columns;
        let page = fitting(self.area.height, self.cell);
        let in_row = |row: usize| row.saturating_mul(columns).saturating_add(column).min(last);
        let target = match key {
            GridKey::Left => i.saturating_sub(1),
            GridKey::Right => i.saturating_add(1).min(last),
            GridKey::Up if row == 0 => i,
            GridKey::Up => in_row(row - 1),
            GridKey::Down if row == last_row => i,
            GridKey::Down => in_row(row + 1),
            GridKey::PageUp => in_row(row.saturating_sub(page)),
            GridKey::PageDown => in_row(row.saturating_add(page).min(last_row)),
        };
        relative(i, target)
    }
}

/// One row of square cells, scrolled horizontally.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct StripGeometry {
    area: SizeD,
    count: usize,
    cell: f64,
}

impl StripGeometry {
    pub fn new(area: SizeD, count: usize, cell: f64) -> Self {
        Self {
            area: SizeD {
                width: length(area.width),
                height: length(area.height),
            },
            count,
            cell: cell_size(cell),
        }
    }

    pub fn max_scroll(&self) -> f64 {
        (self.count as f64 * self.cell - self.area.width).max(0.0)
    }

    pub fn cell(&self, i: usize, scroll: f64) -> RectD {
        RectD {
            x: i as f64 * self.cell - offset(scroll),
            y: 0.0,
            width: self.cell,
            height: self.cell,
        }
    }

    /// The photos whose cells touch the area.
    pub fn visible(&self, scroll: f64) -> Range<usize> {
        if self.count == 0 || self.area.width <= 0.0 {
            return 0..0;
        }
        let scroll = offset(scroll);
        let first = (scroll / self.cell).floor() as usize;
        let end = ((scroll + self.area.width) / self.cell).ceil() as usize;
        first.min(self.count)..end.min(self.count)
    }

    pub fn hit(&self, p: PointD, scroll: f64) -> Option<usize> {
        let row = RectD {
            x: 0.0,
            y: 0.0,
            width: self.area.width,
            height: self.area.height.min(self.cell),
        };
        let x = p.x + offset(scroll);
        if !covers(row, p) || x < 0.0 {
            return None;
        }
        let i = (x / self.cell).floor() as usize;
        (i < self.count).then_some(i)
    }

    /// The scroll offset that shows photo `i`.
    pub fn reveal(&self, i: usize, scroll: f64) -> f64 {
        let Some(last) = self.count.checked_sub(1) else {
            return 0.0;
        };
        revealed(
            i.min(last) as f64 * self.cell,
            self.cell,
            scroll,
            self.area.width,
            self.max_scroll(),
        )
    }

    /// How far the selection at `i` moves for `key`; Up and Down do nothing in one row.
    pub fn step(&self, i: usize, key: GridKey) -> i32 {
        let Some(last) = self.count.checked_sub(1) else {
            return 0;
        };
        let i = i.min(last);
        let page = fitting(self.area.width, self.cell);
        let target = match key {
            GridKey::Left => i.saturating_sub(1),
            GridKey::Right => i.saturating_add(1).min(last),
            GridKey::Up | GridKey::Down => i,
            GridKey::PageUp => i.saturating_sub(page),
            GridKey::PageDown => i.saturating_add(page).min(last),
        };
        relative(i, target)
    }
}
