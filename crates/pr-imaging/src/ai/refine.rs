//! A model's low-resolution probability as an 8-bit mask that follows the edges of the picture: the fast guided filter
//! (He and Sun) with the colour picture as guide. Also the sky of a DETR panoptic answer.

use pr_core::sync::CancelToken;

use super::input::area_rgb;
use super::{Rect, StepError, pixels};
use crate::pixels::PixelBuffer;

/// Largest long side of a mask.
pub const MAX_MASK_SIDE: u32 = 2048;

/// The sky among the classes of the DETR panoptic model.
pub const SKY_CLASS: usize = 187;

const FOUND: f32 = 0.5;
const QUERY_SCORE: f32 = 0.5;
const PIXEL_SCORE: f32 = 0.2;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Refine {
    /// Long side of the mask; a smaller picture keeps its own.
    pub long_side: u32,
    /// Radius of the filter window, in mask pixels.
    pub radius: u32,
    /// Regularisation, for colours in 0..1.
    pub epsilon: f64,
    /// The coefficients are computed on a grid this many times coarser.
    pub step: u32,
    /// Values at or below the first become 0, at or above the second 255. Fixed, never taken from the answer.
    pub levels: [f32; 2],
}

pub const SKY: Refine = Refine {
    long_side: 1024,
    radius: 12,
    epsilon: 1e-4,
    step: 1,
    levels: [0.1, 0.9],
};

pub const SUBJECT: Refine = Refine {
    long_side: MAX_MASK_SIDE,
    radius: 16,
    epsilon: 1e-4,
    step: 4,
    levels: [0.0, 1.0],
};

/// Probabilities in 0..1, row by row.
#[derive(Debug, Clone, Copy)]
pub struct ProbMap<'a> {
    pub width: usize,
    pub height: usize,
    pub values: &'a [f32],
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Mask {
    pub width: usize,
    pub height: usize,
    pub data: Vec<u8>,
}

/// The cells of one side of a map that hold the picture.
#[derive(Debug, Clone, Copy)]
struct Span {
    start: f64,
    length: f64,
    first: usize,
    last: usize,
}

impl Span {
    fn new(start: f64, length: f64, cells: usize) -> Result<Self, StepError> {
        if !(start >= 0.0 && length > 0.0 && start + length <= 1.0 + 1e-9) {
            return Err(StepError::Shape);
        }
        let (start, length) = (start * cells as f64, length * cells as f64);
        let first = (start as usize).min(cells - 1);
        let last = ((start + length - 1e-6).ceil() as usize).clamp(first + 1, cells) - 1;
        Ok(Self {
            start,
            length,
            first,
            last,
        })
    }

    /// The two cells and the share of the second for the point `at` (0..1) of the picture.
    fn sample(self, at: f64) -> (usize, usize, f64) {
        let position = (self.start + at * self.length - 0.5).clamp(self.first as f64, self.last as f64);
        let low = position as usize;
        (low, (low + 1).min(self.last), position - low as f64)
    }
}

/// Bilinear value of a plane of `width` cells per row.
fn bilinear<T: Copy + Into<f64>>(plane: &[T], width: usize, x: (usize, usize, f64), y: (usize, usize, f64)) -> f64 {
    let at = |column: usize, row: usize| -> f64 { plane[row * width + column].into() };
    let top = at(x.0, y.0) + (at(x.1, y.0) - at(x.0, y.0)) * x.2;
    let bottom = at(x.0, y.1) + (at(x.1, y.1) - at(x.0, y.1)) * x.2;
    top + (bottom - top) * y.2
}

/// Mean over a window of side `2 * radius + 1`, smaller at the borders. The sums are in `f64`.
fn box_mean(plane: &[f32], width: usize, radius: usize, cancel: &CancelToken) -> Result<Vec<f32>, StepError> {
    fn line(values: impl Iterator<Item = f64>, radius: usize, sums: &mut Vec<f64>, mut set: impl FnMut(usize, f32)) {
        sums.clear();
        sums.push(0.0);
        let mut total = 0.0;
        for value in values {
            total += value;
            sums.push(total);
        }
        let count = sums.len() - 1;
        for i in 0..count {
            let low = i.saturating_sub(radius);
            let high = i.saturating_add(radius + 1).min(count);
            set(i, ((sums[high] - sums[low]) / (high - low) as f64) as f32);
        }
    }
    let height = plane.len() / width;
    let mut sums = Vec::new();
    let mut across = vec![0.0; plane.len()];
    for (row, out) in plane.chunks_exact(width).zip(across.chunks_exact_mut(width)) {
        cancel.check()?;
        line(row.iter().map(|&v| f64::from(v)), radius, &mut sums, |x, mean| {
            out[x] = mean
        });
    }
    let mut down = vec![0.0; plane.len()];
    for x in 0..width {
        cancel.check()?;
        let column = (0..height).map(|y| f64::from(across[y * width + x]));
        line(column, radius, &mut sums, |y, mean| down[y * width + x] = mean);
    }
    Ok(down)
}

