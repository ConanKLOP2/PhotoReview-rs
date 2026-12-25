//! Rust-only, no C# counterpart: the photos of a panorama put together on one canvas, left to right, with one photo in
//! memory at a time. Each photo is warped from its place on the cylinder ([`super::pano_geometry`]), brightened by its
//! gain ([`super::gain`]), cut against what the canvas already holds ([`super::seam`]) and blended over several bands
//! around the cut. [`Composer::finish`] finds the largest rectangle without empty places. The same photos give the same
//! bytes.
//!
//! [`super::plan::plan_panorama`] says at which size this fits the memory.

use std::fmt;

use pr_core::sync::CancelToken;

use super::filled;
use super::gain::linear_table;
use super::pano_geometry::{PanoLayout, from_cylinder};
use super::plan::{BLEND_MARGIN, MAX_OUTPUT_SIDE};
use super::pyramid::{Size, Workers};
use super::seam::find_seam;
use super::warp::{CoveredArea, Source};
use crate::pixels::{PixelBuffer, PixelBufferError, PixelLayout};

/// Bands of the blend; the last one is what is left of the four reductions.
const LEVELS: usize = 5;
/// Side of a cell of the trim mask, in canvas pixels.
const CELL: usize = 8;
/// Slack of the coverage test, in pixels of a photo: rounding must not cut off the edge of an exact placement.
const EPSILON: f64 = 1e-4;
/// The mask value that takes all of the new photo.
const ALL_NEW: i16 = 256;

/// Why there is no panorama picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ComposeError {
    /// The gains, the canvas or the number of photos added do not match the layout.
    Mismatch,
    /// A side of the canvas is above [`MAX_OUTPUT_SIDE`].
    TooLarge,
    /// A buffer could not be allocated.
    OutOfMemory,
    Canceled,
    Pixels(PixelBufferError),
}

impl fmt::Display for ComposeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Mismatch => f.write_str("The photos do not match the panorama layout."),
            Self::TooLarge => f.write_str("The panorama is too large to write."),
            Self::OutOfMemory => f.write_str("There is not enough memory to join the photos."),
            Self::Canceled => f.write_str("Joining the photos was canceled."),
            Self::Pixels(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for ComposeError {}

impl From<PixelBufferError> for ComposeError {
    fn from(error: PixelBufferError) -> Self {
        match error {
            PixelBufferError::OutOfMemory { .. } => Self::OutOfMemory,
            other => Self::Pixels(other),
        }
    }
}

/// `len` copies of `value`; an allocation failure is an error, not an abort.
fn buffer<T: Clone>(len: usize, value: T) -> Result<Vec<T>, ComposeError> {
    filled(len, value).map_err(|_| ComposeError::OutOfMemory)
}

fn check(cancel: &CancelToken) -> Result<(), ComposeError> {
    if cancel.is_canceled() {
        Err(ComposeError::Canceled)
    } else {
        Ok(())
    }
}

/// What all photos of a layout take up, in layout canvas units.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CanvasBounds {
    /// The leftmost pixel centre of any photo.
    pub left: f64,
    /// The topmost one.
    pub top: f64,
    /// From the leftmost to the rightmost pixel centre.
    pub width: f64,
    /// From the topmost to the bottommost one.
    pub height: f64,
}

/// The box `(left, top, right, bottom)` of the outline of photo `photo` on the layout canvas.
fn outline(layout: &PanoLayout, photo: usize) -> (f64, f64, f64, f64) {
    let (width, height) = layout.sizes().get(photo).copied().unwrap_or((0, 0));
    let (right, bottom) = (width.saturating_sub(1), height.saturating_sub(1));
    let across = (0..width).flat_map(|x| [(x, 0), (x, bottom)]);
    let down = (0..height).flat_map(|y| [(0, y), (right, y)]);
    across
        .chain(down)
        .filter_map(|(x, y)| layout.to_canvas(photo, x as f64, y as f64))
        .fold(
            (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY),
            |sum, (x, y)| (sum.0.min(x), sum.1.min(y), sum.2.max(x), sum.3.max(y)),
        )
}

/// The bounds of all photos of `layout`.
pub fn canvas_bounds(layout: &PanoLayout) -> CanvasBounds {
    let (left, top, right, bottom) = (0..layout.sizes().len()).map(|photo| outline(layout, photo)).fold(
        (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY),
        |sum, one| (sum.0.min(one.0), sum.1.min(one.1), sum.2.max(one.2), sum.3.max(one.3)),
    );
    CanvasBounds {
        left,
        top,
        width: right - left,
        height: bottom - top,
    }
}

