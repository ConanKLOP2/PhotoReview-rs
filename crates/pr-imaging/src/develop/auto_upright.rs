//! Automatic upright (Rust-only): finds straight edges in a photo ([`super::lines`]), decides whether they say enough
//! about how the camera was held, and gives the values of the sliders. **It gives nothing when in doubt**: a wrong
//! correction is worse than none. Every threshold here is a choice checked on synthetic pictures only, not on photos.
//!
//! The edges are taken without the lens warp, in half diagonals from the middle (as in [`super::upright`]). An edge near
//! an axis is a candidate for that axis. [`AutoUprightMode::Level`] sets the straighten angle alone, to the lean that
//! most of the edges share. [`AutoUprightMode::Vertical`] finds the one point the edges that are upright on screen run
//! to (hypotheses from every pair of the longest ones, the best one refitted to its supporters), draws two exact lines
//! towards it and gives them to the solver of the guided upright; [`AutoUprightMode::Full`] does the same for the level
//! edges too. The result is accepted only when it brings the supporting edges to their axes.

use pr_core::edit::recipe::Perspective;
use pr_core::sync::CancelToken;

use crate::pixels::PixelBuffer;

use super::lens::Warp;
use super::lines::{Segment, segments};
use super::perspective::{DEFAULT_FOCAL, LEAST_W, turned_camera};
use super::proxy::shrink;
use super::render::LookError;
use super::upright::{GuideLine, Upright, solve};
use super::{Geometry, LensRecipe, Look};

/// The most pixels the edges are searched in: the cost does not grow with the photo past this.
const SEARCH_PIXELS: i64 = 1_200_000;

/// How far from an axis, in degrees, an edge counts for it: when levelling, and when looking for a common point.
const LEVEL_WINDOW: f64 = 15.0;
const POINT_WINDOW: f64 = 20.0;
/// How far apart two leans may be to agree, and from how far on a lean is another one, in degrees.
const SAME_LEAN: f64 = 1.0;
const OTHER_LEAN: f64 = 2.0;
/// How far, in degrees, an edge may point past the common point and still support it.
const AT_POINT: f64 = 1.0;
/// Another explanation with more than this share of the best one's weight makes the picture ambiguous.
const RIVAL: f64 = 0.5;
/// The share of the candidate length that has to agree: when levelling, and for a common point.
const LEVEL_SHARE: f64 = 0.5;
const POINT_SHARE: f64 = 0.6;
/// Pieces whose lines meet the middle axis nearer than this (half diagonals) are one line.
const ONE_LINE: f64 = 0.04;
/// The fewest different lines that speak for a lean or a point.
const FEWEST_LINES: usize = 3;
/// Levelling: the least total length, and the length of one edge that is enough by itself (a sea horizon) with the most
/// lean it may have then, in long sides and degrees.
const LEVEL_LENGTH: f64 = 0.6;
const LONE_EDGE: f64 = 0.6;
const LONE_LEAN: f64 = 8.0;
const MOST_LEAN: f64 = 12.0;
/// A common point: the least total length in long sides, and how far apart (half diagonals) the outer lines must be.
const POINT_LENGTH: f64 = 1.0;
const POINT_SPREAD: f64 = 0.5;
/// How much, in degrees, the point may turn the edges half a diagonal from the middle differently when the edges of one
/// line are left out.
const STEADY: f64 = 0.7;
/// The longest pieces that make hypotheses.
const HYPOTHESES: usize = 60;
/// The most accepted correction, in hundredths of a degree: the angles of the camera, and the straighten angle.
const MOST_ANGLE: i16 = 2000;
const MOST_STRAIGHTEN: i32 = 1200;
/// A change of every value by no more than this, in hundredths of a degree, is no change.
const NO_CHANGE: i32 = 15;
/// Afterwards the supporting edges lean by no more than this on average, and by this much less than before (degrees).
const LEFT_OVER: f64 = 0.8;
const BETTER_BY: f64 = 0.2;
/// The two lines given to the solver: how far from the middle, and half their length (half diagonals).
const DRAWN_AT: f64 = 0.4;
const DRAWN_HALF: f64 = 0.35;