/// The mean coefficients `a` (per colour) and `b` of the guided filter. The planes are `f32` to bound RAM: with the
/// guide, about 100 bytes per cell of the grid at the peak.
fn coefficients(
    guide: &[f32],
    p: &[f32],
    width: usize,
    settings: &Refine,
    cancel: &CancelToken,
) -> Result<[Vec<f32>; 4], StepError> {
    let count = p.len();
    let radius = (settings.radius / settings.step).max(1) as usize;
    let colour = |c: usize| guide[c * count..(c + 1) * count].iter().map(|&v| v / 255.0);
    let mean = |plane: &[f32]| box_mean(plane, width, radius, cancel);
    let [r, g, b]: [Vec<f32>; 3] = [0, 1, 2].map(|c| colour(c).collect());
    let product = |x: &[f32], y: &[f32]| {
        let both: Vec<f32> = x.iter().zip(y).map(|(x, y)| x * y).collect();
        mean(&both)
    };
    let m_r = mean(&r)?;
    let m_g = mean(&g)?;
    let m_b = mean(&b)?;
    let m_p = mean(p)?;
    let rp = product(&r, p)?;
    let gp = product(&g, p)?;
    let bp = product(&b, p)?;
    let rr = product(&r, &r)?;
    let rg = product(&r, &g)?;
    let rb = product(&r, &b)?;
    let gg = product(&g, &g)?;
    let gb = product(&g, &b)?;
    let bb = product(&b, &b)?;
    let mut out: [Vec<f32>; 4] = std::array::from_fn(|_| vec![0.0; count]);
    for (i, &mp) in m_p.iter().enumerate() {
        let at = |plane: &[f32]| f64::from(plane[i]);
        let (mr, mg, mb, mp) = (at(&m_r), at(&m_g), at(&m_b), f64::from(mp));
        // The symmetric matrix of the colour variances plus epsilon, inverted by its cofactors.
        let s_rr = at(&rr) - mr * mr + settings.epsilon;
        let s_rg = at(&rg) - mr * mg;
        let s_rb = at(&rb) - mr * mb;
        let s_gg = at(&gg) - mg * mg + settings.epsilon;
        let s_gb = at(&gb) - mg * mb;
        let s_bb = at(&bb) - mb * mb + settings.epsilon;
        let i_rr = s_gg * s_bb - s_gb * s_gb;
        let i_rg = s_gb * s_rb - s_rg * s_bb;
        let i_rb = s_rg * s_gb - s_gg * s_rb;
        let i_gg = s_rr * s_bb - s_rb * s_rb;
        let i_gb = s_rb * s_rg - s_rr * s_gb;
        let i_bb = s_rr * s_gg - s_rg * s_rg;
        let determinant = s_rr * i_rr + s_rg * i_rg + s_rb * i_rb;
        let (c_r, c_g, c_b) = (at(&rp) - mr * mp, at(&gp) - mg * mp, at(&bp) - mb * mp);
        let (a_r, a_g, a_b) = if determinant > 0.0 {
            (
                (i_rr * c_r + i_rg * c_g + i_rb * c_b) / determinant,
                (i_rg * c_r + i_gg * c_g + i_gb * c_b) / determinant,
                (i_rb * c_r + i_gb * c_g + i_bb * c_b) / determinant,
            )
        } else {
            (0.0, 0.0, 0.0)
        };
        let values = [a_r, a_g, a_b, mp - a_r * mr - a_g * mg - a_b * mb];
        for (plane, value) in out.iter_mut().zip(values) {
            plane[i] = value as f32;
        }
    }
    drop((r, g, b, m_r, m_g, m_b, m_p, rp, gp, bp, rr, rg, rb, gg, gb, bb));
    // Each plane of `out` is freed as soon as its mean is taken.
    let [a_r, a_g, a_b, b] = out.map(|plane| mean(&plane));
    Ok([a_r?, a_g?, a_b?, b?])
}

