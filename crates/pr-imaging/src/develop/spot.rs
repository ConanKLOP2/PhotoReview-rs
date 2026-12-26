//! Round spot removal (Rust-only: no C# counterpart): clone and heal on an upright 8-bit image.
//!
//! A clone copies the disc at [`Spot::source`] over the disc at [`Spot::target`]. A heal does the same and adds a smooth
//! correction, the harmonic function on the disc whose border values are the difference between the target's and the
//! source's surroundings (Poisson's formula), so the copied texture takes the tone of its new place. It is meant for dust and
//! small blemishes on fairly even surroundings: a line or a strong edge through a spot smears.
//!
//! [`apply_spots`] changes the image in place, spot after spot, so a later spot reads the result of an earlier one.
//! [`find_source`] and [`find_source_avoiding`] choose a source once; the caller stores it, and it is never searched
//! again for the same spot.

use pr_core::edit::local;
use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::render::LookError;

/// Most spots of one photo; whoever stores or adds spots enforces it.
pub use pr_core::edit::local::MAX_SPOTS;

/// A point coordinate of this value is the full width or height; a radius of this value is the long side.
pub const SPOT_SCALE: i32 = 100_000;

/// Smallest radius, in 1/[`SPOT_SCALE`] of the long side.
pub const RADIUS_MIN: i32 = 200;
/// Largest radius.
pub const RADIUS_MAX: i32 = 3_000;
/// Radius of a new spot.
pub const RADIUS_DEFAULT: i32 = 1_000;
/// Widest feather: the blend fades over the whole radius.
pub const FEATHER_MAX: i32 = 100;
/// Feather of a new spot.
pub const FEATHER_DEFAULT: i32 = 25;
/// Opacity of a new spot, and the largest one.
pub const OPACITY_MAX: i32 = 100;

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// Points on the border of a disc at which a heal compares target and source.
const BORDER_SAMPLES: usize = 128;
/// Side of the square grid on which the correction is computed; pixels between its nodes are interpolated.
const GRID: usize = 64;
/// Nearer to the border than this (as a part of the radius) the correction is that of this distance: the discrete sum
/// ripples close to the border.
const RHO_MAX: f64 = 0.9;

/// Directions in which [`find_source`] looks.
const DIRECTIONS: usize = 16;
/// Distances of the candidates, in radii.
const DISTANCES: [f64; 3] = [2.5, 3.25, 4.0];
/// Outer edge, in radii, of the ring around a disc whose pixels [`find_source`] compares.
const RING: f64 = 1.4;
/// Cells from the middle cell to the edge of the grid of [`inner_penalty`], which has `2 * CELL_REACH + 1` to a side.
const CELL_REACH: i64 = 2;
/// Side of that grid.
const CELLS: usize = 2 * CELL_REACH as usize + 1;
/// On a smaller disc (radius in pixels) the cells hold too few pixels to tell anything.
const INNER_MIN_RADIUS: f64 = 5.0;
/// Weight of [`inner_penalty`] against the ring difference.
const INNER_WEIGHT: f64 = 4.0;
/// Parts of the ring around a candidate, centred on the eight directions of the pixel grid.
const SECTORS: usize = 8;

/// How a spot takes the source pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpotMode {
    /// The source with its tone adapted to the surroundings of the target.
    #[default]
    Heal,
    /// The source as it is.
    Clone,
}

/// A position on the upright photo in 1/[`SPOT_SCALE`] of its width and of its height.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct SpotPoint {
    pub x: i32,
    pub y: i32,
}

impl SpotPoint {
    /// The point in the middle of pixel (`x`, `y`) of a `width` x `height` image.
    pub fn at_pixel(x: i64, y: i64, width: i32, height: i32) -> Self {
        let scaled = |pixel: i64, length: i32| {
            let length = i64::from(length.max(1));
            let half_units = pixel.saturating_mul(2).saturating_add(1);
            let value = half_units
                .saturating_mul(i64::from(SPOT_SCALE))
                .saturating_add(length)
                .div_euclid(length.saturating_mul(2));
            i32::try_from(value.clamp(i64::from(-SPOT_SCALE), i64::from(2 * SPOT_SCALE))).unwrap_or(0)
        };
        Self {
            x: scaled(x, width),
            y: scaled(y, height),
        }
    }