/// What an automatic upright corrects.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoUprightMode {
    /// The straighten angle alone.
    Level,
    /// The edges that are upright on screen become parallel and upright.
    Vertical,
    /// Both directions; needs edges of both.
    Full,
}

/// Why there are no values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AutoUprightError {
    /// The edges do not say clearly enough what to correct.
    Weak,
    /// They say that there is nothing to correct.
    Straight,
    /// The picture could not be read.
    Unreadable,
    Canceled,
}

impl From<LookError> for AutoUprightError {
    fn from(error: LookError) -> Self {
        match error {
            LookError::Canceled => Self::Canceled,
            LookError::Pixels(_) => Self::Unreadable,
        }
    }
}

/// The values for the upright photo `base` as it was captured (not turned, any size). Of `look` count the lens
/// correction, the quarter turns (which edges are upright on screen) and the present straighten angle and perspective;
/// what the mode does not correct is returned as it is.
pub fn auto_upright(
    base: &PixelBuffer,
    look: &Look,
    mode: AutoUprightMode,
    cancel: &CancelToken,
) -> Result<Upright, AutoUprightError> {
    let small = shrink(base, SEARCH_PIXELS).map_err(|_| AutoUprightError::Unreadable)?;
    let picture = small.as_ref().unwrap_or(base);
    let found = segments(picture, cancel)?;
    let (width, height) = (picture.width(), picture.height());
    let warp = Warp::of(&look.lens, look.lens_profile(), look.database_profile(), width, height);
    let photo = Photo::new(width, height);
    let edges: Vec<Edge> = found
        .iter()
        .filter_map(|&Segment { from, to }| {
            let at = |(x, y): (f64, f64)| {
                let (x, y) = warp.map_or((x, y), |warp| warp.corrected(x, y));
                photo.normalised((x, y))
            };
            Edge::new(at(from), at(to))
        })
        .collect();
    decide(&edges, look, photo, mode, cancel)
}

/// The size of the searched picture.
#[derive(Debug, Clone, Copy)]
struct Photo {
    width: i32,
    height: i32,
}

impl Photo {
    fn new(width: i32, height: i32) -> Self {
        Self { width, height }
    }

    fn diagonal(self) -> f64 {
        f64::from(self.width).hypot(f64::from(self.height)) / 2.0
    }

    /// The long side in half diagonals.
    fn long(self) -> f64 {
        f64::from(self.width.max(self.height)) / self.diagonal()
    }

    fn normalised(self, (x, y): (f64, f64)) -> (f64, f64) {
        let diagonal = self.diagonal();
        (
            (x + 0.5 - f64::from(self.width) / 2.0) / diagonal,
            (y + 0.5 - f64::from(self.height) / 2.0) / diagonal,
        )
    }

    fn pixel(self, (x, y): (f64, f64)) -> (f64, f64) {
        let diagonal = self.diagonal();
        (
            x * diagonal + f64::from(self.width) / 2.0 - 0.5,
            y * diagonal + f64::from(self.height) / 2.0 - 0.5,
        )
    }
}

/// A straight edge, in half diagonals from the middle of the photo as captured.
#[derive(Debug, Clone, Copy)]
struct Edge {
    from: (f64, f64),
    to: (f64, f64),
    length: f64,
    /// Nearer to up and down than to across, as captured.
    upright: bool,
}

/// The degrees a direction leans clockwise from its axis: up and down (`upright`) or across.
fn lean_of((from, to): ((f64, f64), (f64, f64)), upright: bool) -> f64 {
    let (dx, dy) = (to.0 - from.0, to.1 - from.1);
    if upright {
        let turn = if dy < 0.0 { -1.0 } else { 1.0 };
        -(dx * turn).atan2(dy * turn).to_degrees()
    } else {
        let turn = if dx < 0.0 { -1.0 } else { 1.0 };
        (dy * turn).atan2(dx * turn).to_degrees()
    }
}

