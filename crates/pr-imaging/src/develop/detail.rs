//! Noise reduction and sharpening, which look at neighbouring pixels and so run over the painted buffer (Rust-only).
//!
//! A pixel is taken apart into `Y = (54R + 183G + 19B + 128) >> 8`, `Cb = B - Y` and `Cr = R - Y`. Luminance noise is a
//! guided filter of `Y`; colour noise is a guided filter of `Cb` and `Cr` on cells of 2x2 pixels, taken back to the
//! pixels bilinearly; sharpening is an unsharp mask of the filtered `Y`. All pixel arithmetic is integer and every filter
//! sees the picture with its edge pixel repeated. Every size in pixels is one of the full photo, scaled to the buffer.
//!
//! The buffer is changed in place, one slab of rows at a time: the slab and the rows around it that the filters read (the
//! halo) are first copied, then the slab is cut into bands, one per thread, and each band is worked tile by tile.
//!
//! With masks (the renderer of a look does that) the strength of luminance noise reduction and of sharpening is that of
//! each pixel's place: noise that of the middle of every window of the guided filter, sharpening that of the pixel it is
//! added to. A tile where neither has any strength and colour noise is off is not worked.

use pr_core::edit::recipe::SHARPEN_LIMIT;
use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::geometry::Positions;
use super::mask::{DetailValue, MaskStage};
use super::render::{unpremultiply, worker_count};
use super::wide::RUN_PIXELS;
use super::{Detail, RenderScale, SLIDER_LIMIT};

/// Most rows of one band. Even, as `TILE`, so that every tile starts on the grid of the colour cells.
const BAND_ROWS: usize = 192;

/// A slab is not cut into bands of fewer rows than this: each band filters its halo again.
const LEAST_BAND_ROWS: usize = 64;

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
    /// What is added to `Y`, by `16 * Y - blur + GAIN_OFFSET`, at the global amount.
    change: Vec<i16>,
    /// Below this size of `16 * Y - blur` little is added.
    threshold: f64,
}

/// What the masks change of a [`DetailPlan`]; one of `noise` and `sharpen` is set.
#[derive(Debug)]
struct Masked {
    masks: MaskStage,
    /// Where the pixels of the buffer lie in the source of the masks.
    positions: Positions,
    noise: Option<MaskedNoise>,
    /// The global sharpening amount.
    sharpen: Option<i32>,
}

#[derive(Debug)]
struct MaskedNoise {
    global: i32,
    /// The `eps` of the luminance filter at each amount of `0..=100`.
    eps: Vec<u32>,
}

/// What [`DetailPlan::apply`] needs of a [`Detail`] at one scale.
#[derive(Debug)]
pub struct DetailPlan {
    luma: Option<Guided>,
    color: Option<ColorNoise>,
    sharpen: Option<Sharpen>,
    masked: Option<Masked>,
    /// Rows and columns around a tile that its filters read; even, at least 2 and at most 18.
    halo: usize,
}

impl DetailPlan {
    /// `None` when `detail` changes nothing at `scale`.
    pub fn of(detail: &Detail, scale: RenderScale) -> Option<Self> {
        Self::build(detail, scale, None)
    }

    /// [`DetailPlan::of`] with what `masks` add to the global values by place. Only the values named in `takes` are
    /// taken from the masks; `positions` says where the pixels of the buffer lie in their source.
    pub(super) fn of_masked(
        detail: &Detail,
        scale: RenderScale,
        masks: &MaskStage,
        positions: Positions,
        takes: &[DetailValue],
    ) -> Option<Self> {
        Self::build(detail, scale, Some((masks, positions, takes)))
    }