/// The width and height of the canvas at `scale` canvas pixels per layout unit, however large (a side saturates): what
/// [`super::plan::PanoRequest`] takes, as the plan reduces a canvas that is too large to write.
///
/// # Errors
/// [`ComposeError::Mismatch`] for a scale that is not positive.
pub fn full_canvas_size(layout: &PanoLayout, scale: f64) -> Result<(u32, u32), ComposeError> {
    full_size_of(canvas_bounds(layout), scale)
}

fn full_size_of(bounds: CanvasBounds, scale: f64) -> Result<(u32, u32), ComposeError> {
    if !(scale.is_finite() && scale > 0.0) {
        return Err(ComposeError::Mismatch);
    }
    // The cast saturates, and a size that is no number gives 0.
    let side = |extent: f64| ((extent * scale + EPSILON).floor() + 1.0) as u32;
    Ok((side(bounds.width), side(bounds.height)))
}

/// [`full_canvas_size`] of a canvas that can be made.
///
/// # Errors
/// [`ComposeError::Mismatch`] for a scale that is not positive, [`ComposeError::TooLarge`].
pub fn canvas_size(layout: &PanoLayout, scale: f64) -> Result<(usize, usize), ComposeError> {
    size_of(canvas_bounds(layout), scale)
}

fn size_of(bounds: CanvasBounds, scale: f64) -> Result<(usize, usize), ComposeError> {
    let (width, height) = full_size_of(bounds, scale)?;
    let side = |pixels: u32| {
        if pixels == 0 || pixels > MAX_OUTPUT_SIDE {
            Err(ComposeError::TooLarge)
        } else {
            Ok(pixels as usize)
        }
    };
    Ok((side(width)?, side(height)?))
}

/// One photo warped onto the canvas.
#[derive(Debug)]
struct Warp<'a> {
    source: Source<'a>,
    focal: f64,
    /// From the layout canvas back to the cylinder of the photo: sine and cosine of the turn, then the shift.
    turn: (f64, f64),
    shift: (f64, f64),
    centre: (f64, f64),
    last: (f64, f64),
    /// Pixels of the given picture per pixel of the layout.
    ratio: (f64, f64),
    /// Canvas pixels per layout unit, and where canvas pixel 0 lies.
    scale: f64,
    origin: (f64, f64),
    brightness: [u8; 256],
}

impl Warp<'_> {
    /// The opaque pixel the photo gives the canvas pixel, `None` where it does not reach.
    fn pixel(&self, column: usize, row: usize) -> Option<[u8; 4]> {
        let x = self.origin.0 + column as f64 / self.scale;
        let y = self.origin.1 + row as f64 / self.scale;
        let (sin, cos) = self.turn;
        let (x, y) = (cos * x - sin * y + self.shift.0, sin * x + cos * y + self.shift.1);
        let (x, y) = from_cylinder(self.focal, x, y)?;
        let (u, v) = (x + self.centre.0, y + self.centre.1);
        let across = -EPSILON..=self.last.0 + EPSILON;
        let down = -EPSILON..=self.last.1 + EPSILON;
        let inside = across.contains(&u) && down.contains(&v);
        inside.then(|| {
            let [b, g, r, _] = self
                .source
                .sample((u + 0.5) * self.ratio.0 - 0.5, (v + 0.5) * self.ratio.1 - 0.5);
            let lift = |channel: u8| self.brightness[usize::from(channel)];
            [lift(b), lift(g), lift(r), 255]
        })
    }
}

/// Each sRGB byte with its linear light multiplied by `gain`.
fn brightness_table(gain: f64) -> [u8; 256] {
    let mut table = [0_u8; 256];
    for (slot, linear) in table.iter_mut().zip(linear_table()) {
        let lifted = (linear * gain / 255.0).clamp(0.0, 1.0);
        let encoded = if lifted <= 0.003_130_8 {
            12.92 * lifted
        } else {
            1.055 * lifted.powf(1.0 / 2.4) - 0.055
        };
        // Within 0..=255, and the cast saturates.
        *slot = (encoded * 255.0 + 0.5) as u8;
    }
    table
}

