//! The homography between two frames: fixed-seed RANSAC over the matched corners, then a refinement on small patches
//! of the full-resolution frames. A rigid model leaves several pixels of error on hand-held shots.

use super::features::{FrameFeatures, match_features};
use super::gray::LumaView;
use super::{AlignError, Rng};
use crate::pixels::PixelBuffer;

/// RANSAC inlier distance in pixels of the analysis image.
pub(super) const TOLERANCE: f64 = 3.0;
const ITERATIONS: usize = 1000;
pub(super) const RANSAC_SEED: u64 = 0x5052_5261_6e73_6163;
/// Fewest inliers of an accepted alignment.
const MIN_INLIERS: usize = 20;
/// Smallest share of the reference frame that the box around the inliers may cover.
const MIN_SPREAD: f64 = 0.15;
/// Scale, length and perspective limits of [`near_rotation`].
const LIMITS: std::ops::RangeInclusive<f64> = 0.8..=1.25;
/// Inliers refined at full resolution.
pub(super) const REFINE_POINTS: usize = 60;
/// Fewest refined points that must agree for the refined model to replace the coarse one.
pub(super) const MIN_REFINED: usize = 12;
/// Weakest patch correlation of a refined point.
const MIN_CORRELATION: f64 = 0.7;

/// A point of the reference frame and the point of the moving frame that shows the same thing.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PointPair {
    pub from: (f64, f64),
    pub to: (f64, f64),
}

/// A 3 x 3 projective map in pixel indices (the centre of the first pixel is `(0, 0)`), row by row.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Homography([f64; 9]);

impl Homography {
    pub const IDENTITY: Self = Self([1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]);

    pub fn new(elements: [f64; 9]) -> Self {
        Self(elements)
    }

    pub fn elements(&self) -> [f64; 9] {
        self.0
    }

    /// Where `(x, y)` goes; `None` when it goes to infinity or behind the camera.
    pub fn map(&self, x: f64, y: f64) -> Option<(f64, f64)> {
        let h = &self.0;
        let depth = h[6] * x + h[7] * y + h[8];
        (depth > 1e-9).then(|| {
            (
                (h[0] * x + h[1] * y + h[2]) / depth,
                (h[3] * x + h[4] * y + h[5]) / depth,
            )
        })
    }
}

/// A model and the indices of the pairs it explains.
#[derive(Debug, Clone, PartialEq)]
pub struct RansacFit {
    pub homography: Homography,
    pub inliers: Vec<usize>,
}

/// How a moving frame lies over the reference frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Alignment {
    /// Carries a point of the reference frame to the moving frame (the direction a warp samples in).
    pub homography: Homography,
    pub matches: usize,
    /// Matches the coarse model explains.
    pub inliers: usize,
    /// Full-resolution points behind the model; 0 when the coarse model was kept.
    pub refined: usize,
}

/// Aligns `moving` to `reference`. Each features value must be the [`super::features::analyse`] result of the pixels
/// beside it.
pub fn align(
    reference_pixels: &PixelBuffer,
    reference: &FrameFeatures,
    moving_pixels: &PixelBuffer,
    moving: &FrameFeatures,
) -> Result<Alignment, AlignError> {
    let reference_view = LumaView::new(reference_pixels)?;
    let moving_view = LumaView::new(moving_pixels)?;
    let pairs = match_features(reference, moving);
    let matches = pairs.len();
    let scale = reference.pixel_scale().max(moving.pixel_scale());
    let Some(coarse) = ransac(&pairs, TOLERANCE * scale, RANSAC_SEED) else {
        return Err(AlignError::TooFewMatches { inliers: 0, matches });
    };
    let inliers = coarse.inliers.len();
    if !accepts(inliers, matches) {
        return Err(AlignError::TooFewMatches { inliers, matches });
    }
    let (width, height) = (reference.width(), reference.height());
    if !near_rotation(&coarse.homography, width, height) {
        return Err(AlignError::NotARotation);
    }
    if !spreads(coarse.inliers.iter().map(|&i| pairs[i].from), width, height) {
        return Err(AlignError::TooFewMatches { inliers, matches });
    }
    // The inliers follow the grid cells, so an even stride through them covers the frame.
    let count = inliers.min(REFINE_POINTS);
    let measured: Vec<PointPair> = (0..count)
        .filter_map(|i| {
            let pair = pairs[coarse.inliers[i * inliers / count]];
            refine_point(&reference_view, &moving_view, &coarse.homography, pair.from, scale)
        })
        .collect();
    let refined = refit(&coarse.homography, &measured, scale, width, height);
    Ok(Alignment {
        homography: refined.as_ref().map_or(coarse.homography, |fit| fit.homography),
        matches,
        inliers,
        refined: refined.map_or(0, |fit| fit.inliers.len()),
    })
}

