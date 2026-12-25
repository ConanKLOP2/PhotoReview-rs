//! Noise reduction and sharpening, which look at neighbouring pixels and so run over the painted buffer (Rust-only).
//!
//! A pixel is taken apart into `Y = (54R + 183G + 19B + 128) >> 8`, `Cb = B - Y` and `Cr = R - Y`. Luminance noise is a
//! guided filter of `Y`; colour noise is a guided filter of `Cb` and `Cr` on cells of 2x2 pixels, taken back to the
//! pixels bilinearly; sharpening is an unsharp mask of the filtered `Y`. All pixel arithmetic is integer and every filter
//! sees the picture with its edge pixel repeated. Every size in pixels is one of the full photo, scaled to the buffer.
//!
//! The buffer is changed in place, one slab of rows at a time: the slab and the rows around it that the filters read (the
//! halo) are first copied, then the slab is cut into bands, one per thread, and each band is worked tile by tile.

use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::render::{unpremultiply, worker_count};
use super::{Detail, RenderScale};

/// Rows of one band. Even, as `TILE`, so that every tile starts on the grid of the colour cells.
const BAND_ROWS: usize = 192;

/// Columns of one tile.
const TILE: usize = 256;

/// Most threads of this stage: each needs its own planes of a tile.
const MAX_DETAIL_THREADS: usize = 6;

/// `16 * Y - blur` lies in `-GAIN_OFFSET..=GAIN_OFFSET`.
const GAIN_OFFSET: i32 = 4080;

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// One guided filter of a plane with itself: a window of side `2 * radius + 1`, `eps` in 1/256 of a squared level.
#[derive(Debug, Clone, Copy)]
struct Guided {
    radius: usize,
    eps: u32,
}

#[derive(Debug, Clone, Copy)]
struct ColorNoise {
    /// Over the cells, not the pixels.
    filter: Guided,
    /// How much of the filtered chroma is taken, in 1/256.
    strength: i32,
}

#[derive(Debug)]
struct Sharpen {
    /// One side of the blur, the middle first; the whole kernel adds up to 4096.
    weights: Vec<u32>,
    /// What is added to `Y`, by `16 * Y - blur + GAIN_OFFSET`.
    change: Vec<i16>,
}

/// What [`DetailPlan::apply`] needs of a [`Detail`] at one scale.
#[derive(Debug)]
pub struct DetailPlan {
    luma: Option<Guided>,
    color: Option<ColorNoise>,
    sharpen: Option<Sharpen>,
    /// Rows and columns around a tile that its filters read; even, at least 2 and at most 18.
    halo: usize,
}

impl DetailPlan {
    /// `None` when `detail` changes nothing at `scale`.
    pub fn of(detail: &Detail, scale: RenderScale) -> Option<Self> {
        if scale.is_off() {
            return None;
        }
        let detail = detail.clamped();
        let factor = scale.factor();
        let luma = luma_noise(detail.noise_luminance, factor);
        let color = color_noise(detail.noise_color, factor);
        let sharpen = Sharpen::of(&detail, factor);
        if luma.is_none() && color.is_none() && sharpen.is_none() {
            return None;
        }
        let luma_halo = luma.map_or(0, |filter| 2 * filter.radius)
            + sharpen
                .as_ref()
                .map_or(0, |sharpen| sharpen.weights.len().saturating_sub(1));
        let color_halo = color.map_or(0, |color| 4 * color.filter.radius + 2);
        Some(Self {
            luma,
            color,
            sharpen,
            halo: luma_halo.max(color_halo).next_multiple_of(2),
        })
    }

    /// Over the whole of `buffer`, in place. After `cancel` the buffer may be incomplete.
    pub fn apply(&self, buffer: &mut PixelBuffer, cancel: &CancelToken) -> Result<(), PixelBufferError> {
        let pixels = i64::from(buffer.width()) * i64::from(buffer.height());
        let stride = usize::try_from(buffer.stride()).unwrap_or(0);
        let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let threads = worker_count(pixels, stride, available).min(MAX_DETAIL_THREADS);
        self.apply_banded(buffer, cancel, BAND_ROWS, threads)
    }

