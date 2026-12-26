//! A finder of small blemishes (Rust-only: no C# counterpart): small dark or red blobs on even surroundings, proposed
//! as spots. It changes no pixel.
//!
//! It works on the OKLab `L` and `a` planes of the searched area, on a photo reduced to at most 3000 pixels. At
//! five radii from 0.2 % of the long side, each 1.4 times the one before, a difference of two Gaussians picks out
//! blobs of that size; it is divided by how much the same difference varies around that place, so that grain and skin
//! texture need a stronger blob than smooth skin does. A find is a maximum over its neighbours in place and size.
//! Lines, the surroundings of eyes, nostrils and lips, and places already covered are rejected.
//!
//! The thresholds come from synthetic pictures. Freckles, beard stubble and jewellery are blobs too: the finds are
//! proposals.

use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::range::oklab;
use super::render::{LookError, unpremultiply};
use super::spot::{RADIUS_MAX, RADIUS_MIN, SPOT_SCALE, SpotPoint};

/// The longest long side of the photo that is searched; a larger photo is reduced by a whole factor.
const WORK_SIDE: usize = 3000;
/// The smallest searched radius, as a part of the long side.
const RADIUS_FIRST: f64 = 0.002;
/// From one searched radius to the next.
const RADIUS_STEP: f64 = 1.4;
/// Number of searched radii: the last is just under 0.8 % of the long side.
const SCALES: usize = 5;
/// Side of the window of the local noise, and margin around the area, in radii.
const WINDOW: f64 = 16.0;
/// Lowest local noise, so that perfectly flat surroundings do not make every ripple a find.
const NOISE_FLOOR: f32 = 0.002;
/// Weight of redness against darkness.
const RED_WEIGHT: f32 = 1.5;
/// Lowest response of a find at sensitivity 0 and at 100.
const THRESHOLDS: (f32, f32) = (6.0, 4.0);
/// A response this many times more curved across than along is a line.
const ELONGATION: f64 = 3.0;
/// Distance, in searched radii, at which a line is looked for on both sides of a find.
const LINE_REACH: f64 = 3.0;
/// Number of directions, over half a turn, in which it is looked for.
const LINE_DIRECTIONS: usize = 8;
/// A find that keeps more than this part of its darkness or redness on both sides is part of a line.
const LINE_SHARE: f32 = 0.4;
/// Inner and outer edge, in radii, of the ring that shows the surroundings of a find.
const RING: (f64, f64) = (1.5, 2.5);
/// Surroundings whose `L` has a larger standard deviation are not plain skin.
const BUSY: f64 = 0.06;
/// A neutral find darker than its ring by more than this may be a mole.
const MOLE_DARKNESS: f64 = 0.12;
/// Radius of the answer, in searched radii.
const ANSWER_RADIUS: f64 = 1.6;
/// Most finds of one search.
const FINDS_MAX: usize = 200;
/// Rows between two looks at the [`CancelToken`].
const CANCEL_ROWS: usize = 64;

/// One proposed place for a spot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Blemish {
    pub center: SpotPoint,
    /// As of a spot: 1/[`SPOT_SCALE`] of the long side, [`RADIUS_MIN`]`..=`[`RADIUS_MAX`].
    pub radius: i32,
    /// How far the blob stands out from the noise around it; larger is surer.
    pub score: f32,
    /// Dark without being red: the owner may want to keep it.
    pub maybe_mole: bool,
}

