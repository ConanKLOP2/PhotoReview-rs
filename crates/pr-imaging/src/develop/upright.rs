//! Guided upright (Rust-only): the two angles, the straighten angle and the focal length that bring two to four lines
//! drawn on a photo to the axis each is nearer to. The camera is that of `perspective`.
//!
//! A line is upright when its ends are more apart down than across, else level, in the upright photo as captured; quarter
//! turns swap both, so the drawn lines keep their pairing. The unknowns are found by Levenberg-Marquardt on the sine of
//! the angle each line is off, with a small pull to no tilt and to the usual focal length, so that lines that do not fix
//! every value choose a small tilt. The pull to no tilt starts strong and is weakened step by step. Two lines leave a
//! narrow curved valley of answers, along which plain steps creep and stop far from its bottom, so each of their steps
//! is also brought back to where both lines are straight. That bottom is the smallest tilt near the start: it is not
//! proven to be the smallest of all, and when it lies past a slider the lines are refused. The same input gives the same
//! bits.

use super::Look;
use super::lens::Warp;
use super::perspective::{DEFAULT_FOCAL, LEAST_W, turned_camera};
use pr_core::edit::recipe::{PERSPECTIVE_ANGLE_LIMIT, STRAIGHTEN_LIMIT};

const FEWEST_LINES: usize = 2;
const MOST_LINES: usize = 4;

/// The shortest line, and the distance below which two ends are the same, as shares of the long side.
const SHORTEST: f64 = 0.05;
const SAME_END: f64 = 0.01;

/// A coordinate further from 0 than this many long sides cannot be a drawn line.
const FARTHEST: f64 = 4.0;

/// How far off its axis a line may stay, in degrees.
const WORST_DEGREES: f64 = 1.5;

/// The weights of the pull to no tilt (per radian; the first step's and the final one) and to the usual focal length
/// (per natural logarithm).
const FIRST_TILT_WEIGHT: f64 = 0.1;
const TILT_WEIGHT: f64 = 1e-4;
const FOCAL_WEIGHT: f64 = 1e-3;

/// The unknowns: the two angles and the straighten angle in radians, and the logarithm of the focal length.
const UNKNOWNS: usize = 4;
const RESIDUALS: usize = MOST_LINES + 3;

const ITERATIONS: u32 = 60;
const DIFFERENCE: f64 = 1e-6;
const FIRST_DAMPING: f64 = 1e-3;
const LEAST_DAMPING: f64 = 1e-9;
const MOST_DAMPING: f64 = 1e12;
/// Keeps the step back to two straight lines finite when both ask for the same change.
const RIDGE: f64 = 1e-9;

/// Bounds of the search, wider than what is accepted, so that a solution out of range is seen as one.
const ANGLE_BOUND: f64 = std::f64::consts::FRAC_PI_3;
const STRAIGHTEN_BOUND: f64 = std::f64::consts::FRAC_PI_4;
const LONGEST_FOCAL: f64 = 10.0;

/// A line drawn on the upright photo as captured, by its two ends in pixels.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GuideLine {
    pub from: (f64, f64),
    pub to: (f64, f64),
}

/// The values that bring the lines to their axes, in the units of [`Geometry`](super::Geometry).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Upright {
    pub vertical: i16,
    pub horizontal: i16,
    pub straighten: i32,
    /// 0 without an angle.
    pub focal: i16,
}

/// Why lines give no values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GuideError {
    TooFew,
    TooMany,
    TooShort,
    /// Two lines are the same.
    Duplicate,
    /// A coordinate is not a number or lies far outside the photo, or the size of the photo is unknown.
    NotFinite,
    /// The lines ask for more than the sliders give.
    OutOfRange,
    /// No values bring every line near its axis.
    Inconsistent,
}