impl Edge {
    fn new(from: (f64, f64), to: (f64, f64)) -> Option<Self> {
        let length = (to.0 - from.0).hypot(to.1 - from.1);
        (length.is_finite() && length > 0.0).then(|| Self {
            from,
            to,
            length,
            upright: (to.1 - from.1).abs() > (to.0 - from.0).abs(),
        })
    }

    fn lean(&self) -> f64 {
        lean_of((self.from, self.to), self.upright)
    }

    /// Where its line meets the middle axis across it.
    fn offset(&self) -> f64 {
        let (dx, dy) = (self.to.0 - self.from.0, self.to.1 - self.from.1);
        if self.upright {
            self.from.0 - self.from.1 * dx / dy
        } else {
            self.from.1 - self.from.0 * dy / dx
        }
    }

    /// The line through it, `a x + b y + c = 0` with `(a, b)` of length 1.
    fn line(&self) -> [f64; 3] {
        let (dx, dy) = (self.to.0 - self.from.0, self.to.1 - self.from.1);
        let (a, b) = (-dy / self.length, dx / self.length);
        [a, b, -(a * self.from.0 + b * self.from.1)]
    }

    /// The degrees between it and the way from its middle to `point` (homogeneous).
    fn off(&self, [x, y, w]: [f64; 3]) -> f64 {
        let middle = ((self.from.0 + self.to.0) / 2.0, (self.from.1 + self.to.1) / 2.0);
        let towards = (x - w * middle.0, y - w * middle.1);
        let along = (self.to.0 - self.from.0, self.to.1 - self.from.1);
        if towards.0.hypot(towards.1) < 1e-12 {
            return 90.0;
        }
        let cross = along.0 * towards.1 - along.1 * towards.0;
        let dot = along.0 * towards.0 + along.1 * towards.1;
        cross.abs().atan2(dot.abs()).to_degrees()
    }
}

