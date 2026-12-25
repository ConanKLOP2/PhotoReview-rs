//! Harris corners spread over a grid, a 256-bit binary descriptor of each and their matching.

use super::align::PointPair;
use super::gray::GrayImage;
use super::{AlignError, Rng, filled};
use crate::pixels::PixelBuffer;

/// Cells of the grid along each side.
const GRID: usize = 10;
/// Best corners kept per cell.
const PER_CELL: usize = 12;
/// Half of the 31 x 31 descriptor patch: no corner is closer than this to the border.
const MARGIN: usize = 15;
/// Half of the box that smooths each descriptor sample.
const SMOOTH: usize = 2;
/// Largest coordinate of a sample pair, so that its smoothing box stays in the patch.
const REACH: usize = MARGIN - SMOOTH;
/// Harris constant.
const HARRIS_K: f64 = 0.04;
/// Weakest response that counts as a corner (Sobel gradients summed over 5 x 5).
const MIN_RESPONSE: f64 = 1e7;
const PATTERN_SEED: u64 = 0x5052_5061_7474_6572;
const BITS: usize = 256;

/// One corner: its position in pixels of the full frame and its descriptor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Feature {
    pub x: f64,
    pub y: f64,
    pub descriptor: [u64; 4],
}

/// What [`analyse`] found in one frame.
#[derive(Debug, Clone, PartialEq)]
pub struct FrameFeatures {
    width: usize,
    height: usize,
    pixel_scale: f64,
    points: Vec<Feature>,
}

impl FrameFeatures {
    /// Width of the full frame.
    pub fn width(&self) -> usize {
        self.width
    }

    /// Height of the full frame.
    pub fn height(&self) -> usize {
        self.height
    }

    /// Full-resolution pixels per pixel of the analysis image (1 or more).
    pub fn pixel_scale(&self) -> f64 {
        self.pixel_scale
    }

    pub fn points(&self) -> &[Feature] {
        &self.points
    }
}

/// The corners of a frame, found on its reduced and equalised luma.
pub fn analyse(pixels: &PixelBuffer) -> Result<FrameFeatures, AlignError> {
    let mut gray = GrayImage::from_pixels(pixels)?;
    gray.equalise();
    let width = usize::try_from(pixels.width()).unwrap_or(0);
    let height = usize::try_from(pixels.height()).unwrap_or(0);
    let scale_x = width as f64 / gray.width().max(1) as f64;
    let scale_y = height as f64 / gray.height().max(1) as f64;
    let pattern = pattern();
    let points = corners(&gray)?
        .into_iter()
        .map(|(x, y)| Feature {
            // Centre of the analysis pixel, in full-resolution pixel indices.
            x: (x as f64 + 0.5) * scale_x - 0.5,
            y: (y as f64 + 0.5) * scale_y - 0.5,
            descriptor: describe(&gray, x, y, &pattern),
        })
        .collect();
    Ok(FrameFeatures {
        width,
        height,
        pixel_scale: scale_x.max(scale_y),
        points,
    })
}

/// Pairs that are each other's nearest descriptor and pass the ratio test (nearest below 0.8 of the second).
pub fn match_features(reference: &FrameFeatures, moving: &FrameFeatures) -> Vec<PointPair> {
    let back: Vec<Option<usize>> = moving
        .points
        .iter()
        .map(|point| {
            let distances = reference.points.iter().map(|other| hamming(point, other));
            distances
                .enumerate()
                .min_by_key(|&(_, distance)| distance)
                .map(|(index, _)| index)
        })
        .collect();
    let mut pairs = Vec::new();
    for (index, point) in reference.points.iter().enumerate() {
        let (mut best, mut second, mut nearest) = (u32::MAX, u32::MAX, None);
        for (other_index, other) in moving.points.iter().enumerate() {
            let distance = hamming(point, other);
            if distance < best {
                second = best;
                best = distance;
                nearest = Some(other_index);
            } else if distance < second {
                second = distance;
            }
        }
        let Some(nearest) = nearest else { continue };
        if u64::from(best) * 5 < u64::from(second) * 4 && back[nearest] == Some(index) {
            let other = &moving.points[nearest];
            pairs.push(PointPair {
                from: (point.x, point.y),
                to: (other.x, other.y),
            });
        }
    }
    pairs
}

fn hamming(a: &Feature, b: &Feature) -> u32 {
    a.descriptor
        .iter()
        .zip(&b.descriptor)
        .map(|(x, y)| (x ^ y).count_ones())
        .sum()
}