    fn clamped(self) -> Self {
        Self {
            x: self.x.clamp(-SPOT_SCALE, 2 * SPOT_SCALE),
            y: self.y.clamp(-SPOT_SCALE, 2 * SPOT_SCALE),
        }
    }
}

/// One round spot. A value outside its range is clamped before use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Spot {
    pub mode: SpotMode,
    /// Centre of the disc that is covered.
    pub target: SpotPoint,
    /// Centre of the disc that is copied.
    pub source: SpotPoint,
    /// In 1/[`SPOT_SCALE`] of the long side, [`RADIUS_MIN`]`..=`[`RADIUS_MAX`]; at least one pixel on any image.
    pub radius: i32,
    /// Part of the radius, in percent, over which the blend fades out towards the border; `0..=`[`FEATHER_MAX`].
    pub feather: i32,
    /// `1..=`[`OPACITY_MAX`] percent.
    pub opacity: i32,
}

impl Spot {
    /// A spot with the default radius, feather and opacity.
    pub fn new(mode: SpotMode, target: SpotPoint, source: SpotPoint) -> Self {
        Self {
            mode,
            target,
            source,
            radius: RADIUS_DEFAULT,
            feather: FEATHER_DEFAULT,
            opacity: OPACITY_MAX,
        }
    }

    /// Every value brought into its range.
    pub fn clamped(self) -> Self {
        Self {
            mode: self.mode,
            target: self.target.clamped(),
            source: self.source.clamped(),
            radius: self.radius.clamp(RADIUS_MIN, RADIUS_MAX),
            feather: self.feather.clamp(0, FEATHER_MAX),
            opacity: self.opacity.clamp(1, OPACITY_MAX),
        }
    }
}

/// A stored spot: its positions and radius have the scale of this module.
impl From<&local::Spot> for Spot {
    fn from(stored: &local::Spot) -> Self {
        let point = |point: local::Point| SpotPoint { x: point.x, y: point.y };
        Self {
            mode: match stored.mode {
                local::SpotMode::Heal => SpotMode::Heal,
                local::SpotMode::Clone => SpotMode::Clone,
            },
            target: point(stored.target),
            source: point(stored.source),
            radius: stored.radius,
            feather: stored.feather,
            opacity: stored.opacity,
        }
    }
}

/// Applies `spots` to `image`, in order. An image without spots is not touched and nothing is allocated. `cancel` is asked
/// before each spot; after an `Err` the image may hold only some of the spots, so the caller drops it. `Err` also for a
/// disposed image and when a working buffer cannot be allocated.
pub fn apply_spots(image: &mut PixelBuffer, spots: &[Spot], cancel: &CancelToken) -> Result<(), LookError> {
    let size = Size::of(image);
    let layout = image.layout();
    let bytes = image.bytes_mut()?;
    let mut weights: Vec<f32> = Vec::new();
    let mut field: Vec<[f32; PIXEL]> = Vec::new();
    let mut patch: Vec<u8> = Vec::new();
    for spot in spots {
        if cancel.is_canceled() {
            return Err(LookError::Canceled);
        }
        let spot = spot.clamped();
        let disc = size.disc(spot.target, spot.radius);
        let Some(area) = disc.area(size) else {
            continue;
        };
        let (source_x, source_y) = size.pixel(spot.source);
        let shift = (source_x - disc.x, source_y - disc.y);
        let view = View { bytes: &*bytes, size };
        let heal = spot.mode == SpotMode::Heal;
        if heal {
            if weights.is_empty() {
                poisson_weights(&mut weights)?;
            }
            correction(view, disc, shift, &weights, &mut field)?;
        }

        // The whole patch is computed before any of it is written: the source disc may overlap the target disc.
        patch.clear();
        reserve(&mut patch, area.width() * area.height() * PIXEL)?;
        let inner = disc.radius * f64::from(FEATHER_MAX - spot.feather) / f64::from(FEATHER_MAX);
        let opacity = f64::from(spot.opacity) / f64::from(OPACITY_MAX);
        for y in area.top..=area.bottom {
            for x in area.left..=area.right {
                let original = view.pixel(x, y);
                let (across, down) = ((x - disc.x) as f64, (y - disc.y) as f64);
                let weight = opacity * coverage(across.hypot(down), inner, disc.radius);
                if weight <= 0.0 {
                    patch.extend_from_slice(&original);
                    continue;
                }
                let mut value = view.pixel(x + shift.0, y + shift.1).map(f32::from);
                if heal {
                    let added = interpolate(&field, across / disc.radius, down / disc.radius);
                    for (channel, extra) in value.iter_mut().zip(added) {
                        *channel = (*channel + extra).clamp(0.0, 255.0);
                    }
                }
                let weight = weight as f32;
                let mut mixed = original;
                for (to, value) in mixed.iter_mut().zip(value) {
                    let from = f32::from(*to);
                    // In 0..=255 by construction; the cast cannot truncate anything else.
                    *to = (from + weight * (value - from)).round() as u8;
                }
                if layout == PixelLayout::Pbgra32 {
                    let alpha = mixed[3];
                    for colour in &mut mixed[..3] {
                        *colour = (*colour).min(alpha);
                    }
                }
                patch.extend_from_slice(&mixed);
            }
        }

        let row_bytes = area.width() * PIXEL;
        for (row, from) in (area.top..).zip(patch.chunks_exact(row_bytes)) {
            let start = size.offset(area.left, row);
            if let Some(to) = bytes.get_mut(start..start + row_bytes) {
                to.copy_from_slice(from);
            }
        }
    }
    Ok(())
}