/// Puts the photos of a layout together. Add them one by one in the order of [`Composer::next_photo`], then
/// [`Composer::finish`]. A composer that returned an error holds a half made picture and is to be dropped.
#[derive(Debug)]
pub struct Composer<'a> {
    layout: &'a PanoLayout,
    gains: &'a [f64],
    scale: f64,
    bounds: CanvasBounds,
    /// The fourth byte of a pixel is 0 while no photo covers it.
    canvas: PixelBuffer,
    width: usize,
    height: usize,
    added: usize,
    workers: Workers,
}

impl<'a> Composer<'a> {
    /// A composer with a canvas of its own. `gains` are those of [`super::gain::solve_gains`], one per photo in input
    /// order; `scale` is the number of canvas pixels per layout unit.
    ///
    /// # Errors
    /// [`ComposeError::Mismatch`], [`ComposeError::TooLarge`], [`ComposeError::OutOfMemory`].
    pub fn new(layout: &'a PanoLayout, gains: &'a [f64], scale: f64) -> Result<Self, ComposeError> {
        let (width, height) = canvas_size(layout, scale)?;
        let side = |pixels: usize| i32::try_from(pixels).map_err(|_| ComposeError::TooLarge);
        let canvas = PixelBuffer::allocate(side(width)?, side(height)?, PixelLayout::Bgr32)?;
        Self::with_canvas(layout, gains, scale, canvas)
    }

    /// Like [`Composer::new`] on a buffer of the caller, of the size [`canvas_size`] gives. Whatever it holds is
    /// cleared.
    ///
    /// # Errors
    /// [`ComposeError::Mismatch`], [`ComposeError::TooLarge`], [`ComposeError::OutOfMemory`].
    pub fn with_canvas(
        layout: &'a PanoLayout,
        gains: &'a [f64],
        scale: f64,
        mut canvas: PixelBuffer,
    ) -> Result<Self, ComposeError> {
        let bounds = canvas_bounds(layout);
        let (width, height) = size_of(bounds, scale)?;
        let fits = usize::try_from(canvas.width()) == Ok(width) && usize::try_from(canvas.height()) == Ok(height);
        let usable = gains.iter().all(|gain| gain.is_finite() && *gain > 0.0);
        if !fits || !usable || gains.len() != layout.sizes().len() {
            return Err(ComposeError::Mismatch);
        }
        canvas.bytes_mut()?.fill(0);
        // Two processors stay free for browsing.
        let threads = std::thread::available_parallelism().map_or(1, |cores| cores.get().saturating_sub(2).max(1));
        Ok(Self {
            layout,
            gains,
            scale,
            bounds,
            canvas,
            width,
            height,
            added: 0,
            workers: Workers::new(threads, 1).ok_or(ComposeError::OutOfMemory)?,
        })
    }

    /// The input index of the photo to add next, from left to right; `None` when all are on the canvas.
    pub fn next_photo(&self) -> Option<usize> {
        self.layout.order().get(self.added).copied()
    }

    /// Puts the picture of photo [`Composer::next_photo`] on the canvas. It may have any size with the shape of the one
    /// the layout was made from.
    ///
    /// # Errors
    /// See [`ComposeError`].
    pub fn add(&mut self, pixels: &PixelBuffer, cancel: &CancelToken) -> Result<(), ComposeError> {
        check(cancel)?;
        let photo = self.next_photo().ok_or(ComposeError::Mismatch)?;
        let warp = self.warp_of(photo, pixels)?;
        let footprint = self.footprint(photo);
        let overlap = self.overlap(&warp, footprint);
        check(cancel)?;
        let region = overlap.map(|overlap| self.grown(overlap));
        // The blend reads the canvas as it was, so it comes first; outside the region the new photo only fills places.
        if let Some((overlap, region)) = overlap.zip(region) {
            self.blend(&warp, overlap, region, cancel)?;
        }
        self.fill_outside(&warp, footprint, region)?;
        self.added += 1;
        Ok(())
    }