/// The different lines among `edges`, each as its pieces.
fn lines_of<'a>(edges: &[&'a Edge]) -> Vec<Vec<&'a Edge>> {
    let mut sorted = edges.to_vec();
    sorted.sort_by(|a, b| {
        (a.upright, a.offset())
            .partial_cmp(&(b.upright, b.offset()))
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    let mut lines: Vec<Vec<&Edge>> = Vec::new();
    for edge in sorted {
        match lines.last_mut() {
            Some(line)
                if line.first().is_some_and(|first| {
                    first.upright == edge.upright && edge.offset() - first.offset() <= ONE_LINE
                }) =>
            {
                line.push(edge);
            }
            _ => lines.push(vec![edge]),
        }
    }
    lines
}

fn length_of(edges: &[&Edge]) -> f64 {
    edges.iter().map(|edge| edge.length).sum()
}

/// The weight that speaks for `lean` among `(lean, length)`.
fn support(leans: &[(f64, f64)], lean: f64) -> f64 {
    leans
        .iter()
        .map(|&(other, length)| length * (1.0 - ((other - lean) / SAME_LEAN).powi(2)).max(0.0))
        .sum()
}

/// The lean in degrees that the edges share, as they appear under the present perspective without a straighten angle.
fn shared_lean(edges: &[Edge], look: &Look, long: f64) -> Result<f64, AutoUprightError> {
    let values = look.geometry.clamped().perspective;
    let seen: Vec<Edge> = edges
        .iter()
        .filter_map(|edge| under(edge, values, 0))
        .filter(|edge| edge.lean().abs() <= LEVEL_WINDOW)
        .collect();
    let leans: Vec<(f64, f64)> = seen.iter().map(|edge| (edge.lean(), edge.length)).collect();
    let (best, weight) = leans
        .iter()
        .map(|&(lean, _)| (lean, support(&leans, lean)))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .ok_or(AutoUprightError::Weak)?;
    let agree: Vec<&Edge> = seen
        .iter()
        .filter(|edge| (edge.lean() - best).abs() <= SAME_LEAN)
        .collect();
    let squares: f64 = agree.iter().map(|edge| edge.length * edge.length).sum();
    let lean = agree
        .iter()
        .map(|edge| edge.length * edge.length * edge.lean())
        .sum::<f64>()
        / squares;
    let rival = leans
        .iter()
        .filter(|(other, _)| (other - lean).abs() > OTHER_LEAN)
        .map(|&(other, _)| support(&leans, other))
        .fold(0.0, f64::max);
    let total: f64 = leans.iter().map(|&(_, length)| length).sum();
    let agreeing = length_of(&agree);
    let many = lines_of(&agree).len() >= FEWEST_LINES && agreeing >= LEVEL_LENGTH * long;
    let lone = lean.abs() <= LONE_LEAN && agree.iter().any(|edge| edge.length >= LONE_EDGE * long);
    let clear = agreeing >= LEVEL_SHARE * total && rival <= RIVAL * weight;
    if (many || lone) && clear && lean.abs() <= MOST_LEAN {
        Ok(lean)
    } else {
        Err(AutoUprightError::Weak)
    }
}

fn cross(a: [f64; 3], b: [f64; 3]) -> [f64; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// The unit point nearest to all the lines of `edges`: the eigenvector of the smallest eigenvalue of the sum of
/// `line line^T`, weighted by the squared length, by Jacobi rotations.
fn meeting(edges: &[&Edge]) -> [f64; 3] {
    let mut matrix = [[0.0_f64; 3]; 3];
    for edge in edges {
        let line = edge.line();
        for (row, a) in matrix.iter_mut().zip(line) {
            for (entry, b) in row.iter_mut().zip(line) {
                *entry += edge.length * edge.length * a * b;
            }
        }
    }
    let mut vectors = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];
    for _ in 0..30 {
        for (p, q) in [(0, 1), (0, 2), (1, 2)] {
            if matrix[p][q].abs() < 1e-18 {
                continue;
            }
            let angle = 0.5 * (2.0 * matrix[p][q]).atan2(matrix[q][q] - matrix[p][p]);
            let (sin, cos) = angle.sin_cos();
            let turn = |a: f64, b: f64| (cos * a - sin * b, sin * a + cos * b);
            for row in &mut matrix {
                (row[p], row[q]) = turn(row[p], row[q]);
            }
            let (first, second) = (matrix[p], matrix[q]);
            for column in 0..3 {
                (matrix[p][column], matrix[q][column]) = turn(first[column], second[column]);
            }
            for row in &mut vectors {
                (row[p], row[q]) = turn(row[p], row[q]);
            }
        }
    }
    let least = (0..3)
        .min_by(|&a, &b| matrix[a][a].total_cmp(&matrix[b][b]))
        .unwrap_or(2);
    vectors.map(|row| row[least])
}

fn weight_at(edges: &[&Edge], point: [f64; 3]) -> f64 {
    edges
        .iter()
        .map(|edge| edge.length * (1.0 - (edge.off(point) / AT_POINT).powi(2)).max(0.0))
        .sum()
}

/// The point of the best pair among the longest of `edges`, with its weight.
fn best_point(edges: &[&Edge], cancel: &CancelToken) -> Result<Option<([f64; 3], f64)>, AutoUprightError> {
    let mut longest = edges.to_vec();
    longest.sort_by(|a, b| b.length.total_cmp(&a.length));
    longest.truncate(HYPOTHESES);
    let mut best: Option<([f64; 3], f64)> = None;
    for (index, first) in longest.iter().enumerate() {
        if cancel.is_canceled() {
            return Err(AutoUprightError::Canceled);
        }
        for second in longest.iter().skip(index + 1) {
            if (first.offset() - second.offset()).abs() <= 2.0 * ONE_LINE {
                continue;
            }
            let point = cross(first.line(), second.line());
            let size = point.iter().map(|v| v * v).sum::<f64>().sqrt();
            if size <= 0.0 {
                continue;
            }
            let point = point.map(|v| v / size);
            let weight = weight_at(edges, point);
            if best.is_none_or(|(_, most)| weight > most) {
                best = Some((point, weight));
            }
        }
    }
    Ok(best)
}

/// The degrees the way from a place half a diagonal to either side of the middle to `point` leans from the axis.
fn turns_at(point: [f64; 3], upright: bool) -> [f64; 2] {
    [-0.5, 0.5].map(|at| {
        let from = if upright { (at, 0.0) } else { (0.0, at) };
        let way = (point[0] - point[2] * from.0, point[1] - point[2] * from.1);
        lean_of((from, (from.0 + way.0, from.1 + way.1)), upright)
    })
}

/// The common point of the edges of one direction and its supporters; an error without a clear one.
fn common_point<'a>(
    edges: &'a [Edge],
    upright: bool,
    long: f64,
    cancel: &CancelToken,
) -> Result<([f64; 3], Vec<&'a Edge>), AutoUprightError> {
    let candidates: Vec<&Edge> = edges
        .iter()
        .filter(|edge| edge.upright == upright && edge.lean().abs() <= POINT_WINDOW)
        .collect();
    let (mut point, _) = best_point(&candidates, cancel)?.ok_or(AutoUprightError::Weak)?;
    let supporters = |point: [f64; 3]| -> Vec<&'a Edge> {
        candidates
            .iter()
            .copied()
            .filter(|edge| edge.off(point) < AT_POINT)
            .collect()
    };
    for _ in 0..2 {
        point = meeting(&supporters(point));
    }
    let agree = supporters(point);
    let lines = lines_of(&agree);
    let offsets = || agree.iter().map(|edge| edge.offset());
    let spread = offsets().fold(f64::NEG_INFINITY, f64::max) - offsets().fold(f64::INFINITY, f64::min);
    let enough = lines.len() >= FEWEST_LINES
        && spread >= POINT_SPREAD
        && length_of(&agree) >= POINT_LENGTH * long
        && length_of(&agree) >= POINT_SHARE * length_of(&candidates);
    if !enough {
        return Err(AutoUprightError::Weak);
    }
    let others: Vec<&Edge> = candidates
        .iter()
        .copied()
        .filter(|edge| edge.off(point) >= AT_POINT)
        .collect();
    if let Some((_, rival)) = best_point(&others, cancel)?
        && rival > RIVAL * weight_at(&agree, point)
    {
        return Err(AutoUprightError::Weak);
    }
    // No single line may decide the point.
    let whole = turns_at(point, upright);
    for left_out in 0..lines.len() {
        let rest: Vec<&Edge> = lines
            .iter()
            .enumerate()
            .filter(|&(index, _)| index != left_out)
            .flat_map(|(_, line)| line.iter().copied())
            .collect();
        let without = turns_at(meeting(&rest), upright);
        if whole.iter().zip(without).any(|(a, b)| (a - b).abs() > STEADY) {
            return Err(AutoUprightError::Weak);
        }
    }
    Ok((point, agree))
}