/// [`find_source_avoiding`] with nothing to avoid.
pub fn find_source(image: &PixelBuffer, target: SpotPoint, radius: i32) -> Result<Option<SpotPoint>, PixelBufferError> {
    find_source_avoiding(image, target, radius, &[])
}

/// A source for a heal or clone of the disc of `radius` at `target`, or `None` when the photo has no room for one. The
/// candidates lie in 16 directions at 2.5, 3.25 and 4 radii; a candidate disc is inside the photo, the ring around it
/// (1.0 to 1.4 radii) does not touch the target disc and the disc itself overlaps no disc of `avoid` (centre and radius
/// as of a spot). The lowest score wins: how much the ring differs (mean squared difference) from the ring around the
/// target, plus four times how far the inside of the candidate leaves the colours of its own ring, so that
/// a disc holding another blemish loses. Of equals the nearest wins, then the first clockwise from the right.
pub fn find_source_avoiding(
    image: &PixelBuffer,
    target: SpotPoint,
    radius: i32,
    avoid: &[(SpotPoint, i32)],
) -> Result<Option<SpotPoint>, PixelBufferError> {
    let size = Size::of(image);
    let view = View {
        bytes: image.bytes()?,
        size,
    };
    let channels = match image.layout() {
        PixelLayout::Bgr32 => 3,
        PixelLayout::Pbgra32 => PIXEL,
    };
    let disc = size.disc(target.clamped(), radius.clamp(RADIUS_MIN, RADIUS_MAX));
    // On a disc of a few pixels 1.4 radii would leave the ring empty.
    let outer = (disc.radius * RING).max(disc.radius + 1.5);
    let reach = disc.radius.floor() as i64;
    let mut best: Option<(f64, i64, i64)> = None;
    for distance in DISTANCES {
        for direction in 0..DIRECTIONS {
            let angle = std::f64::consts::TAU * direction as f64 / DIRECTIONS as f64;
            let across = (distance * disc.radius * angle.cos()).round() as i64;
            let down = (distance * disc.radius * angle.sin()).round() as i64;
            let (x, y) = (disc.x + across, disc.y + down);
            let inside = x - reach >= 0 && y - reach >= 0 && x + reach < size.width && y + reach < size.height;
            let clear = (across as f64).hypot(down as f64) >= disc.radius + outer;
            let taken = avoid.iter().any(|&(point, other)| {
                let other = size.disc(point.clamped(), other.clamp(RADIUS_MIN, RADIUS_MAX));
                ((x - other.x) as f64).hypot((y - other.y) as f64) < disc.radius + other.radius
            });
            if !inside || !clear || taken {
                continue;
            }
            let Some(difference) = ring_difference(view, disc, outer, (across, down), channels) else {
                continue;
            };
            // The penalty is not negative: a ring that already differs as much as the best score cannot win.
            if best.is_some_and(|(least, _, _)| difference >= least) {
                continue;
            }
            let score = difference + INNER_WEIGHT * inner_penalty(view, Disc { x, y, ..disc }, outer, channels);
            if best.is_none_or(|(least, _, _)| score < least) {
                best = Some((score, x, y));
            }
        }
    }
    Ok(best.map(|(_, x, y)| SpotPoint::at_pixel(x, y, image.width(), image.height())))
}

