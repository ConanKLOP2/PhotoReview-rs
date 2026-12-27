//! A finder of small blemishes (Rust-only: no C# counterpart): small dark or red blobs on even skin, proposed as
//! spots. It changes no pixel.
//!
//! It works on the OKLab planes of the searched area and its surroundings, on a photo reduced to at most 3000 pixels,
//! halved again for the larger sizes. At six radii from 0.2 % of the long side, each 1.4 times the one before, a
//! difference of two Gaussians picks out blobs of that size; it is divided by how much the same difference varies
//! around that place (a median, so that one eyebrow does not hide a cheek). A find is a maximum over its neighbours in
//! place and size. Lines, places whose surroundings are busy or not skin, nostrils, parts of a larger dark area, finds
//! in a crowd of alike ones (freckles, stubble, a weave) and places already covered are rejected.
//!
//! The thresholds come from synthetic pictures. Moles and jewellery on skin are blobs too: the finds are proposals.

use std::sync::{Mutex, PoisonError};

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
/// Number of searched radii: the last is just under 1.1 % of the long side.
const SCALES: usize = 6;
/// A radius is searched on planes halved until it is below this many of their pixels.
const HALVED_FROM: f64 = 6.0;
/// Pixels of the full plane along the side of one of the most halved plane that is searched.
const COARSEST: usize = 16;
/// Side of the window of the local noise, in radii.
const WINDOW: f64 = 8.0;
/// Lowest local noise, so that perfectly flat surroundings do not make every ripple a find.
const NOISE_FLOOR: f32 = 0.002;
/// The standard deviation of normal noise, in medians of its size.
const MEDIAN_TO_DEVIATION: f32 = 1.4826;
/// Weight of redness against darkness.
const RED_WEIGHT: f32 = 1.5;
/// Lowest response of a find at sensitivity 0 and at 100. On portraits the first shows only what is plain to see; the
/// second also shows pores and freckles.
const THRESHOLDS: (f32, f32) = (6.0, 2.5);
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
/// Surroundings are skin when this part of their ring, as (numerator, denominator), has the colour of skin.
const SKIN_SHARE: (usize, usize) = (4, 5);
/// Skin is lighter than this `L`.
const SKIN_LIGHT: f64 = 0.12;
/// Skin has more chroma than this.
const SKIN_CHROMA: f64 = 0.015;
/// Lowest and highest OKLab hue of skin, in degrees.
const SKIN_HUE: (f64, f64) = (15.0, 95.0);
/// How far the two hues widen as the chroma falls, for pale skin in cold light.
const SKIN_HUE_WIDER: (f64, f64) = (15.0, 5.0);
/// The chroma from which the hues start to widen, and the one at which they are widest.
const SKIN_PALE: (f64, f64) = (0.06, 0.03);
/// A middle darker than the first `L` in surroundings lighter than the second is a hole (a nostril).
const HOLE: (f64, f64) = (0.18, 0.35);
/// The least darkness of a find for which the size of its dark area is looked at.
const DARK_DEPTH: f64 = 0.03;
/// A dark area larger than a disc of this many searched radii is not a blemish.
const DARK_MOST: f64 = 2.0;
/// How far, in searched radii, the dark area is followed.
const DARK_REACH: f64 = 4.0;
/// Distance, in radii of a find, within which others count as its neighbours.
const NEIGHBOUR_REACH: f64 = 12.0;
/// The largest radius used for that distance, as a part of the long side: a large blemish has no larger crowd.
const NEIGHBOUR_RADIUS_MOST: f64 = 0.008;
/// A neighbour has at least this part of the score of the find.
const NEIGHBOUR_SHARE: f32 = 0.6;
/// A find with more neighbours than this is in a crowd.
const CROWD: usize = 5;
/// A find in a crowd is kept when its score is this many times the median of its neighbours' scores.
const STANDS_OUT: f32 = 1.6;
/// Radius of the answer, in searched radii.
const ANSWER_RADIUS: f64 = 1.6;
/// Most finds of one search.
const FINDS_MAX: usize = 200;
/// Rows of one piece of work: fixed, so that the number of threads changes no rounding.
const BAND_ROWS: usize = 64;
/// Rows of one piece of work when each row is costly.
const COSTLY_BAND_ROWS: usize = 4;
/// Smaller planes are not worth starting threads for.
const THREADED_PIXELS: usize = 1 << 16;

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
/// 200. `sensitivity` is `0..=100`; a higher one only adds weaker finds. With `skin_only` a find whose surroundings do
/// not have the colour of skin is left out; switch it off for an area drawn by hand. A find that overlaps a disc of
/// `avoid` (centre and radius as of a spot) or a stronger find is left out. The same input gives the same answer. `Err`
/// for a disposed image, when a working buffer cannot be allocated, and once `cancel` is set.
pub fn find_blemishes(
    image: &PixelBuffer,
    area: (SpotPoint, SpotPoint),
    sensitivity: u8,
    avoid: &[(SpotPoint, i32)],
    skin_only: bool,
    cancel: &CancelToken,
) -> Result<Vec<Blemish>, LookError> {
    let threads = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let asked = Asked {
        area,
        sensitivity,
        avoid,
        skin_only,
    };
    search_with(image, &asked, threads, cancel)
}

/// What a caller of [`find_blemishes`] asks for.
#[derive(Debug, Clone, Copy)]
struct Asked<'a> {
    area: (SpotPoint, SpotPoint),
    sensitivity: u8,
    avoid: &'a [(SpotPoint, i32)],
    skin_only: bool,
}