/// Two exact lines towards `point`, one at each side of the middle.
fn drawn(point: [f64; 3], upright: bool, photo: Photo) -> [GuideLine; 2] {
    [-DRAWN_AT, DRAWN_AT].map(|at| {
        let middle = if upright { (at, 0.0) } else { (0.0, at) };
        let way = (point[0] - point[2] * middle.0, point[1] - point[2] * middle.1);
        let size = way.0.hypot(way.1);
        let step = (way.0 / size * DRAWN_HALF, way.1 / size * DRAWN_HALF);
        GuideLine {
            from: photo.pixel((middle.0 - step.0, middle.1 - step.1)),
            to: photo.pixel((middle.0 + step.0, middle.1 + step.1)),
        }
    })
}

/// `edge` in the picture with these values.
fn under(edge: &Edge, values: Perspective, straighten: i32) -> Option<Edge> {
    let focal = if values.focal == 0 { DEFAULT_FOCAL } else { values.focal };
    let angle = |hundredths: i32| (f64::from(hundredths) / 100.0).to_radians();
    let camera = turned_camera(
        (angle(values.vertical.into()), angle(values.horizontal.into())),
        angle(straighten),
        f64::from(focal) / 100.0,
        values.aspect,
    );
    let seen = |(a, b): (f64, f64)| {
        let [s, r, w] = camera.map(|row| row[0] * a + row[1] * b + row[2]);
        (w >= LEAST_W).then(|| (s / w, r / w))
    };
    let (from, to) = (seen(edge.from)?, seen(edge.to)?);
    Edge::new(from, to).map(|seen| Edge {
        upright: edge.upright,
        ..seen
    })
}