/// The model of the full-resolution points, when it may replace `coarse`: at least 12 of them agree, it is
/// [`near_rotation`], and it puts every corner of the `width x height` reference frame within twice the coarse RANSAC
/// tolerance of where `coarse` puts it. `scale` is the full-resolution pixels per analysis pixel. Points bunched in one
/// part of the frame fit well there and drift far away at the corners, which only the last condition sees.
pub fn refit(
    coarse: &Homography,
    measured: &[PointPair],
    scale: f64,
    width: usize,
    height: usize,
) -> Option<RansacFit> {
    let limit = 2.0 * TOLERANCE * scale;
    let stays = |model: &Homography| {
        frame_corners(width, height).into_iter().all(|(x, y)| {
            model
                .map(x, y)
                .zip(coarse.map(x, y))
                .is_some_and(|(a, b)| (a.0 - b.0).hypot(a.1 - b.1) <= limit)
        })
    };
    ransac(measured, scale.max(2.0), RANSAC_SEED).filter(|fit| {
        fit.inliers.len() >= MIN_REFINED && near_rotation(&fit.homography, width, height) && stays(&fit.homography)
    })
}

/// Top left, top right, bottom right, bottom left.
fn frame_corners(width: usize, height: usize) -> [(f64, f64); 4] {
    let right = width.saturating_sub(1) as f64;
    let bottom = height.saturating_sub(1) as f64;
    [(0.0, 0.0), (right, 0.0), (right, bottom), (0.0, bottom)]
}

/// Whether `inliers` of `matches` are enough: at least 20 and more than `8 + 0.3 * matches`, so a share of 30 % is
/// never enough.
pub fn accepts(inliers: usize, matches: usize) -> bool {
    inliers >= MIN_INLIERS && inliers.saturating_mul(10) > matches.saturating_mul(3).saturating_add(80)
}

/// Whether the box around `points` covers at least 15 % of a `width x height` frame. A homography of points bunched in
/// one part of the frame fits them well and can be hundreds of pixels off elsewhere.
pub fn spreads(points: impl IntoIterator<Item = (f64, f64)>, width: usize, height: usize) -> bool {
    let infinite = (f64::INFINITY, f64::NEG_INFINITY);
    let ((left, right), (top, bottom)) = points.into_iter().fold((infinite, infinite), |(across, down), (x, y)| {
        ((across.0.min(x), across.1.max(x)), (down.0.min(y), down.1.max(y)))
    });
    // Without points both sides are negative infinity.
    (right - left).max(0.0) * (bottom - top).max(0.0) >= MIN_SPREAD * width as f64 * height as f64
}

/// Whether the map of a `width x height` frame looks like a slightly turned camera: not mirrored, and the perspective
/// depth of the corners, the sides and the diagonals all change by less than a quarter.
pub fn near_rotation(homography: &Homography, width: usize, height: usize) -> bool {
    let corners = frame_corners(width, height);
    // The third corner is the far one.
    let (right, bottom) = corners[2];
    let h = homography.elements();
    let depth = |(x, y): (f64, f64)| h[6] * x + h[7] * y + h[8];
    let centre = depth((right / 2.0, bottom / 2.0));
    let mut mapped = [(0.0, 0.0); 4];
    for (target, &(x, y)) in mapped.iter_mut().zip(&corners) {
        let Some(point) = homography.map(x, y) else {
            return false;
        };
        if !LIMITS.contains(&(depth((x, y)) / centre)) {
            return false;
        }
        *target = point;
    }
    // Shoelace sum: positive for this corner order, negative once mirrored.
    let area: f64 = (0..4)
        .map(|i| {
            let (a, b) = (mapped[i], mapped[(i + 1) % 4]);
            a.0 * b.1 - b.0 * a.1
        })
        .sum();
    let length = |a: (f64, f64), b: (f64, f64)| (a.0 - b.0).hypot(a.1 - b.1);
    area > 0.0
        && [(0, 1), (1, 2), (2, 3), (3, 0), (0, 2), (1, 3)]
            .iter()
            .all(|&(a, b)| LIMITS.contains(&(length(mapped[a], mapped[b]) / length(corners[a], corners[b]))))
}