/// [`find_blemishes`] on at most `threads` threads.
fn search_with(
    image: &PixelBuffer,
    asked: &Asked<'_>,
    threads: usize,
    cancel: &CancelToken,
) -> Result<Vec<Blemish>, LookError> {
    check(cancel)?;
    let bytes = image.bytes()?;
    let size = |value: i32| usize::try_from(value).unwrap_or(0).max(1);
    let (width, height) = (size(image.width()), size(image.height()));
    let area = asked.area;
    let (Some(columns), Some(rows)) = (span(area.0.x, area.1.x, width), span(area.0.y, area.1.y, height)) else {
        return Ok(Vec::new());
    };
    let long = width.max(height);
    let factor = long.div_ceil(WORK_SIDE);
    let margin = margin_of(long, factor);
    let around = |(first, last): (usize, usize), length: usize| {
        // A multiple of the coarsest pixel, so that the halved planes are the same for every area; the noise cells are
        // anchored to the photo ([`noise`]).
        let start = (first / factor).saturating_sub(margin) / COARSEST * COARSEST;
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
    let threads = if grid.len() < THREADED_PIXELS { 1 } else { threads };

    let finest = source.planes(grid, (left, top), factor, threads, cancel)?;
    let (planes, levels) = pyramid(finest, (long, factor), (left, top), threads, cancel)?;

    let search = Search {
        planes: &planes,
        levels: &levels,
        skin_only: asked.skin_only,
        origin: (left, top),
        factor,
        image: (width, height),
    };
    let mut finds = Vec::new();
    for scale in 0..SCALES {
        search.finds(scale, &mut finds, threads, cancel)?;
    }

    let share = f32::from(asked.sensitivity.min(100)) / 100.0;
    let threshold = THRESHOLDS.0 + (THRESHOLDS.1 - THRESHOLDS.0) * share;
    check(cancel)?;
    Ok(chosen(finds, threshold, (columns, rows), asked.avoid, (width, height)))
}

/// The level of every searched radius, and the planes by how often `finest` is halved. When no radius is searched on
/// `finest` itself, its values are freed as soon as they are halved and the first entry is empty.
fn pyramid(
    finest: Colours,
    (long, factor): (usize, usize),
    (left, top): (usize, usize),
    threads: usize,
    cancel: &CancelToken,
) -> Result<(Vec<Colours>, Vec<Level>), LookError> {
    // The radii only grow, and with them how often their planes are halved.
    let least_octave = halved_to(radius_of(0, long, factor)).0;
    let mut planes = vec![finest];
    let mut levels = Vec::new();
    for scale in 0..SCALES {
        let full = radius_of(scale, long, factor);
        let (octave, radius) = halved_to(full);
        while planes.len() <= octave {
            let half = planes[planes.len() - 1].halved(threads, cancel)?;
            planes.push(half);
            if least_octave > 0 && planes.len() == 2 {
                planes[0].release();
            }
        }
        let origin = (left >> octave, top >> octave);
        levels.push(Level::of(
            &planes[octave],
            (octave, radius, full),
            origin,
            threads,
            cancel,
        )?);
    }
    Ok((planes, levels))
}

/// The searched radius number `scale` (below [`SCALES`]), in pixels of a photo of long side `long` reduced by `factor`.
fn radius_of(scale: usize, long: usize, factor: usize) -> f64 {
    RADIUS_FIRST * RADIUS_STEP.powi(scale as i32) * long as f64 / factor as f64
}

/// How many pixels of the reduced photo around the searched area are read: to the neighbours of a find at its edge, and
/// around the farthest of them all that its score is made of.
fn margin_of(long: usize, factor: usize) -> usize {
    let neighbours = (NEIGHBOUR_REACH * NEIGHBOUR_RADIUS_MOST * long as f64 / factor as f64).ceil() as usize;
    let reach = (0..SCALES).map(|scale| reach_of(radius_of(scale, long, factor))).max();
    neighbours + reach.unwrap_or(0)
}

/// How often the planes are halved for a radius of `full` pixels, and that radius on them.
fn halved_to(full: f64) -> (usize, f64) {
    let (mut octave, mut radius) = (0, full);
    while radius >= HALVED_FROM {
        octave += 1;
        radius /= 2.0;
    }
    (octave, radius)
}

/// The side of a cell of [`noise`] and half the side of its window, for a blob of `radius`.
fn noise_cell(radius: f64) -> (usize, usize) {
    let cell = ((2.0 * radius).round() as usize).max(1);
    let half = ((WINDOW / 2.0 * radius).round() as usize).max(1);
    (cell, half)
}

/// How far, in pixels of the reduced photo, the score at a place looks for a radius of `full` of them: the next noise
/// cell, its window and the wider Gaussian under it, and the pixels beside them.
fn reach_of(full: f64) -> usize {
    let (octave, radius) = halved_to(full);
    let (cell, half) = noise_cell(radius);
    let blur: usize = box_radii(2.0 * radius / RADIUS_STEP).iter().sum();
    (cell + half + blur + 2) << octave
}

/// The finds by their places, to look only at the near ones.
struct Places<'a> {
    cell: f64,
    columns: usize,
    cells: Vec<Vec<&'a Find>>,
}

impl<'a> Places<'a> {
    /// Cells at least as wide as two overlapping finds are apart and as neighbours are counted.
    fn new((width, height): (usize, usize)) -> Self {
        let long = width.max(height) as f64;
        let widest = 2.0 * f64::from(RADIUS_MAX) / f64::from(SPOT_SCALE);
        let cell = (long * widest.max(NEIGHBOUR_REACH * NEIGHBOUR_RADIUS_MOST)).max(1.0);
        let columns = (width as f64 / cell) as usize + 1;
        let rows = (height as f64 / cell) as usize + 1;
        Self {
            cell,
            columns,
            cells: (0..columns * rows).map(|_| Vec::new()).collect(),
        }
    }

    fn add(&mut self, find: &'a Find) {
        let at = (find.y as f64 / self.cell) as usize * self.columns + (find.x as f64 / self.cell) as usize;
        if let Some(cell) = self.cells.get_mut(at) {
            cell.push(find);
        }
    }

    /// Every find within one cell width of `find`, and some farther ones.
    fn near(&self, find: &Find) -> impl Iterator<Item = &'a Find> + '_ {
        let column = (find.x as f64 / self.cell) as usize;
        let row = (find.y as f64 / self.cell) as usize;
        let columns = column.saturating_sub(1)..=(column + 1).min(self.columns - 1);
        (row.saturating_sub(1)..=row + 1).flat_map(move |row| {
            columns
                .clone()
                .filter_map(move |column| self.cells.get(row * self.columns + column))
                .flatten()
                .copied()
        })
    }
}

fn apart(one: &Find, other: &Find) -> f64 {
    (one.x as f64 - other.x as f64).hypot(one.y as f64 - other.y as f64)
}