    /// [`DetailPlan::apply`] with bands of `band_rows` rows (even) on at most `threads` threads; neither changes a byte of
    /// the result. All memory is taken before the first pixel is written.
    fn apply_banded(
        &self,
        buffer: &mut PixelBuffer,
        cancel: &CancelToken,
        band_rows: usize,
        threads: usize,
    ) -> Result<(), PixelBufferError> {
        let layout = buffer.layout();
        let width = usize::try_from(buffer.width()).unwrap_or(0);
        let height = usize::try_from(buffer.height()).unwrap_or(0);
        let stride = width.saturating_mul(PIXEL);
        let bytes = buffer.bytes_mut()?;
        if width == 0 || height == 0 || band_rows == 0 || threads == 0 || bytes.len() < stride.saturating_mul(height) {
            return Ok(());
        }
        let halo = self.halo;
        let slab_rows = band_rows.saturating_mul(threads);
        let window_rows = slab_rows.saturating_add(2 * halo).min(height);
        let mut window = zeroed::<u8>(window_rows.saturating_mul(stride))?;
        // The original rows above the next slab, which are overwritten by then.
        let mut saved = zeroed::<u8>(halo.min(height).saturating_mul(stride))?;
        let across = TILE.min(width) + 2 * halo;
        let down = band_rows.min(height) + 2 * halo;
        let mut scratches = Vec::new();
        for _ in 0..threads.min(height.div_ceil(band_rows)) {
            scratches.push(Scratch::new(across, down)?);
        }

        for y0 in (0..height).step_by(slab_rows) {
            if cancel.is_canceled() {
                break;
            }
            let y1 = y0.saturating_add(slab_rows).min(height);
            let top = y0.saturating_sub(halo);
            let bottom = y1.saturating_add(halo).min(height);
            let above = (y0 - top) * stride;
            let filled = (bottom - top) * stride;
            window[..above].copy_from_slice(&saved[..above]);
            window[above..filled].copy_from_slice(&bytes[y0 * stride..bottom * stride]);
            let next_top = y1.saturating_sub(halo);
            saved[..(y1 - next_top) * stride].copy_from_slice(&window[(next_top - top) * stride..(y1 - top) * stride]);

            let source = Source {
                bytes: &window[..filled],
                top,
                width,
                height,
                stride,
                layout,
            };
            let source = &source;
            let slab = &mut bytes[y0 * stride..y1 * stride];
            let mut bands = slab
                .chunks_mut(band_rows.saturating_mul(stride))
                .enumerate()
                .zip(scratches.iter_mut());
            std::thread::scope(|scope| {
                // This thread takes the first band.
                let first = bands.next();
                for ((index, band), scratch) in bands {
                    scope.spawn(move || self.band(source, y0 + index * band_rows, band, scratch, cancel));
                }
                if let Some(((index, band), scratch)) = first {
                    self.band(source, y0 + index * band_rows, band, scratch, cancel);
                }
            });
        }
        Ok(())
    }

    /// The rows of `band`, which start at row `first_row` of the picture.
    fn band(
        &self,
        source: &Source<'_>,
        first_row: usize,
        band: &mut [u8],
        scratch: &mut Scratch,
        cancel: &CancelToken,
    ) {
        let height = band.len() / source.stride;
        for left in (0..source.width).step_by(TILE) {
            if cancel.is_canceled() {
                return;
            }
            let tile = Tile {
                left,
                top: first_row,
                width: TILE.min(source.width - left),
                height,
            };
            self.load(source, tile, scratch);
            self.filter(tile, scratch);
            self.write(source, tile, scratch, band);
        }
    }

    /// `Y`, `Cb + 256` and `Cr + 256` of `tile` and its halo.
    fn load(&self, source: &Source<'_>, tile: Tile, scratch: &mut Scratch) {
        let halo = self.halo;
        let across = tile.width + 2 * halo;
        for row in 0..tile.height + 2 * halo {
            let y = (tile.top + row).saturating_sub(halo).min(source.height - 1);
            let from = &source.bytes[(y - source.top) * source.stride..][..source.stride];
            for column in 0..across {
                let x = (tile.left + column).saturating_sub(halo).min(source.width - 1);
                let [blue, green, red] = straight(source.layout, &from[x * PIXEL..][..PIXEL]);
                let luma = luma_of(blue, green, red);
                let at = row * across + column;
                scratch.y[at] = plane_value(luma);
                scratch.cb[at] = plane_value(i32::from(blue) - luma + 256);
                scratch.cr[at] = plane_value(i32::from(red) - luma + 256);
            }
        }
    }

