//! Applies a [`ToneLut`] to a [`PixelBuffer`] (Rust-only, `docs/LIGHTROOM-PLAN.md` E2). Pure: the source is never changed.
//!
//! `Bgr32`: the fourth byte is copied. `Pbgra32`: a pixel with alpha 0 or 255 is handled directly; any other alpha is
//! un-premultiplied, mapped through the tables and premultiplied again, so the colour never exceeds the alpha, which is copied.
//! Big images are split into bands of rows and worked on by several threads.

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::ToneRecipe;
use super::lut::ToneLut;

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

/// A new buffer holding `src` mapped through `lut`, even when `lut` is the identity.
pub fn render_with_lut(src: &PixelBuffer, lut: &ToneLut) -> Result<PixelBuffer, PixelBufferError> {
    let source = src.bytes()?;
    let mut dst = PixelBuffer::allocate(src.width(), src.height(), src.layout())?;
    let layout = src.layout();
    let pixels = i64::from(src.width()) * i64::from(src.height());
    let target = dst.bytes_mut()?;
    let stride = usize::try_from(src.stride()).unwrap_or(0);
    let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let threads = worker_count(pixels, stride, available);
    if threads <= 1 {
        tone_rows(layout, lut, source, target);
    } else {
        let rows = usize::try_from(src.height()).unwrap_or(1);
        let band = stride.saturating_mul(rows.div_ceil(threads).max(1));
        std::thread::scope(|scope| {
            for (from, to) in source.chunks(band).zip(target.chunks_mut(band)) {
                scope.spawn(move || tone_rows(layout, lut, from, to));
            }
        });
    }
    Ok(dst)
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