/// The blemishes whose centres lie in `area` (two opposite corners, clamped to the photo), strongest first and at most
/// 200. `sensitivity` is `0..=100`; a higher one only adds weaker finds. A find that overlaps a disc of `avoid` (centre
/// and radius as of a spot) or a stronger find is left out. The same input gives the same answer. `Err` for a disposed
/// image, when a working buffer cannot be allocated, and once `cancel` is set.
pub fn find_blemishes(
    image: &PixelBuffer,
    area: (SpotPoint, SpotPoint),
    sensitivity: u8,
    avoid: &[(SpotPoint, i32)],
    cancel: &CancelToken,
) -> Result<Vec<Blemish>, LookError> {
    check(cancel)?;
    let bytes = image.bytes()?;
    let size = |value: i32| usize::try_from(value).unwrap_or(0).max(1);
    let (width, height) = (size(image.width()), size(image.height()));
    let (Some(columns), Some(rows)) = (span(area.0.x, area.1.x, width), span(area.0.y, area.1.y, height)) else {
        return Ok(Vec::new());
    };
    let long = width.max(height);
    let factor = long.div_ceil(WORK_SIDE);
    let radius_of = |scale: usize| {
        // `scale` is below `SCALES`.
        RADIUS_FIRST * RADIUS_STEP.powi(scale as i32) * long as f64 / factor as f64
    };
    let margin = (WINDOW * radius_of(SCALES - 1)).ceil() as usize;
    let around = |(first, last): (usize, usize), length: usize| {
        let start = (first / factor).saturating_sub(margin);
        let end = (last / factor).saturating_add(margin).min(length.div_ceil(factor) - 1);
        (start, end - start + 1)
    };
    let (left, crop_width) = around(columns, width);
    let (top, crop_height) = around(rows, height);
    let grid = Grid {
        width: crop_width,
        height: crop_height,
    };
    let source = Source {
        bytes,
        layout: image.layout(),
        width,
        height,
        stride: size(image.stride()),
    };
    let (light, red) = source.planes(grid, (left, top), factor, cancel)?;

    let share = f32::from(sensitivity.min(100)) / 100.0;
    let search = Search {
        grid,
        light: &light,
        threshold: THRESHOLDS.0 + (THRESHOLDS.1 - THRESHOLDS.0) * share,
        columns,
        rows,
        origin: (left, top),
        factor,
        image: (width, height),
    };
    let level = |scale: usize| Level::of(grid, &light, &red, radius_of(scale), cancel);
    let mut finds: Vec<Find> = Vec::new();
    let mut before: Option<Level> = None;
    let mut here = Some(level(0)?);
    let mut scale = 0;
    while let Some(current) = here {
        scale += 1;
        let after = if scale < SCALES { Some(level(scale)?) } else { None };
        search.finds(before.as_ref(), &current, after.as_ref(), &mut finds, cancel)?;
        before = Some(current);
        here = after;
    }

    Ok(chosen(finds, avoid, (width, height)))
}

/// The finds that overlap neither a disc of `avoid` nor a stronger find, strongest first.
fn chosen(mut finds: Vec<Find>, avoid: &[(SpotPoint, i32)], (width, height): (usize, usize)) -> Vec<Blemish> {
    let long = width.max(height) as f64;
    let pixels = |radius: i32| long * f64::from(radius) / f64::from(SPOT_SCALE);
    let pixel = |at: i32, length: usize| (f64::from(at) * length as f64 / f64::from(SPOT_SCALE)).floor();
    let avoided: Vec<(f64, f64, f64)> = avoid
        .iter()
        .map(|&(point, radius)| {
            (
                pixel(point.x, width),
                pixel(point.y, height),
                pixels(radius.clamp(RADIUS_MIN, RADIUS_MAX)),
            )
        })
        .collect();
    finds.sort_by(|one, other| {
        other
            .blemish
            .score
            .total_cmp(&one.blemish.score)
            .then(one.y.cmp(&other.y))
            .then(one.x.cmp(&other.x))
    });
    let mut kept: Vec<(f64, f64, f64)> = Vec::new();
    let mut answer = Vec::new();
    for find in finds {
        if answer.len() == FINDS_MAX {
            break;
        }
        let (x, y, radius) = (find.x as f64, find.y as f64, pixels(find.blemish.radius));
        let overlaps = |&(other_x, other_y, other): &(f64, f64, f64)| (x - other_x).hypot(y - other_y) < radius + other;
        if avoided.iter().any(overlaps) || kept.iter().any(overlaps) {
            continue;
        }
        kept.push((x, y, radius));
        answer.push(find.blemish);
    }
    answer
}

/// The first and last pixel of a side of `length` pixels between the coordinates `one` and `other`; `None` when nothing
/// of the photo lies between them.
fn span(one: i32, other: i32, length: usize) -> Option<(usize, usize)> {
    let clamped = |value: i32| u64::from(value.clamp(0, SPOT_SCALE).unsigned_abs());
    let (low, high) = (clamped(one.min(other)), clamped(one.max(other)));
    if low >= high {
        return None;
    }
    let (scale, length) = (u64::from(SPOT_SCALE.unsigned_abs()), length as u64);
    let first = (low * length / scale).min(length - 1);
    let last = (high * length)
        .div_ceil(scale)
        .saturating_sub(1)
        .clamp(first, length - 1);
    // Both are below `length`, which was a `usize`.
    Some((first as usize, last as usize))
}

fn check(cancel: &CancelToken) -> Result<(), LookError> {
    if cancel.is_canceled() {
        Err(LookError::Canceled)
    } else {
        Ok(())
    }
}

/// [`check`] at every [`CANCEL_ROWS`]th row.
fn check_row(row: usize, cancel: &CancelToken) -> Result<(), LookError> {
    if row % CANCEL_ROWS == 0 {
        check(cancel)?;
    }
    Ok(())
}

/// `length` zeros, as an error rather than an abort when there is no room.
fn zeros<T: Clone + Default>(length: usize) -> Result<Vec<T>, LookError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(length)
        .map_err(|_| PixelBufferError::OutOfMemory {
            byte_count: i64::try_from(length.saturating_mul(size_of::<T>())).unwrap_or(i64::MAX),
        })?;
    values.resize(length, T::default());
    Ok(values)
}