    /// The filtered `Y`, what sharpening adds to it and the filtered colour cells of the loaded planes.
    fn filter(&self, tile: Tile, scratch: &mut Scratch) {
        let halo = self.halo;
        let across = tile.width + 2 * halo;
        let down = tile.height + 2 * halo;
        let size = (across, down);
        match self.luma {
            Some(filter) => guided(&scratch.y, size, filter, &mut scratch.sums, &mut scratch.y1),
            None => scratch.y1[..across * down].copy_from_slice(&scratch.y[..across * down]),
        }
        if let Some(sharpen) = &self.sharpen {
            sharpen.run(tile, halo, scratch);
        }
        if let Some(color) = self.color {
            let cells = (across / 2, down / 2);
            for (plane, filtered) in [(&scratch.cb, &mut scratch.fcb), (&scratch.cr, &mut scratch.fcr)] {
                for row in 0..cells.1 {
                    for column in 0..cells.0 {
                        let at = 2 * row * across + 2 * column;
                        // Four values of 1..=511.
                        let sum = plane[at] + plane[at + 1] + plane[at + across] + plane[at + across + 1];
                        scratch.cell[row * cells.0 + column] = (sum + 2) >> 2;
                    }
                }
                guided(&scratch.cell, cells, color.filter, &mut scratch.sums, filtered);
            }
        }
    }

    /// Writes the pixels of `tile` over `band`, which still holds their original values.
    fn write(&self, source: &Source<'_>, tile: Tile, scratch: &Scratch, band: &mut [u8]) {
        let halo = self.halo;
        let across = tile.width + 2 * halo;
        for row in 0..tile.height {
            let y = halo + row;
            let target = &mut band[row * source.stride + tile.left * PIXEL..][..tile.width * PIXEL];
            for (column, pixel) in target.chunks_exact_mut(PIXEL).enumerate() {
                if source.layout == PixelLayout::Pbgra32 && pixel[3] != 255 {
                    continue;
                }
                let x = halo + column;
                let at = y * across + x;
                let mut luma = i32::from(scratch.y1[at]) - i32::from(scratch.y[at]);
                if self.sharpen.is_some() {
                    luma += i32::from(scratch.sharpened[at]);
                }
                let (mut cb, mut cr) = (0, 0);
                if let Some(color) = self.color {
                    let cells = across / 2;
                    let change = |filtered: &[u16], own: u16| {
                        let taken = upsampled(filtered, cells, x, y) - 16 * i32::from(own);
                        (taken * color.strength + 2048) >> 12
                    };
                    cb = change(&scratch.fcb, scratch.cb[at]);
                    cr = change(&scratch.fcr, scratch.cr[at]);
                }
                // The change of green that keeps the change of `Y` at `luma`, rounded half away from zero.
                let rest = 54 * cr + 19 * cb;
                let green = -((rest + 91 * rest.signum()) / 183);
                pixel[0] = level(i32::from(pixel[0]) + luma + cb);
                pixel[1] = level(i32::from(pixel[1]) + luma + green);
                pixel[2] = level(i32::from(pixel[2]) + luma + cr);
            }
        }
    }
}

impl Sharpen {
    fn of(detail: &Detail, factor: f64) -> Option<Self> {
        let sigma = f64::from(10 + detail.radius) / 10.0 * factor;
        if detail.sharpen <= 0 || sigma < 0.2 {
            return None;
        }
        let weights = if sigma <= 0.6 {
            let side = rounded(4096.0 * sigma * sigma / 2.0);
            vec![4096 - 2 * side, side]
        } else {
            // 2..=8: `sigma` is above 0.6 here.
            let reach = (2.5 * sigma).ceil().min(8.0) as u32;
            let gauss: Vec<f64> = (0..=reach)
                .map(|i| (-f64::from(i * i) / (2.0 * sigma * sigma)).exp())
                .collect();
            let total = gauss[0] + 2.0 * gauss.iter().skip(1).sum::<f64>();
            let mut weights: Vec<u32> = gauss.iter().map(|g| rounded(4096.0 * g / total)).collect();
            weights[0] = 4096 - 2 * weights.iter().skip(1).sum::<u32>();
            weights
        };
        let threshold = f64::from(detail.threshold) * 0.16 * factor * 16.0;
        let change = (-GAIN_OFFSET..=GAIN_OFFSET)
            .map(|difference| {
                let d4 = f64::from(difference);
                let gate = if threshold > 0.0 {
                    d4 * d4 / (d4 * d4 + threshold * threshold)
                } else {
                    1.0
                };
                // At most 1.5 * 4080 either way.
                let gain = (f64::from(detail.sharpen) / 100.0 * d4 * gate).round() as i32;
                let step = gain.signum() * ((gain.abs() + 8) >> 4);
                i16::try_from(step.clamp(-64, 64)).unwrap_or(0)
            })
            .collect();
        Some(Self { weights, change })
    }