/// The model most pairs agree on within `tolerance` pixels of the moving frame, refitted on those pairs. The same
/// pairs and `seed` give the same bytes. `None` with fewer than four pairs or when every sample is degenerate.
pub fn ransac(pairs: &[PointPair], tolerance: f64, seed: u64) -> Option<RansacFit> {
    if pairs.len() < 4 {
        return None;
    }
    let explains = |model: &Homography, pair: &PointPair| {
        model.map(pair.from.0, pair.from.1).is_some_and(|(x, y)| {
            let (dx, dy) = (x - pair.to.0, y - pair.to.1);
            dx * dx + dy * dy <= tolerance * tolerance
        })
    };
    let support =
        |model: &Homography| -> Vec<usize> { (0..pairs.len()).filter(|&i| explains(model, &pairs[i])).collect() };
    let mut rng = Rng(seed);
    let mut best: Option<(usize, Homography)> = None;
    for _ in 0..ITERATIONS {
        let mut picked = [0_usize; 4];
        let mut filled = 0;
        while filled < picked.len() {
            let index = rng.below(pairs.len());
            if !picked[..filled].contains(&index) {
                picked[filled] = index;
                filled += 1;
            }
        }
        let Some(model) = fit_homography(&picked.map(|i| pairs[i])) else {
            continue;
        };
        let count = pairs.iter().filter(|pair| explains(&model, pair)).count();
        if best.is_none_or(|(most, _)| count > most) {
            best = Some((count, model));
        }
    }
    let (_, mut homography) = best?;
    let mut inliers = support(&homography);
    for _ in 0..3 {
        let chosen: Vec<PointPair> = inliers.iter().map(|&i| pairs[i]).collect();
        let Some(model) = fit_homography(&chosen) else {
            break;
        };
        let next = support(&model);
        if next.len() < inliers.len() {
            break;
        }
        homography = model;
        inliers = next;
    }
    (inliers.len() >= 4).then_some(RansacFit { homography, inliers })
}

/// Least-squares homography of four or more pairs (exact for four): the direct linear transform on normalised points,
/// solved as an 8 x 8 system. `None` for fewer pairs or degenerate ones.
pub fn fit_homography(pairs: &[PointPair]) -> Option<Homography> {
    if pairs.len() < 4 {
        return None;
    }
    let from = Normalisation::of(pairs.iter().map(|pair| pair.from))?;
    let to = Normalisation::of(pairs.iter().map(|pair| pair.to))?;
    let mut system = [[0.0_f64; 9]; 8];
    for pair in pairs {
        let (x, y) = from.apply(pair.from);
        let (u, v) = to.apply(pair.to);
        for row in [
            [x, y, 1.0, 0.0, 0.0, 0.0, -u * x, -u * y, u],
            [0.0, 0.0, 0.0, x, y, 1.0, -v * x, -v * y, v],
        ] {
            for (index, line) in system.iter_mut().enumerate() {
                for (cell, value) in line.iter_mut().zip(row) {
                    *cell += row[index] * value;
                }
            }
        }
    }
    let n = solve(system)?;
    // `to^-1 * normalised * from`.
    let normalised = [[n[0], n[1], n[2]], [n[3], n[4], n[5]], [n[6], n[7], 1.0]];
    let right = normalised.map(|[a, b, c]| {
        [
            a * from.scale,
            b * from.scale,
            c - from.scale * (a * from.centre.0 + b * from.centre.1),
        ]
    });
    let mut elements = [0.0_f64; 9];
    for column in 0..3 {
        elements[column] = right[0][column] / to.scale + to.centre.0 * right[2][column];
        elements[3 + column] = right[1][column] / to.scale + to.centre.1 * right[2][column];
        elements[6 + column] = right[2][column];
    }
    let last = elements[8];
    if last.abs() < 1e-12 {
        return None;
    }
    let elements = elements.map(|value| value / last);
    elements
        .iter()
        .all(|value| value.is_finite())
        .then_some(Homography(elements))
}

/// Moves points to their centroid with a mean distance of the square root of 2.
struct Normalisation {
    centre: (f64, f64),
    scale: f64,
}

impl Normalisation {
    fn of(points: impl Iterator<Item = (f64, f64)> + Clone) -> Option<Self> {
        let count = points.clone().count() as f64;
        let (sum_x, sum_y) = points.clone().fold((0.0, 0.0), |sum, p| (sum.0 + p.0, sum.1 + p.1));
        let centre = (sum_x / count, sum_y / count);
        let mean = points.map(|p| (p.0 - centre.0).hypot(p.1 - centre.1)).sum::<f64>() / count;
        (mean > 1e-9).then(|| Self {
            centre,
            scale: std::f64::consts::SQRT_2 / mean,
        })
    }