/// The size of a plane, both sides at least 1.
#[derive(Debug, Clone, Copy)]
struct Grid {
    width: usize,
    height: usize,
}

impl Grid {
    fn len(self) -> usize {
        self.width.saturating_mul(self.height)
    }
}

/// The pixels of the photo as they are read.
struct Source<'a> {
    bytes: &'a [u8],
    layout: PixelLayout,
    width: usize,
    height: usize,
    stride: usize,
}

impl Source<'_> {
    /// `L` and `a` of the pixels of `grid`, whose first is `origin` of the photo reduced by `factor`.
    fn planes(
        &self,
        grid: Grid,
        origin: (usize, usize),
        factor: usize,
        cancel: &CancelToken,
    ) -> Result<(Vec<f32>, Vec<f32>), LookError> {
        let mut light = zeros::<f32>(grid.len())?;
        let mut red = zeros::<f32>(grid.len())?;
        let lines = light.chunks_exact_mut(grid.width).zip(red.chunks_exact_mut(grid.width));
        for (row, (light, red)) in lines.enumerate() {
            check_row(row, cancel)?;
            let top = (origin.1 + row) * factor;
            for (column, (light, red)) in light.iter_mut().zip(red).enumerate() {
                let left = (origin.0 + column) * factor;
                let [l, a, _] = oklab(self.mean((left, top), factor));
                (*light, *red) = (l as f32, a as f32);
            }
        }
        Ok((light, red))
    }

    /// The mean colour of the square of `side` pixels at (`left`, `top`), as far as it lies in the photo; a fully
    /// transparent pixel has no colour.
    fn mean(&self, (left, top): (usize, usize), side: usize) -> [u8; 3] {
        let pixel = BYTES_PER_PIXEL as usize;
        let (mut sum, mut count) = ([0usize; 3], 0usize);
        for y in top..(top + side).min(self.height) {
            let start = y * self.stride + left * pixel;
            let end = y * self.stride + (left + side).min(self.width) * pixel;
            let Some(row) = self.bytes.get(start..end) else {
                continue;
            };
            for bytes in row.chunks_exact(pixel) {
                let mut colour = [bytes[0], bytes[1], bytes[2]];
                if self.layout == PixelLayout::Pbgra32 {
                    match bytes[3] {
                        0 => continue,
                        u8::MAX => {}
                        alpha => colour = colour.map(|value| unpremultiply(value, alpha)),
                    }
                }
                for (total, value) in sum.iter_mut().zip(colour) {
                    *total += usize::from(value);
                }
                count += 1;
            }
        }
        let count = count.max(1);
        // The mean of bytes is a byte.
        sum.map(|total| u8::try_from((total + count / 2) / count).unwrap_or(u8::MAX))
    }
}

/// The mean over the square of `2 * radius + 1` values around each value of `plane`; the edge values repeat.
fn box_mean(
    grid: Grid,
    plane: &mut [f32],
    other: &mut [f32],
    radius: usize,
    cancel: &CancelToken,
) -> Result<(), LookError> {
    if radius == 0 {
        return Ok(());
    }
    let count = (2 * radius + 1) as f64;
    let Grid { width, height } = grid;
    for (row, (from, to)) in plane.chunks_exact(width).zip(other.chunks_exact_mut(width)).enumerate() {
        check_row(row, cancel)?;
        let at = |x: usize| f64::from(from[x.min(width - 1)]);
        let mut sum = at(0) * radius as f64 + (0..=radius).map(at).sum::<f64>();
        for (x, to) in to.iter_mut().enumerate() {
            *to = (sum / count) as f32;
            sum += at(x + radius + 1) - at(x.saturating_sub(radius));
        }
    }
    let other: &[f32] = other;
    let line = |y: usize| {
        let start = y.min(height - 1) * width;
        &other[start..start + width]
    };
    let mut sums = zeros::<f64>(width)?;
    for (sum, &first) in sums.iter_mut().zip(line(0)) {
        *sum = f64::from(first) * radius as f64;
    }
    for y in 0..=radius {
        for (sum, &value) in sums.iter_mut().zip(line(y)) {
            *sum += f64::from(value);
        }
    }
    for (y, to) in plane.chunks_exact_mut(width).enumerate() {
        check_row(y, cancel)?;
        let (entering, leaving) = (line(y + radius + 1), line(y.saturating_sub(radius)));
        for (((to, sum), &add), &drop) in to.iter_mut().zip(&mut sums).zip(entering).zip(leaving) {
            *to = (*sum / count) as f32;
            *sum += f64::from(add) - f64::from(drop);
        }
    }
    Ok(())
}