/// The strongest [`PER_CELL`] local maxima of the Harris response in every cell, as analysis coordinates.
fn corners(gray: &GrayImage) -> Result<Vec<(usize, usize)>, AlignError> {
    let (width, height) = (gray.width(), gray.height());
    if width <= 2 * MARGIN || height <= 2 * MARGIN {
        return Ok(Vec::new());
    }
    let response = harris(gray)?;
    let mut cells: Vec<Vec<(f32, usize, usize)>> = vec![Vec::new(); GRID * GRID];
    for y in MARGIN..height - MARGIN {
        for x in MARGIN..width - MARGIN {
            let value = response[y * width + x];
            if f64::from(value) > MIN_RESPONSE && is_peak(&response, width, x, y) {
                cells[y * GRID / height * GRID + x * GRID / width].push((value, y, x));
            }
        }
    }
    let mut found = Vec::new();
    for cell in &mut cells {
        cell.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| (a.1, a.2).cmp(&(b.1, b.2))));
        found.extend(cell.iter().take(PER_CELL).map(|&(_, y, x)| (x, y)));
    }
    Ok(found)
}

/// Largest of its 3 x 3 neighbourhood; of equal neighbours the first in row order wins.
fn is_peak(response: &[f32], width: usize, x: usize, y: usize) -> bool {
    let here = y * width + x;
    let value = response[here];
    [here - width - 1, here - width, here - width + 1, here - 1]
        .iter()
        .all(|&at| value > response[at])
        && [here + 1, here + width - 1, here + width, here + width + 1]
            .iter()
            .all(|&at| value >= response[at])
}

/// Harris response of every pixel at least 3 from the border (0 elsewhere). Running column sums keep the working
/// memory to a few rows.
fn harris(gray: &GrayImage) -> Result<Vec<f32>, AlignError> {
    let (width, height) = (gray.width(), gray.height());
    let mut response = filled(width * height, 0.0_f32)?;
    let mut columns = filled(width, [0_i32; 3])?;
    for y in 1..height.saturating_sub(1) {
        add_gradients(gray, y, 1, &mut columns);
        if y >= 6 {
            add_gradients(gray, y - 5, -1, &mut columns);
        }
        if y < 5 {
            continue;
        }
        let centre = y - 2;
        for x in 3..width.saturating_sub(3) {
            let [xx, yy, xy] = columns[x - 2..=x + 2].iter().fold([0_i32; 3], |sum, column| {
                [sum[0] + column[0], sum[1] + column[1], sum[2] + column[2]]
            });
            let (xx, yy, xy) = (f64::from(xx), f64::from(yy), f64::from(xy));
            let trace = xx + yy;
            response[centre * width + x] = (xx * yy - xy * xy - HARRIS_K * trace * trace) as f32;
        }
    }
    Ok(response)
}

/// Adds (`sign` 1) or removes (`sign` -1) the Sobel products of row `y` from the column sums.
fn add_gradients(gray: &GrayImage, y: usize, sign: i32, columns: &mut [[i32; 3]]) {
    let width = gray.width();
    let data = gray.data();
    for (x, column) in columns.iter_mut().enumerate().take(width.saturating_sub(1)).skip(1) {
        let at = |dx: usize, dy: usize| i32::from(data[(y + dy - 1) * width + x + dx - 1]);
        let gx = at(2, 0) + 2 * at(2, 1) + at(2, 2) - at(0, 0) - 2 * at(0, 1) - at(0, 2);
        let gy = at(0, 2) + 2 * at(1, 2) + at(2, 2) - at(0, 0) - 2 * at(1, 0) - at(2, 0);
        column[0] += sign * gx * gx;
        column[1] += sign * gy * gy;
        column[2] += sign * gx * gy;
    }
}

/// The sample pairs of the descriptor, as offsets from the top-left of the reach square.
fn pattern() -> [[usize; 4]; BITS] {
    let mut rng = Rng(PATTERN_SEED);
    let mut pairs = [[0_usize; 4]; BITS];
    for pair in &mut pairs {
        for value in pair {
            *value = rng.below(2 * REACH + 1);
        }
    }
    pairs
}

/// Bit `i` says whether the first smoothed sample of pair `i` is darker than the second. `(x, y)` is at least
/// [`MARGIN`] from every border.
fn describe(gray: &GrayImage, x: usize, y: usize, pattern: &[[usize; 4]; BITS]) -> [u64; 4] {
    let width = gray.width();
    let data = gray.data();
    let smoothed = |dx: usize, dy: usize| -> u32 {
        let left = x + dx - REACH - SMOOTH;
        let top = y + dy - REACH - SMOOTH;
        (top..=top + 2 * SMOOTH)
            .flat_map(|row| &data[row * width + left..=row * width + left + 2 * SMOOTH])
            .map(|&value| u32::from(value))
            .sum()
    };
    let mut bits = [0_u64; 4];
    for (index, &[ax, ay, bx, by]) in pattern.iter().enumerate() {
        if smoothed(ax, ay) < smoothed(bx, by) {
            bits[index / 64] |= 1 << (index % 64);
        }
    }
    bits
}