    /// The finished canvas and the largest rectangle of it without empty places.
    ///
    /// # Errors
    /// [`ComposeError::Mismatch`] while photos are missing, [`ComposeError::OutOfMemory`].
    pub fn finish(mut self) -> Result<Composed, ComposeError> {
        if self.added != self.layout.sizes().len() {
            return Err(ComposeError::Mismatch);
        }
        let (width, height) = (self.width, self.height);
        let (across, down) = (width.div_ceil(CELL), height.div_ceil(CELL));
        let mut mask = buffer(across * down, true)?;
        let bytes = self.canvas.bytes_mut()?;
        for (y, row) in bytes.chunks_exact_mut(width * 4).enumerate() {
            for (x, pixel) in row.chunks_exact_mut(4).enumerate() {
                if pixel[3] == 0 {
                    mask[(y / CELL) * across + x / CELL] = false;
                }
                // Empty places stay black.
                pixel[3] = 255;
            }
        }
        let trimmed = trim_area(&mask, across, down)?.map_or(
            CoveredArea {
                x: 0,
                y: 0,
                width,
                height,
            },
            |cells| CoveredArea {
                x: cells.x * CELL,
                y: cells.y * CELL,
                width: ((cells.x + cells.width) * CELL).min(width) - cells.x * CELL,
                height: ((cells.y + cells.height) * CELL).min(height) - cells.y * CELL,
            },
        );
        Ok(Composed {
            pixels: self.canvas,
            trimmed,
        })
    }

