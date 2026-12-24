//! Applies a [`ToneLut`] and a crop to a [`PixelBuffer`] (Rust-only, `docs/LIGHTROOM-PLAN.md` E2 and E7). Pure: the source is
//! never changed. The crop is taken from the upright image and copied or toned in the same pass, so only one new buffer is made.
//!
//! `Bgr32`: the fourth byte is copied. `Pbgra32`: a pixel with alpha 0 or 255 is handled directly; any other alpha is
//! un-premultiplied, mapped through the tables and premultiplied again, so the colour never exceeds the alpha, which is copied.
//! Big images are split into bands of rows and worked on by several threads.

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::lut::ToneLut;
use super::{CropRecipe, CropRect, Look, ToneRecipe};

/// An image of at least this many pixels is split between threads.
pub const PARALLEL_MIN_PIXELS: i64 = 1 << 20;

/// Most threads used for one image.
pub const MAX_THREADS: usize = 8;

/// A new buffer holding `src` adjusted by `recipe`, or `None` when the recipe changes nothing (the caller keeps using `src`:
/// no copy, same object). `Err` only for a disposed source or when the new buffer cannot be allocated.
pub fn render_tone(src: &PixelBuffer, recipe: &ToneRecipe) -> Result<Option<PixelBuffer>, PixelBufferError> {
    let lut = ToneLut::from_recipe(recipe);
    if lut.is_identity() {
        return Ok(None);
    }
    render_with_lut(src, &lut).map(Some)
}

/// Only the crop: a new buffer holding the pixels `crop` keeps of `src`, or `None` when it keeps the whole image (the caller keeps
/// using `src`). `src` must already be upright. `Err` as [`render_tone`].
pub fn render_crop(src: &PixelBuffer, crop: &CropRecipe) -> Result<Option<PixelBuffer>, PixelBufferError> {
    render_edit(src, &ToneRecipe::default(), Some(crop))
}

/// Everything a [`Look`] does, the one entry point of the screen and the export. `None` when nothing changes. `src` must
/// already be upright. `Err` as [`render_tone`].
pub fn render_look(src: &PixelBuffer, look: &Look) -> Result<Option<PixelBuffer>, PixelBufferError> {
    render_edit(src, &look.tone, look.crop.as_ref())
}

/// Crop, then tone, in one pass with one allocation. `None` when nothing changes. `src` must already be upright. `Err` as
/// [`render_tone`].
pub fn render_edit(
    src: &PixelBuffer,
    tone: &ToneRecipe,
    crop: Option<&CropRecipe>,
) -> Result<Option<PixelBuffer>, PixelBufferError> {
    let table = ToneLut::from_recipe(tone);
    let full = whole(src);
    let rect = crop.map_or(full, |crop| crop.rect(src.width(), src.height()));
    let lut = (!table.is_identity()).then_some(&table);
    if lut.is_none() && rect == full {
        return Ok(None);
    }
    render_region(src, rect, lut).map(Some)
}

/// A new buffer holding `src` mapped through `lut`, even when `lut` is the identity.
pub fn render_with_lut(src: &PixelBuffer, lut: &ToneLut) -> Result<PixelBuffer, PixelBufferError> {
    render_region(src, whole(src), Some(lut))
}

fn whole(src: &PixelBuffer) -> CropRect {
    CropRect {
        x: 0,
        y: 0,
        width: src.width(),
        height: src.height(),
    }
}

/// A new `rect.width` x `rect.height` buffer of the pixels of `rect` (inside `src`), mapped through `lut` if there is one.
fn render_region(src: &PixelBuffer, rect: CropRect, lut: Option<&ToneLut>) -> Result<PixelBuffer, PixelBufferError> {
    let source = src.bytes()?;
    let layout = src.layout();
    let mut dst = PixelBuffer::allocate(rect.width, rect.height, layout)?;
    let src_stride = usize::try_from(src.stride()).unwrap_or(0);
    let stride = usize::try_from(dst.stride()).unwrap_or(0);
    // Byte position of the rectangle: `left` inside each source row, `top` before the first row.
    let left = usize::try_from(rect.x)
        .unwrap_or(0)
        .saturating_mul(BYTES_PER_PIXEL as usize);
    let top = usize::try_from(rect.y).unwrap_or(0).saturating_mul(src_stride);
    let source = source.get(top..).unwrap_or(&[]);
    let pixels = i64::from(rect.width) * i64::from(rect.height);
    let target = dst.bytes_mut()?;
    let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let threads = worker_count(pixels, stride, available);
    if threads <= 1 {
        region_rows(layout, lut, source, src_stride, left, target, stride);
    } else {
        let rows = usize::try_from(rect.height).unwrap_or(1);
        let band_rows = rows.div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            for (index, to) in target.chunks_mut(stride.saturating_mul(band_rows)).enumerate() {
                let start = index.saturating_mul(band_rows).saturating_mul(src_stride);
                let from = source.get(start..).unwrap_or(&[]);
                scope.spawn(move || region_rows(layout, lut, from, src_stride, left, to, stride));
            }
        });
    }
    Ok(dst)
}