/// The values for `lines` drawn on a `width` x `height` upright photo. `look` is the resolved one: its lens correction
/// is undone on the ends first, and of its geometry only the aspect counts.
pub fn solve(lines: &[GuideLine], look: &Look, width: i32, height: i32) -> Result<Upright, GuideError> {
    check(lines, width, height)?;
    let problem = Problem::of(lines, look, width, height);
    let [vertical, horizontal, straighten, log_focal] = problem.minimum()?;
    let hundredths = |radians: f64| (radians.to_degrees() * 100.0).round();
    let (vertical, horizontal, straighten) = (hundredths(vertical), hundredths(horizontal), hundredths(straighten));
    let angle_limit = f64::from(PERSPECTIVE_ANGLE_LIMIT);
    if vertical.abs() > angle_limit || horizontal.abs() > angle_limit || straighten.abs() > f64::from(STRAIGHTEN_LIMIT)
    {
        return Err(GuideError::OutOfRange);
    }
    let focal = if vertical == 0.0 && horizontal == 0.0 {
        0.0
    } else {
        (log_focal.exp() * 100.0).round()
    };
    // Whole numbers inside the limits above, and a focal length of 100 to 1000 or 0.
    let found = Upright {
        vertical: vertical as i16,
        horizontal: horizontal as i16,
        straighten: straighten as i32,
        focal: focal as i16,
    };
    if problem.holds(found) {
        Ok(found)
    } else {
        Err(GuideError::Inconsistent)
    }
}

/// What can be said about the lines as they are drawn.
fn check(lines: &[GuideLine], width: i32, height: i32) -> Result<(), GuideError> {
    if lines.len() < FEWEST_LINES {
        return Err(GuideError::TooFew);
    }
    if lines.len() > MOST_LINES {
        return Err(GuideError::TooMany);
    }
    if width <= 0 || height <= 0 {
        return Err(GuideError::NotFinite);
    }
    let long = f64::from(width.max(height));
    let usable = |value: f64| value.is_finite() && value.abs() <= FARTHEST * long;
    let drawn = |line: &GuideLine| [line.from.0, line.from.1, line.to.0, line.to.1].into_iter().all(usable);
    if !lines.iter().all(drawn) {
        return Err(GuideError::NotFinite);
    }
    let apart = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1);
    if lines.iter().any(|line| apart(line.from, line.to) < SHORTEST * long) {
        return Err(GuideError::TooShort);
    }
    let same = |a: (f64, f64), b: (f64, f64)| apart(a, b) <= SAME_END * long;
    let repeats = |(index, line): (usize, &GuideLine)| {
        lines.iter().skip(index + 1).any(|other| {
            (same(line.from, other.from) && same(line.to, other.to))
                || (same(line.from, other.to) && same(line.to, other.from))
        })
    };
    if lines.iter().enumerate().any(repeats) {
        return Err(GuideError::Duplicate);
    }
    Ok(())
}

/// A line without the lens warp, in half diagonals from the middle of the photo.
#[derive(Debug, Clone, Copy, Default)]
struct Ends {
    from: (f64, f64),
    to: (f64, f64),
    upright: bool,
}

#[derive(Debug)]
struct Problem {
    lines: [Ends; MOST_LINES],
    count: usize,
    aspect: i8,
}

impl Problem {
    fn of(lines: &[GuideLine], look: &Look, width: i32, height: i32) -> Self {
        let warp = Warp::of(&look.lens, look.lens_profile(), look.database_profile(), width, height);
        let (w, h) = (f64::from(width), f64::from(height));
        let diagonal = w.hypot(h) / 2.0;
        let normalised = |(x, y): (f64, f64)| {
            let (x, y) = warp.map_or((x, y), |warp| warp.corrected(x, y));
            ((x + 0.5 - w / 2.0) / diagonal, (y + 0.5 - h / 2.0) / diagonal)
        };
        let mut ends = [Ends::default(); MOST_LINES];
        for (end, line) in ends.iter_mut().zip(lines) {
            let (from, to) = (normalised(line.from), normalised(line.to));
            *end = Ends {
                from,
                to,
                upright: (to.1 - from.1).abs() > (to.0 - from.0).abs(),
            };
        }
        Self {
            lines: ends,
            count: lines.len(),
            aspect: look.geometry.clamped().perspective.aspect,
        }
    }