/// The mask of `map` over the picture; `region` is the part of the map that holds the picture
/// ([`Mapping::region`](super::input::Mapping::region)). `None` when no probability reaches one half.
pub fn refine(
    picture: &PixelBuffer,
    map: &ProbMap<'_>,
    region: [f64; 4],
    settings: &Refine,
    cancel: &CancelToken,
) -> Result<Option<Mask>, StepError> {
    cancel.check()?;
    let [low, high] = settings.levels;
    if map.width == 0
        || map.height == 0
        || map.width.checked_mul(map.height) != Some(map.values.len())
        || !(1..=MAX_MASK_SIDE).contains(&settings.long_side)
        || settings.step == 0
        || !(settings.epsilon > 0.0 && low < high)
    {
        return Err(StepError::Shape);
    }
    if map.values.iter().any(|v| !v.is_finite()) {
        return Err(StepError::NotFinite);
    }
    let across = Span::new(region[0], region[2], map.width)?;
    let down = Span::new(region[1], region[3], map.height)?;
    let found = map
        .values
        .chunks_exact(map.width)
        .take(down.last + 1)
        .skip(down.first)
        .any(|row| row[across.first..=across.last].iter().any(|&v| v >= FOUND));
    if !found {
        return Ok(None);
    }

    let (sw, sh, _) = pixels(picture)?;
    let long = sw.max(sh);
    let target = long.min(settings.long_side as usize);
    let side = |s: usize| ((s as f64 * target as f64 / long as f64).round() as usize).max(1);
    let (width, height) = (side(sw), side(sh));
    let step = settings.step as usize;
    let (small_width, small_height) = (width.div_ceil(step), height.div_ceil(step));
    let whole = Rect {
        x: 0,
        y: 0,
        width: sw,
        height: sh,
    };

    let small_guide = area_rgb(picture, whole, (small_width, small_height), cancel)?;
    let mut p = Vec::with_capacity(small_width * small_height);
    for y in 0..small_height {
        cancel.check()?;
        let row = down.sample((y as f64 + 0.5) / small_height as f64);
        for x in 0..small_width {
            let column = across.sample((x as f64 + 0.5) / small_width as f64);
            p.push(bilinear(map.values, map.width, column, row).clamp(0.0, 1.0) as f32);
        }
    }
    let [a_r, a_g, a_b, b] = coefficients(&small_guide, &p, small_width, settings, cancel)?;

    let guide = area_rgb(picture, whole, (width, height), cancel)?;
    let plane = width * height;
    let small_x = Span::new(0.0, 1.0, small_width)?;
    let small_y = Span::new(0.0, 1.0, small_height)?;
    let mut data = Vec::with_capacity(plane);
    for y in 0..height {
        cancel.check()?;
        let row = small_y.sample((y as f64 + 0.5) / height as f64);
        for x in 0..width {
            let column = small_x.sample((x as f64 + 0.5) / width as f64);
            let at = y * width + x;
            let colour = |c: usize| f64::from(guide[c * plane + at]) / 255.0;
            let value = |values: &[f32]| bilinear(values, small_width, column, row);
            let q = value(&a_r) * colour(0) + value(&a_g) * colour(1) + value(&a_b) * colour(2) + value(&b);
            let level = (q - f64::from(low)) / f64::from(high - low);
            data.push((level.clamp(0.0, 1.0) * 255.0).round() as u8);
        }
    }
    Ok(Some(Mask { width, height, data }))
}

/// The sky of a DETR panoptic answer as a map of 0 and 1. `logits` holds `classes` values per query, the last one for
/// "no object"; `masks` holds one map of `width` x `height` mask logits per query. A pixel goes to the query with the
/// highest score times probability, so another class that fits better takes it from the sky.
pub fn sky_map(
    logits: &[f32],
    classes: usize,
    masks: &[f32],
    (width, height): (usize, usize),
    cancel: &CancelToken,
) -> Result<Vec<f32>, StepError> {
    let plane = width.checked_mul(height).filter(|&n| n > 0).ok_or(StepError::Shape)?;
    if classes <= SKY_CLASS + 1
        || logits.len() % classes != 0
        || (logits.len() / classes).checked_mul(plane) != Some(masks.len())
    {
        return Err(StepError::Shape);
    }
    if logits.iter().chain(masks).any(|v| !v.is_finite()) {
        return Err(StepError::NotFinite);
    }
    let mut best = vec![0.0f32; plane];
    let mut sky = vec![0.0f32; plane];
    for (query, mask) in logits.chunks_exact(classes).zip(masks.chunks_exact(plane)) {
        cancel.check()?;
        let top = query.iter().copied().fold(f32::NEG_INFINITY, f32::max);
        let sum: f32 = query.iter().map(|&v| (v - top).exp()).sum();
        let Some(label) = query.iter().position(|&v| v >= top) else {
            continue;
        };
        let score = 1.0 / sum;
        if label == classes - 1 || score <= QUERY_SCORE {
            continue;
        }
        let is_sky = if label == SKY_CLASS { 1.0 } else { 0.0 };
        for ((best, sky), &logit) in best.iter_mut().zip(&mut sky).zip(mask) {
            let value = score / (1.0 + (-logit).exp());
            if value > *best {
                *best = value;
                *sky = is_sky;
            }
        }
    }
    for (sky, &best) in sky.iter_mut().zip(&best) {
        if best <= PIXEL_SCORE {
            *sky = 0.0;
        }
    }
    Ok(sky)
}