/// Mean squared difference between the ring around `disc` and the same ring shifted by `shift`, over the pairs of pixels
/// that both lie inside the photo; `None` without such a pair.
fn ring_difference(view: View<'_>, disc: Disc, outer: f64, shift: (i64, i64), channels: usize) -> Option<f64> {
    let reach = outer.floor() as i64;
    let size = view.size;
    let (mut total, mut count) = (0u64, 0u64);
    for down in -reach..=reach {
        for across in -reach..=reach {
            let distance = (across as f64).hypot(down as f64);
            if distance <= disc.radius || distance > outer {
                continue;
            }
            let (x, y) = (disc.x + across, disc.y + down);
            let (other_x, other_y) = (x + shift.0, y + shift.1);
            if !size.contains(x, y) || !size.contains(other_x, other_y) {
                continue;
            }
            let pairs = view.pixel(x, y).into_iter().zip(view.pixel(other_x, other_y));
            for (here, there) in pairs.take(channels) {
                let difference = u64::from(here.abs_diff(there));
                total += difference * difference;
            }
            count += 1;
        }
    }
    (count > 0).then(|| total as f64 / count as f64)
}

/// How far the inside of `disc`, which lies wholly inside the photo, leaves the colours that the ring around it shows:
/// the disc is cut by a grid of 5 x 5 square cells, of which those with their centre inside count, and the ring into
/// eight sectors. The answer is the largest squared distance, summed over the channels, of a cell's mean from the range
/// of the sectors' means, so that an edge, a gradient or a highlight that the ring crosses too costs nothing. 0 for a
/// small disc and without a ring pixel inside the photo.
fn inner_penalty(view: View<'_>, disc: Disc, outer: f64, channels: usize) -> f64 {
    if disc.radius < INNER_MIN_RADIUS {
        return 0.0;
    }
    let step = 2.0 * disc.radius / CELLS as f64;
    let cell = |offset: i64| {
        (offset as f64 / step)
            .round()
            .clamp(-(CELL_REACH as f64), CELL_REACH as f64) as i64
    };
    let index = |column: i64, row: i64| usize::try_from((row + CELL_REACH) * CELLS as i64 + column + CELL_REACH);
    let mut cells = [([0u64; PIXEL], 0u64); CELLS * CELLS];
    let mut sectors = [([0u64; PIXEL], 0u64); SECTORS];
    let reach = outer.floor() as i64;
    for down in -reach..=reach {
        for across in -reach..=reach {
            let distance = (across as f64).hypot(down as f64);
            let (x, y) = (disc.x + across, disc.y + down);
            if distance > outer || !view.size.contains(x, y) {
                continue;
            }
            let part = if distance > disc.radius {
                sectors.get_mut(sector(across, down))
            } else {
                let (column, row) = (cell(across), cell(down));
                if (column as f64).hypot(row as f64) * step > disc.radius {
                    continue;
                }
                index(column, row).ok().and_then(|at| cells.get_mut(at))
            };
            let Some((sum, count)) = part else {
                continue;
            };
            for (total, value) in sum.iter_mut().zip(view.pixel(x, y)) {
                *total += u64::from(value);
            }
            *count += 1;
        }
    }
    let (mut low, mut high) = ([f64::INFINITY; PIXEL], [f64::NEG_INFINITY; PIXEL]);
    for (sum, count) in sectors.iter().filter(|(_, count)| *count > 0) {
        for ((low, high), &total) in low.iter_mut().zip(&mut high).zip(sum) {
            let mean = total as f64 / *count as f64;
            (*low, *high) = (low.min(mean), high.max(mean));
        }
    }
    // Without a ring pixel there is no range.
    if low[0] > high[0] {
        return 0.0;
    }
    cells
        .iter()
        .filter(|(_, count)| *count > 0)
        .map(|(sum, count)| {
            sum.iter()
                .zip(low)
                .zip(high)
                .take(channels)
                .map(|((&total, low), high)| {
                    let mean = total as f64 / *count as f64;
                    let outside = (low - mean).max(mean - high).max(0.0);
                    outside * outside
                })
                .sum::<f64>()
        })
        .fold(0.0, f64::max)
}

