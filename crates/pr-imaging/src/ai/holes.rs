//! Removal of painted areas with an inpainting model: the painted area is split into holes, each hole gets a crop the
//! model reads at [`MODEL_SIDE`], and the answer is brought back with the colour and grain of what surrounds the hole.
//! Only pixels of the painted, grown area ever change.

use pr_core::sync::CancelToken;

use super::input::area_rgb;
use super::{Rect, StepError, pixels};
use crate::pixels::PixelBuffer;

/// Side of the tensors the model reads and answers.
pub const MODEL_SIDE: usize = 512;

/// A mask value from here up is painted.
const PAINTED: u8 = 128;
const MAX_GROW: usize = 256;
/// Parts nearer than this (and than twice the growth) share one hole.
const MERGE_GAP: usize = 32;
const MIN_MARGIN: usize = 128;
const MAX_RUNS: usize = 1 << 20;
const MAX_PARTS: usize = 1024;
/// Width of the ring whose colour is matched, in model pixels.
const COLOUR_RING: usize = 6;
/// Width of the ring whose grain is measured, in picture pixels.
const GRAIN_RING: usize = 16;
const MAX_GRAIN: f64 = 12.0;
const FEATHER: usize = 8;

/// Pixels `x0..x1` of row `y`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Run {
    y: usize,
    x0: usize,
    x1: usize,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hole {
    /// Around the grown area.
    pub bounds: Rect,
    /// What the model sees: square unless the picture is too narrow for that.
    pub crop: Rect,
    /// Sorted by row, then column, without overlap.
    runs: Vec<Run>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct HoleInput {
    /// 3 x 512 x 512, R, G, B in 0..1.
    pub image: Vec<f32>,
    /// 512 x 512, 1 inside a hole.
    pub mask: Vec<f32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Removal {
    width: usize,
    height: usize,
    feather: usize,
    holes: Vec<Hole>,
    /// The runs of every hole, sorted.
    all: Vec<Run>,
}

/// How far the painted area of a picture is grown, so that a shadow or a left-over edge is not copied into the hole.
pub fn default_grow(width: usize, height: usize) -> usize {
    (width.max(height) / 400).clamp(8, 64)
}

/// Runs of the painted pixels, row by row.
fn painted_runs(mask: &[u8], width: usize, cancel: &CancelToken) -> Result<Vec<Run>, StepError> {
    let mut runs = Vec::new();
    for (y, row) in mask.chunks_exact(width).enumerate() {
        cancel.check()?;
        let mut x = 0;
        while let Some(start) = row[x..].iter().position(|&v| v >= PAINTED) {
            let x0 = x + start;
            let x1 = row[x0..].iter().position(|&v| v < PAINTED).map_or(width, |n| x0 + n);
            if runs.len() == MAX_RUNS {
                return Err(StepError::TooManyParts);
            }
            runs.push(Run { y, x0, x1 });
            x = x1;
        }
    }
    Ok(runs)
}

fn root(parents: &mut [usize], mut i: usize) -> usize {
    while parents[i] != i {
        parents[i] = parents[parents[i]];
        i = parents[i];
    }
    i
}

/// Left, top, right and bottom, the last two exclusive.
type Bounds = [usize; 4];

fn union(a: Bounds, b: Bounds) -> Bounds {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

fn near(a: Bounds, b: Bounds, gap: usize) -> bool {
    let apart = |low: usize, high: usize| low.saturating_sub(high);
    apart(a[0], b[2]).max(apart(b[0], a[2])) <= gap && apart(a[1], b[3]).max(apart(b[1], a[3])) <= gap
}

/// The runs of each group of connected (8 neighbours) or near parts.
fn groups(runs: &[Run], gap: usize, cancel: &CancelToken) -> Result<Vec<Vec<Run>>, StepError> {
    let mut parents: Vec<usize> = (0..runs.len()).collect();
    let mut above = 0;
    for (i, run) in runs.iter().enumerate() {
        while runs[above].y + 1 < run.y || (runs[above].y + 1 == run.y && runs[above].x1 < run.x0) {
            above += 1;
        }
        let touching = runs[above..i]
            .iter()
            .enumerate()
            .take_while(|(_, other)| other.y + 1 == run.y && other.x0 <= run.x1);
        for (offset, _) in touching {
            let (a, b) = (root(&mut parents, above + offset), root(&mut parents, i));
            parents[a] = b;
        }
    }

    // Part of each run, and the bounds of each part.
    let mut part_of_root = vec![usize::MAX; runs.len()];
    let mut part_of_run = Vec::with_capacity(runs.len());
    let mut parts: Vec<Bounds> = Vec::new();
    for (i, run) in runs.iter().enumerate() {
        let head = root(&mut parents, i);
        let bounds = [run.x0, run.y, run.x1, run.y + 1];
        if part_of_root[head] == usize::MAX {
            if parts.len() == MAX_PARTS {
                return Err(StepError::TooManyParts);
            }
            part_of_root[head] = parts.len();
            parts.push(bounds);
        } else {
            let part = part_of_root[head];
            parts[part] = union(parts[part], bounds);
        }
        part_of_run.push(part_of_root[head]);
    }

    let mut owner: Vec<usize> = (0..parts.len()).collect();
    let mut merged = true;
    while merged {
        merged = false;
        for a in 0..parts.len() {
            cancel.check()?;
            for b in a + 1..parts.len() {
                let (ra, rb) = (root(&mut owner, a), root(&mut owner, b));
                if ra != rb && near(parts[ra], parts[rb], gap) {
                    owner[rb] = ra;
                    parts[ra] = union(parts[ra], parts[rb]);
                    merged = true;
                }
            }
        }
    }

    let mut grouped = vec![Vec::new(); parts.len()];
    for (run, part) in runs.iter().zip(part_of_run) {
        grouped[root(&mut owner, part)].push(*run);
    }
    grouped.retain(|group: &Vec<Run>| !group.is_empty());
    Ok(grouped)
}

/// Every pixel within `radius` (square) of a run, inside the picture.
fn grown(
    runs: &[Run],
    radius: usize,
    width: usize,
    height: usize,
    cancel: &CancelToken,
) -> Result<Vec<Run>, StepError> {
    let mut rows: Vec<Vec<(usize, usize)>> = Vec::new();
    let Some(top) = runs.first().map(|r| r.y.saturating_sub(radius)) else {
        return Ok(Vec::new());
    };
    for run in runs {
        cancel.check()?;
        let span = (run.x0.saturating_sub(radius), (run.x1 + radius).min(width));
        for y in run.y.saturating_sub(radius)..(run.y + radius + 1).min(height) {
            if rows.len() <= y - top {
                rows.resize_with(y - top + 1, Vec::new);
            }
            let row = &mut rows[y - top];
            // Runs arrive in order, so most spans extend the last one.
            match row.last_mut() {
                Some(last) if span.0 <= last.1 && last.0 <= span.1 => {
                    *last = (last.0.min(span.0), last.1.max(span.1));
                }
                _ => row.push(span),
            }
        }
    }
    let mut out = Vec::new();
    for (offset, mut row) in rows.into_iter().enumerate() {
        cancel.check()?;
        row.sort_unstable();
        let mut spans = row.into_iter();
        let Some(mut current) = spans.next() else {
            continue;
        };
        let y = top + offset;
        for span in spans {
            if span.0 <= current.1 {
                current.1 = current.1.max(span.1);
            } else {
                out.push(Run {
                    y,
                    x0: current.0,
                    x1: current.1,
                });
                current = span;
            }
        }
        out.push(Run {
            y,
            x0: current.0,
            x1: current.1,
        });
    }
    Ok(out)
}

fn bounds_of(runs: &[Run]) -> Rect {
    let x0 = runs.iter().map(|r| r.x0).min().unwrap_or(0);
    let x1 = runs.iter().map(|r| r.x1).max().unwrap_or(0);
    let y0 = runs.first().map_or(0, |r| r.y);
    let y1 = runs.last().map_or(0, |r| r.y + 1);
    Rect {
        x: x0,
        y: y0,
        width: x1 - x0,
        height: y1 - y0,
    }
}

/// The hole with a margin of three quarters of its side (at least 128 pixels), shifted into the picture.
fn crop_of(bounds: Rect, width: usize, height: usize) -> Rect {
    let hole = bounds.width.max(bounds.height);
    let side = hole + 2 * (hole * 3).div_ceil(4).max(MIN_MARGIN);
    let (w, h) = (side.min(width), side.min(height));
    Rect {
        x: (bounds.x + bounds.width / 2).saturating_sub(w / 2).min(width - w),
        y: (bounds.y + bounds.height / 2).saturating_sub(h / 2).min(height - h),
        width: w,
        height: h,
    }
}

/// The mask at the size of the model: a cell is inside when any pixel under it is.
fn model_mask(runs: &[Run], crop: Rect) -> Vec<bool> {
    let mut mask = vec![false; MODEL_SIDE * MODEL_SIDE];
    let cells =
        |low: usize, high: usize, length: usize| low * MODEL_SIDE / length..(high * MODEL_SIDE).div_ceil(length);
    let first = runs.partition_point(|r| r.y < crop.y);
    for run in runs[first..].iter().take_while(|r| r.y < crop.y + crop.height) {
        let x0 = run.x0.max(crop.x);
        let x1 = run.x1.min(crop.x + crop.width);
        if x0 >= x1 {
            continue;
        }
        let y = run.y - crop.y;
        for row in cells(y, y + 1, crop.height) {
            for column in cells(x0 - crop.x, x1 - crop.x, crop.width) {
                mask[row * MODEL_SIDE + column] = true;
            }
        }
    }
    mask
}

fn contains(runs: &[Run], x: usize, y: usize) -> bool {
    let after = runs.partition_point(|r| (r.y, r.x0) <= (y, x));
    after > 0 && runs[after - 1].y == y && x < runs[after - 1].x1
}

/// Splits the painted pixels of `mask` (one byte per picture pixel) into holes grown by `grow` pixels. A mask with
/// nothing painted gives no hole.
pub fn plan(mask: &[u8], width: usize, height: usize, grow: usize, cancel: &CancelToken) -> Result<Removal, StepError> {
    cancel.check()?;
    if width == 0 || height == 0 || width.checked_mul(height) != Some(mask.len()) || grow > MAX_GROW {
        return Err(StepError::Shape);
    }
    let painted = painted_runs(mask, width, cancel)?;
    let mut holes = Vec::new();
    let mut all = Vec::new();
    if !painted.is_empty() {
        for group in groups(&painted, MERGE_GAP.max(2 * grow), cancel)? {
            let runs = grown(&group, grow, width, height, cancel)?;
            let bounds = bounds_of(&runs);
            all.extend_from_slice(&runs);
            holes.push(Hole {
                bounds,
                crop: crop_of(bounds, width, height),
                runs,
            });
        }
    }
    all.sort_unstable_by_key(|r| (r.y, r.x0));
    for hole in &holes {
        cancel.check()?;
        if model_mask(&all, hole.crop).iter().all(|&inside| inside) {
            return Err(StepError::CoversEverything);
        }
    }
    Ok(Removal {
        width,
        height,
        feather: grow.min(FEATHER),
        holes,
        all,
    })
}

/// Fills the cells without weight from coarser averages of those with one (pull-push). `side` is a power of two.
fn pull_push(values: &mut [[f32; 3]], weights: &[f32], side: usize) {
    if side < 2 {
        return;
    }
    let half = side / 2;
    let mut coarse = vec![[0.0f32; 3]; half * half];
    let mut coarse_weights = vec![0.0f32; half * half];
    for (i, (value, &weight)) in values.iter().zip(weights).enumerate() {
        let at = (i / side / 2) * half + (i % side) / 2;
        coarse_weights[at] += weight;
        for (sum, &v) in coarse[at].iter_mut().zip(value) {
            *sum += weight * v;
        }
    }
    for (value, weight) in coarse.iter_mut().zip(&mut coarse_weights) {
        if *weight > 0.0 {
            for v in value.iter_mut() {
                *v /= *weight;
            }
            *weight = weight.min(1.0);
        }
    }
    pull_push(&mut coarse, &coarse_weights, half);
    for (i, (value, &weight)) in values.iter_mut().zip(weights).enumerate() {
        if weight >= 1.0 {
            continue;
        }
        let x = cell(i % side, side, half);
        let y = cell(i / side, side, half);
        let from = sample(&coarse, half, x, y);
        for (v, from) in value.iter_mut().zip(from) {
            *v = weight * *v + (1.0 - weight) * from;
        }
    }
}

/// The two cells of a grid of `cells` and the share of the second, for pixel `at` of `length` pixels over that grid.
fn cell(at: usize, length: usize, cells: usize) -> (usize, usize, f32) {
    let position = ((at as f64 + 0.5) * cells as f64 / length as f64 - 0.5).clamp(0.0, (cells - 1) as f64);
    let low = position as usize;
    (low, (low + 1).min(cells - 1), (position - low as f64) as f32)
}

fn sample(grid: &[[f32; 3]], width: usize, x: (usize, usize, f32), y: (usize, usize, f32)) -> [f32; 3] {
    let at = |column: usize, row: usize| grid[row * width + column];
    let (a, b, c, d) = (at(x.0, y.0), at(x.1, y.0), at(x.0, y.1), at(x.1, y.1));
    std::array::from_fn(|i| {
        let top = a[i] + (b[i] - a[i]) * x.2;
        let bottom = c[i] + (d[i] - c[i]) * x.2;
        top + (bottom - top) * y.2
    })
}

/// Standard deviation of the grain around a hole, from the median of the luma Laplacian (which edges hardly move).
fn grain_of(bytes: &[u8], removal: &Removal, hole: &Hole, cancel: &CancelToken) -> Result<f64, StepError> {
    let (width, height) = (removal.width, removal.height);
    let luma = |x: usize, y: usize| {
        let at = (y * width + x) * 4;
        (i32::from(bytes[at]) * 29 + i32::from(bytes[at + 1]) * 150 + i32::from(bytes[at + 2]) * 77 + 128) >> 8
    };
    let known = |x: usize, y: usize| !contains(&removal.all, x, y);
    let mut counts = vec![0u64; 4 * 255 + 1];
    let mut total = 0u64;
    for run in grown(&hole.runs, GRAIN_RING, width, height, cancel)? {
        cancel.check()?;
        let y = run.y;
        if y == 0 || y + 1 >= height {
            continue;
        }
        for x in run.x0.max(1)..run.x1.min(width - 1) {
            if known(x, y) && known(x - 1, y) && known(x + 1, y) && known(x, y - 1) && known(x, y + 1) {
                let laplacian = 4 * luma(x, y) - luma(x - 1, y) - luma(x + 1, y) - luma(x, y - 1) - luma(x, y + 1);
                counts[laplacian.unsigned_abs() as usize] += 1;
                total += 1;
            }
        }
    }
    let mut seen = 0;
    let median = counts.iter().position(|&n| {
        seen += n;
        seen * 2 >= total
    });
    // White noise of deviation s gives a Laplacian of deviation s * sqrt(20); 1.4826 turns a median into a deviation.
    let sigma = median.filter(|_| total > 0).unwrap_or(0) as f64 * 1.4826 / 20.0f64.sqrt();
    Ok(sigma.min(MAX_GRAIN))
}

/// Noise of deviation 1, the same for a seed and a place.
fn noise(seed: u64, x: usize, y: usize) -> f32 {
    // SplitMix64; the sum of its four 16-bit parts is close enough to a normal distribution.
    let mut z = (seed ^ ((x as u64) << 32 | y as u64)).wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^= z >> 31;
    let sum: f32 = [0, 16, 32, 48]
        .into_iter()
        .map(|shift| f32::from((z >> shift) as u16) / 65_536.0)
        .sum();
    (sum - 2.0) * 3.0f32.sqrt()
}

/// Steps (8 neighbours) from each pixel of the hole to a picture pixel outside it, over `area`; the picture border does
/// not count as outside.
fn depth(runs: &[Run], area: Rect) -> Vec<u16> {
    let (width, height) = (area.width, area.height);
    let mut depth = vec![0u16; width * height];
    for run in runs {
        let row = (run.y - area.y) * width;
        depth[row + run.x0 - area.x..row + run.x1 - area.x].fill(u16::MAX);
    }
    let mut relax = |x: usize, y: usize, dy: usize, dx: usize| {
        // The neighbours already visited: the three of the row `dy` and the one at `dx` in this row.
        let mut near = u16::MAX;
        if dy < height {
            for column in x.saturating_sub(1)..(x + 2).min(width) {
                near = near.min(depth[dy * width + column]);
            }
        }
        if dx < width {
            near = near.min(depth[y * width + dx]);
        }
        let at = y * width + x;
        depth[at] = depth[at].min(near.saturating_add(1));
    };
    for y in 0..height {
        for x in 0..width {
            relax(x, y, y.wrapping_sub(1), x.wrapping_sub(1));
        }
    }
    for y in (0..height).rev() {
        for x in (0..width).rev() {
            relax(x, y, y + 1, x + 1);
        }
    }
    depth
}

impl Removal {
    pub fn holes(&self) -> &[Hole] {
        &self.holes
    }

    /// Whether the pixel may change.
    pub fn covers(&self, x: usize, y: usize) -> bool {
        contains(&self.all, x, y)
    }

    fn hole(&self, picture: &PixelBuffer, index: usize) -> Result<&Hole, StepError> {
        let (width, height, _) = pixels(picture)?;
        if (width, height) != (self.width, self.height) {
            return Err(StepError::Shape);
        }
        self.holes.get(index).ok_or(StepError::Shape)
    }

    /// What the model reads for hole `index`. The mask covers every hole in sight, so none is copied into another.
    pub fn input(&self, picture: &PixelBuffer, index: usize, cancel: &CancelToken) -> Result<HoleInput, StepError> {
        let hole = self.hole(picture, index)?;
        let mut image = area_rgb(picture, hole.crop, (MODEL_SIDE, MODEL_SIDE), cancel)?;
        for value in &mut image {
            *value /= 255.0;
        }
        let mask = model_mask(&self.all, hole.crop)
            .into_iter()
            .map(|inside| if inside { 1.0 } else { 0.0 })
            .collect();
        Ok(HoleInput { image, mask })
    }

    /// Puts the model's answer (3 x 512 x 512, R, G, B in 0..255) into hole `index`. The picture changes only when this
    /// returns `Ok`.
    pub fn apply(
        &self,
        picture: &mut PixelBuffer,
        index: usize,
        answer: &[f32],
        seed: u64,
        cancel: &CancelToken,
    ) -> Result<(), StepError> {
        cancel.check()?;
        let hole = self.hole(picture, index)?;
        let cells = MODEL_SIDE * MODEL_SIDE;
        if answer.len() != 3 * cells {
            return Err(StepError::Shape);
        }
        if answer.iter().any(|v| !v.is_finite()) {
            return Err(StepError::NotFinite);
        }

        // The difference between picture and answer just outside the hole, carried smoothly into it.
        let original = area_rgb(picture, hole.crop, (MODEL_SIDE, MODEL_SIDE), cancel)?;
        let inside = model_mask(&self.all, hole.crop);
        let inside_runs: Vec<Run> = inside
            .chunks_exact(MODEL_SIDE)
            .enumerate()
            .flat_map(|(y, row)| {
                row.iter()
                    .enumerate()
                    .filter(|&(_, &v)| v)
                    .map(move |(x, _)| Run { y, x0: x, x1: x + 1 })
            })
            .collect();
        let mut weights = vec![0.0f32; cells];
        for run in grown(&inside_runs, COLOUR_RING, MODEL_SIDE, MODEL_SIDE, cancel)? {
            let row = run.y * MODEL_SIDE;
            for (weight, &inside) in weights[row + run.x0..row + run.x1]
                .iter_mut()
                .zip(&inside[row + run.x0..row + run.x1])
            {
                *weight = if inside { 0.0 } else { 1.0 };
            }
        }
        let mut fill: Vec<[f32; 3]> = (0..cells)
            .map(|i| std::array::from_fn(|c| original[c * cells + i] - answer[c * cells + i]))
            .collect();
        pull_push(&mut fill, &weights, MODEL_SIDE);
        for (i, value) in fill.iter_mut().enumerate() {
            for (c, v) in value.iter_mut().enumerate() {
                *v += answer[c * cells + i];
            }
        }

        let (width, height) = (self.width, self.height);
        let (_, _, bytes) = pixels(picture)?;
        let grain = grain_of(bytes, self, hole, cancel)? as f32;
        let b = hole.bounds;
        let (left, top) = (b.x.saturating_sub(1), b.y.saturating_sub(1));
        let area = Rect {
            x: left,
            y: top,
            width: (b.x + b.width + 1).min(width) - left,
            height: (b.y + b.height + 1).min(height) - top,
        };
        let depth = depth(&hole.runs, area);
        let crop = hole.crop;
        let ramp = self.feather + 1;
        let mut changed: Vec<[u8; 3]> = Vec::new();
        for run in &hole.runs {
            cancel.check()?;
            let y = cell(run.y - crop.y, crop.height, MODEL_SIDE);
            for x in run.x0..run.x1 {
                let column = cell(x - crop.x, crop.width, MODEL_SIDE);
                let [r, g, b] = sample(&fill, MODEL_SIDE, column, y);
                let steps = usize::from(depth[(run.y - area.y) * area.width + x - area.x]);
                let alpha = steps.min(ramp) as f32 / ramp as f32;
                let added = grain * noise(seed, x, run.y);
                let at = (run.y * width + x) * 4;
                let mix = |old: u8, new: f32| {
                    let old = f32::from(old);
                    (old + alpha * ((new + added).clamp(0.0, 255.0) - old)).round() as u8
                };
                changed.push([mix(bytes[at], b), mix(bytes[at + 1], g), mix(bytes[at + 2], r)]);
            }
        }

        cancel.check()?;
        picture.renew_id();
        let out = picture.bytes_mut()?;
        let targets = hole
            .runs
            .iter()
            .flat_map(|run| (run.x0..run.x1).map(move |x| (run.y * width + x) * 4));
        for (at, colour) in targets.zip(changed) {
            out[at..at + 3].copy_from_slice(&colour);
        }
        Ok(())
    }
}