    /// The sine of the angle each line is off its axis (0 past the last line), then the two pulls on the tilt and the one
    /// on the focal length. `None`: an end at the horizon, or a line without a direction.
    fn residuals(
        &self,
        [vertical, horizontal, straighten, log_focal]: [f64; UNKNOWNS],
        tilt_weight: f64,
    ) -> Option<[f64; RESIDUALS]> {
        let camera = turned_camera((vertical, horizontal), straighten, log_focal.exp(), self.aspect);
        let seen = |(a, b): (f64, f64)| {
            let [s, r, w] = camera.map(|row| row[0] * a + row[1] * b + row[2]);
            (w >= LEAST_W).then(|| (s / w, r / w))
        };
        let mut residuals = [0.0; RESIDUALS];
        for (residual, line) in residuals.iter_mut().zip(self.lines.iter().take(self.count)) {
            let (from, to) = (seen(line.from)?, seen(line.to)?);
            let (across, down) = (to.0 - from.0, to.1 - from.1);
            let length = across.hypot(down);
            if !length.is_finite() || length <= 0.0 {
                return None;
            }
            *residual = if line.upright { across } else { down } / length;
        }
        let usual = (f64::from(DEFAULT_FOCAL) / 100.0).ln();
        residuals[MOST_LINES] = tilt_weight * vertical;
        residuals[MOST_LINES + 1] = tilt_weight * horizontal;
        residuals[MOST_LINES + 2] = FOCAL_WEIGHT * (log_focal - usual);
        Some(residuals)
    }

    /// The unknowns with the least sum of squared residuals.
    fn minimum(&self) -> Result<[f64; UNKNOWNS], GuideError> {
        let mut at = [0.0, 0.0, 0.0, (f64::from(DEFAULT_FOCAL) / 100.0).ln()];
        let mut weight = FIRST_TILT_WEIGHT;
        let mut damping = FIRST_DAMPING;
        for _ in 0..ITERATIONS {
            // At the start no end is at the horizon and no line has lost its length, and later `at` was accepted.
            let residuals = self.residuals(at, weight).ok_or(GuideError::NotFinite)?;
            let Some(slopes) = self.slopes(at, weight) else {
                return Ok(at);
            };
            let mut matrix: [[f64; UNKNOWNS]; UNKNOWNS] =
                std::array::from_fn(|row| std::array::from_fn(|column| dot(&slopes[row], &slopes[column])));
            for (index, row) in matrix.iter_mut().enumerate() {
                row[index] *= 1.0 + damping;
            }
            let right = std::array::from_fn(|row| -dot(&slopes[row], &residuals));
            let next = eliminate(matrix, right).map(|step| {
                let next = bounded(std::array::from_fn(|i| at[i] + step[i]));
                // Not for more lines: from far off, the way back can end at another, larger answer.
                if self.count == FEWEST_LINES {
                    self.straightened(next, weight).unwrap_or(next)
                } else {
                    next
                }
            });
            let better = next.filter(|&next| {
                self.residuals(next, weight)
                    .is_some_and(|found| dot(&found, &found) < dot(&residuals, &residuals))
            });
            if let Some(next) = better {
                at = next;
                damping = (damping / 10.0).max(LEAST_DAMPING);
            } else {
                damping *= 10.0;
                if damping > MOST_DAMPING && weight <= TILT_WEIGHT {
                    break;
                }
            }
            weight = (weight / 10.0).max(TILT_WEIGHT);
        }
        Ok(at)
    }

    /// The change of every residual per unit of every unknown, by central differences; `None` beside a horizon.
    fn slopes(&self, at: [f64; UNKNOWNS], tilt_weight: f64) -> Option<[[f64; RESIDUALS]; UNKNOWNS]> {
        let mut slopes = [[0.0; RESIDUALS]; UNKNOWNS];
        for (unknown, slope) in slopes.iter_mut().enumerate() {
            let (mut low, mut high) = (at, at);
            low[unknown] -= DIFFERENCE;
            high[unknown] += DIFFERENCE;
            let (low, high) = (self.residuals(low, tilt_weight)?, self.residuals(high, tilt_weight)?);
            *slope = std::array::from_fn(|i| (high[i] - low[i]) / (2.0 * DIFFERENCE));
        }
        Some(slopes)
    }