/// The mean lean of `edges` with these values, in degrees, weighted by length.
fn left_over(edges: &[&Edge], values: Upright, aspect: i8) -> Option<f64> {
    let perspective = Perspective {
        vertical: values.vertical,
        horizontal: values.horizontal,
        focal: values.focal,
        aspect,
        ..Perspective::default()
    };
    let mut sum = 0.0;
    let mut total = 0.0;
    for edge in edges {
        let seen = under(edge, perspective, values.straighten)?;
        sum += seen.length * seen.lean().abs();
        total += seen.length;
    }
    (total > 0.0).then(|| sum / total)
}

/// The values the sliders have now.
fn present(geometry: Geometry) -> Upright {
    Upright {
        vertical: geometry.perspective.vertical,
        horizontal: geometry.perspective.horizontal,
        straighten: geometry.straighten,
        focal: geometry.perspective.focal,
    }
}

fn unchanged(a: Upright, b: Upright) -> bool {
    let near = |a: i32, b: i32| (a - b).abs() <= NO_CHANGE;
    near(a.vertical.into(), b.vertical.into())
        && near(a.horizontal.into(), b.horizontal.into())
        && near(a.straighten, b.straighten)
}

fn decide(
    edges: &[Edge],
    look: &Look,
    photo: Photo,
    mode: AutoUprightMode,
    cancel: &CancelToken,
) -> Result<Upright, AutoUprightError> {
    let geometry = look.geometry.clamped();
    let now = present(geometry);
    if mode == AutoUprightMode::Level {
        let lean = shared_lean(edges, look, photo.long())?;
        // The straighten angle turns the picture clockwise, after the perspective.
        let found = Upright {
            straighten: (-lean * 100.0).round() as i32,
            ..now
        };
        return if unchanged(found, now) {
            Err(AutoUprightError::Straight)
        } else {
            Ok(found)
        };
    }

    // Quarter turns swap which captured direction is upright on screen.
    let upright = geometry.turns % 2 == 0;
    let directions: &[bool] = match mode {
        AutoUprightMode::Full => &[true, false],
        _ if upright => &[true],
        _ => &[false],
    };
    let mut lines = Vec::new();
    let mut agree = Vec::new();
    for &direction in directions {
        let (point, supporters) = common_point(edges, direction, photo.long(), cancel)?;
        lines.extend(drawn(point, direction, photo));
        agree.extend(supporters);
    }
    // The lines are free of the lens warp already.
    let plain = Look {
        geometry: Geometry {
            turns: geometry.turns,
            perspective: Perspective {
                aspect: geometry.perspective.aspect,
                ..Perspective::default()
            },
            ..Geometry::default()
        },
        lens: LensRecipe::default(),
        profile: None,
        database: None,
        ..look.clone()
    };
    let solved = solve(&lines, &plain, photo.width, photo.height).map_err(|_| AutoUprightError::Weak)?;
    let mut found = solved;
    if mode == AutoUprightMode::Vertical {
        // The angle of the other direction stays the user's.
        if upright {
            found.horizontal = now.horizontal;
        } else {
            found.vertical = now.vertical;
        }
    }
    if found.vertical == 0 && found.horizontal == 0 {
        found.focal = 0;
    } else if found.focal == 0 {
        found.focal = now.focal;
    }
    if unchanged(found, now) {
        return Err(AutoUprightError::Straight);
    }
    let moderate = |angle: i16| angle.unsigned_abs() <= MOST_ANGLE.unsigned_abs();
    let in_range = moderate(found.vertical) && moderate(found.horizontal) && found.straighten.abs() <= MOST_STRAIGHTEN;
    let aspect = geometry.perspective.aspect;
    let before = left_over(&agree, now, aspect);
    let after = left_over(&agree, found, aspect);
    match (before, after) {
        (Some(before), Some(after)) if in_range && after <= LEFT_OVER && after <= before - BETTER_BY => Ok(found),
        _ => Err(AutoUprightError::Weak),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PHOTO: Photo = Photo {
        width: 1200,
        height: 800,
    };

    fn edge(from: (f64, f64), to: (f64, f64)) -> Edge {
        Edge::new(from, to).expect("an edge")
    }

    /// An edge of length 0.8 through `(x, y)` that leans by `lean` degrees.
    fn leaning((x, y): (f64, f64), lean: f64, upright: bool) -> Edge {
        let (sin, cos) = lean.to_radians().sin_cos();
        let half = if upright {
            (-sin * 0.4, cos * 0.4)
        } else {
            (cos * 0.4, sin * 0.4)
        };
        edge((x - half.0, y - half.1), (x + half.0, y + half.1))
    }

    fn run(edges: &[Edge], mode: AutoUprightMode) -> Result<Upright, AutoUprightError> {
        decide(edges, &Look::default(), PHOTO, mode, &CancelToken::new())
    }

    #[test]
    fn level_follows_the_common_lean_and_one_long_horizon_is_enough() {
        let three: Vec<Edge> = [-0.3, 0.0, 0.3].map(|y| leaning((0.0, y), 3.0, false)).to_vec();
        assert_eq!(run(&three, AutoUprightMode::Level).expect("found").straighten, -300);
        let horizon = [edge((-0.8, 0.0), (0.8, 0.05))];
        let found = run(&horizon, AutoUprightMode::Level).expect("found");
        assert!((-182..=-176).contains(&found.straighten), "{found:?}");
        let level = [edge((-0.8, 0.0), (0.8, 0.0))];
        assert_eq!(run(&level, AutoUprightMode::Level), Err(AutoUprightError::Straight));
    }

    #[test]
    fn level_refuses_little_disagreeing_or_steep_evidence() {
        let weak = Err(AutoUprightError::Weak);
        assert_eq!(run(&[], AutoUprightMode::Level), weak);
        assert_eq!(run(&[leaning((0.0, 0.0), 3.0, false)], AutoUprightMode::Level), weak);
        // Two long diagonals, and a steep horizon.
        let pair = [edge((-0.8, -0.2), (0.6, 0.1)), edge((-0.6, 0.2), (0.8, 0.5))];
        assert_eq!(run(&pair, AutoUprightMode::Level), weak);
        // The two sides of a tower seen from below.
        let tower = [-7.0, 7.0].map(|lean| leaning((lean / 25.0, 0.0), lean, true));
        assert_eq!(run(&tower, AutoUprightMode::Level), weak);
        let split = [-6.0, -6.0, 5.0, 5.0]
            .iter()
            .zip([-0.3, -0.1, 0.1, 0.3])
            .map(|(&lean, y)| leaning((0.0, y), lean, false))
            .collect::<Vec<_>>();
        assert_eq!(run(&split, AutoUprightMode::Level), weak);
    }

    #[test]
    fn two_lines_or_lines_close_together_give_no_point() {
        let two = [-4.0, 4.0].map(|lean| leaning((lean / 10.0, 0.0), lean, true));
        assert_eq!(run(&two, AutoUprightMode::Vertical), Err(AutoUprightError::Weak));
        let close = [-0.05, 0.0, 0.05].map(|x| leaning((x, 0.0), x * 40.0, true));
        assert_eq!(run(&close, AutoUprightMode::Vertical), Err(AutoUprightError::Weak));
    }

    #[test]
    fn cancel_is_reported() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let edges = [-0.5, 0.0, 0.5].map(|x| leaning((x, 0.0), x * 8.0, true));
        let answer = decide(&edges, &Look::default(), PHOTO, AutoUprightMode::Vertical, &cancel);
        assert_eq!(answer, Err(AutoUprightError::Canceled));
    }
}