/// The sector of the ring that holds the offset, below [`SECTORS`].
fn sector(across: i64, down: i64) -> usize {
    let (wide, high) = (across.unsigned_abs() as f64, down.unsigned_abs() as f64);
    // The tangent of half a sector.
    let half = std::f64::consts::SQRT_2 - 1.0;
    if high <= half * wide {
        usize::from(across > 0)
    } else if wide <= half * high {
        2 + usize::from(down > 0)
    } else {
        4 + usize::from(across > 0) + 2 * usize::from(down > 0)
    }
}

/// The part of the blend at `distance` from the centre: 1 up to `inner`, then a smooth fall to 0 at `radius`.
fn coverage(distance: f64, inner: f64, radius: f64) -> f64 {
    if distance > radius {
        0.0
    } else if distance <= inner {
        1.0
    } else {
        let t = (radius - distance) / (radius - inner);
        t * t * (3.0 - 2.0 * t)
    }
}

/// For every node of the grid over the unit disc, the weight of each border sample: Poisson's kernel, made to sum to 1 so
/// that equal border values give exactly that value. It does not depend on the radius.
fn poisson_weights(weights: &mut Vec<f32>) -> Result<(), PixelBufferError> {
    reserve(weights, GRID * GRID * BORDER_SAMPLES)?;
    let border = border_points();
    let node = |index: usize| 2.0 * index as f64 / (GRID - 1) as f64 - 1.0;
    let mut kernel = [0.0f64; BORDER_SAMPLES];
    for row in 0..GRID {
        for column in 0..GRID {
            let (mut x, mut y) = (node(column), node(row));
            let rho = x.hypot(y);
            if rho > RHO_MAX {
                (x, y) = (x * RHO_MAX / rho, y * RHO_MAX / rho);
            }
            let inside = 1.0 - (x * x + y * y);
            for (value, &(cos, sin)) in kernel.iter_mut().zip(&border) {
                *value = inside / ((cos - x) * (cos - x) + (sin - y) * (sin - y));
            }
            let sum: f64 = kernel.iter().sum();
            weights.extend(kernel.iter().map(|value| (value / sum) as f32));
        }
    }
    Ok(())
}

/// The border samples on the unit circle as (cosine, sine).
fn border_points() -> [(f64, f64); BORDER_SAMPLES] {
    std::array::from_fn(|index| {
        let (sin, cos) = (std::f64::consts::TAU * index as f64 / BORDER_SAMPLES as f64).sin_cos();
        (cos, sin)
    })
}

/// Fills `field` with what a heal adds to the source at each node of the grid.
fn correction(
    view: View<'_>,
    disc: Disc,
    shift: (i64, i64),
    weights: &[f32],
    field: &mut Vec<[f32; PIXEL]>,
) -> Result<(), PixelBufferError> {
    let side = ((disc.radius / 16.0).round() as i64).max(1);
    let size = view.size;
    let mut differences = [[0.0f32; PIXEL]; BORDER_SAMPLES];
    let mut inside = [false; BORDER_SAMPLES];
    let samples = differences.iter_mut().zip(&mut inside).zip(border_points());
    for ((difference, inside), (cos, sin)) in samples {
        let across = disc.x + (disc.radius * cos).round() as i64;
        let down = disc.y + (disc.radius * sin).round() as i64;
        *inside = size.contains(across, down) && size.contains(across + shift.0, down + shift.1);
        let (left, top) = (across - side / 2, down - side / 2);
        let mut sum = [0.0f32; PIXEL];
        for y in top..top + side {
            for x in left..left + side {
                // Target and source are read at the same place of their discs, moved inwards together at the edges of
                // the photo, so that an even gradient gives the same difference everywhere.
                let x = joint(x, shift.0, size.width);
                let y = joint(y, shift.1, size.height);
                let target = view.pixel(x, y);
                let source = view.pixel(x + shift.0, y + shift.1);
                for ((sum, target), source) in sum.iter_mut().zip(target).zip(source) {
                    *sum += f32::from(target) - f32::from(source);
                }
            }
        }
        *difference = sum.map(|total| total / (side * side) as f32);
    }
    // At an edge of the photo the nearest pixels of samples outside it can be the blemish itself.
    fill_outside(&mut differences, &inside);
    field.clear();
    reserve(field, GRID * GRID)?;
    field.extend(weights.chunks_exact(BORDER_SAMPLES).map(|node| {
        let mut value = [0.0f32; PIXEL];
        for (&weight, difference) in node.iter().zip(&differences) {
            for (value, difference) in value.iter_mut().zip(difference) {
                *value += weight * difference;
            }
        }
        value
    }));
    Ok(())
}