    fn warp_of<'p>(&self, photo: usize, pixels: &'p PixelBuffer) -> Result<Warp<'p>, ComposeError> {
        let source = Source::new(pixels).map_err(|_| ComposeError::Pixels(PixelBufferError::Disposed))?;
        let (Some(&(width, height)), Some(placement), Some(&gain)) = (
            self.layout.sizes().get(photo),
            self.layout.placements().get(photo),
            self.gains.get(photo),
        ) else {
            return Err(ComposeError::Mismatch);
        };
        let back = placement.inverse();
        let last = (width.saturating_sub(1) as f64, height.saturating_sub(1) as f64);
        Ok(Warp {
            ratio: (
                source.width as f64 / width.max(1) as f64,
                source.height as f64 / height.max(1) as f64,
            ),
            source,
            focal: self.layout.focal(),
            turn: back.angle.sin_cos(),
            shift: (back.x, back.y),
            centre: (last.0 / 2.0, last.1 / 2.0),
            last,
            scale: self.scale,
            origin: (self.bounds.left, self.bounds.top),
            brightness: brightness_table(gain),
        })
    }

    /// A canvas rectangle that holds everything the photo can reach.
    fn footprint(&self, photo: usize) -> CoveredArea {
        let (left, top, right, bottom) = outline(self.layout, photo);
        // The casts saturate, and a margin of a pixel takes up the rounding.
        let first = |value: f64, origin: f64| ((value - origin) * self.scale - 1.0).floor().max(0.0) as usize;
        let end = |value: f64, origin: f64, side: usize| {
            (((value - origin) * self.scale + 2.0).ceil().max(0.0) as usize).min(side)
        };
        let x = first(left, self.bounds.left).min(self.width);
        let y = first(top, self.bounds.top).min(self.height);
        CoveredArea {
            x,
            y,
            width: end(right, self.bounds.left, self.width).saturating_sub(x),
            height: end(bottom, self.bounds.top, self.height).saturating_sub(y),
        }
    }

    /// The box of the places both the canvas and the new photo cover.
    fn overlap(&self, warp: &Warp<'_>, footprint: CoveredArea) -> Option<CoveredArea> {
        let bytes = self.canvas.bytes().ok()?;
        let (mut left, mut top, mut right, mut bottom) = (usize::MAX, usize::MAX, 0, 0);
        for y in footprint.y..footprint.y + footprint.height {
            for x in footprint.x..footprint.x + footprint.width {
                if bytes[(y * self.width + x) * 4 + 3] != 0 && warp.pixel(x, y).is_some() {
                    left = left.min(x);
                    top = top.min(y);
                    right = right.max(x + 1);
                    bottom = bottom.max(y + 1);
                }
            }
        }
        (right > left).then(|| CoveredArea {
            x: left,
            y: top,
            width: right - left,
            height: bottom - top,
        })
    }

    /// `overlap` with the blend margin around it, within the canvas.
    fn grown(&self, overlap: CoveredArea) -> CoveredArea {
        let margin = BLEND_MARGIN as usize;
        let (x, y) = (overlap.x.saturating_sub(margin), overlap.y.saturating_sub(margin));
        CoveredArea {
            x,
            y,
            width: (overlap.x + overlap.width + margin).min(self.width) - x,
            height: (overlap.y + overlap.height + margin).min(self.height) - y,
        }
    }

    /// Copies the new photo to the places of its footprint outside the blend region, none of which is covered yet.
    fn fill_outside(
        &mut self,
        warp: &Warp<'_>,
        footprint: CoveredArea,
        region: Option<CoveredArea>,
    ) -> Result<(), ComposeError> {
        if footprint.width == 0 || footprint.height == 0 {
            return Ok(());
        }
        let stride = self.width * 4;
        let rows = self
            .canvas
            .bytes_mut()?
            .get_mut(footprint.y * stride..(footprint.y + footprint.height) * stride)
            .ok_or(ComposeError::Mismatch)?;
        self.workers.rows(rows, stride, |row, out, _| {
            let y = footprint.y + row;
            for x in footprint.x..footprint.x + footprint.width {
                let blended =
                    region.is_some_and(|r| (r.x..r.x + r.width).contains(&x) && (r.y..r.y + r.height).contains(&y));
                if blended {
                    continue;
                }
                if let Some(pixel) = warp.pixel(x, y) {
                    out[x * 4..x * 4 + 4].copy_from_slice(&pixel);
                }
            }
        });
        Ok(())
    }

    /// Cuts the new photo against the canvas inside `overlap` and blends the two over `region`.
    fn blend(
        &mut self,
        warp: &Warp<'_>,
        overlap: CoveredArea,
        region: CoveredArea,
        cancel: &CancelToken,
    ) -> Result<(), ComposeError> {
        let mut new = buffer(region.width * region.height * 4, 0_u8)?;
        self.workers.rows(&mut new, region.width * 4, |row, out, _| {
            for (column, target) in out.chunks_exact_mut(4).enumerate() {
                if let Some(pixel) = warp.pixel(region.x + column, region.y + row) {
                    target.copy_from_slice(&pixel);
                }
            }
        });
        check(cancel)?;
        let pair = Pair {
            width: self.width,
            region,
            new,
        };
        let height = self.height;
        let canvas = self.canvas.bytes_mut()?;

        let (box_x, box_y) = (overlap.x - region.x, overlap.y - region.y);
        let seen: &[u8] = canvas;
        let seam = find_seam(overlap.width, overlap.height, |x, y| {
            pair.squared_difference(seen, box_x + x, box_y + y)
        })
        .map_err(|_| ComposeError::OutOfMemory)?;
        check(cancel)?;

        let size = Size {
            width: region.width,
            height: region.height,
        };
        let mut weights = Bands::new(size)?;
        for (y, line) in weights.levels[0].chunks_exact_mut(region.width).enumerate() {
            let row = y.saturating_sub(box_y).min(overlap.height - 1);
            let cut = box_x + seam[row];
            for (x, weight) in line.iter_mut().enumerate() {
                let (old, new) = (pair.is_old(seen, x, y), pair.is_new(x, y));
                let takes_new = if old == new { x >= cut } else { new };
                *weight = if takes_new { ALL_NEW } else { 0 };
            }
        }
        weights.reduce_all();
        let spans = pair.spans(seen)?;
        let mut bands = Bands::new(size)?;
        for channel in 0..3 {
            check(cancel)?;
            for (y, line) in bands.levels[0].chunks_exact_mut(region.width).enumerate() {
                for (x, value) in line.iter_mut().enumerate() {
                    *value = pair.difference(canvas, spans[y], x, channel);
                }
            }
            bands.reduce_all();
            bands.weigh_details(&weights);
            bands.collapse();
            let blended = &bands.levels[0];
            // Places only the new photo covers first: they read the difference where both cover, which the second
            // loop overwrites.
            for (y, &span) in spans.iter().enumerate() {
                for x in 0..region.width {
                    if pair.is_new(x, y) && !pair.is_old(canvas, x, y) {
                        let shift = i32::from(pair.difference(canvas, span, x, channel))
                            - i32::from(blended[y * region.width + x]);
                        let value =
                            16 * i32::from(pair.new[pair.new_at(x, y) + channel]) - pair.faded(shift, height, x, y);
                        canvas[pair.canvas_at(x, y) + channel] = to_byte(value);
                    }
                }
            }
            for y in 0..region.height {
                for x in 0..region.width {
                    if pair.is_old(canvas, x, y) {
                        let at = pair.canvas_at(x, y) + channel;
                        let shift = i32::from(blended[y * region.width + x]);
                        let value = 16 * i32::from(canvas[at]) + pair.faded(shift, height, x, y);
                        canvas[at] = to_byte(value);
                    }
                }
            }
        }
        for y in 0..region.height {
            for x in 0..region.width {
                if pair.is_new(x, y) {
                    canvas[pair.canvas_at(x, y) + 3] = 255;
                }
            }
        }
        Ok(())
    }
}