    /// Fills `scratch.sharpened` for the pixels of `tile` from `scratch.y1`.
    fn run(&self, tile: Tile, halo: usize, scratch: &mut Scratch) {
        let across = tile.width + 2 * halo;
        let reach = self.weights.len().saturating_sub(1);
        let columns = halo..halo + tile.width;
        for row in halo - reach..halo + tile.height + reach {
            for column in columns.clone() {
                let sum = self.blur(&scratch.y1, row * across + column, 1);
                scratch.h4[row * across + column] = u16::try_from((sum + 128) >> 8).unwrap_or(u16::MAX);
            }
        }
        for row in halo..halo + tile.height {
            for column in columns.clone() {
                let at = row * across + column;
                let blurred = (self.blur(&scratch.h4, at, across) + 2048) >> 12;
                // Both are 0..=4080.
                let difference = 16 * i32::from(scratch.y1[at]) - i32::try_from(blurred).unwrap_or(0);
                let index = usize::try_from(difference + GAIN_OFFSET).unwrap_or(0);
                scratch.sharpened[at] = self.change.get(index).copied().unwrap_or(0);
            }
        }
    }

    /// The kernel over the values `step` apart around `at`.
    fn blur(&self, plane: &[u16], at: usize, step: usize) -> u32 {
        let mut sum = 0;
        for (distance, &weight) in self.weights.iter().enumerate() {
            let offset = distance * step;
            let mut pair = u32::from(plane[at + offset]);
            if distance > 0 {
                pair += u32::from(plane[at - offset]);
            }
            sum += weight * pair;
        }
        sum
    }
}

fn luma_noise(strength: i32, factor: f64) -> Option<Guided> {
    if strength <= 0 {
        return None;
    }
    let eps = rounded((0.16 * f64::from(strength) * factor).powi(2) * 256.0);
    let radius = usize::try_from(rounded(2.0 * factor)).unwrap_or(1).max(1);
    (eps >= 1).then_some(Guided { radius, eps })
}

fn color_noise(strength: i32, factor: f64) -> Option<ColorNoise> {
    let radius = usize::try_from(rounded(4.0 * factor)).unwrap_or(0);
    if strength <= 0 || radius < 1 {
        return None;
    }
    let eps = rounded((0.24 * f64::from(strength)).powi(2) * 256.0);
    Some(ColorNoise {
        filter: Guided { radius, eps },
        strength: i32::try_from(rounded(f64::from(strength) * 256.0 / 100.0)).unwrap_or(0),
    })
}

/// For the tables and sizes of a plan only: `value` is 0..=147456, so the cast loses nothing but the fraction.
fn rounded(value: f64) -> u32 {
    value.round() as u32
}

/// The rows of the picture a slab reads, as they were before it was written.
#[derive(Debug)]
struct Source<'a> {
    bytes: &'a [u8],
    /// The row of the picture that `bytes` starts with.
    top: usize,
    width: usize,
    height: usize,
    stride: usize,
    layout: PixelLayout,
}

#[derive(Debug, Clone, Copy)]
struct Tile {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
}

/// The planes of one thread, row by row over a tile and its halo.
#[derive(Debug)]
struct Scratch {
    y: Vec<u16>,
    cb: Vec<u16>,
    cr: Vec<u16>,
    y1: Vec<u16>,
    h4: Vec<u16>,
    sharpened: Vec<i16>,
    cell: Vec<u16>,
    fcb: Vec<u16>,
    fcr: Vec<u16>,
    sums: Sums,
}

impl Scratch {
    fn new(across: usize, down: usize) -> Result<Self, PixelBufferError> {
        let pixels = across.saturating_mul(down);
        let cells = (across / 2).saturating_mul(down / 2);
        Ok(Self {
            y: zeroed(pixels)?,
            cb: zeroed(pixels)?,
            cr: zeroed(pixels)?,
            y1: zeroed(pixels)?,
            h4: zeroed(pixels)?,
            sharpened: zeroed(pixels)?,
            cell: zeroed(cells)?,
            fcb: zeroed(cells)?,
            fcr: zeroed(cells)?,
            sums: Sums {
                first: zeroed(pixels)?,
                second: zeroed(pixels)?,
                a: zeroed(pixels)?,
                b: zeroed(pixels)?,
                rows: zeroed(pixels)?,
                columns: zeroed(across)?,
            },
        })
    }
}