    /// One Newton step of the smallest size from `at` towards both of two lines straight, if it lowers the whole sum.
    fn straightened(&self, at: [f64; UNKNOWNS], tilt_weight: f64) -> Option<[f64; UNKNOWNS]> {
        let residuals = self.residuals(at, tilt_weight)?;
        let slopes = self.slopes(at, tilt_weight)?;
        let [first, second] = [0, 1].map(|line| slopes.map(|slope| slope[line]));
        let product = |a: [f64; UNKNOWNS], b: [f64; UNKNOWNS]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
        let (a, b, d) = (
            product(first, first) + RIDGE,
            product(first, second),
            product(second, second) + RIDGE,
        );
        // Positive with the ridge.
        let determinant = a * d - b * b;
        let share_first = (b * residuals[1] - d * residuals[0]) / determinant;
        let share_second = (b * residuals[0] - a * residuals[1]) / determinant;
        let moved = bounded(std::array::from_fn(|i| {
            at[i] + first[i] * share_first + second[i] * share_second
        }));
        let found = self.residuals(moved, tilt_weight)?;
        (dot(&found, &found) < dot(&residuals, &residuals)).then_some(moved)
    }

    /// Every line is near its axis with the rounded values.
    fn holds(&self, found: Upright) -> bool {
        let radians = |hundredths: i32| (f64::from(hundredths) / 100.0).to_radians();
        let focal = if found.focal == 0 { DEFAULT_FOCAL } else { found.focal };
        let values = [
            radians(found.vertical.into()),
            radians(found.horizontal.into()),
            radians(found.straighten),
            (f64::from(focal) / 100.0).ln(),
        ];
        let worst = WORST_DEGREES.to_radians().sin();
        self.residuals(values, TILT_WEIGHT)
            .is_some_and(|residuals| residuals.iter().take(self.count).all(|off| off.abs() <= worst))
    }
}

/// The unknowns inside the bounds of the search.
fn bounded([vertical, horizontal, straighten, log_focal]: [f64; UNKNOWNS]) -> [f64; UNKNOWNS] {
    [
        vertical.clamp(-ANGLE_BOUND, ANGLE_BOUND),
        horizontal.clamp(-ANGLE_BOUND, ANGLE_BOUND),
        straighten.clamp(-STRAIGHTEN_BOUND, STRAIGHTEN_BOUND),
        log_focal.clamp(0.0, LONGEST_FOCAL.ln()),
    ]
}

fn dot(a: &[f64; RESIDUALS], b: &[f64; RESIDUALS]) -> f64 {
    a.iter().zip(b).map(|(a, b)| a * b).sum()
}

/// The solution of `matrix * x = right` by Gaussian elimination with partial pivoting; `None` without one.
fn eliminate(mut matrix: [[f64; UNKNOWNS]; UNKNOWNS], mut right: [f64; UNKNOWNS]) -> Option<[f64; UNKNOWNS]> {
    for column in 0..UNKNOWNS {
        let pivot = (column..UNKNOWNS).max_by(|&a, &b| matrix[a][column].abs().total_cmp(&matrix[b][column].abs()))?;
        matrix.swap(column, pivot);
        right.swap(column, pivot);
        let (top, from_top) = (matrix[column], right[column]);
        if top[column] == 0.0 {
            return None;
        }
        for (row, value) in matrix.iter_mut().zip(right.iter_mut()).skip(column + 1) {
            let factor = row[column] / top[column];
            for (entry, above) in row.iter_mut().zip(top) {
                *entry -= factor * above;
            }
            *value -= factor * from_top;
        }
    }
    let mut found = [0.0; UNKNOWNS];
    for row in (0..UNKNOWNS).rev() {
        let known: f64 = (row + 1..UNKNOWNS)
            .map(|column| matrix[row][column] * found[column])
            .sum();
        found[row] = (right[row] - known) / matrix[row][row];
    }
    found.iter().all(|value| value.is_finite()).then_some(found)
}