/// A value in sixteenths as a byte.
fn to_byte(value: i32) -> u8 {
    // Clamped, so the cast keeps the value.
    ((value + 8) >> 4).clamp(0, 255) as u8
}

/// Where the difference of one row of the region is read: a row with places both cover, and their first and last column.
#[derive(Debug, Clone, Copy)]
struct Span {
    row: usize,
    first: usize,
    last: usize,
}

/// The blend region of the canvas and the new photo warped onto it. Coordinates are of the region.
#[derive(Debug)]
struct Pair {
    /// Of the canvas.
    width: usize,
    region: CoveredArea,
    new: Vec<u8>,
}

impl Pair {
    fn canvas_at(&self, x: usize, y: usize) -> usize {
        ((self.region.y + y) * self.width + self.region.x + x) * 4
    }

    fn new_at(&self, x: usize, y: usize) -> usize {
        (y * self.region.width + x) * 4
    }

    /// The part of the blend's change `shift` kept at this place: all of it [`BLEND_MARGIN`] or more inside the region,
    /// none on a side of it that is not a side of the canvas (of `height` rows), so that no step shows against the
    /// untouched pixels beyond. The margin puts the places both cover that far inside.
    fn faded(&self, shift: i32, height: usize, x: usize, y: usize) -> i32 {
        let CoveredArea {
            x: left,
            y: top,
            width: across,
            height: down,
        } = self.region;
        let margin = BLEND_MARGIN as usize;
        let inside = [
            (left > 0).then_some(x),
            (top > 0).then_some(y),
            (left + across < self.width).then(|| across - 1 - x),
            (top + down < height).then(|| down - 1 - y),
        ]
        .into_iter()
        .flatten()
        .fold(margin, usize::min);
        // At most the margin, so the cast keeps the value.
        (shift * inside as i32 + BLEND_MARGIN as i32 / 2).div_euclid(BLEND_MARGIN as i32)
    }

    fn is_old(&self, canvas: &[u8], x: usize, y: usize) -> bool {
        canvas[self.canvas_at(x, y) + 3] != 0
    }

    fn is_new(&self, x: usize, y: usize) -> bool {
        self.new[self.new_at(x, y) + 3] != 0
    }

    fn squared_difference(&self, canvas: &[u8], x: usize, y: usize) -> Option<u32> {
        (self.is_old(canvas, x, y) && self.is_new(x, y)).then(|| {
            let (old, new) = (self.canvas_at(x, y), self.new_at(x, y));
            (0..3)
                .map(|channel| u32::from(canvas[old + channel].abs_diff(self.new[new + channel])).pow(2))
                .sum()
        })
    }

    /// Per row of the region where its difference is read; a row without overlap reads the nearest one above, or the
    /// first below.
    fn spans(&self, canvas: &[u8]) -> Result<Vec<Span>, ComposeError> {
        let own = |row: usize| {
            let both = |x: &usize| self.is_old(canvas, *x, row) && self.is_new(*x, row);
            let first = (0..self.region.width).find(both)?;
            let last = (0..self.region.width).rev().find(both)?;
            Some(Span { row, first, last })
        };
        let mut previous = (0..self.region.height).find_map(own).ok_or(ComposeError::Mismatch)?;
        let mut spans = buffer(self.region.height, previous)?;
        for (row, span) in spans.iter_mut().enumerate() {
            previous = own(row).unwrap_or(previous);
            *span = previous;
        }
        Ok(spans)
    }

    /// New minus canvas, in sixteenths, at the place both cover that is nearest to column `x` in the row of `span`.
    /// Outside the overlap this carries its edge on, so the bands see no step there.
    fn difference(&self, canvas: &[u8], span: Span, x: usize, channel: usize) -> i16 {
        let mut x = x.clamp(span.first, span.last);
        while x > span.first && !(self.is_old(canvas, x, span.row) && self.is_new(x, span.row)) {
            x -= 1;
        }
        let new = i16::from(self.new[self.new_at(x, span.row) + channel]);
        let old = i16::from(canvas[self.canvas_at(x, span.row) + channel]);
        16 * (new - old)
    }
}

/// A plane at every band, each half the size of the one before.
#[derive(Debug)]
struct Bands {
    levels: [Vec<i16>; LEVELS],
    sizes: [Size; LEVELS],
    /// One row of the largest plane.
    scratch: Vec<i32>,
}