/// The working memory of [`guided`].
#[derive(Debug)]
struct Sums {
    /// The sums of the values, then `a`.
    first: Vec<u32>,
    /// The sums of the squares, then `b`.
    second: Vec<u32>,
    /// The sums of `a`.
    a: Vec<u32>,
    /// The sums of `b`.
    b: Vec<u32>,
    rows: Vec<u32>,
    columns: Vec<u32>,
}

fn zeroed<T: Clone + Default>(len: usize) -> Result<Vec<T>, PixelBufferError> {
    let mut values = Vec::new();
    values
        .try_reserve_exact(len)
        .map_err(|_| PixelBufferError::OutOfMemory {
            byte_count: i64::try_from(len.saturating_mul(size_of::<T>())).unwrap_or(i64::MAX),
        })?;
    values.resize(len, T::default());
    Ok(values)
}

/// The guided filter of `plane` (values of at most 511, a window of at most 81) with itself. `out` is set where the
/// whole window of windows lies inside the plane, `2 * radius` from its sides. Every sum fits a `u32`, and
/// `variance * 2^20` fits a `u64`.
fn guided(plane: &[u16], size: (usize, usize), filter: Guided, sums: &mut Sums, out: &mut [u16]) {
    let (width, height) = size;
    let radius = filter.radius;
    let side = 2 * radius + 1;
    let count = u32::try_from(side * side).unwrap_or(u32::MAX);
    let Sums {
        first,
        second,
        a,
        b,
        rows,
        columns,
    } = sums;
    box_sum(|i| u32::from(plane[i]), size, 0, radius, rows, columns, first);
    let square = |i: usize| u32::from(plane[i]) * u32::from(plane[i]);
    box_sum(square, size, 0, radius, rows, columns, second);
    let noise = u64::from(count) * u64::from(count) * u64::from(filter.eps);
    for y in radius..height - radius {
        let span = y * width + radius..y * width + width - radius;
        for (own, squares) in first[span.clone()].iter_mut().zip(&mut second[span]) {
            let sum = *own;
            let variance = u64::from(count * *squares - sum * sum) * 256;
            // Below 4096, as `noise` is above 0.
            let share = u32::try_from((variance << 12) / (variance + noise)).unwrap_or(0);
            *own = share;
            *squares = (4096 - share) * sum / count;
        }
    }
    box_sum(|i| first[i], size, radius, radius, rows, columns, a);
    box_sum(|i| second[i], size, radius, radius, rows, columns, b);
    for y in 2 * radius..height - 2 * radius {
        let span = y * width + 2 * radius..y * width + width - 2 * radius;
        let values = a[span.clone()].iter().zip(&b[span.clone()]).zip(&plane[span.clone()]);
        for (target, ((&a, &b), &own)) in out[span].iter_mut().zip(values) {
            let value = (a * u32::from(own) + b + count * 2048) / (count * 4096);
            *target = u16::try_from(value).unwrap_or(u16::MAX);
        }
    }
}

/// The sum of `source` over the window of side `2 * radius + 1` around every position whose window lies at least `inset`
/// inside the plane of `size`, which holds at least one such window.
fn box_sum(
    source: impl Fn(usize) -> u32,
    (width, height): (usize, usize),
    inset: usize,
    radius: usize,
    rows: &mut [u32],
    columns: &mut [u32],
    out: &mut [u32],
) {
    let first = inset + radius;
    let end_x = width - first;
    let end_y = height - first;
    for y in inset..height - inset {
        let row = y * width;
        let mut sum: u32 = (row + inset..=row + inset + 2 * radius).map(&source).sum();
        rows[row + first] = sum;
        let start = row + first + 1;
        for (offset, total) in rows[start..row + end_x].iter_mut().enumerate() {
            let at = start + offset;
            sum = sum + source(at + radius) - source(at - radius - 1);
            *total = sum;
        }
    }
    for (x, column) in columns.iter_mut().enumerate().take(end_x).skip(first) {
        *column = (inset..=inset + 2 * radius).map(|y| rows[y * width + x]).sum();
    }
    let length = end_x - first;
    for y in first..end_y {
        if y > first {
            let added = &rows[(y + radius) * width + first..][..length];
            let dropped = &rows[(y - radius - 1) * width + first..][..length];
            for ((column, add), drop) in columns[first..end_x].iter_mut().zip(added).zip(dropped) {
                *column = *column + add - drop;
            }
        }
        out[y * width + first..y * width + end_x].copy_from_slice(&columns[first..end_x]);
    }
}