    fn apply(&self, (x, y): (f64, f64)) -> (f64, f64) {
        ((x - self.centre.0) * self.scale, (y - self.centre.1) * self.scale)
    }
}

/// Gaussian elimination with partial pivoting of an augmented 8 x 8 system; `None` when it is singular.
fn solve(mut system: [[f64; 9]; 8]) -> Option<[f64; 8]> {
    for column in 0..8 {
        let pivot = (column..8).max_by(|&a, &b| system[a][column].abs().total_cmp(&system[b][column].abs()))?;
        system.swap(column, pivot);
        let lead = system[column];
        if lead[column].abs() < 1e-9 {
            return None;
        }
        for row in system.iter_mut().skip(column + 1) {
            let factor = row[column] / lead[column];
            for (value, above) in row.iter_mut().zip(lead).skip(column) {
                *value -= factor * above;
            }
        }
    }
    let mut solution = [0.0_f64; 8];
    for row in (0..8).rev() {
        let known: f64 = (row + 1..8).map(|i| system[row][i] * solution[i]).sum();
        solution[row] = (system[row][8] - known) / system[row][row];
    }
    Some(solution)
}

/// Finds the patch around `from` in the moving frame, searching around where `model` puts it. The patch is compared
/// through the model, so a small turn does not blur the match, and by correlation, so brightness does not matter.
pub(super) fn refine_point(
    reference: &LumaView<'_>,
    moving: &LumaView<'_>,
    model: &Homography,
    from: (f64, f64),
    scale: f64,
) -> Option<PointPair> {
    // Both grow with the reduction of the analysis image; the casts are of clamped small numbers.
    let half = (4.0 * scale).round().clamp(10.0, 24.0) as i32;
    let radius = (2.0 * scale).ceil().clamp(3.0, 16.0) as i32;
    let (x, y) = (from.0.round(), from.1.round());
    let mut patch = Vec::new();
    let mut targets = Vec::new();
    for dy in -half..=half {
        for dx in -half..=half {
            let (px, py) = (x + f64::from(dx), y + f64::from(dy));
            if px < 0.0 || py < 0.0 || px >= reference.width as f64 || py >= reference.height as f64 {
                return None;
            }
            // Inside the frame and integral.
            patch.push(f64::from(reference.at(px as usize, py as usize)));
            targets.push(model.map(px, py)?);
        }
    }
    let count = patch.len() as f64;
    let mean = patch.iter().sum::<f64>() / count;
    for value in &mut patch {
        *value -= mean;
    }
    let energy: f64 = patch.iter().map(|value| value * value).sum();
    if energy < 4.0 * count {
        return None;
    }
    let correlation = |ox: i32, oy: i32| -> Option<f64> {
        let (mut sum, mut squares, mut product) = (0.0, 0.0, 0.0);
        for (&(tx, ty), &value) in targets.iter().zip(&patch) {
            let sample = moving.sample(tx + f64::from(ox), ty + f64::from(oy))?;
            sum += sample;
            squares += sample * sample;
            product += sample * value;
        }
        let spread = squares - sum * sum / count;
        Some(if spread > 1e-6 {
            product / (spread * energy).sqrt()
        } else {
            0.0
        })
    };
    let mut best = (f64::MIN, 0, 0);
    for oy in -radius..=radius {
        for ox in -radius..=radius {
            let score = correlation(ox, oy)?;
            if score > best.0 {
                best = (score, ox, oy);
            }
        }
    }
    let (score, ox, oy) = best;
    // A best score on the edge of the search may belong to a point further away.
    if score < MIN_CORRELATION || ox.abs() == radius || oy.abs() == radius {
        return None;
    }
    // Peak of the parabola through the score and its two neighbours.
    let peak = |before: f64, after: f64| {
        let curve = before - 2.0 * score + after;
        if curve < -1e-12 {
            ((before - after) / (2.0 * curve)).clamp(-0.5, 0.5)
        } else {
            0.0
        }
    };
    let shift_x = f64::from(ox) + peak(correlation(ox - 1, oy)?, correlation(ox + 1, oy)?);
    let shift_y = f64::from(oy) + peak(correlation(ox, oy - 1)?, correlation(ox, oy + 1)?);
    let (tx, ty) = model.map(x, y)?;
    Some(PointPair {
        from: (x, y),
        to: (tx + shift_x, ty + shift_y),
    })
}