/// Gives every border sample that is not `inside` a value between those of the nearest ones on both sides that are. With
/// no sample inside, all keep their own.
fn fill_outside(differences: &mut [[f32; PIXEL]; BORDER_SAMPLES], inside: &[bool; BORDER_SAMPLES]) {
    let at = |index: usize| index % BORDER_SAMPLES;
    for (index, _) in inside.iter().enumerate().filter(|&(_, &inside)| !inside) {
        let before = (1..BORDER_SAMPLES).find(|&step| inside[at(index + BORDER_SAMPLES - step)]);
        let after = (1..BORDER_SAMPLES).find(|&step| inside[at(index + step)]);
        let (Some(before), Some(after)) = (before, after) else {
            return;
        };
        let first = differences[at(index + BORDER_SAMPLES - before)];
        let last = differences[at(index + after)];
        let part = before as f32 / (before + after) as f32;
        differences[index] = std::array::from_fn(|channel| first[channel] + part * (last[channel] - first[channel]));
    }
}

/// `position` moved so that both it and `position + shift` lie in `0..length`; only into that range itself when no
/// position has both.
fn joint(position: i64, shift: i64, length: i64) -> i64 {
    let (low, high) = ((-shift).max(0), (length - 1 - shift).min(length - 1));
    if low <= high {
        position.clamp(low, high)
    } else {
        position.clamp(0, (length - 1).max(0))
    }
}

/// The correction at (`x`, `y`), in radii from the centre of the disc.
fn interpolate(field: &[[f32; PIXEL]], x: f64, y: f64) -> [f32; PIXEL] {
    let cell = |value: f64| {
        let position = ((value + 1.0) * 0.5 * (GRID - 1) as f64).clamp(0.0, (GRID - 1) as f64);
        let index = (position as usize).min(GRID - 2);
        (index, (position - index as f64) as f32)
    };
    let ((column, across), (row, down)) = (cell(x), cell(y));
    let at = |column: usize, row: usize| field.get(row * GRID + column).copied().unwrap_or_default();
    let (top_left, top_right) = (at(column, row), at(column + 1, row));
    let (bottom_left, bottom_right) = (at(column, row + 1), at(column + 1, row + 1));
    std::array::from_fn(|channel| {
        let top = top_left[channel] + across * (top_right[channel] - top_left[channel]);
        let bottom = bottom_left[channel] + across * (bottom_right[channel] - bottom_left[channel]);
        top + down * (bottom - top)
    })
}

/// Room for exactly `count` items in the empty `buffer`, as an error rather than an abort when there is none.
fn reserve<T>(buffer: &mut Vec<T>, count: usize) -> Result<(), PixelBufferError> {
    buffer
        .try_reserve_exact(count)
        .map_err(|_| PixelBufferError::OutOfMemory {
            byte_count: i64::try_from(count.saturating_mul(size_of::<T>())).unwrap_or(i64::MAX),
        })
}

/// Width and height of the image in pixels.
#[derive(Debug, Clone, Copy)]
struct Size {
    width: i64,
    height: i64,
}

impl Size {
    fn of(image: &PixelBuffer) -> Self {
        Self {
            width: i64::from(image.width()),
            height: i64::from(image.height()),
        }
    }

    /// The pixel that holds `point`; it may lie outside the image.
    fn pixel(self, point: SpotPoint) -> (i64, i64) {
        let scale = i64::from(SPOT_SCALE);
        (
            (i64::from(point.x) * self.width).div_euclid(scale),
            (i64::from(point.y) * self.height).div_euclid(scale),
        )
    }

    /// The disc of a spot of `radius` at `point`.
    fn disc(self, point: SpotPoint, radius: i32) -> Disc {
        let (x, y) = self.pixel(point);
        let long = self.width.max(self.height) as f64;
        Disc {
            x,
            y,
            radius: (long * f64::from(radius) / f64::from(SPOT_SCALE)).max(1.0),
        }
    }