/// 16 times the value of the cell plane (rows of `cells`) at pixel `(x, y)` of the planes, both at least 2: weights 3
/// to 1 between its own cell and the nearer one beside it, on each axis.
fn upsampled(plane: &[u16], cells: usize, x: usize, y: usize) -> i32 {
    let (column, row) = (x / 2, y / 2);
    let side = if x % 2 == 0 { column - 1 } else { column + 1 };
    let other = if y % 2 == 0 { row - 1 } else { row + 1 };
    let at = |column: usize, row: usize| i32::from(plane[row * cells + column]);
    9 * at(column, row) + 3 * at(side, row) + 3 * at(column, other) + at(side, other)
}

/// The colour of `pixel`, blue first, not premultiplied; a pixel with alpha 0 is taken as stored.
fn straight(layout: PixelLayout, pixel: &[u8]) -> [u8; 3] {
    let alpha = pixel[3];
    if layout == PixelLayout::Pbgra32 && alpha != 0 && alpha != 255 {
        [
            unpremultiply(pixel[0], alpha),
            unpremultiply(pixel[1], alpha),
            unpremultiply(pixel[2], alpha),
        ]
    } else {
        [pixel[0], pixel[1], pixel[2]]
    }
}

fn luma_of(blue: u8, green: u8, red: u8) -> i32 {
    (54 * i32::from(red) + 183 * i32::from(green) + 19 * i32::from(blue) + 128) >> 8
}

/// `value` is 0..=511.
fn plane_value(value: i32) -> u16 {
    u16::try_from(value).unwrap_or(0)
}

fn level(value: i32) -> u8 {
    u8::try_from(value.clamp(0, 255)).unwrap_or(u8::MAX)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn every_stage() -> DetailPlan {
        let detail = Detail {
            sharpen: 150,
            radius: 20,
            threshold: 10,
            noise_luminance: 60,
            noise_color: 80,
        };
        DetailPlan::of(&detail, RenderScale::FULL).expect("a plan")
    }

    /// Pseudo-random bytes of a linear congruential generator, the fourth byte too.
    fn noise(width: i32, height: i32) -> PixelBuffer {
        let mut buffer = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).expect("allocate");
        let mut state = 1_u32;
        for byte in buffer.bytes_mut().expect("bytes") {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            *byte = state.to_be_bytes()[0];
        }
        buffer
    }

    #[test]
    fn the_halo_covers_the_widest_stage() {
        assert_eq!(every_stage().halo, 18);
        let luma = Detail {
            noise_luminance: 100,
            ..Detail::default()
        };
        assert_eq!(DetailPlan::of(&luma, RenderScale::FULL).expect("a plan").halo, 4);
        let sharpen = Detail {
            sharpen: 50,
            ..Detail::default()
        };
        // Reach 3 at radius 1.0, rounded up to even.
        assert_eq!(DetailPlan::of(&sharpen, RenderScale::FULL).expect("a plan").halo, 4);
    }

    #[test]
    fn the_bytes_do_not_depend_on_the_bands_or_the_threads() {
        let plan = every_stage();
        let run = |band_rows: usize, threads: usize| {
            let mut buffer = noise(1200, 901);
            plan.apply_banded(&mut buffer, &CancelToken::none(), band_rows, threads)
                .expect("apply");
            buffer.bytes().expect("bytes").to_vec()
        };
        let one = run(192, 1);
        assert!(one.as_slice() != noise(1200, 901).bytes().expect("bytes"));
        for (band_rows, threads) in [(192, 6), (64, 3), (256, 2)] {
            assert!(run(band_rows, threads) == one, "{band_rows} rows, {threads} threads");
        }
    }

    #[test]
    fn a_slab_smaller_than_the_halo_still_reads_the_original_rows() {
        let run = |band_rows: usize| {
            let mut buffer = noise(70, 50);
            every_stage()
                .apply_banded(&mut buffer, &CancelToken::none(), band_rows, 1)
                .expect("apply");
            buffer.bytes().expect("bytes").to_vec()
        };

        assert!(run(2) == run(192));
    }

    #[test]
    fn a_canceled_token_leaves_the_buffer_as_it_was() {
        let cancel = CancelToken::new();
        cancel.cancel();
        let mut buffer = noise(64, 48);

        every_stage().apply(&mut buffer, &cancel).expect("apply");

        assert!(buffer.bytes().expect("bytes") == noise(64, 48).bytes().expect("bytes"));
    }
}