/// The radii of the three box means that together come close to a Gaussian of `sigma`.
fn box_radii(sigma: f64) -> [usize; 3] {
    let variance = 12.0 * sigma * sigma;
    let ideal = (variance / 3.0 + 1.0).sqrt().floor() as usize;
    // The largest odd width that is not above the ideal one.
    let narrow = ideal.saturating_sub(1) | 1;
    let width = narrow as f64;
    let narrow_boxes = ((variance - 3.0 * width * width - 12.0 * width - 9.0) / (-4.0 * width - 4.0))
        .round()
        .clamp(0.0, 3.0) as usize;
    std::array::from_fn(|index| {
        let width = if index < narrow_boxes { narrow } else { narrow + 2 };
        width / 2
    })
}

fn gaussian(
    grid: Grid,
    from: &[f32],
    sigma: f64,
    other: &mut [f32],
    cancel: &CancelToken,
) -> Result<Vec<f32>, LookError> {
    let mut plane = zeros::<f32>(grid.len())?;
    plane.copy_from_slice(from);
    for radius in box_radii(sigma) {
        box_mean(grid, &mut plane, other, radius, cancel)?;
    }
    Ok(plane)
}

/// The difference of Gaussians of `plane` for a blob of `radius`: negative where the blob is lower than around it.
fn difference(grid: Grid, plane: &[f32], radius: f64, cancel: &CancelToken) -> Result<Vec<f32>, LookError> {
    let mut other = zeros::<f32>(grid.len())?;
    let mut fine = gaussian(grid, plane, radius / RADIUS_STEP, &mut other, cancel)?;
    let coarse = gaussian(grid, plane, 2.0 * radius / RADIUS_STEP, &mut other, cancel)?;
    for (fine, coarse) in fine.iter_mut().zip(coarse) {
        *fine -= coarse;
    }
    Ok(fine)
}

/// How much `difference` varies around each place: 1.25 times the mean of its size in a window of `half` to each side,
/// where no value counts for more than 3 times the plain mean there, so that the blobs themselves weigh little.
fn noise(grid: Grid, difference: &[f32], half: usize, cancel: &CancelToken) -> Result<Vec<f32>, LookError> {
    let mut other = zeros::<f32>(grid.len())?;
    let mut mean = zeros::<f32>(grid.len())?;
    for (to, value) in mean.iter_mut().zip(difference) {
        *to = value.abs();
    }
    box_mean(grid, &mut mean, &mut other, half, cancel)?;
    for (mean, value) in mean.iter_mut().zip(difference) {
        *mean = value.abs().min(3.0 * *mean);
    }
    box_mean(grid, &mut mean, &mut other, half, cancel)?;
    for value in &mut mean {
        *value = (1.25 * *value).max(NOISE_FLOOR);
    }
    Ok(mean)
}

/// One searched radius.
struct Level {
    radius: f64,
    light: Vec<f32>,
    red: Vec<f32>,
    /// The larger of darkness and redness, each against its own noise.
    response: Vec<f32>,
}

impl Level {
    fn of(grid: Grid, light: &[f32], red: &[f32], radius: f64, cancel: &CancelToken) -> Result<Self, LookError> {
        check(cancel)?;
        let half = (WINDOW / 2.0 * radius).round() as usize;
        let light = difference(grid, light, radius, cancel)?;
        let red = difference(grid, red, radius, cancel)?;
        let mut response = noise(grid, &light, half, cancel)?;
        for (noise, &light) in response.iter_mut().zip(&light) {
            *noise = -light / *noise;
        }
        for ((response, noise), &red) in response.iter_mut().zip(noise(grid, &red, half, cancel)?).zip(&red) {
            *response = response.max(RED_WEIGHT * red / noise);
        }
        Ok(Self {
            radius,
            light,
            red,
            response,
        })
    }
}

/// A blemish and the pixel of the photo at its centre.
struct Find {
    x: usize,
    y: usize,
    blemish: Blemish,
}

/// What the search of every level shares.
struct Search<'a> {
    grid: Grid,
    light: &'a [f32],
    threshold: f32,
    /// First and last pixel of the photo where a centre may lie.
    columns: (usize, usize),
    rows: (usize, usize),
    /// Of the planes in the reduced photo.
    origin: (usize, usize),
    factor: usize,
    image: (usize, usize),
}