impl Bands {
    fn new(size: Size) -> Result<Self, ComposeError> {
        let mut sizes = [size; LEVELS];
        for level in 1..LEVELS {
            sizes[level] = sizes[level - 1].reduced();
        }
        let [a, b, c, d, e] = sizes.map(Size::len);
        Ok(Self {
            levels: [
                buffer(a, 0)?,
                buffer(b, 0)?,
                buffer(c, 0)?,
                buffer(d, 0)?,
                buffer(e, 0)?,
            ],
            sizes,
            scratch: buffer(size.width, 0)?,
        })
    }

    /// Each level blurred and halved from the one below it.
    fn reduce_all(&mut self) {
        for level in 1..LEVELS {
            let size = self.sizes[level - 1];
            let (below, above) = self.levels.split_at_mut(level);
            reduce(&below[level - 1], size, &mut above[0], &mut self.scratch);
        }
    }

    /// Turns the levels into what each has beyond the next one, times the weight of the new photo there.
    fn weigh_details(&mut self, weights: &Self) {
        for level in 0..LEVELS {
            if level + 1 < LEVELS {
                let (below, above) = self.levels.split_at_mut(level + 1);
                expand(&above[0], self.sizes[level], &mut below[level], &mut self.scratch, -1);
            }
            for (value, &weight) in self.levels[level].iter_mut().zip(&weights.levels[level]) {
                *value = saturate((i32::from(*value) * i32::from(weight) + 128) >> 8);
            }
        }
    }

    /// Adds the levels up into level 0.
    fn collapse(&mut self) {
        for level in (0..LEVELS - 1).rev() {
            let (below, above) = self.levels.split_at_mut(level + 1);
            expand(&above[0], self.sizes[level], &mut below[level], &mut self.scratch, 1);
        }
    }
}

fn saturate(value: i32) -> i16 {
    // Clamped, so the cast keeps the value.
    value.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16
}

/// `src` (of `size`) blurred with `[1 4 6 4 1] / 16` in both directions and halved into `dst`. Edges repeat.
fn reduce(src: &[i16], size: Size, dst: &mut [i16], scratch: &mut [i32]) {
    let Size { width, height } = size;
    if width == 0 || height == 0 {
        return;
    }
    for (y, out) in dst.chunks_exact_mut(size.reduced().width).enumerate() {
        let line = |offset: usize| {
            let row = (2 * y + offset).saturating_sub(2).min(height - 1);
            &src[row * width..(row + 1) * width]
        };
        let lines = [line(0), line(1), line(2), line(3), line(4)];
        let blurred = &mut scratch[..width];
        for (x, value) in blurred.iter_mut().enumerate() {
            let at = |line: usize| i32::from(lines[line][x]);
            *value = at(0) + at(4) + 4 * (at(1) + at(3)) + 6 * at(2);
        }
        for (x, value) in out.iter_mut().enumerate() {
            let at = |offset: usize| blurred[(2 * x + offset).saturating_sub(2).min(width - 1)];
            *value = saturate((at(0) + at(4) + 4 * (at(1) + at(3)) + 6 * at(2) + 128) >> 8);
        }
    }
}

/// Adds `sign` times the expansion of `coarse` (of `size.reduced()`) to `dst` (of `size`).
fn expand(coarse: &[i16], size: Size, dst: &mut [i16], scratch: &mut [i32], sign: i32) {
    let small = size.reduced();
    if size.len() == 0 {
        return;
    }
    for (y, out) in dst.chunks_exact_mut(size.width).enumerate() {
        let row = |at: usize| {
            let at = at.min(small.height - 1);
            &coarse[at * small.width..(at + 1) * small.width]
        };
        let centre = y / 2;
        let line = &mut scratch[..small.width];
        // Eighths in each direction.
        if y % 2 == 0 {
            let (before, at, after) = (row(centre.saturating_sub(1)), row(centre), row(centre + 1));
            for (x, value) in line.iter_mut().enumerate() {
                *value = i32::from(before[x]) + 6 * i32::from(at[x]) + i32::from(after[x]);
            }
        } else {
            let (at, after) = (row(centre), row(centre + 1));
            for (x, value) in line.iter_mut().enumerate() {
                *value = 4 * (i32::from(at[x]) + i32::from(after[x]));
            }
        }
        let last = small.width - 1;
        for (x, value) in out.iter_mut().enumerate() {
            let centre = x / 2;
            let next = line[(centre + 1).min(last)];
            let across = if x % 2 == 0 {
                line[centre.saturating_sub(1)] + 6 * line[centre] + next
            } else {
                4 * (line[centre] + next)
            };
            *value = saturate(i32::from(*value) + sign * ((across + 32) >> 6));
        }
    }
}