    fn build(
        detail: &Detail,
        scale: RenderScale,
        masks: Option<(&MaskStage, Positions, &[DetailValue])>,
    ) -> Option<Self> {
        if scale.is_off() {
            return None;
        }
        let detail = detail.clamped();
        let factor = scale.factor();
        // The masks change a value: they ask for it, and there is a strength somewhere.
        let changed = |value: DetailValue, global: i32| {
            masks.is_some_and(|(masks, _, takes)| {
                takes.contains(&value) && masks.asks(value) && (global > 0 || masks.raises(value))
            })
        };
        let masked_noise = changed(DetailValue::Noise, detail.noise_luminance);
        let masked_sharpen = changed(DetailValue::Sharpness, detail.sharpen);
        let luma = if masked_noise {
            Some(Guided {
                radius: noise_radius(factor),
                eps: noise_eps(detail.noise_luminance, factor),
            })
        } else {
            luma_noise(detail.noise_luminance, factor)
        };
        let color = color_noise(detail.noise_color, factor);
        let sharpen = Sharpen::of(&detail, factor, masked_sharpen);
        let masked_sharpen = masked_sharpen && sharpen.is_some();
        let masked = masks
            .filter(|_| masked_noise || masked_sharpen)
            .map(|(masks, positions, _)| Masked {
                masks: masks.clone(),
                positions,
                noise: masked_noise.then(|| MaskedNoise {
                    global: detail.noise_luminance,
                    eps: (0..=SLIDER_LIMIT).map(|amount| noise_eps(amount, factor)).collect(),
                }),
                sharpen: masked_sharpen.then_some(detail.sharpen),
            });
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
            masked,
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
        // Slabs of nearly the same even height, so that the last one does not leave threads idle.
        let most = band_rows.saturating_mul(threads);
        let slab_rows = height.div_ceil(height.div_ceil(most)).next_multiple_of(2).min(most);
        let window_rows = slab_rows.saturating_add(2 * halo).min(height);
        let mut window = zeroed::<u8>(window_rows.saturating_mul(stride))?;
        // The original rows above the next slab, which are overwritten by then.
        let mut saved = zeroed::<u8>(halo.min(height).saturating_mul(stride))?;
        let across = TILE.min(width) + 2 * halo;
        let down = band_rows.min(height) + 2 * halo;
        let amounts = |wanted: bool| if wanted { across.saturating_mul(down) } else { 0 };
        let noise_amounts = amounts(self.masked.as_ref().is_some_and(|masked| masked.noise.is_some()));
        let sharpen_amounts = amounts(self.masked.as_ref().is_some_and(|masked| masked.sharpen.is_some()));
        let mut scratches = Vec::new();
        for _ in 0..threads.min(height.div_ceil(band_rows.min(LEAST_BAND_ROWS))) {
            scratches.push(Scratch::new(across, down, [noise_amounts, sharpen_amounts])?);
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
            let rows = (y1 - y0)
                .div_ceil(threads)
                .next_multiple_of(2)
                .max(band_rows.min(LEAST_BAND_ROWS));
            let mut bands = slab
                .chunks_mut(rows.saturating_mul(stride))
                .enumerate()
                .zip(scratches.iter_mut());
            std::thread::scope(|scope| {
                // This thread takes the first band.
                let first = bands.next();
                for ((index, band), scratch) in bands {
                    scope.spawn(move || self.band(source, y0 + index * rows, band, scratch, cancel));
                }
                if let Some(((index, band), scratch)) = first {
                    self.band(source, y0 + index * rows, band, scratch, cancel);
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
            if let Some(masked) = &self.masked {
                self.place(masked, source, tile, scratch);
                if self.idle(masked, tile, scratch) {
                    continue;
                }
            }
            self.load(source, tile, scratch);
            self.filter(tile, scratch);
            self.write(source, tile, scratch, band);
        }
    }

    /// The amounts of the masks at the pixels of `tile`: of noise also over its halo, the edge of the picture repeated.
    fn place(&self, masked: &Masked, source: &Source<'_>, tile: Tile, scratch: &mut Scratch) {
        let halo = self.halo;
        let across = tile.width + 2 * halo;
        if let Some(noise) = &masked.noise {
            let inside = halo.saturating_sub(tile.left)..across.min(source.width + halo - tile.left);
            let first = tile.left.saturating_sub(halo);
            for row in 0..tile.height + 2 * halo {
                let y = (tile.top + row).saturating_sub(halo).min(source.height - 1);
                let line = &mut scratch.noise_amounts[row * across..(row + 1) * across];
                masked.row(
                    DetailValue::Noise,
                    noise.global,
                    SLIDER_LIMIT,
                    (first, y),
                    &mut line[inside.clone()],
                );
                let (left, right) = (line[inside.start], line[inside.end - 1]);
                line[..inside.start].fill(left);
                line[inside.end..].fill(right);
            }
        }
        if let Some(global) = masked.sharpen {
            for row in 0..tile.height {
                let at = (halo + row) * across + halo;
                masked.row(
                    DetailValue::Sharpness,
                    global,
                    SHARPEN_LIMIT,
                    (tile.left, tile.top + row),
                    &mut scratch.sharpen_amounts[at..at + tile.width],
                );
            }
        }
    }

    /// No pixel of `tile` can change.
    fn idle(&self, masked: &Masked, tile: Tile, scratch: &Scratch) -> bool {
        let halo = self.halo;
        let across = tile.width + 2 * halo;
        let none = |amounts: &[u8]| amounts.iter().all(|&amount| amount == 0);
        let noise = match &masked.noise {
            Some(_) => none(&scratch.noise_amounts[..across * (tile.height + 2 * halo)]),
            None => self.luma.is_none(),
        };
        let sharpen = match masked.sharpen {
            Some(_) => (halo..halo + tile.height)
                .all(|row| none(&scratch.sharpen_amounts[row * across + halo..][..tile.width])),
            None => self.sharpen.is_none(),
        };
        self.color.is_none() && noise && sharpen
    }

    /// `Y`, `Cb + 256` and `Cr + 256` of `tile` and its halo.
    fn load(&self, source: &Source<'_>, tile: Tile, scratch: &mut Scratch) {
        let halo = self.halo;
        let across = tile.width + 2 * halo;
        // The columns `inside` are pixels of the picture; the others repeat its edge.
        let inside = halo.saturating_sub(tile.left)..across.min(source.width + halo - tile.left);
        let first = tile.left.saturating_sub(halo);
        for row in 0..tile.height + 2 * halo {
            let y = (tile.top + row).saturating_sub(halo).min(source.height - 1);
            let from = &source.bytes[(y - source.top) * source.stride..][..source.stride];
            let mut pixels = &from[first * PIXEL..][..inside.len() * PIXEL];
            if source.layout == PixelLayout::Pbgra32 && any_translucent(pixels) {
                let straightened = &mut scratch.straight[..pixels.len()];
                for (to, from) in straightened.chunks_exact_mut(PIXEL).zip(pixels.chunks_exact(PIXEL)) {
                    to[..3].copy_from_slice(&straight(source.layout, from));
                }
                pixels = straightened;
            }
            let at = row * across..(row + 1) * across;
            let (luma, cb, cr) = (
                &mut scratch.y[at.clone()],
                &mut scratch.cb[at.clone()],
                &mut scratch.cr[at],
            );
            split(
                pixels,
                &mut luma[inside.clone()],
                &mut cb[inside.clone()],
                &mut cr[inside.clone()],
            );
            for plane in [luma, cb, cr] {
                let (left, right) = (plane[inside.start], plane[inside.end - 1]);
                plane[..inside.start].fill(left);
                plane[inside.end..].fill(right);
            }
        }
    }

    /// The filtered `Y`, what sharpening adds to it and the filtered colour cells of the loaded planes.
    fn filter(&self, tile: Tile, scratch: &mut Scratch) {
        let halo = self.halo;
        let across = tile.width + 2 * halo;
        let down = tile.height + 2 * halo;
        let size = (across, down);
        let masked_noise = self.masked.as_ref().and_then(|masked| masked.noise.as_ref());
        match (self.luma, masked_noise) {
            (Some(filter), Some(noise)) => {
                let amounts = &scratch.noise_amounts;
                let eps = |at: usize| noise.eps.get(usize::from(amounts[at])).copied().unwrap_or(0);
                guided_by(&scratch.y, size, filter.radius, eps, &mut scratch.sums, &mut scratch.y1);
            }
            (Some(filter), None) => guided(&scratch.y, size, filter, &mut scratch.sums, &mut scratch.y1),
            (None, _) => scratch.y1[..across * down].copy_from_slice(&scratch.y[..across * down]),
        }
        if let Some(sharpen) = &self.sharpen {
            let masked = self.masked.as_ref().is_some_and(|masked| masked.sharpen.is_some());
            sharpen.run(tile, halo, masked, scratch);
        }
        if let Some(color) = self.color {
            let cells = (across / 2, down / 2);
            for (plane, filtered) in [(&scratch.cb, &mut scratch.fcb), (&scratch.cr, &mut scratch.fcr)] {
                for (row, target) in scratch.cell.chunks_exact_mut(cells.0).take(cells.1).enumerate() {
                    let top = &plane[2 * row * across..][..2 * cells.0];
                    let bottom = &plane[(2 * row + 1) * across..][..2 * cells.0];
                    for ((value, top), bottom) in target.iter_mut().zip(top.chunks_exact(2)).zip(bottom.chunks_exact(2))
                    {
                        // Four values of 1..=511.
                        *value = (top[0] + top[1] + bottom[0] + bottom[1] + 2) >> 2;
                    }
                }
                guided(&scratch.cell, cells, color.filter, &mut scratch.sums, filtered);
            }
        }
    }

    /// Writes the pixels of `tile` over `band`, which still holds their original values.
    fn write(&self, source: &Source<'_>, tile: Tile, scratch: &mut Scratch, band: &mut [u8]) {
        let halo = self.halo;
        let across = tile.width + 2 * halo;
        let width = tile.width;
        for row in 0..tile.height {
            let y = halo + row;
            let at = y * across + halo..y * across + halo + width;
            // What is added to `Y`, to `Cb` and to `Cr` of each pixel.
            let luma = &mut scratch.luma[..width];
            for ((value, &new), &old) in luma.iter_mut().zip(&scratch.y1[at.clone()]).zip(&scratch.y[at.clone()]) {
                *value = new as i16 - old as i16;
            }
            if self.sharpen.is_some() {
                for (value, &added) in luma.iter_mut().zip(&scratch.sharpened[at.clone()]) {
                    *value += added;
                }
            }
            let delta = &mut scratch.delta[..width * PIXEL];
            if let Some(color) = self.color {
                let cells = across / 2;
                let strength = color.strength;
                for (filtered, own, change) in [
                    (&scratch.fcb, &scratch.cb, &mut scratch.blue),
                    (&scratch.fcr, &scratch.cr, &mut scratch.red),
                ] {
                    upsample(
                        filtered,
                        cells,
                        (halo, y),
                        &mut scratch.blend,
                        &mut change[..width.next_multiple_of(2)],
                    );
                    for (value, &own) in change[..width].iter_mut().zip(&own[at.clone()]) {
                        let taken = i32::from(*value) - 16 * i32::from(own);
                        // At most 511 either way.
                        *value = ((taken * strength + 2048) >> 12) as i16;
                    }
                }
                let changes = luma.iter().zip(&scratch.blue[..width]).zip(&scratch.red[..width]);
                for (target, ((&luma, &cb), &cr)) in delta.chunks_exact_mut(PIXEL).zip(changes) {
                    // The change of green that keeps the change of `Y` at `luma`, rounded half away from zero.
                    let rest = 54 * i32::from(cr) + 19 * i32::from(cb);
                    // Below 37_500, as `cb` and `cr` are at most 511 either way.
                    let size = ((rest.unsigned_abs() as u16 + 91) / 183) as i16;
                    let green = if rest < 0 { size } else { -size };
                    target.copy_from_slice(&[luma + cb, luma + green, luma + cr, 0]);
                }
            } else {
                for (target, &luma) in delta.chunks_exact_mut(PIXEL).zip(luma.iter()) {
                    target.copy_from_slice(&[luma, luma, luma, 0]);
                }
            }
            let target = &mut band[row * source.stride + tile.left * PIXEL..][..width * PIXEL];
            if source.layout == PixelLayout::Pbgra32 {
                for (delta, pixel) in delta.chunks_exact_mut(PIXEL).zip(target.chunks_exact(PIXEL)) {
                    let keep = i16::from(pixel[3] == 255);
                    for value in delta {
                        *value *= keep;
                    }
                }
            }
            for (byte, &delta) in target.iter_mut().zip(delta.iter()) {
                // The cast is of 0..=255.
                *byte = (i16::from(*byte) + delta).clamp(0, 255) as u8;
            }
        }
    }
}

impl Masked {
    /// The amounts of `value` at the pixels of row `y` of the buffer from column `first` on, as many as `out` holds.
    fn row(&self, value: DetailValue, global: i32, max: i32, (first, y): (usize, usize), out: &mut [u8]) {
        let run = self.positions.run(0, y);
        let (mut across, mut down) = ([0.0; RUN_PIXELS], [0.0; RUN_PIXELS]);
        let mut amounts = [0; RUN_PIXELS];
        for (part, out) in out.chunks_mut(RUN_PIXELS).enumerate() {
            let count = out.len();
            run.fill(first + part * RUN_PIXELS, &mut across[..count], &mut down[..count]);
            let positions = (&across[..count], &down[..count]);
            self.masks
                .amounts(value, global, positions, (0, max), &mut amounts[..count]);
            for (out, &amount) in out.iter_mut().zip(&amounts) {
                // In `0..=max`, at most 150.
                *out = u8::try_from(amount).unwrap_or(0);
            }
        }
    }
}

/// What sharpening at `amount` percent adds to `Y` where `16 * Y - blur` is `difference`.
fn sharpen_step(amount: i32, difference: i32, threshold: f64) -> i16 {
    let d4 = f64::from(difference);
    let gate = if threshold > 0.0 {
        d4 * d4 / (d4 * d4 + threshold * threshold)
    } else {
        1.0
    };
    // At most 1.5 * 4080 either way.
    let gain = (f64::from(amount) / 100.0 * d4 * gate).round() as i32;
    let step = gain.signum() * ((gain.abs() + 8) >> 4);
    i16::try_from(step.clamp(-64, 64)).unwrap_or(0)
}

impl Sharpen {
    /// `masked`: masks add to the amount, so there is a plan also where the global one is 0.
    fn of(detail: &Detail, factor: f64, masked: bool) -> Option<Self> {
        let sigma = f64::from(10 + detail.radius) / 10.0 * factor;
        if (detail.sharpen <= 0 && !masked) || sigma < 0.2 {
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
            .map(|difference| sharpen_step(detail.sharpen, difference, threshold))
            .collect();
        Some(Self {
            weights,
            change,
            threshold,
        })
    }

    /// Fills `scratch.sharpened` for the pixels of `tile` from `scratch.y1`. `masked`: by the amounts of
    /// `scratch.sharpen_amounts`.
    fn run(&self, tile: Tile, halo: usize, masked: bool, scratch: &mut Scratch) {
        let across = tile.width + 2 * halo;
        let reach = self.weights.len().saturating_sub(1);
        let width = tile.width;
        let sum = &mut scratch.sums.values[..width];
        for row in halo - reach..halo + tile.height + reach {
            let at = row * across + halo;
            self.blur(&scratch.y1, at, 1, sum);
            for (value, &sum) in scratch.h4[at..at + width].iter_mut().zip(sum.iter()) {
                // At most 16 * 511.
                *value = ((sum + 128) >> 8) as u16;
            }
        }
        for row in halo..halo + tile.height {
            let at = row * across + halo;
            self.blur(&scratch.h4, at, across, sum);
            let target = scratch.sharpened[at..at + width].iter_mut();
            let pairs = target.zip(sum.iter()).zip(&scratch.y1[at..at + width]);
            // Both are 0..=4080.
            let difference = |sum: u32, own: u16| 16 * i32::from(own) - ((sum + 2048) >> 12) as i32;
            if masked {
                let amounts = &scratch.sharpen_amounts[at..at + width];
                for (((target, &sum), &own), &amount) in pairs.zip(amounts) {
                    *target = sharpen_step(i32::from(amount), difference(sum, own), self.threshold);
                }
            } else {
                for ((target, &sum), &own) in pairs {
                    let index = usize::try_from(difference(sum, own) + GAIN_OFFSET).unwrap_or(0);
                    *target = self.change.get(index).copied().unwrap_or(0);
                }
            }
        }
    }

    /// The kernel over the values `step` apart around each of the `sum.len()` values from `at` on.
    fn blur(&self, plane: &[u16], at: usize, step: usize, sum: &mut [u32]) {
        let length = sum.len();
        let row = |start: usize| &plane[start..start + length];
        let weight = self.weights.first().copied().unwrap_or(0);
        for (sum, &value) in sum.iter_mut().zip(row(at)) {
            *sum = weight * u32::from(value);
        }
        for (distance, &weight) in self.weights.iter().enumerate().skip(1) {
            let pairs = row(at - distance * step).iter().zip(row(at + distance * step));
            for (sum, (&before, &after)) in sum.iter_mut().zip(pairs) {
                // Two values of at most 4080.
                *sum += weight * u32::from(before + after);
            }
        }
    }
}

fn luma_noise(strength: i32, factor: f64) -> Option<Guided> {
    if strength <= 0 {
        return None;
    }
    let eps = noise_eps(strength, factor);
    let radius = noise_radius(factor);
    (eps >= 1).then_some(Guided { radius, eps })
}

fn noise_eps(strength: i32, factor: f64) -> u32 {
    rounded((0.16 * f64::from(strength) * factor).powi(2) * 256.0)
}

fn noise_radius(factor: f64) -> usize {
    usize::try_from(rounded(2.0 * factor)).unwrap_or(1).max(1)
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

/// The planes of one thread, row by row over a tile and its halo, and its working rows.
#[derive(Debug)]
struct Scratch {
    y: Vec<u16>,
    cb: Vec<u16>,
    cr: Vec<u16>,
    y1: Vec<u16>,
    h4: Vec<u16>,
    sharpened: Vec<i16>,
    /// The amounts of the masks, laid out as `y`; empty without them.
    noise_amounts: Vec<u8>,
    sharpen_amounts: Vec<u8>,
    cell: Vec<u16>,
    fcb: Vec<u16>,
    fcr: Vec<u16>,
    sums: Sums,
    /// A row of pixels without their alpha.
    straight: Vec<u8>,
    /// A row of cells between two rows of them, times 4.
    blend: Vec<u16>,
    /// What one row of the tile changes: `Y`, `Cb`, `Cr`, and then the four bytes of each pixel.
    luma: Vec<i16>,
    blue: Vec<i16>,
    red: Vec<i16>,
    delta: Vec<i16>,
}

impl Scratch {
    fn new(across: usize, down: usize, [noise, sharpen]: [usize; 2]) -> Result<Self, PixelBufferError> {
        let pixels = across.saturating_mul(down);
        let cells = (across / 2).saturating_mul(down / 2);
        Ok(Self {
            y: zeroed(pixels)?,
            cb: zeroed(pixels)?,
            cr: zeroed(pixels)?,
            y1: zeroed(pixels)?,
            h4: zeroed(pixels)?,
            sharpened: zeroed(pixels)?,
            noise_amounts: zeroed(noise)?,
            sharpen_amounts: zeroed(sharpen)?,
            cell: zeroed(cells)?,
            fcb: zeroed(cells)?,
            fcr: zeroed(cells)?,
            sums: Sums {
                a: zeroed(pixels)?,
                b: zeroed(pixels)?,
                columns: zeroed(across)?,
                squares: zeroed(across)?,
                values: zeroed(across)?,
                windows: zeroed(across)?,
            },
            straight: zeroed(across.saturating_mul(PIXEL))?,
            blend: zeroed(across / 2)?,
            luma: zeroed(across)?,
            blue: zeroed(across)?,
            red: zeroed(across)?,
            delta: zeroed(across.saturating_mul(PIXEL))?,
        })
    }
}

/// The working memory of [`guided`].
#[derive(Debug)]
struct Sums {
    a: Vec<u32>,
    b: Vec<u32>,
    /// The sums down the columns of a window, of the values or of `a`.
    columns: Vec<u32>,
    /// The same of the squares or of `b`.
    squares: Vec<u32>,
    /// The sums over the whole windows of one row, of the values or of `a`; also the blur of sharpening.
    values: Vec<u32>,
    /// The same of the squares or of `b`.
    windows: Vec<u32>,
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
/// whole window of windows lies inside the plane, `2 * radius` from its sides. Every sum fits a `u32`.
fn guided(plane: &[u16], size: (usize, usize), filter: Guided, sums: &mut Sums, out: &mut [u16]) {
    guided_by(plane, size, filter.radius, |_| filter.eps, sums, out);
}

/// [`guided`] with the `eps` of each window given by the place of its middle in the plane.
fn guided_by(
    plane: &[u16],
    size: (usize, usize),
    radius: usize,
    eps: impl Fn(usize) -> u32,
    sums: &mut Sums,
    out: &mut [u16],
) {
    // A radius is 1..=4; a side known to the compiler turns the divisions by the size of a window into multiplications.
    match radius {
        1 => guided_of::<3>(plane, size, eps, sums, out),
        2 => guided_of::<5>(plane, size, eps, sums, out),
        3 => guided_of::<7>(plane, size, eps, sums, out),
        _ => guided_of::<9>(plane, size, eps, sums, out),
    }
}

/// [`guided_by`] with windows of side `SIDE`.
fn guided_of<const SIDE: usize>(
    plane: &[u16],
    (width, height): (usize, usize),
    eps: impl Fn(usize) -> u32,
    sums: &mut Sums,
    out: &mut [u16],
) {
    let radius = SIDE / 2;
    let count = (SIDE * SIDE) as u32;
    let squared = u64::from(count) * u64::from(count);
    let Sums {
        a,
        b,
        columns,
        squares,
        values,
        windows,
    } = sums;
    let (columns, squares) = (&mut columns[..width], &mut squares[..width]);

    // `a` and `b` of every window of the plane.
    let line = |y: usize| &plane[y * width..][..width];
    columns.fill(0);
    squares.fill(0);
    for y in 0..SIDE - 1 {
        for ((column, square), &value) in columns.iter_mut().zip(&mut *squares).zip(line(y)) {
            *column += u32::from(value);
            *square += u32::from(value) * u32::from(value);
        }
    }
    let length = width - 2 * radius;
    for y in radius..height - radius {
        for ((column, square), &value) in columns.iter_mut().zip(&mut *squares).zip(line(y + radius)) {
            *column += u32::from(value);
            *square += u32::from(value) * u32::from(value);
        }
        let (values, windows) = (&mut values[..length], &mut windows[..length]);
        window_sums::<SIDE>(columns, values);
        window_sums::<SIDE>(squares, windows);
        let first = y * width + radius;
        let at = first..first + length;
        let targets = a[at.clone()].iter_mut().zip(&mut b[at.clone()]);
        for (((a, b), (&sum, &square)), middle) in targets.zip(values.iter().zip(windows.iter())).zip(at) {
            let noise = (squared * u64::from(eps(middle))) as f64;
            // At most 81 * 81 * 511 * 511, which fits an `i32`.
            let variance = f64::from((count * square - sum * sum) as i32);
            // floor(variance * 2^20 / (variance * 256 + noise)): below 4096 where `noise` is above 0, and where it is 0
            // exactly 4096, or 0 (from 0 / 0) for a flat window, both of which leave the pixel as it is. Both sides are
            // exact, and the quotient is too far from the next integer for the rounding of the division to reach it.
            let share = (variance * 1_048_576.0 / (variance * 256.0 + noise)) as i32;
            *a = share as u32;
            *b = (4096 - share as u32) * sum / count;
        }
        for ((column, square), &value) in columns.iter_mut().zip(&mut *squares).zip(line(y - radius)) {
            *column -= u32::from(value);
            *square -= u32::from(value) * u32::from(value);
        }
    }

    // The means of `a` and `b` over the windows around each pixel.
    let span = |y: usize| y * width + radius..y * width + width - radius;
    columns.fill(0);
    squares.fill(0);
    let (columns, squares) = (&mut columns[..length], &mut squares[..length]);
    for y in radius..radius + SIDE - 1 {
        add(columns, &a[span(y)]);
        add(squares, &b[span(y)]);
    }
    let length = width - 4 * radius;
    for y in 2 * radius..height - 2 * radius {
        add(columns, &a[span(y + radius)]);
        add(squares, &b[span(y + radius)]);
        let (values, windows) = (&mut values[..length], &mut windows[..length]);
        window_sums::<SIDE>(columns, values);
        window_sums::<SIDE>(squares, windows);
        let at = y * width + 2 * radius..y * width + 2 * radius + length;
        let sums = values.iter().zip(windows.iter()).zip(&plane[at.clone()]);
        for (target, ((&a, &b), &own)) in out[at].iter_mut().zip(sums) {
            // At most 511.
            *target = (((a * u32::from(own) + b + count * 2048) >> 12) / count) as u16;
        }
        remove(columns, &a[span(y - radius)]);
        remove(squares, &b[span(y - radius)]);
    }
}

fn add(sums: &mut [u32], values: &[u32]) {
    for (sum, &value) in sums.iter_mut().zip(values) {
        *sum += value;
    }
}

fn remove(sums: &mut [u32], values: &[u32]) {
    for (sum, &value) in sums.iter_mut().zip(values) {
        *sum -= value;
    }
}

/// `out[i]` is the sum of the `SIDE` values of `columns` from `i` on.
fn window_sums<const SIDE: usize>(columns: &[u32], out: &mut [u32]) {
    let length = out.len();
    out.copy_from_slice(&columns[..length]);
    for offset in 1..SIDE {
        add(out, &columns[offset..offset + length]);
    }
}

/// Whether `pixels` hold an alpha other than 0 and 255.
fn any_translucent(pixels: &[u8]) -> bool {
    pixels
        .chunks_exact(PIXEL)
        .fold(false, |any, pixel| any | (pixel[3].wrapping_sub(1) < 254))
}

/// `Y`, `Cb + 256` and `Cr + 256` of the pixels, blue first.
fn split(pixels: &[u8], luma: &mut [u16], cb: &mut [u16], cr: &mut [u16]) {
    let targets = luma.iter_mut().zip(cb).zip(cr);
    for (pixel, ((luma, cb), cr)) in pixels.chunks_exact(PIXEL).zip(targets) {
        let word = u32::from_le_bytes([pixel[0], pixel[1], pixel[2], pixel[3]]);
        let [blue, green, red] = [word & 255, (word >> 8) & 255, (word >> 16) & 255].map(|value| value as u16);
        // At most 255 * 256 + 128.
        *luma = (54 * red + 183 * green + 19 * blue + 128) >> 8;
        *cb = blue + 256 - *luma;
        *cr = red + 256 - *luma;
    }
}

/// 16 times the values of the cell plane (rows of `cells`) at the pixels of row `y` of the planes, `out.len()` of them
/// from the even column `left` on: weights 3 to 1 between the own cell and the nearer one beside it, on each axis.
/// `left` and `y` are at least 2, `out.len()` is even.
fn upsample(plane: &[u16], cells: usize, (left, y): (usize, usize), blend: &mut [u16], out: &mut [i16]) {
    let row = y / 2;
    let other = if y % 2 == 0 { row - 1 } else { row + 1 };
    // The cells of the pixels and one more at each side.
    let start = left / 2 - 1;
    let blend = &mut blend[..out.len() / 2 + 2];
    let own = &plane[row * cells + start..][..blend.len()];
    let next = &plane[other * cells + start..][..blend.len()];
    for ((value, &own), &next) in blend.iter_mut().zip(own).zip(next) {
        *value = 3 * own + next;
    }
    let beside = blend.iter().zip(&blend[1..]).zip(&blend[2..]);
    for (pair, ((&before, &own), &after)) in out.chunks_exact_mut(2).zip(beside) {
        // At most 16 * 511.
        pair[0] = (3 * own + before) as i16;
        pair[1] = (3 * own + after) as i16;
    }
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
