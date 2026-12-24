//! Rust-only (no C# counterpart): the geometry of the crop frame (`docs/WORKSPACE-PLAN.md`, W15). Pixels of the upright
//! photo in, pixels out; nothing here knows the screen or the recipe.

use pr_core::edit::recipe::CropRect;

use crate::input::primitives::RectD;

/// The shortest side a drag leaves, as a share of the photo's shorter side: the handles stay apart.
const MIN_SIDE_SHARE: f64 = 0.02;

/// What is dragged: an edge (one field 0), a corner, or (both 0) the whole frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CropPart {
    /// -1 the left edge, 1 the right one.
    pub horizontal: i8,
    /// -1 the top edge, 1 the bottom one.
    pub vertical: i8,
}

impl CropPart {
    /// The inside first, then the edges, then the corners: later ones lie on top.
    pub const ALL: [Self; 9] = [
        Self::at(0, 0),
        Self::at(-1, 0),
        Self::at(1, 0),
        Self::at(0, -1),
        Self::at(0, 1),
        Self::at(-1, -1),
        Self::at(1, -1),
        Self::at(-1, 1),
        Self::at(1, 1),
    ];

    pub const fn at(horizontal: i8, vertical: i8) -> Self {
        Self { horizontal, vertical }
    }
}

/// The inner lines of a grid of `cells` by `cells` over `photo`, one unit thick: those across first. Nothing for a
/// photo without a size or for fewer than two cells.
pub fn grid_lines(photo: RectD, cells: u32) -> Vec<RectD> {
    let usable = |side: f64| side.is_finite() && side > 0.0;
    if !photo.x.is_finite() || !photo.y.is_finite() || !usable(photo.width) || !usable(photo.height) {
        return Vec::new();
    }
    let share = |line: u32| f64::from(line) / f64::from(cells);
    let across = (1..cells).map(|line| RectD {
        y: photo.y + photo.height * share(line),
        height: 1.0,
        ..photo
    });
    let down = (1..cells).map(|line| RectD {
        x: photo.x + photo.width * share(line),
        width: 1.0,
        ..photo
    });
    across.chain(down).collect()
}

/// One axis: the side at `edge` (-1 start, 1 end) moves by `delta`, the other one stays. The new length, unlimited.
fn stretched(length: f64, edge: i8, delta: f64) -> f64 {
    length + f64::from(edge) * delta
}

/// `value` within `low..=high`; `high` wins when the two cross.
fn limited(value: f64, low: f64, high: f64) -> f64 {
    value.max(low).min(high)
}

/// The room of a side: from the fixed edge to the border it moves towards, or (0) both ways from the middle.
fn room(start: f64, length: f64, edge: i8, full: f64) -> f64 {
    match edge {
        1 => full - start,
        -1 => start + length,
        _ => {
            let middle = start + length / 2.0;
            2.0 * middle.min(full - middle)
        }
    }
}

/// Where a side of the new `length` starts: the fixed edge, or (0) the middle, stays.
fn origin(start: f64, old: f64, edge: i8, length: f64) -> f64 {
    match edge {
        1 => start,
        -1 => start + old - length,
        _ => start + (old - length) / 2.0,
    }
}

/// `start` with `part` moved by `delta` (photo pixels), inside a photo of `size`. With `ratio` (width / height) the frame
/// keeps that shape: a corner keeps the opposite corner, an edge keeps the opposite edge and grows from its middle.
pub fn dragged(start: CropRect, part: CropPart, delta: (f64, f64), size: (i32, i32), ratio: Option<f64>) -> CropRect {
    let (full_w, full_h) = (f64::from(size.0.max(1)), f64::from(size.1.max(1)));
    let (x, y) = (f64::from(start.x), f64::from(start.y));
    let (w, h) = (f64::from(start.width), f64::from(start.height));
    let (dx, dy) = delta;
    if !dx.is_finite() || !dy.is_finite() {
        return start;
    }
    let CropPart { horizontal, vertical } = part;
    if horizontal == 0 && vertical == 0 {
        return CropRect {
            x: limited(x + dx, 0.0, full_w - w).round() as i32,
            y: limited(y + dy, 0.0, full_h - h).round() as i32,
            ..start
        };
    }
    let shortest = (full_w.min(full_h) * MIN_SIDE_SHARE).max(1.0);
    let (wide, high) = (stretched(w, horizontal, dx), stretched(h, vertical, dy));
    let (new_w, new_h) = match ratio.filter(|ratio| ratio.is_finite() && *ratio > 0.0) {
        Some(ratio) => {
            let wanted = match (horizontal, vertical) {
                (0, _) => high * ratio,
                (_, 0) => wide,
                // The pointer rarely follows the diagonal: the side it pulled further counts.
                _ => wide.max(high * ratio),
            };
            let room = room(x, w, horizontal, full_w).min(room(y, h, vertical, full_h) * ratio);
            let width = limited(wanted, shortest.max(shortest * ratio), room);
            (width, width / ratio)
        }
        None => {
            let side = |wanted: f64, old: f64, start: f64, edge: i8, full: f64| match edge {
                0 => old,
                _ => limited(wanted, shortest, room(start, old, edge, full)),
            };
            (side(wide, w, x, horizontal, full_w), side(high, h, y, vertical, full_h))
        }
    };
    // Whole pixels, and never past a border by the rounding.
    let whole = |start: f64, length: f64, full: f64| {
        let length = limited(length.round(), 1.0, full);
        (limited(start.round(), 0.0, full - length) as i32, length as i32)
    };
    let (left, width) = whole(origin(x, w, horizontal, new_w), new_w, full_w);
    let (top, height) = whole(origin(y, h, vertical, new_h), new_h, full_h);
    CropRect {
        x: left,
        y: top,
        width,
        height,
    }
}