impl Search<'_> {
    /// Adds the maxima of `here` that pass to `finds`; `before` and `after` are the neighbouring radii.
    fn finds(
        &self,
        before: Option<&Level>,
        here: &Level,
        after: Option<&Level>,
        finds: &mut Vec<Find>,
        cancel: &CancelToken,
    ) -> Result<(), LookError> {
        let (width, height) = self.image;
        let middle = |at: usize, length: usize| (at * self.factor + self.factor / 2).min(length - 1);
        let radius = (ANSWER_RADIUS * here.radius * self.factor as f64 * f64::from(SPOT_SCALE)
            / width.max(height) as f64)
            .round()
            .clamp(f64::from(RADIUS_MIN), f64::from(RADIUS_MAX)) as i32;
        for (row, line) in here.response.chunks_exact(self.grid.width).enumerate() {
            check_row(row, cancel)?;
            let y = middle(self.origin.1 + row, height);
            if y < self.rows.0 || y > self.rows.1 {
                continue;
            }
            for (column, &score) in line.iter().enumerate() {
                let x = middle(self.origin.0 + column, width);
                if score <= self.threshold || x < self.columns.0 || x > self.columns.1 {
                    continue;
                }
                let at = (column, row);
                if !self.is_maximum(at, score, before, here, after) || self.is_line(at, here) || self.runs_on(at, here)
                {
                    continue;
                }
                let (centre, ring, deviation) = self.surroundings(at, here.radius);
                if deviation > BUSY {
                    continue;
                }
                let index = row * self.grid.width + column;
                let neutral = here.red[index] < -here.light[index] / 4.0;
                finds.push(Find {
                    x,
                    y,
                    blemish: Blemish {
                        // Both are pixels of the photo, whose sides are `i32`.
                        center: SpotPoint::at_pixel(x as i64, y as i64, width as i32, height as i32),
                        radius,
                        score,
                        maybe_mole: neutral && ring - centre > MOLE_DARKNESS,
                    },
                });
            }
        }
        Ok(())
    }

    /// The value of `plane` at the position moved by (`across`, `down`), inside the planes.
    fn at(&self, plane: &[f32], (column, row): (usize, usize), across: isize, down: isize) -> f32 {
        let column = column.saturating_add_signed(across).min(self.grid.width - 1);
        let row = row.saturating_add_signed(down).min(self.grid.height - 1);
        plane[row * self.grid.width + column]
    }

    /// No neighbour in place or radius is larger; of equals next to each other only the first counts.
    fn is_maximum(
        &self,
        at: (usize, usize),
        score: f32,
        before: Option<&Level>,
        here: &Level,
        after: Option<&Level>,
    ) -> bool {
        (-1..=1).all(|down| {
            (-1..=1).all(|across| {
                let value = |level: &Level| self.at(&level.response, at, across, down);
                let inside = at.0.checked_add_signed(across).is_some_and(|x| x < self.grid.width)
                    && at.1.checked_add_signed(down).is_some_and(|y| y < self.grid.height);
                let earlier = down < 0 || (down == 0 && across < 0);
                let same_radius = !inside
                    || (across, down) == (0, 0)
                    || if earlier {
                        score > value(here)
                    } else {
                        score >= value(here)
                    };
                same_radius
                    && before.is_none_or(|level| score > value(level))
                    && after.is_none_or(|level| score >= value(level))
            })
        })
    }

    /// The response is not curved like a round top: a ridge of a hair or a wrinkle, or a saddle.
    fn is_line(&self, at: (usize, usize), level: &Level) -> bool {
        let step = ((level.radius / 2.0).round() as isize).max(1);
        let value = |across: isize, down: isize| f64::from(self.at(&level.response, at, across * step, down * step));
        let centre = value(0, 0);
        let across = value(1, 0) - 2.0 * centre + value(-1, 0);
        let down = value(0, 1) - 2.0 * centre + value(0, -1);
        let mixed = (value(1, 1) - value(1, -1) - value(-1, 1) + value(-1, -1)) / 4.0;
        let (trace, determinant) = (across + down, across * down - mixed * mixed);
        // Of eigenvalues with the ratio `r`, `trace^2 / determinant` is `(r + 1)^2 / r`.
        determinant <= 0.0 || trace * trace * ELONGATION > determinant * (ELONGATION + 1.0) * (ELONGATION + 1.0)
    }

    /// The find goes on to both sides in one direction, as a hair does that is too thin for [`Self::is_line`]. A side
    /// outside the planes does not count against the other.
    fn runs_on(&self, (column, row): (usize, usize), level: &Level) -> bool {
        let strength = |column: usize, row: usize| {
            let index = row * self.grid.width + column;
            (-level.light[index]).max(RED_WEIGHT * level.red[index])
        };
        let least = LINE_SHARE * strength(column, row);
        let reach = LINE_REACH * level.radius;
        (0..LINE_DIRECTIONS).any(|direction| {
            let (sin, cos) = (std::f64::consts::PI * direction as f64 / LINE_DIRECTIONS as f64).sin_cos();
            let (across, down) = ((cos * reach).round() as isize, (sin * reach).round() as isize);
            let mut sides = [(across, down), (-across, -down)]
                .into_iter()
                .filter_map(|(across, down)| {
                    let x = column.checked_add_signed(across).filter(|&x| x < self.grid.width)?;
                    let y = row.checked_add_signed(down).filter(|&y| y < self.grid.height)?;
                    Some(strength(x, y))
                })
                .peekable();
            sides.peek().is_some() && sides.all(|side| side > least)
        })
    }

    /// The mean `L` of the middle of a find of `radius`, and the mean and standard deviation of `L` in the ring around
    /// it.
    fn surroundings(&self, (column, row): (usize, usize), radius: f64) -> (f64, f64, f64) {
        let reach = (RING.1 * radius).floor() as usize;
        let near = |at: usize, length: usize| at.saturating_sub(reach)..=at.saturating_add(reach).min(length - 1);
        let (mut middle, mut in_middle) = (0.0, 0u32);
        let (mut sum, mut squares, mut in_ring) = (0.0, 0.0, 0u32);
        for y in near(row, self.grid.height) {
            for x in near(column, self.grid.width) {
                let distance = (x as f64 - column as f64).hypot(y as f64 - row as f64);
                let value = f64::from(self.light[y * self.grid.width + x]);
                if distance <= radius / 2.0 {
                    middle += value;
                    in_middle += 1;
                } else if distance > RING.0 * radius && distance <= RING.1 * radius {
                    sum += value;
                    squares += value * value;
                    in_ring += 1;
                }
            }
        }
        // The find itself is in its middle.
        let centre = middle / f64::from(in_middle.max(1));
        if in_ring == 0 {
            return (centre, centre, 0.0);
        }
        let mean = sum / f64::from(in_ring);
        let variance = (squares / f64::from(in_ring) - mean * mean).max(0.0);
        (centre, mean, variance.sqrt())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIDTH: i32 = 600;
    const HEIGHT: i32 = 450;
    /// Blue, green, red of a light, a middle and a dark skin, each with the seed of its grain.
    const SKINS: [([i32; 3], u32); 3] = [([170, 195, 235], 1), ([110, 140, 190], 2), ([50, 65, 100], 3)];
    /// Parts in percent of the blue, green and red of the skin.
    const RED: [i32; 3] = [70, 72, 100];
    const DARK: [i32; 3] = [70, 70, 70];
    const MOLE: [i32; 3] = [25, 25, 25];
    const SHADOW: [i32; 3] = [30, 30, 30];

    /// Skin that grows lighter to the right, with seeded grain of up to 6 levels.
    fn skin((base, seed): ([i32; 3], u32)) -> PixelBuffer {
        let mut image = PixelBuffer::allocate(WIDTH, HEIGHT, PixelLayout::Bgr32).expect("a buffer");
        let mut state = seed;
        for y in 0..HEIGHT {
            let row = image.get_row_mut(y).expect("row");
            for (x, pixel) in (0..).zip(row.chunks_exact_mut(4)) {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                let grain = i32::try_from(state % 13).expect("small") - 6;
                let shade = 850 + 300 * x / WIDTH;
                for (to, base) in pixel.iter_mut().zip(base) {
                    *to = u8::try_from((base * shade / 1000 + grain).clamp(0, 255)).expect("a byte");
                }
                pixel[3] = 255;
            }
        }
        image
    }

    /// Takes `parts` percent of every pixel for which `inside` holds.
    fn paint(image: &mut PixelBuffer, parts: [i32; 3], inside: impl Fn(i32, i32) -> bool) {
        for y in 0..image.height() {
            let row = image.get_row_mut(y).expect("row");
            for (x, pixel) in (0..).zip(row.chunks_exact_mut(4)) {
                if inside(x, y) {
                    for (to, part) in pixel.iter_mut().zip(parts) {
                        *to = u8::try_from(i32::from(*to) * part / 100).expect("a byte");
                    }
                }
            }
        }
    }

    fn dot(image: &mut PixelBuffer, (cx, cy): (i32, i32), parts: [i32; 3]) {
        paint(image, parts, |x, y| (x - cx).pow(2) + (y - cy).pow(2) <= 9);
    }

    fn places() -> Vec<(i32, i32)> {
        (0..4)
            .flat_map(|row| (0..5).map(move |column| (80 + 110 * column, 75 + 100 * row)))
            .collect()
    }

    fn dotted(tone: ([i32; 3], u32)) -> PixelBuffer {
        let mut image = skin(tone);
        for (index, place) in places().into_iter().enumerate() {
            dot(&mut image, place, if index % 2 == 0 { RED } else { DARK });
        }
        image
    }

    fn whole() -> (SpotPoint, SpotPoint) {
        (
            SpotPoint { x: 0, y: 0 },
            SpotPoint {
                x: SPOT_SCALE,
                y: SPOT_SCALE,
            },
        )
    }

    fn search(image: &PixelBuffer, sensitivity: u8) -> Vec<Blemish> {
        find_blemishes(image, whole(), sensitivity, &[], &CancelToken::none()).expect("search")
    }

    /// The pixel of the centre of a find.
    fn pixel_of(image: &PixelBuffer, find: &Blemish) -> (f64, f64) {
        let side = |at: i32, length: i32| (f64::from(at) * f64::from(length) / f64::from(SPOT_SCALE)).floor();
        (side(find.center.x, image.width()), side(find.center.y, image.height()))
    }

    fn found_at(image: &PixelBuffer, finds: &[Blemish], (x, y): (i32, i32)) -> Option<Blemish> {
        finds.iter().copied().find(|find| {
            let (at_x, at_y) = pixel_of(image, find);
            (at_x - f64::from(x)).hypot(at_y - f64::from(y)) <= 3.0
        })
    }

    #[test]
    fn red_and_dark_dots_are_found_on_every_skin_tone() {
        for tone in SKINS {
            let image = dotted(tone);
            let finds = search(&image, 50);

            let found = places()
                .into_iter()
                .filter(|&place| found_at(&image, &finds, place).is_some())
                .count();
            assert!(found >= 18, "{found} of 20 on {tone:?}");
            assert!(finds.windows(2).all(|pair| pair[0].score >= pair[1].score));
            assert!(
                finds
                    .iter()
                    .all(|find| (RADIUS_MIN..=RADIUS_MAX).contains(&find.radius))
            );
            assert_eq!(search(&image, 50), finds);
        }
    }

    #[test]
    fn nothing_is_proposed_on_a_hair_line_or_a_strong_edge() {
        // Distance from the line through (300, 225) with the slope 0.37.
        let from_line = |x: f64, y: f64| ((y - 225.0) - (x - 300.0) * 0.37).abs() / 1f64.hypot(0.37);
        for tone in SKINS {
            let mut line = skin(tone);
            paint(&mut line, [45; 3], |x, y| from_line(x.into(), y.into()) <= 1.0);
            for find in search(&line, 50) {
                let (x, y) = pixel_of(&line, &find);
                assert!(from_line(x, y) > 10.0, "on the line at {x},{y} on {tone:?}");
            }

            let mut edge = skin(tone);
            paint(&mut edge, [45; 3], |x, _| x >= 300);
            for find in search(&edge, 50) {
                let (x, y) = pixel_of(&edge, &find);
                assert!((x - 300.0).abs() > 10.0, "on the edge at {x},{y} on {tone:?}");
            }
        }
    }

    #[test]
    fn thin_and_faint_lines_are_not_proposed() {
        // Half the width, the part of the skin that is left, the slope.
        let lines = [
            (0.5, 60, 1.0),
            (0.5, 75, 1.0),
            (1.5, 60, 0.37),
            (1.5, 60, 1.0),
            (1.5, 75, 0.37),
            (1.5, 75, 1.0),
        ];
        for tone in SKINS {
            for (half, percent, slope) in lines {
                let mut line = skin(tone);
                paint(&mut line, [percent; 3], |x, y| {
                    (f64::from(y - 225) - f64::from(x - 300) * slope).abs() / 1f64.hypot(slope) <= half
                });

                assert_eq!(search(&line, 50), Vec::new(), "{tone:?} {half} {percent} {slope}");
            }
        }
    }

    #[test]
    fn a_dot_beside_a_deep_shadow_is_not_proposed() {
        for tone in [SKINS[1], SKINS[2]] {
            let mut image = skin(tone);
            dot(&mut image, (300, 225), RED);
            assert!(found_at(&image, &search(&image, 50), (300, 225)).is_some(), "{tone:?}");

            paint(&mut image, SHADOW, |x, y| {
                (305..325).contains(&x) && (y - 225).abs() <= 20
            });

            assert_eq!(found_at(&image, &search(&image, 50), (300, 225)), None, "{tone:?}");
        }
    }

    #[test]
    fn a_dark_neutral_dot_may_be_a_mole_and_a_red_one_is_not() {
        for tone in SKINS {
            for (parts, mole) in [(MOLE, true), (RED, false)] {
                let mut image = skin(tone);
                dot(&mut image, (300, 225), parts);

                let find = found_at(&image, &search(&image, 50), (300, 225)).expect("found");

                assert_eq!(find.maybe_mole, mole, "{tone:?} {parts:?}");
            }
        }
    }

    #[test]
    fn neither_a_faint_nor_a_red_dot_is_a_mole_and_redness_alone_is_found() {
        // A faint neutral one, a strong red one that is darker than a mole, and two that are red but not darker.
        let redder = [100, 88, 115];
        for (parts, tone) in [
            (DARK, SKINS[2]),
            ([30, 35, 90], SKINS[0]),
            (redder, SKINS[1]),
            (redder, SKINS[2]),
        ] {
            let mut image = skin(tone);
            dot(&mut image, (300, 225), parts);

            let find = found_at(&image, &search(&image, 50), (300, 225)).expect("found");

            assert!(!find.maybe_mole, "{tone:?} {parts:?}");
        }
    }

    #[test]
    fn nothing_outside_the_area_is_proposed() {
        let image = dotted(SKINS[1]);
        // The left half, its corners given the other way round and beyond the photo.
        let area = (SpotPoint { x: 50_000, y: 200_000 }, SpotPoint { x: -20_000, y: -5 });

        let finds = find_blemishes(&image, area, 50, &[], &CancelToken::none()).expect("search");

        assert!(finds.iter().all(|find| find.center.x <= 50_000), "{finds:?}");
        let left = places().into_iter().filter(|&(x, _)| x < 300);
        assert_eq!(
            left.filter(|&place| found_at(&image, &finds, place).is_some()).count(),
            8
        );

        let empty = (
            SpotPoint { x: 50_000, y: 0 },
            SpotPoint {
                x: 50_000,
                y: SPOT_SCALE,
            },
        );
        assert_eq!(
            find_blemishes(&image, empty, 50, &[], &CancelToken::none()),
            Ok(Vec::new())
        );
    }

    #[test]
    fn a_covered_place_is_not_proposed_again() {
        let image = dotted(SKINS[0]);
        let covered = SpotPoint::at_pixel(80, 75, WIDTH, HEIGHT);

        let finds = find_blemishes(&image, whole(), 50, &[(covered, 1_000)], &CancelToken::none()).expect("search");

        assert_eq!(found_at(&image, &finds, (80, 75)), None);
        assert!(found_at(&image, &finds, (190, 75)).is_some());
    }

    #[test]
    fn a_higher_sensitivity_never_finds_fewer_and_there_is_a_most() {
        let image = dotted(SKINS[1]);

        let counts = [0, 25, 50, 75, 100, 255].map(|sensitivity| search(&image, sensitivity).len());

        assert!(counts.windows(2).all(|pair| pair[0] <= pair[1]), "{counts:?}");
        assert!(counts[0] < counts[4], "{counts:?}");
        assert_eq!(counts[4], counts[5]);
        assert!(counts[4] <= FINDS_MAX, "{counts:?}");
        // Grain alone gives hardly anything.
        for tone in SKINS {
            let clean = search(&skin(tone), 100).len();
            assert!(clean <= 8, "{clean} on {tone:?}");
        }
    }

    #[test]
    fn a_large_photo_is_searched_reduced_and_answered_in_its_own_places() {
        let mut image = PixelBuffer::allocate(6_000, 400, PixelLayout::Bgr32).expect("a buffer");
        for y in 0..image.height() {
            for pixel in image.get_row_mut(y).expect("row").chunks_exact_mut(4) {
                pixel.copy_from_slice(&[110, 140, 190, 255]);
            }
        }
        paint(&mut image, RED, |x, y| (x - 3_001).pow(2) + (y - 201).pow(2) <= 400);
        let around = |x: i64| SpotPoint::at_pixel(x, 0, 6_000, 400).x;
        let area = (
            SpotPoint { x: around(2_900), y: 0 },
            SpotPoint {
                x: around(3_100),
                y: SPOT_SCALE,
            },
        );

        let finds = find_blemishes(&image, area, 50, &[], &CancelToken::none()).expect("search");

        assert_eq!(finds.len(), 1, "{finds:?}");
        assert!(found_at(&image, &finds, (3_001, 201)).is_some(), "{finds:?}");
    }

    #[test]
    fn both_layouts_give_the_same_finds() {
        let image = dotted(SKINS[2]);
        let mut premultiplied = PixelBuffer::allocate(WIDTH, HEIGHT, PixelLayout::Pbgra32).expect("a buffer");
        for y in 0..HEIGHT {
            premultiplied
                .get_row_mut(y)
                .expect("row")
                .copy_from_slice(image.get_row(y).expect("row"));
        }

        assert_eq!(search(&premultiplied, 50), search(&image, 50));
    }

    #[test]
    fn a_tiny_a_canceled_and_a_disposed_photo() {
        for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
            let mut tiny = PixelBuffer::allocate(1, 1, layout).expect("a buffer");
            tiny.get_row_mut(0).expect("row").fill(255);
            assert_eq!(
                find_blemishes(&tiny, whole(), 100, &[], &CancelToken::none()),
                Ok(Vec::new())
            );

            let cancel = CancelToken::new();
            cancel.cancel();
            assert_eq!(
                find_blemishes(&tiny, whole(), 100, &[], &cancel),
                Err(LookError::Canceled)
            );

            tiny.dispose();
            assert_eq!(
                find_blemishes(&tiny, whole(), 100, &[], &CancelToken::none()),
                Err(LookError::Pixels(PixelBufferError::Disposed))
            );
        }
    }
}