/// The finds above `threshold` in `area` that overlap neither a disc of `avoid` nor a stronger find and that are not
/// one of a crowd, strongest first.
fn chosen(
    mut finds: Vec<Find>,
    threshold: f32,
    (columns, rows): ((usize, usize), (usize, usize)),
    avoid: &[(SpotPoint, i32)],
    (width, height): (usize, usize),
) -> Vec<Blemish> {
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
    let overlaps =
        |one: &Find, other: &Find| apart(one, other) < pixels(one.blemish.radius) + pixels(other.blemish.radius);

    // One find for every blob, wherever it lies and however weak: the crowd around a find is the same for every area
    // and sensitivity.
    let mut blobs = Places::new((width, height));
    for find in &finds {
        if !blobs.near(find).any(|other| overlaps(find, other)) {
            blobs.add(find);
        }
    }
    let crowded = |find: &Find| {
        let reach = NEIGHBOUR_REACH * pixels(find.blemish.radius).min(NEIGHBOUR_RADIUS_MOST * long);
        let mut scores: Vec<f32> = blobs
            .near(find)
            .filter(|&other| !overlaps(find, other) && apart(find, other) <= reach)
            .map(|other| other.blemish.score)
            .filter(|&score| score >= NEIGHBOUR_SHARE * find.blemish.score)
            .collect();
        if scores.len() <= CROWD {
            return false;
        }
        let middle = scores.len() / 2;
        let (_, &mut median, _) = scores.select_nth_unstable_by(middle, f32::total_cmp);
        find.blemish.score < STANDS_OUT * median
    };

    let mut kept = Places::new((width, height));
    let mut answer = Vec::new();
    for find in &finds {
        if answer.len() == FINDS_MAX {
            break;
        }
        let inside = (columns.0..=columns.1).contains(&find.x) && (rows.0..=rows.1).contains(&find.y);
        let covered = avoided
            .iter()
            .any(|&(x, y, other)| (find.x as f64 - x).hypot(find.y as f64 - y) < pixels(find.blemish.radius) + other);
        if find.blemish.score <= threshold || !inside || covered || kept.near(find).any(|other| overlaps(find, other)) {
            continue;
        }
        kept.add(find);
        if !crowded(find) {
            answer.push(find.blemish);
        }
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

/// Calls `work(first_row, band)` for every piece of `band` rows of `plane` (rows of `line` values), on at most
/// `threads` threads, this one too.
fn for_rows<T: Send>(
    plane: &mut [T],
    line: usize,
    band: usize,
    threads: usize,
    cancel: &CancelToken,
    work: impl Fn(usize, &mut [T]) + Sync,
) -> Result<(), LookError> {
    let length = line.saturating_mul(band).max(1);
    let threads = threads.min(plane.len().div_ceil(length));
    let bands = Mutex::new(plane.chunks_mut(length).enumerate());
    let take = || {
        while !cancel.is_canceled() {
            // The lock is held only to take a band.
            let next = bands.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((index, rows)) = next else {
                break;
            };
            work(index * band, rows);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..threads {
            scope.spawn(take);
        }
        take();
    });
    check(cancel)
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
    /// The OKLab planes of the pixels of `grid`, whose first is `origin` of the photo reduced by `factor`.
    fn planes(
        &self,
        grid: Grid,
        origin: (usize, usize),
        factor: usize,
        threads: usize,
        cancel: &CancelToken,
    ) -> Result<Colours, LookError> {
        let mut light = zeros::<f32>(grid.len())?;
        let mut red = zeros::<f32>(grid.len())?;
        let mut yellow = zeros::<f32>(grid.len())?;
        // The same row of each plane together.
        let mut lines: Vec<_> = light
            .chunks_exact_mut(grid.width)
            .zip(red.chunks_exact_mut(grid.width))
            .zip(yellow.chunks_exact_mut(grid.width))
            .collect();
        for_rows(&mut lines, 1, BAND_ROWS, threads, cancel, |first, band| {
            for (row, ((light, red), yellow)) in (first..).zip(band) {
                let top = (origin.1 + row) * factor;
                let pixels = light.iter_mut().zip(red.iter_mut()).zip(yellow.iter_mut());
                for (column, ((light, red), yellow)) in pixels.enumerate() {
                    let left = (origin.0 + column) * factor;
                    [*light, *red, *yellow] = oklab(self.mean((left, top), factor)).map(|value| value as f32);
                }
            }
        })?;
        drop(lines);
        Ok(Colours {
            grid,
            light,
            red,
            yellow,
        })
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

/// The OKLab `L`, `a` and `b` planes of the searched part.
struct Colours {
    grid: Grid,
    light: Vec<f32>,
    red: Vec<f32>,
    yellow: Vec<f32>,
}

impl Colours {
    /// Frees the values of planes that nothing reads any more.
    fn release(&mut self) {
        self.light = Vec::new();
        self.red = Vec::new();
        self.yellow = Vec::new();
    }

    /// The planes at half the size.
    fn halved(&self, threads: usize, cancel: &CancelToken) -> Result<Self, LookError> {
        let grid = Grid {
            width: self.grid.width.div_ceil(2),
            height: self.grid.height.div_ceil(2),
        };
        let halve = |plane: &[f32]| {
            let mut half = zeros::<f32>(grid.len())?;
            for_rows(&mut half, grid.width, BAND_ROWS, threads, cancel, |first, band| {
                let Grid { width, height } = self.grid;
                for (row, line) in (first..).zip(band.chunks_exact_mut(grid.width)) {
                    let (top, bottom) = (2 * row, (2 * row + 1).min(height - 1));
                    for (column, to) in line.iter_mut().enumerate() {
                        let (left, right) = (2 * column, (2 * column + 1).min(width - 1));
                        let at = |x: usize, y: usize| plane[y * width + x];
                        *to = 0.25 * (at(left, top) + at(right, top) + at(left, bottom) + at(right, bottom));
                    }
                }
            })?;
            Ok::<_, LookError>(half)
        };
        Ok(Self {
            grid,
            light: halve(&self.light)?,
            red: halve(&self.red)?,
            yellow: halve(&self.yellow)?,
        })
    }
}

/// The mean over the square of `2 * radius + 1` values around each value of `plane`; the edge values repeat.
fn box_mean(
    grid: Grid,
    plane: &mut [f32],
    other: &mut [f32],
    radius: usize,
    threads: usize,
    cancel: &CancelToken,
) -> Result<(), LookError> {
    if radius == 0 {
        return Ok(());
    }
    let count = (2 * radius + 1) as f64;
    let Grid { width, height } = grid;
    let from: &[f32] = plane;
    for_rows(other, width, BAND_ROWS, threads, cancel, |first, band| {
        for (from, to) in from.chunks_exact(width).skip(first).zip(band.chunks_exact_mut(width)) {
            let at = |x: usize| f64::from(from[x.min(width - 1)]);
            let mut sum = at(0) * radius as f64 + (0..=radius).map(at).sum::<f64>();
            for (x, to) in to.iter_mut().enumerate() {
                *to = (sum / count) as f32;
                sum += at(x + radius + 1) - at(x.saturating_sub(radius));
            }
        }
    })?;
    let other: &[f32] = other;
    let line = |y: usize| {
        let start = y.min(height - 1) * width;
        &other[start..start + width]
    };
    for_rows(plane, width, BAND_ROWS, threads, cancel, |first, band| {
        let mut sums = vec![0.0f64; width];
        // The rows `first - radius ..= first + radius`, those above the plane as the first one.
        for offset in 0..=2 * radius {
            for (sum, &value) in sums.iter_mut().zip(line((first + offset).saturating_sub(radius))) {
                *sum += f64::from(value);
            }
        }
        for (y, to) in (first..).zip(band.chunks_exact_mut(width)) {
            let (entering, leaving) = (line(y + radius + 1), line(y.saturating_sub(radius)));
            for (((to, sum), &add), &drop) in to.iter_mut().zip(&mut sums).zip(entering).zip(leaving) {
                *to = (*sum / count) as f32;
                *sum += f64::from(add) - f64::from(drop);
            }
        }
    })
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
    threads: usize,
    cancel: &CancelToken,
) -> Result<Vec<f32>, LookError> {
    let mut plane = zeros::<f32>(grid.len())?;
    plane.copy_from_slice(from);
    for radius in box_radii(sigma) {
        box_mean(grid, &mut plane, other, radius, threads, cancel)?;
    }
    Ok(plane)
}

/// The difference of Gaussians of `plane` for a blob of `radius`: negative where the blob is lower than around it.
fn difference(
    grid: Grid,
    plane: &[f32],
    radius: f64,
    threads: usize,
    cancel: &CancelToken,
) -> Result<Vec<f32>, LookError> {
    let mut other = zeros::<f32>(grid.len())?;
    let mut fine = gaussian(grid, plane, radius / RADIUS_STEP, &mut other, threads, cancel)?;
    let coarse = gaussian(grid, plane, 2.0 * radius / RADIUS_STEP, &mut other, threads, cancel)?;
    for (fine, coarse) in fine.iter_mut().zip(coarse) {
        *fine -= coarse;
    }
    Ok(fine)
}

/// The two of the `count` cells of `cell` pixels from cell `first` on between which pixel `at` lies, counted from
/// `first`, and how far from the lower one. Cells and `at` are counted from the edge of the photo.
fn between(at: usize, cell: usize, (first, count): (usize, usize)) -> (usize, usize, f32) {
    let last = first + count - 1;
    let position = ((at as f64 + 0.5) / cell as f64 - 0.5).clamp(first as f64, last as f64);
    let low = position.floor();
    (
        low as usize - first,
        (low as usize + 1).min(last) - first,
        (position - low) as f32,
    )
}

/// How much `difference` varies around each place, as the deviation of normal noise with the same median size in a
/// window of [`WINDOW`] radii: a hair, an eyebrow or the blob itself fill less than half of it and so weigh nothing.
/// It is taken on a grid of cells two radii wide and interpolated between them. The cells are counted from the edge of
/// the photo, of which the first pixel of `grid` is `origin`, so that they are the same for every searched area.
fn noise(
    grid: Grid,
    difference: &[f32],
    radius: f64,
    origin: (usize, usize),
    threads: usize,
    cancel: &CancelToken,
) -> Result<Vec<f32>, LookError> {
    let Grid { width, height } = grid;
    let (cell, half) = noise_cell(radius);
    // About sixteen samples along each side of the window.
    let step = half.div_ceil(8).max(1);
    let (left, top) = (origin.0 / cell, origin.1 / cell);
    let columns = (origin.0 + width - 1) / cell - left + 1;
    let rows = (origin.1 + height - 1) / cell - top + 1;
    let mut cells = zeros::<f32>(columns.saturating_mul(rows))?;
    for_rows(&mut cells, columns, COSTLY_BAND_ROWS, threads, cancel, |first, band| {
        let mut window = Vec::new();
        for (row, line) in (first..).zip(band.chunks_exact_mut(columns)) {
            let middle = ((top + row) * cell + cell / 2).saturating_sub(origin.1).min(height - 1);
            for (column, to) in line.iter_mut().enumerate() {
                let centre = ((left + column) * cell + cell / 2)
                    .saturating_sub(origin.0)
                    .min(width - 1);
                window.clear();
                for down in (0..=2 * half).step_by(step) {
                    let y = (middle + down).saturating_sub(half).min(height - 1);
                    for across in (0..=2 * half).step_by(step) {
                        let x = (centre + across).saturating_sub(half).min(width - 1);
                        window.push(difference[y * width + x].abs());
                    }
                }
                let half_way = window.len() / 2;
                let (_, &mut median, _) = window.select_nth_unstable_by(half_way, f32::total_cmp);
                *to = (MEDIAN_TO_DEVIATION * median).max(NOISE_FLOOR);
            }
        }
    })?;
    let mut plane = zeros::<f32>(grid.len())?;
    for_rows(&mut plane, width, BAND_ROWS, threads, cancel, |first, band| {
        for (y, line) in (first..).zip(band.chunks_exact_mut(width)) {
            let (above, below, down) = between(origin.1 + y, cell, (top, rows));
            for (x, to) in line.iter_mut().enumerate() {
                let (before, after, across) = between(origin.0 + x, cell, (left, columns));
                let at = |column: usize, row: usize| cells[row * columns + column];
                let upper = at(before, above) * (1.0 - across) + at(after, above) * across;
                let lower = at(before, below) * (1.0 - across) + at(after, below) * across;
                *to = upper * (1.0 - down) + lower * down;
            }
        }
    })?;
    Ok(plane)
}

/// One searched radius.
struct Level {
    /// How often its planes are halved.
    octave: usize,
    /// In pixels of its planes.
    radius: f64,
    /// In pixels of the reduced photo.
    full: f64,
    grid: Grid,
    light: Vec<f32>,
    red: Vec<f32>,
    /// The larger of darkness and redness, each against its own noise.
    response: Vec<f32>,
}

impl Level {
    fn of(
        planes: &Colours,
        (octave, radius, full): (usize, f64, f64),
        origin: (usize, usize),
        threads: usize,
        cancel: &CancelToken,
    ) -> Result<Self, LookError> {
        check(cancel)?;
        let grid = planes.grid;
        let light = difference(grid, &planes.light, radius, threads, cancel)?;
        let red = difference(grid, &planes.red, radius, threads, cancel)?;
        let mut response = noise(grid, &light, radius, origin, threads, cancel)?;
        for (noise, &light) in response.iter_mut().zip(&light) {
            *noise = -light / *noise;
        }
        let red_noise = noise(grid, &red, radius, origin, threads, cancel)?;
        for ((response, noise), &red) in response.iter_mut().zip(red_noise).zip(&red) {
            *response = response.max(RED_WEIGHT * red / noise);
        }
        Ok(Self {
            octave,
            radius,
            full,
            grid,
            light,
            red,
            response,
        })
    }

    /// The pixels of the reduced photo along the side of one of its pixels.
    fn size(&self) -> f64 {
        (1u64 << self.octave) as f64
    }

    /// The response at the position (`x`, `y`) of the reduced photo, from the first pixel of the planes.
    fn response_at(&self, x: f64, y: f64) -> f32 {
        // A negative position becomes 0.
        let pixel = |at: f64, length: usize| ((at / self.size()) as usize).min(length - 1);
        self.response[pixel(y, self.grid.height) * self.grid.width + pixel(x, self.grid.width)]
    }
}

/// Where, from the middle one and in pixels, the top of a parabola through three values lies.
fn top_of(before: f32, middle: f32, after: f32) -> f64 {
    let curve = f64::from(before) - 2.0 * f64::from(middle) + f64::from(after);
    if curve < 0.0 {
        (0.5 * (f64::from(before) - f64::from(after)) / curve).clamp(-0.5, 0.5)
    } else {
        0.0
    }
}

/// The colour of skin, from very dark skin in shade to pale skin in cold light.
fn is_skin(light: f32, red: f32, yellow: f32) -> bool {
    let (red, yellow) = (f64::from(red), f64::from(yellow));
    let chroma = red.hypot(yellow);
    let hue = yellow.atan2(red).to_degrees();
    let pale = ((SKIN_PALE.0 - chroma) / (SKIN_PALE.0 - SKIN_PALE.1)).clamp(0.0, 1.0);
    let hues = (SKIN_HUE.0 - SKIN_HUE_WIDER.0 * pale)..=(SKIN_HUE.1 + SKIN_HUE_WIDER.1 * pale);
    f64::from(light) > SKIN_LIGHT && chroma > SKIN_CHROMA && hues.contains(&hue)
}

/// Whether the pixels darker than `limit` that are joined to the middle of a find of `radius` cover more than a disc of
/// [`DARK_MOST`] radii: the find is then a part of something larger, a nostril or the corner of an eye.
fn is_part_of_a_dark_area(grid: Grid, light: &[f32], (column, row): (usize, usize), radius: f64, limit: f64) -> bool {
    let reach = (DARK_REACH * radius).ceil() as usize;
    let near = |at: usize, length: usize| at.saturating_sub(reach)..=at.saturating_add(reach).min(length - 1);
    let (columns, rows) = (near(column, grid.width), near(row, grid.height));
    let across = columns.end() - columns.start() + 1;
    let mut seen = vec![false; across * (rows.end() - rows.start() + 1)];
    let mut open = Vec::new();
    let mut count = 0usize;
    let mut take = |x: usize, y: usize, open: &mut Vec<(usize, usize)>| {
        let index = (y - rows.start()) * across + (x - columns.start());
        if !seen[index] && f64::from(light[y * grid.width + x]) < limit {
            seen[index] = true;
            count += 1;
            open.push((x, y));
        }
        count
    };
    for y in rows.clone() {
        for x in columns.clone() {
            if (x as f64 - column as f64).hypot(y as f64 - row as f64) <= radius / 2.0 {
                take(x, y, &mut open);
            }
        }
    }
    let most = std::f64::consts::PI * (DARK_MOST * radius).powi(2);
    while let Some((x, y)) = open.pop() {
        let sides = [
            (x.checked_sub(1), Some(y)),
            (Some(x + 1), Some(y)),
            (Some(x), y.checked_sub(1)),
            (Some(x), Some(y + 1)),
        ];
        for side in sides {
            let (Some(x), Some(y)) = side else {
                continue;
            };
            if columns.contains(&x) && rows.contains(&y) && take(x, y, &mut open) as f64 > most {
                return true;
            }
        }
    }
    false
}

/// What the ring around a find shows.
struct Surroundings {
    /// Mean `L` of the middle of the find.
    centre: f64,
    /// Mean and standard deviation of `L` in the ring.
    ring: f64,
    deviation: f64,
    /// Enough of the ring has the colour of skin.
    skin: bool,
}

/// A blemish and the pixel of the photo at its centre.
struct Find {
    x: usize,
    y: usize,
    blemish: Blemish,
}

/// What the search of every level shares.
struct Search<'a> {
    /// The planes, each half the size of the one before.
    planes: &'a [Colours],
    levels: &'a [Level],
    skin_only: bool,
    /// Of the planes in the reduced photo.
    origin: (usize, usize),
    factor: usize,
    image: (usize, usize),
}

impl Search<'_> {
    /// Adds the maxima of level `scale` that pass to `finds`, however weak the threshold of the caller is: the weaker
    /// ones are the neighbours of the others.
    fn finds(
        &self,
        scale: usize,
        finds: &mut Vec<Find>,
        threads: usize,
        cancel: &CancelToken,
    ) -> Result<(), LookError> {
        let here = &self.levels[scale];
        let mut rows: Vec<Vec<Find>> = (0..here.grid.height).map(|_| Vec::new()).collect();
        for_rows(&mut rows, 1, BAND_ROWS, threads, cancel, |first, band| {
            for (row, found) in (first..).zip(band) {
                for column in 0..here.grid.width {
                    found.extend(self.find(scale, (column, row)));
                }
            }
        })?;
        finds.extend(rows.into_iter().flatten());
        Ok(())
    }

    /// The find at the pixel `at` of level `scale`, if there is one.
    fn find(&self, scale: usize, at: (usize, usize)) -> Option<Find> {
        let here = &self.levels[scale];
        let index = at.1 * here.grid.width + at.0;
        let score = here.response[index];
        if score <= NEIGHBOUR_SHARE * THRESHOLDS.1
            || !self.is_maximum(scale, at, score)
            || Self::is_line(here, at)
            || Self::runs_on(here, at)
        {
            return None;
        }
        let planes = &self.planes[here.octave];
        let around = Self::surroundings(planes, at, here.radius);
        if around.deviation > BUSY || (self.skin_only && !around.skin) {
            return None;
        }
        if around.centre < HOLE.0 && around.ring > HOLE.1 {
            return None;
        }
        let depth = around.ring - around.centre;
        if depth > DARK_DEPTH
            && is_part_of_a_dark_area(here.grid, &planes.light, at, here.radius, around.ring - depth / 2.0)
        {
            return None;
        }

        // On halved planes a pixel is coarse: the top is looked for between the pixels.
        let (across, down) = if here.octave == 0 {
            (0.0, 0.0)
        } else {
            let value = |across: isize, down: isize| Self::at(here, &here.response, at, across, down);
            (
                top_of(value(-1, 0), score, value(1, 0)),
                top_of(value(0, -1), score, value(0, 1)),
            )
        };
        let (width, height) = self.image;
        let pixel = |origin: usize, at: usize, offset: f64, length: usize| {
            let reduced = origin as f64 + (at as f64 + 0.5 + offset) * here.size();
            ((reduced * self.factor as f64) as usize).min(length - 1)
        };
        let x = pixel(self.origin.0, at.0, across, width);
        let y = pixel(self.origin.1, at.1, down, height);
        let radius = (ANSWER_RADIUS * here.full * self.factor as f64 * f64::from(SPOT_SCALE) / width.max(height) as f64)
            .round()
            .clamp(f64::from(RADIUS_MIN), f64::from(RADIUS_MAX)) as i32;
        let neutral = here.red[index] < -here.light[index] / 4.0;
        Some(Find {
            x,
            y,
            blemish: Blemish {
                // Both are pixels of the photo, whose sides are `i32`.
                center: SpotPoint::at_pixel(x as i64, y as i64, width as i32, height as i32),
                radius,
                score,
                maybe_mole: neutral && depth > MOLE_DARKNESS,
            },
        })
    }

    /// The value of a plane of `level` at the position moved by (`across`, `down`), inside the plane.
    fn at(level: &Level, plane: &[f32], (column, row): (usize, usize), across: isize, down: isize) -> f32 {
        let column = column.saturating_add_signed(across).min(level.grid.width - 1);
        let row = row.saturating_add_signed(down).min(level.grid.height - 1);
        plane[row * level.grid.width + column]
    }

    /// No neighbour in place or radius is larger; of equals next to each other only the first counts.
    fn is_maximum(&self, scale: usize, at: (usize, usize), score: f32) -> bool {
        let here = &self.levels[scale];
        let before = scale.checked_sub(1).and_then(|scale| self.levels.get(scale));
        let after = self.levels.get(scale + 1);
        (-1..=1).all(|down| {
            (-1..=1).all(|across| {
                let value = Self::at(here, &here.response, at, across, down);
                let inside = at.0.checked_add_signed(across).is_some_and(|x| x < here.grid.width)
                    && at.1.checked_add_signed(down).is_some_and(|y| y < here.grid.height);
                let earlier = down < 0 || (down == 0 && across < 0);
                let same_radius =
                    !inside || (across, down) == (0, 0) || if earlier { score > value } else { score >= value };
                // The same place in the planes of another radius.
                let x = (at.0 as f64 + 0.5 + across as f64) * here.size();
                let y = (at.1 as f64 + 0.5 + down as f64) * here.size();
                same_radius
                    && before.is_none_or(|level| score > level.response_at(x, y))
                    && after.is_none_or(|level| score >= level.response_at(x, y))
            })
        })
    }

    /// The response is not curved like a round top: a ridge of a hair or a wrinkle, or a saddle.
    fn is_line(level: &Level, at: (usize, usize)) -> bool {
        let step = ((level.radius / 2.0).round() as isize).max(1);
        let value =
            |across: isize, down: isize| f64::from(Self::at(level, &level.response, at, across * step, down * step));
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
    fn runs_on(level: &Level, (column, row): (usize, usize)) -> bool {
        let strength = |column: usize, row: usize| {
            let index = row * level.grid.width + column;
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
                    let x = column.checked_add_signed(across).filter(|&x| x < level.grid.width)?;
                    let y = row.checked_add_signed(down).filter(|&y| y < level.grid.height)?;
                    Some(strength(x, y))
                })
                .peekable();
            sides.peek().is_some() && sides.all(|side| side > least)
        })
    }

    /// The middle of a find of `radius` and the ring around it.
    fn surroundings(planes: &Colours, (column, row): (usize, usize), radius: f64) -> Surroundings {
        let Grid { width, height } = planes.grid;
        let reach = (RING.1 * radius).floor() as usize;
        let near = |at: usize, length: usize| at.saturating_sub(reach)..=at.saturating_add(reach).min(length - 1);
        let (mut middle, mut in_middle) = (0.0, 0u32);
        let (mut sum, mut squares, mut in_ring, mut skin) = (0.0, 0.0, 0usize, 0usize);
        for y in near(row, height) {
            for x in near(column, width) {
                let distance = (x as f64 - column as f64).hypot(y as f64 - row as f64);
                let index = y * width + x;
                let value = f64::from(planes.light[index]);
                if distance <= radius / 2.0 {
                    middle += value;
                    in_middle += 1;
                } else if distance > RING.0 * radius && distance <= RING.1 * radius {
                    sum += value;
                    squares += value * value;
                    in_ring += 1;
                    skin += usize::from(is_skin(planes.light[index], planes.red[index], planes.yellow[index]));
                }
            }
        }
        // The find itself is in its middle.
        let centre = middle / f64::from(in_middle.max(1));
        let skin = skin * SKIN_SHARE.1 >= in_ring * SKIN_SHARE.0;
        if in_ring == 0 {
            return Surroundings {
                centre,
                ring: centre,
                deviation: 0.0,
                skin,
            };
        }
        let count = in_ring as f64;
        let ring = sum / count;
        Surroundings {
            centre,
            ring,
            deviation: (squares / count - ring * ring).max(0.0).sqrt(),
            skin,
        }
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
    fn skin(tone: ([i32; 3], u32)) -> PixelBuffer {
        let mut image = PixelBuffer::allocate(WIDTH, HEIGHT, PixelLayout::Bgr32).expect("a buffer");
        grain(&mut image, tone);
        image
    }

    /// Fills `image` with [`skin`].
    fn grain(image: &mut PixelBuffer, (base, seed): ([i32; 3], u32)) {
        let width = image.width();
        let mut state = seed;
        for y in 0..image.height() {
            let row = image.get_row_mut(y).expect("row");
            for (x, pixel) in (0..).zip(row.chunks_exact_mut(4)) {
                let grain = below(&mut state, 13) - 6;
                let shade = 850 + 300 * x / width;
                for (to, base) in pixel.iter_mut().zip(base) {
                    *to = u8::try_from((base * shade / 1000 + grain).clamp(0, 255)).expect("a byte");
                }
                pixel[3] = 255;
            }
        }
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
        find_blemishes(image, whole(), sensitivity, &[], true, &CancelToken::none()).expect("search")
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

                assert_eq!(search(&line, 0), Vec::new(), "{tone:?} {half} {percent} {slope}");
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

        let finds = find_blemishes(&image, area, 50, &[], true, &CancelToken::none()).expect("search");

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
            find_blemishes(&image, empty, 50, &[], true, &CancelToken::none()),
            Ok(Vec::new())
        );
    }

    #[test]
    fn the_scores_of_an_area_are_those_of_the_whole_photo() {
        let mut image = PixelBuffer::allocate(1_600, 300, PixelLayout::Bgr32).expect("a buffer");
        grain(&mut image, SKINS[1]);
        // The searched pixels around an area from column 900 start at a column that is no multiple of a noise cell.
        for (index, x) in (0..).zip([950, 1_060, 1_170, 1_280]) {
            dot(&mut image, (x, 150), if index % 2 == 0 { RED } else { DARK });
        }
        let column = |x: i64| SpotPoint::at_pixel(x, 0, 1_600, 300).x;
        let area = (
            SpotPoint { x: column(900), y: 0 },
            SpotPoint {
                x: column(1_330),
                y: SPOT_SCALE,
            },
        );

        let whole_photo = search(&image, 50);
        let part = find_blemishes(&image, area, 50, &[], true, &CancelToken::none()).expect("search");

        assert!(part.len() >= 4, "{part:?}");
        for find in &part {
            let same = whole_photo.iter().find(|other| other.center == find.center);
            let same = same.unwrap_or_else(|| panic!("{find:?} is not in {whole_photo:?}"));
            assert!(
                (same.score - find.score).abs() <= 1e-3 * find.score,
                "{same:?} {find:?}"
            );
        }
    }

    #[test]
    fn the_searched_margin_holds_the_neighbours_and_what_their_scores_read() {
        // The neighbours reach 154 and 288 pixels, the scores of the largest radius 180 and 336 more.
        assert_eq!(margin_of(1_600, 1), 334);
        assert_eq!(margin_of(6_000, 2), 624);
    }

    #[test]
    fn a_covered_place_is_not_proposed_again() {
        let image = dotted(SKINS[0]);
        let covered = SpotPoint::at_pixel(80, 75, WIDTH, HEIGHT);

        let finds =
            find_blemishes(&image, whole(), 50, &[(covered, 1_000)], true, &CancelToken::none()).expect("search");

        assert_eq!(found_at(&image, &finds, (80, 75)), None);
        assert!(found_at(&image, &finds, (190, 75)).is_some());
    }

    #[test]
    fn a_higher_sensitivity_never_finds_fewer_and_there_is_a_most() {
        let mut image = dotted(SKINS[1]);
        // A faint one that only a high sensitivity proposes.
        dot(&mut image, (135, 125), [93, 93, 96]);

        let counts = [0, 25, 50, 75, 100, 255].map(|sensitivity| search(&image, sensitivity).len());

        assert!(counts.windows(2).all(|pair| pair[0] <= pair[1]), "{counts:?}");
        assert!(counts[0] < counts[4], "{counts:?}");
        assert_eq!(counts[4], counts[5]);
        assert!(counts[4] <= FINDS_MAX, "{counts:?}");
        // Grain alone gives hardly anything.
        for tone in SKINS {
            let clean = search(&skin(tone), 28).len();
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

        let finds = find_blemishes(&image, area, 50, &[], true, &CancelToken::none()).expect("search");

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

    /// Fades `parts` in from the rim of a disc of `tenths` / 10 pixels: full in its middle half.
    fn bump(image: &mut PixelBuffer, (cx, cy): (i32, i32), tenths: i32, parts: [i32; 3]) {
        for y in 0..image.height() {
            let row = image.get_row_mut(y).expect("row");
            for (x, pixel) in (0..).zip(row.chunks_exact_mut(4)) {
                let inside = tenths * tenths - 100 * ((x - cx).pow(2) + (y - cy).pow(2));
                let weight = i32::try_from((2000 * i64::from(inside.max(0)) / i64::from(tenths * tenths)).min(1000))
                    .expect("small");
                for (to, part) in pixel.iter_mut().zip(parts) {
                    let value = i32::from(*to);
                    *to = u8::try_from(value - value * (100 - part) * weight / 100_000).expect("a byte");
                }
            }
        }
    }

    /// The next number of a seeded generator, below `limit`.
    fn below(state: &mut u32, limit: u32) -> i32 {
        *state ^= *state << 13;
        *state ^= *state >> 17;
        *state ^= *state << 5;
        i32::try_from(*state % limit).expect("small")
    }

    fn any_skin(image: &PixelBuffer, sensitivity: u8) -> Vec<Blemish> {
        find_blemishes(image, whole(), sensitivity, &[], false, &CancelToken::none()).expect("search")
    }

    #[test]
    fn soft_bumps_of_every_size_are_found_on_every_skin_tone() {
        for (base, seed) in SKINS {
            for parts in [[75, 75, 90], [78, 78, 78]] {
                let mut image = PixelBuffer::allocate(1000, 750, PixelLayout::Bgr32).expect("a buffer");
                grain(&mut image, (base, seed));
                // Radii of 0.25, 0.45, 0.65 and 1.0 % of the long side.
                let sizes = [25, 45, 65, 100];
                let place = |row: i32, column: i32| (140 + 180 * column, 110 + 170 * row);
                for (row, tenths) in (0..).zip(sizes) {
                    for column in 0..5 {
                        bump(&mut image, place(row, column), tenths, parts);
                    }
                }

                let finds = search(&image, 50);

                for (row, tenths) in (0..).zip(sizes) {
                    let found = (0..5)
                        .filter(|&column| found_at(&image, &finds, place(row, column)).is_some())
                        .count();
                    assert!(found >= 4, "{found} of 5 of {tenths} tenths on {base:?} {parts:?}");
                }
                assert!(finds.len() <= 24, "{} on {base:?} {parts:?}", finds.len());
            }
        }
    }

    #[test]
    fn a_bump_larger_than_the_largest_radius_of_five_is_found() {
        let mut image = skin(SKINS[1]);
        bump(&mut image, (300, 225), 130, [75, 75, 90]);

        let finds = search(&image, 50);

        let near = finds.iter().any(|find| {
            let (x, y) = pixel_of(&image, find);
            (x - 300.0).hypot(y - 225.0) <= 6.0
        });
        assert!(near, "{finds:?}");
    }

    #[test]
    fn an_eyebrow_on_both_sides_does_not_hide_a_bump() {
        let mut image = skin(SKINS[1]);
        paint(&mut image, [35; 3], |x, y| {
            (x - 300).abs() <= 40 && ((y - 199).abs() <= 4 || (y - 251).abs() <= 4)
        });
        bump(&mut image, (300, 225), 50, [90, 90, 94]);

        assert!(found_at(&image, &search(&image, 50), (300, 225)).is_some());
    }

    #[test]
    fn nothing_is_proposed_outside_skin_unless_asked() {
        // A grey, a green and a blue surface.
        for colour in [[150, 150, 150], [60, 130, 90], [160, 120, 90]] {
            let mut image = skin((colour, 5));
            let places = [(150, 150), (300, 225), (450, 300)];
            for place in places {
                dot(&mut image, place, DARK);
            }

            assert_eq!(search(&image, 100), Vec::new(), "{colour:?}");
            let finds = any_skin(&image, 50);
            assert!(
                places.iter().all(|&place| found_at(&image, &finds, place).is_some()),
                "{colour:?}"
            );
        }
    }

    #[test]
    fn dark_noisy_background_is_not_skin() {
        let mut image = PixelBuffer::allocate(WIDTH, HEIGHT, PixelLayout::Bgr32).expect("a buffer");
        let mut state = 9;
        for y in 0..HEIGHT {
            for pixel in image.get_row_mut(y).expect("row").chunks_exact_mut(4) {
                for to in pixel.iter_mut().take(3) {
                    *to = u8::try_from(below(&mut state, 28)).expect("a byte");
                }
                pixel[3] = 255;
            }
        }

        assert_eq!(search(&image, 100), Vec::new());
        assert!(!any_skin(&image, 100).is_empty());
    }

    #[test]
    fn the_colours_of_skin() {
        let skin_colour = |colour: [u8; 3]| {
            let [light, red, yellow] = oklab(colour).map(|value| value as f32);
            is_skin(light, red, yellow)
        };
        // Light and dark skin, very dark skin in shade, pale skin in cold light.
        for colour in [
            [170, 195, 235],
            [50, 65, 100],
            [14, 18, 30],
            [10, 16, 34],
            [215, 212, 232],
        ] {
            assert!(skin_colour(colour), "{colour:?}");
        }
        // Black, grey, white, leaves, blue cloth, a yellow.
        for colour in [
            [5, 6, 10],
            [150, 150, 150],
            [225, 225, 225],
            [60, 130, 90],
            [160, 120, 90],
            [130, 200, 210],
        ] {
            assert!(!skin_colour(colour), "{colour:?}");
        }
    }

    /// Small dots close together, 16 across and 12 down from (180, 120).
    fn freckled(tone: ([i32; 3], u32)) -> PixelBuffer {
        let mut image = skin(tone);
        let mut state = 7;
        for row in 0..12 {
            for column in 0..16 {
                let x = 180 + 16 * column + below(&mut state, 5) - 2;
                let y = 120 + 16 * row + below(&mut state, 5) - 2;
                paint(&mut image, [78, 76, 80], |at_x, at_y| {
                    (at_x - x).pow(2) + (at_y - y).pow(2) <= 4
                });
            }
        }
        image
    }

    #[test]
    fn a_field_of_freckles_is_not_proposed_one_by_one() {
        for tone in SKINS {
            let image = freckled(tone);

            let finds = search(&image, 28);

            assert!(finds.len() <= 20, "{} on {tone:?}", finds.len());
            for find in finds {
                let (x, y) = pixel_of(&image, &find);
                assert!(
                    !(212.0..=388.0).contains(&x) || !(152.0..=264.0).contains(&y),
                    "inside the field at {x},{y} on {tone:?}"
                );
            }
        }
    }

    #[test]
    fn a_beard_and_a_weave_give_hardly_anything() {
        for tone in SKINS {
            // Short dark hairs, then a regular pattern of dark knots.
            let mut beard = skin(tone);
            let mut state = 11;
            for _ in 0..2500 {
                let (x, y) = (150 + below(&mut state, 300), 110 + below(&mut state, 230));
                let (across, down) = (below(&mut state, 7) - 3, 4 + below(&mut state, 5));
                for step in 0..down {
                    let at = usize::try_from(x + across * step / down).expect("inside") * 4;
                    let row = beard.get_row_mut(y + step).expect("row");
                    for to in &mut row[at..at + 3] {
                        *to = u8::try_from(u32::from(*to) * 55 / 100).expect("a byte");
                    }
                }
            }
            let mut weave = skin(tone);
            paint(&mut weave, [65; 3], |x, y| {
                (150..450).contains(&x) && (110..340).contains(&y) && x % 10 < 4 && y % 10 < 4
            });

            for image in [beard, weave] {
                let finds = search(&image, 0);
                assert!(finds.len() <= 6, "{} on {tone:?}", finds.len());
            }
        }
    }

    #[test]
    fn neither_a_nostril_nor_a_pair_of_them_is_proposed() {
        let mut one = skin(SKINS[1]);
        paint(&mut one, [8, 8, 10], |x, y| (x - 300).pow(2) + (y - 225).pow(2) <= 16);
        let mut pair = skin(SKINS[1]);
        paint(&mut pair, [8, 8, 10], |x, y| {
            [288, 312]
                .iter()
                .any(|cx| (x - cx).pow(2) * 36 + (y - 225).pow(2) * 81 <= 36 * 81)
        });

        assert_eq!(search(&one, 28), Vec::new());
        assert_eq!(search(&pair, 28), Vec::new());
    }

    #[test]
    fn a_part_of_a_large_dark_area_is_told_from_a_dot() {
        let grid = Grid { width: 60, height: 60 };
        let plane = |dark: &dyn Fn(usize, usize) -> bool| -> Vec<f32> {
            (0..grid.len())
                .map(|index| if dark(index % 60, index / 60) { 0.3 } else { 0.7 })
                .collect()
        };
        let dot = plane(&|x, y| x.abs_diff(30).pow(2) + y.abs_diff(30).pow(2) <= 16);
        // The end of a broad dark band.
        let band = plane(&|x, y| x >= 27 && y.abs_diff(30) <= 6);

        assert!(!is_part_of_a_dark_area(grid, &dot, (30, 30), 4.0, 0.5));
        assert!(is_part_of_a_dark_area(grid, &band, (30, 30), 4.0, 0.5));
    }

    #[test]
    fn dots_near_the_borders_are_found() {
        for tone in SKINS {
            let mut image = skin(tone);
            let places = [(7, 7), (592, 7), (7, 442), (592, 442), (300, 6), (6, 225)];
            for place in places {
                dot(&mut image, place, RED);
            }

            let finds = search(&image, 50);

            for place in places {
                assert!(found_at(&image, &finds, place).is_some(), "{place:?} on {tone:?}");
            }
        }
    }

    #[test]
    fn the_number_of_threads_changes_nothing() {
        let image = dotted(SKINS[1]);
        let asked = Asked {
            area: whole(),
            sensitivity: 100,
            avoid: &[],
            skin_only: true,
        };
        let on = |threads| search_with(&image, &asked, threads, &CancelToken::none()).expect("search");

        assert_eq!(on(1), on(5));
    }

    #[test]
    fn a_tiny_a_canceled_and_a_disposed_photo() {
        for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
            let mut tiny = PixelBuffer::allocate(1, 1, layout).expect("a buffer");
            tiny.get_row_mut(0).expect("row").fill(255);
            assert_eq!(
                find_blemishes(&tiny, whole(), 100, &[], true, &CancelToken::none()),
                Ok(Vec::new())
            );

            let cancel = CancelToken::new();
            cancel.cancel();
            assert_eq!(
                find_blemishes(&tiny, whole(), 100, &[], true, &cancel),
                Err(LookError::Canceled)
            );

            tiny.dispose();
            assert_eq!(
                find_blemishes(&tiny, whole(), 100, &[], true, &CancelToken::none()),
                Err(LookError::Pixels(PixelBufferError::Disposed))
            );
        }
    }

    #[test]
    fn the_planes_hold_the_colour_of_each_reduced_pixel() {
        let (width, height) = (300, 420);
        let stride = width * BYTES_PER_PIXEL as usize;
        let bytes: Vec<u8> = (0..stride * height).map(|i| (i * 7919 % 251) as u8).collect();
        let source = Source {
            bytes: &bytes,
            layout: PixelLayout::Pbgra32,
            width,
            height,
            stride,
        };
        for (factor, origin) in [(1, (0, 0)), (3, (16, 32))] {
            let grid = Grid {
                width: width / factor - origin.0,
                height: height / factor - origin.1,
            };

            let planes = source
                .planes(grid, origin, factor, 4, &CancelToken::none())
                .expect("planes");

            for row in 0..grid.height {
                for column in 0..grid.width {
                    let corner = ((origin.0 + column) * factor, (origin.1 + row) * factor);
                    let expected = oklab(source.mean(corner, factor)).map(|value| (value as f32).to_bits());
                    let at = row * grid.width + column;
                    let found = [planes.light[at], planes.red[at], planes.yellow[at]].map(f32::to_bits);
                    assert_eq!(found, expected, "factor {factor}, ({column}, {row})");
                }
            }
        }
    }

    #[test]
    fn the_full_planes_are_kept_only_when_a_radius_is_searched_on_them() {
        let grid = Grid { width: 64, height: 48 };
        // The smallest radius is 6 pixels at a long side of 3000, and halved; just below 6 at 2999.
        for (long, kept) in [(2_999, true), (3_000, false)] {
            let finest = Colours {
                grid,
                light: vec![0.5; grid.len()],
                red: vec![0.0; grid.len()],
                yellow: vec![0.0; grid.len()],
            };

            let (planes, levels) = pyramid(finest, (long, 1), (0, 0), 1, &CancelToken::none()).expect("levels");

            assert_eq!(levels.len(), SCALES);
            assert_eq!(levels[0].octave == 0, kept, "long side {long}");
            let held = [&planes[0].light, &planes[0].red, &planes[0].yellow].map(Vec::capacity);
            assert_eq!(held, [if kept { grid.len() } else { 0 }; 3], "long side {long}");
            assert_eq!(planes[1].light.len(), 32 * 24);
        }
    }
}