    fn contains(self, x: i64, y: i64) -> bool {
        (0..self.width).contains(&x) && (0..self.height).contains(&y)
    }

    /// Byte position of a pixel inside the image.
    fn offset(self, x: i64, y: i64) -> usize {
        usize::try_from((y * self.width + x) * i64::from(BYTES_PER_PIXEL)).unwrap_or(usize::MAX - PIXEL)
    }
}

/// The image as it is read.
#[derive(Debug, Clone, Copy)]
struct View<'a> {
    bytes: &'a [u8],
    size: Size,
}

impl View<'_> {
    /// The pixel at (`x`, `y`); outside the image the nearest one of its edge.
    fn pixel(self, x: i64, y: i64) -> [u8; PIXEL] {
        let x = x.clamp(0, (self.size.width - 1).max(0));
        let y = y.clamp(0, (self.size.height - 1).max(0));
        let start = self.size.offset(x, y);
        let mut pixel = [0; PIXEL];
        if let Some(from) = self.bytes.get(start..start + PIXEL) {
            pixel.copy_from_slice(from);
        }
        pixel
    }
}

/// A round area of the image: the pixel at its centre and its radius in pixels.
#[derive(Debug, Clone, Copy)]
struct Disc {
    x: i64,
    y: i64,
    radius: f64,
}

impl Disc {
    /// The bounding box of the disc inside the image, or `None` when it lies outside.
    fn area(self, size: Size) -> Option<Area> {
        let reach = self.radius.floor() as i64;
        let area = Area {
            left: (self.x - reach).max(0),
            top: (self.y - reach).max(0),
            right: (self.x + reach).min(size.width - 1),
            bottom: (self.y + reach).min(size.height - 1),
        };
        (area.left <= area.right && area.top <= area.bottom).then_some(area)
    }
}

/// A rectangle of pixels, its last column and row included.
#[derive(Debug, Clone, Copy)]
struct Area {
    left: i64,
    top: i64,
    right: i64,
    bottom: i64,
}

impl Area {
    fn width(self) -> usize {
        usize::try_from(self.right - self.left + 1).unwrap_or(0)
    }

    fn height(self) -> usize {
        usize::try_from(self.bottom - self.top + 1).unwrap_or(0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`inner_penalty`] of the disc of `radius` at (100, 100) of a grey 200 x 200 image.
    fn penalty(radius: f64, grey: impl Fn(i64, i64) -> u8) -> f64 {
        let size = Size {
            width: 200,
            height: 200,
        };
        let bytes: Vec<u8> = (0..size.height)
            .flat_map(|y| (0..size.width).map(move |x| (x, y)))
            .flat_map(|(x, y)| {
                let value = grey(x, y);
                [value, value, value, 255]
            })
            .collect();
        let view = View { bytes: &bytes, size };
        let disc = Disc { x: 100, y: 100, radius };
        inner_penalty(view, disc, radius * RING, 3)
    }

    #[test]
    fn structure_that_the_ring_shows_costs_nothing() {
        let ramp = |x: i64, _: i64| u8::try_from(x).expect("a byte");
        assert_eq!(penalty(12.0, ramp), 0.0);
        assert_eq!(penalty(12.0, |x, y| u8::try_from((x + y) / 2).expect("a byte")), 0.0);
        assert_eq!(penalty(12.0, |_, y| if y < 105 { 60 } else { 180 }), 0.0);
    }

    #[test]
    fn a_band_that_runs_on_through_the_ring_costs_little_beside_a_dot() {
        let band = penalty(12.0, |_, y| if (96..=104).contains(&y) { 180 } else { 120 });
        let dot = penalty(12.0, |x, y| {
            if (x - 100).pow(2) + (y - 100).pow(2) <= 20 {
                180
            } else {
                120
            }
        });
        // The sectors that the band crosses hold a part of its surroundings too.
        assert!(band * 20.0 < dot, "{band} against {dot}");
    }

    #[test]
    fn a_dot_inside_a_clean_ring_costs_unless_the_disc_is_small() {
        let dotted = |x: i64, y: i64| {
            if (x - 100).pow(2) + (y - 100).pow(2) <= 4 {
                10
            } else {
                120
            }
        };
        assert!(penalty(12.0, dotted) > 1_000.0);
        assert_eq!(penalty(4.9, dotted), 0.0);
    }
}