/// Fills every row of `target` from the next row of `source`, starting `left` bytes into it.
fn region_rows(
    layout: PixelLayout,
    lut: Option<&ToneLut>,
    source: &[u8],
    src_stride: usize,
    left: usize,
    target: &mut [u8],
    stride: usize,
) {
    // `chunks_exact(0)` panics.
    if src_stride == 0 || stride == 0 {
        return;
    }
    for (from, to) in source.chunks_exact(src_stride).zip(target.chunks_exact_mut(stride)) {
        let Some(from) = from.get(left..left.saturating_add(to.len())) else {
            return;
        };
        match lut {
            Some(lut) => tone_rows(layout, lut, from, to),
            None => to.copy_from_slice(from),
        }
    }
}

/// Threads for an image of `pixels` pixels whose rows are `stride` bytes, on a machine with `available` hardware threads: 1 below
/// [`PARALLEL_MIN_PIXELS`] or without a stride, else `available` limited to `1..=`[`MAX_THREADS`].
pub fn worker_count(pixels: i64, stride: usize, available: usize) -> usize {
    if pixels >= PARALLEL_MIN_PIXELS && stride > 0 {
        available.clamp(1, MAX_THREADS)
    } else {
        1
    }
}

fn tone_rows(layout: PixelLayout, lut: &ToneLut, source: &[u8], target: &mut [u8]) {
    let pixels = source
        .chunks_exact(BYTES_PER_PIXEL as usize)
        .zip(target.chunks_exact_mut(BYTES_PER_PIXEL as usize));
    match layout {
        PixelLayout::Bgr32 => {
            for (from, to) in pixels {
                to[0] = lut.blue[usize::from(from[0])];
                to[1] = lut.green[usize::from(from[1])];
                to[2] = lut.red[usize::from(from[2])];
                to[3] = from[3];
            }
        }
        PixelLayout::Pbgra32 => {
            for (from, to) in pixels {
                tone_premultiplied(lut, from, to);
            }
        }
    }
}

fn tone_premultiplied(lut: &ToneLut, from: &[u8], to: &mut [u8]) {
    let alpha = from[3];
    to[3] = alpha;
    match alpha {
        0 => {
            to[0] = from[0];
            to[1] = from[1];
            to[2] = from[2];
        }
        255 => {
            to[0] = lut.blue[usize::from(from[0])];
            to[1] = lut.green[usize::from(from[1])];
            to[2] = lut.red[usize::from(from[2])];
        }
        _ => {
            to[0] = premultiply(lut.blue[usize::from(unpremultiply(from[0], alpha))], alpha);
            to[1] = premultiply(lut.green[usize::from(unpremultiply(from[1], alpha))], alpha);
            to[2] = premultiply(lut.red[usize::from(unpremultiply(from[2], alpha))], alpha);
        }
    }
}

/// `min(255, round(colour * 255 / alpha))` for `alpha` in `1..=254` (`alpha` 0 is never passed: such a pixel is copied).
pub fn unpremultiply(colour: u8, alpha: u8) -> u8 {
    let alpha = u32::from(alpha);
    let value = (u32::from(colour) * 255 + alpha / 2) / alpha;
    u8::try_from(value.min(255)).unwrap_or(u8::MAX)
}

/// `round(colour * alpha / 255)`; never above `alpha`.
pub fn premultiply(colour: u8, alpha: u8) -> u8 {
    let value = (u32::from(colour) * u32::from(alpha) + 127) / 255;
    u8::try_from(value).unwrap_or(alpha)
}