/// The largest rectangle of set cells of a `width` x `height` mask, `None` when no cell is set. The first of equally
/// large ones in reading order of its last row is taken.
///
/// # Errors
/// [`ComposeError::Mismatch`] when `mask` does not have `width * height` cells, [`ComposeError::OutOfMemory`].
pub fn largest_rectangle(mask: &[bool], width: usize, height: usize) -> Result<Option<CoveredArea>, ComposeError> {
    if width.checked_mul(height) != Some(mask.len()) {
        return Err(ComposeError::Mismatch);
    }
    let mut heights = buffer(width, 0_usize)?;
    // Columns of rising height; each is pushed once per row.
    let mut open: Vec<usize> = Vec::new();
    open.try_reserve_exact(width).map_err(|_| ComposeError::OutOfMemory)?;
    let mut best: Option<CoveredArea> = None;
    for (y, row) in mask.chunks_exact(width.max(1)).enumerate() {
        for (tall, &set) in heights.iter_mut().zip(row) {
            *tall = if set { *tall + 1 } else { 0 };
        }
        for x in 0..=width {
            let next = heights.get(x).copied().unwrap_or(0);
            while let Some(&top) = open.last() {
                if heights[top] < next {
                    break;
                }
                open.pop();
                let left = open.last().map_or(0, |&before| before + 1);
                let (wide, tall) = (x - left, heights[top]);
                if tall > 0 && best.is_none_or(|most| wide * tall > most.width * most.height) {
                    best = Some(CoveredArea {
                        x: left,
                        y: y + 1 - tall,
                        width: wide,
                        height: tall,
                    });
                }
            }
            if x < width {
                open.push(x);
            }
        }
        open.clear();
    }
    Ok(best)
}

/// The cells to keep of a coverage mask: its [`largest_rectangle`] pulled in by one cell on every side, or as it is
/// when nothing would be left.
///
/// # Errors
/// As [`largest_rectangle`].
pub fn trim_area(mask: &[bool], width: usize, height: usize) -> Result<Option<CoveredArea>, ComposeError> {
    Ok(largest_rectangle(mask, width, height)?.map(|area| {
        if area.width > 2 && area.height > 2 {
            CoveredArea {
                x: area.x + 1,
                y: area.y + 1,
                width: area.width - 2,
                height: area.height - 2,
            }
        } else {
            area
        }
    }))
}

/// The joined picture.
#[derive(Debug)]
pub struct Composed {
    /// The whole canvas, opaque [`PixelLayout::Bgr32`]; places no photo covers are black.
    pub pixels: PixelBuffer,
    /// The part to keep when the edges are trimmed.
    pub trimmed: CoveredArea,
}

impl Composed {
    /// The trimmed part, read from the canvas without a copy.
    ///
    /// # Errors
    /// [`PixelBufferError::Disposed`].
    pub fn trimmed_view(&self) -> Result<CanvasView<'_>, PixelBufferError> {
        let area = self.trimmed;
        let stride = usize::try_from(self.pixels.stride()).unwrap_or(0);
        let start = area.y * stride + area.x * 4;
        let length = area.height.saturating_sub(1) * stride + area.width * 4;
        let bytes = self
            .pixels
            .bytes()?
            .get(start..start + length)
            .ok_or(PixelBufferError::Disposed)?;
        Ok(CanvasView {
            bytes,
            width: area.width,
            height: area.height,
            stride,
        })
    }
}

/// A rectangle of a canvas as an encoder takes it: rows of `width` pixels that lie `stride` bytes apart.
#[derive(Debug, Clone, Copy)]
pub struct CanvasView<'a> {
    /// From the first pixel of the first row to the last pixel of the last one.
    pub bytes: &'a [u8],
    pub width: usize,
    pub height: usize,
    pub stride: usize,
}

impl<'a> CanvasView<'a> {
    /// The pixels of row `y`, `None` past the last one.
    pub fn row(&self, y: usize) -> Option<&'a [u8]> {
        if y >= self.height {
            return None;
        }
        let start = y * self.stride;
        self.bytes.get(start..start + self.width * 4)
    }
}
