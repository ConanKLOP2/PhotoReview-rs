//! Applies a [`Look`] to a [`PixelBuffer`] (Rust-only, `docs/LIGHTROOM-PLAN.md` E2 and E7). Pure: a borrowed or shared
//! source is never changed; only [`render_look_owned`] may paint over a picture that nothing else holds. The crop is
//! taken from the upright image and copied or painted in the same pass, so at most one new buffer is made; a straightened
//! or turned picture is painted run by run as it is shaped, by the same threads.
//!
//! Every stage that paints gets the pixel's position in the result. A detail stage needs the neighbours of a pixel, so it
//! runs over the finished buffer, and the vignette then follows it in one more pass.
//!
//! `Bgr32`: the fourth byte is copied. `Pbgra32`: a pixel with alpha 0 or 255 is handled directly; any other alpha is
//! un-premultiplied, mapped through the tables and premultiplied again, so the colour never exceeds the alpha, which is copied.
//! Big images are split into bands of rows, which several threads take one after another.

use std::fmt;
use std::sync::{Arc, Mutex, PoisonError};

use pr_core::sync::CancelToken;

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError, PixelLayout};

use super::color::ColorTable;
use super::detail::DetailPlan;
use super::lut::ToneLut;
use super::mix::MixTable;
use super::vignette::VignetteMap;
use super::{CropRecipe, CropRect, Geometry, Look, RenderScale, ToneRecipe, geometry};

/// An image of at least this many pixels is split between threads.
pub const PARALLEL_MIN_PIXELS: i64 = 1 << 20;

/// Most threads used for one image.
pub const MAX_THREADS: usize = 16;

/// Bands per thread: a thread that is slowed down takes fewer of them.
const BANDS_PER_THREAD: usize = 4;

/// What is done to every pixel by itself: the tone tables, the mix, the colour, then the vignette.
#[derive(Clone, Copy)]
struct Painter<'a> {
    lut: &'a ToneLut,
    mix: Option<&'a MixTable>,
    color: Option<&'a ColorTable>,
    vignette: Option<&'a VignetteMap>,
}

/// Why [`render_look_cancellable`] gave no picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LookError {
    Pixels(PixelBufferError),
    Canceled,
}

impl fmt::Display for LookError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Pixels(error) => fmt::Display::fmt(error, f),
            Self::Canceled => f.write_str("the render was canceled"),
        }
    }
}

impl std::error::Error for LookError {}

impl From<PixelBufferError> for LookError {
    fn from(error: PixelBufferError) -> Self {
        Self::Pixels(error)
    }
}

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
    shape_and_paint(src, look, RenderScale::FULL, &CancelToken::none())
}

/// [`render_look`] of a buffer at `scale` that stops soon after `cancel`. A canceled token always gives
/// [`LookError::Canceled`], never a picture: it may be filled only in part.
pub fn render_look_cancellable(
    src: &PixelBuffer,
    look: &Look,
    scale: RenderScale,
    cancel: &CancelToken,
) -> Result<Option<PixelBuffer>, LookError> {
    let rendered = shape_and_paint(src, look, scale, cancel);
    // Asked after every thread joined.
    if cancel.is_canceled() {
        return Err(LookError::Canceled);
    }
    Ok(rendered?)
}

/// [`render_look_cancellable`] for a caller that gives its picture up: a picture that keeps its shape is painted over
/// `src` when nothing else holds it, so that no second full-size buffer is made. A shared picture is copied, never
/// written. A look that changes nothing gives `src` back.
pub fn render_look_owned(
    src: Arc<PixelBuffer>,
    look: &Look,
    scale: RenderScale,
    cancel: &CancelToken,
) -> Result<Arc<PixelBuffer>, LookError> {
    let plan = Plan::of(&src, look, scale);
    let whole_picture = plan.shape.is_neutral() && plan.rect == plan.full;
    let packed = src.stride() == src.width().saturating_mul(BYTES_PER_PIXEL);
    let changes = plan.painter().is_some() || plan.detail.is_some();
    let rendered = if whole_picture && packed && changes {
        match Arc::try_unwrap(src) {
            Ok(buffer) => render_in_place(buffer, &plan, cancel).map(Arc::new),
            Err(shared) => render_or_keep(shared, &plan, cancel),
        }
    } else {
        render_or_keep(src, &plan, cancel)
    };
    // Asked after every thread joined; a buffer painted in part is dropped here.
    if cancel.is_canceled() {
        return Err(LookError::Canceled);
    }
    Ok(rendered?)
}

/// The new picture of `plan`, or `src` itself when it changes nothing.
fn render_or_keep(
    src: Arc<PixelBuffer>,
    plan: &Plan,
    cancel: &CancelToken,
) -> Result<Arc<PixelBuffer>, PixelBufferError> {
    Ok(match render_plan(&src, plan, cancel)? {
        Some(rendered) => Arc::new(rendered),
        None => src,
    })
}

/// [`render_plan`] over `buffer` itself, which `plan` does not reshape and whose rows have no padding.
fn render_in_place(
    mut buffer: PixelBuffer,
    plan: &Plan,
    cancel: &CancelToken,
) -> Result<PixelBuffer, PixelBufferError> {
    if let Some(painter) = plan.painter() {
        paint_buffer(&mut buffer, painter, cancel)?;
    }
    finish(&mut buffer, plan, cancel)?;
    Ok(buffer)
}

/// Paints every row of `buffer` over itself.
fn paint_buffer(buffer: &mut PixelBuffer, painter: Painter<'_>, cancel: &CancelToken) -> Result<(), PixelBufferError> {
    let layout = buffer.layout();
    let stride = usize::try_from(buffer.stride()).unwrap_or(0);
    let pixels = i64::from(buffer.width()) * i64::from(buffer.height());
    for_each_band(buffer.bytes_mut()?, stride, pixels, cancel, |first_row, band| {
        // `chunks_exact_mut(0)` panics.
        if stride == 0 {
            return;
        }
        for (y, row) in (first_row..).zip(band.chunks_exact_mut(stride)) {
            paint_run(layout, painter, 0, y, row);
        }
    });
    Ok(())
}

/// The stages that need the finished buffer: the detail, and the vignette that must come after it.
fn finish(buffer: &mut PixelBuffer, plan: &Plan, cancel: &CancelToken) -> Result<(), PixelBufferError> {
    let Some(detail) = &plan.detail else {
        return Ok(());
    };
    if cancel.is_canceled() {
        return Ok(());
    }
    detail.apply(buffer, cancel)?;
    let Some(vignette) = &plan.vignette else {
        return Ok(());
    };
    if cancel.is_canceled() {
        return Ok(());
    }
    let lut = ToneLut::identity();
    let painter = Painter {
        lut: &lut,
        mix: None,
        color: None,
        vignette: Some(vignette),
    };
    paint_buffer(buffer, painter, cancel)
}

/// What a [`Look`] asks of one picture.
struct Plan {
    table: ToneLut,
    mix: Option<MixTable>,
    color: Option<ColorTable>,
    detail: Option<DetailPlan>,
    /// Of the size of the result.
    vignette: Option<VignetteMap>,
    shape: Geometry,
    /// The whole straightened picture.
    full: CropRect,
    /// The part of `full` that is kept.
    rect: CropRect,
}

impl Plan {
    fn of(src: &PixelBuffer, look: &Look, scale: RenderScale) -> Self {
        let table = ToneLut::from_look(&look.tone, &look.develop);
        let mix = MixTable::of(&look.develop.mix);
        let color = ColorTable::of(&look.develop);
        let detail = DetailPlan::of(&look.develop.detail, scale);
        let shape = look.geometry.clamped();
        let (width, height) = geometry::straightened_size(src.width(), src.height(), shape.straighten);
        let full = CropRect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let rect = look.crop.map_or(full, |crop| crop.rect(width, height));
        let (across, down) = geometry::turned_size(rect.width, rect.height, shape.turns);
        let vignette = VignetteMap::of(&look.develop.vignette, across, down);
        Self {
            table,
            mix,
            color,
            detail,
            vignette,
            shape,
            full,
            rect,
        }
    }

    /// The work done pixel by pixel as the result is filled; `None` copies. With a detail stage the vignette must come
    /// after it, so it is left to [`finish`].
    fn painter(&self) -> Option<Painter<'_>> {
        let vignette = self.vignette.as_ref().filter(|_| self.detail.is_none());
        let paints = !self.table.is_identity() || self.mix.is_some() || self.color.is_some() || vignette.is_some();
        paints.then_some(Painter {
            lut: &self.table,
            mix: self.mix.as_ref(),
            color: self.color.as_ref(),
            vignette,
        })
    }
}

/// The work of [`render_look`]. After a cancel the buffer is incomplete, so only a caller that asks the token may have one.
fn shape_and_paint(
    src: &PixelBuffer,
    look: &Look,
    scale: RenderScale,
    cancel: &CancelToken,
) -> Result<Option<PixelBuffer>, PixelBufferError> {
    render_plan(src, &Plan::of(src, look, scale), cancel)
}

/// A new buffer for `plan`, or `None` when it changes nothing.
fn render_plan(src: &PixelBuffer, plan: &Plan, cancel: &CancelToken) -> Result<Option<PixelBuffer>, PixelBufferError> {
    let painter = plan.painter();
    let reshapes = !plan.shape.is_neutral();
    if !reshapes && plan.rect == plan.full && painter.is_none() && plan.detail.is_none() {
        return Ok(None);
    }
    let mut rendered = if reshapes {
        let layout = src.layout();
        let paint = |left: usize, row: usize, run: &mut [u8]| {
            if let Some(painter) = painter {
                paint_run(layout, painter, left, row, run);
            }
        };
        geometry::reshape(src, plan.rect, plan.shape, &paint, cancel)?
    } else {
        render_region(src, plan.rect, painter, cancel)?
    };
    finish(&mut rendered, plan, cancel)?;
    Ok(Some(rendered))
}

/// Crop, then tone: [`render_look`] with nothing else set.
pub fn render_edit(
    src: &PixelBuffer,
    tone: &ToneRecipe,
    crop: Option<&CropRecipe>,
) -> Result<Option<PixelBuffer>, PixelBufferError> {
    let look = Look {
        tone: *tone,
        crop: crop.copied(),
        ..Look::default()
    };
    render_look(src, &look)
}

/// A new buffer holding `src` mapped through `lut`, even when `lut` is the identity.
pub fn render_with_lut(src: &PixelBuffer, lut: &ToneLut) -> Result<PixelBuffer, PixelBufferError> {
    let painter = Painter {
        lut,
        mix: None,
        color: None,
        vignette: None,
    };
    render_region(src, whole(src), Some(painter), &CancelToken::none())
}

fn whole(src: &PixelBuffer) -> CropRect {
    CropRect {
        x: 0,
        y: 0,
        width: src.width(),
        height: src.height(),
    }
}

/// A new `rect.width` x `rect.height` buffer of the pixels of `rect` (inside `src`), painted if there is a `painter`.
fn render_region(
    src: &PixelBuffer,
    rect: CropRect,
    painter: Option<Painter<'_>>,
    cancel: &CancelToken,
) -> Result<PixelBuffer, PixelBufferError> {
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
    for_each_band(target, stride, pixels, cancel, |first_row, band| {
        let from = source.get(first_row.saturating_mul(src_stride)..).unwrap_or(&[]);
        region_rows(layout, painter, first_row, from, src_stride, left, band, stride);
    });
    Ok(dst)
}

/// Calls `work(first_row, band)` until every row of `target` (rows of `stride` bytes, `pixels` pixels in all) is done. A
/// large image is cut into more bands than there are threads and each thread, this one too, takes the next one, until
/// `cancel`: then rows are left undone.
pub(super) fn for_each_band(
    target: &mut [u8],
    stride: usize,
    pixels: i64,
    cancel: &CancelToken,
    work: impl Fn(usize, &mut [u8]) + Sync,
) {
    let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    let threads = worker_count(pixels, stride, available);
    if threads <= 1 {
        work(0, target);
        return;
    }
    // `worker_count` gives 1 without a stride, so neither divisor is zero.
    let band_rows = (target.len() / stride)
        .div_ceil(threads.saturating_mul(BANDS_PER_THREAD))
        .max(1);
    let bands = Mutex::new(target.chunks_mut(stride.saturating_mul(band_rows)).enumerate());
    let take = || {
        while !cancel.is_canceled() {
            // The lock is held only to take a band.
            let next = bands.lock().unwrap_or_else(PoisonError::into_inner).next();
            let Some((index, band)) = next else {
                break;
            };
            work(index.saturating_mul(band_rows), band);
        }
    };
    std::thread::scope(|scope| {
        for _ in 1..threads {
            scope.spawn(take);
        }
        take();
    });
}

/// Paints every pixel of `run`, whole pixels, over itself. The run starts at pixel `(left, y)` of the result.
fn paint_run(layout: PixelLayout, painter: Painter<'_>, left: usize, y: usize, run: &mut [u8]) {
    let pixels = (left..).zip(run.chunks_exact_mut(BYTES_PER_PIXEL as usize));
    match layout {
        PixelLayout::Bgr32 => {
            for (x, pixel) in pixels {
                let [blue, green, red] = painted(painter, x, y, [pixel[0], pixel[1], pixel[2]]);
                pixel[0] = blue;
                pixel[1] = green;
                pixel[2] = red;
            }
        }
        PixelLayout::Pbgra32 => {
            for (x, pixel) in pixels {
                let from = [pixel[0], pixel[1], pixel[2], pixel[3]];
                paint_premultiplied(painter, x, y, &from, pixel);
            }
        }
    }
}

/// Fills every row of `target`, which starts at row `first_row` of the result, from the next row of `source`, starting
/// `left` bytes into it.
#[allow(clippy::too_many_arguments)] // Two strided rectangles of one band, and where the band lies.
fn region_rows(
    layout: PixelLayout,
    painter: Option<Painter<'_>>,
    first_row: usize,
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
    let rows = source.chunks_exact(src_stride).zip(target.chunks_exact_mut(stride));
    for (y, (from, to)) in (first_row..).zip(rows) {
        let Some(from) = from.get(left..left.saturating_add(to.len())) else {
            return;
        };
        match painter {
            Some(painter) => paint_rows(layout, painter, y, from, to),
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

/// Fills row `y` of the result, `target`, from `source`.
fn paint_rows(layout: PixelLayout, painter: Painter<'_>, y: usize, source: &[u8], target: &mut [u8]) {
    let pixels = source
        .chunks_exact(BYTES_PER_PIXEL as usize)
        .zip(target.chunks_exact_mut(BYTES_PER_PIXEL as usize))
        .enumerate();
    match layout {
        PixelLayout::Bgr32 => {
            for (x, (from, to)) in pixels {
                let [blue, green, red] = painted(painter, x, y, [from[0], from[1], from[2]]);
                to[0] = blue;
                to[1] = green;
                to[2] = red;
                to[3] = from[3];
            }
        }
        PixelLayout::Pbgra32 => {
            for (x, (from, to)) in pixels {
                paint_premultiplied(painter, x, y, from, to);
            }
        }
    }
}

/// The opaque pixel at `(x, y)` of the result, blue first: the tables, the mix, the colour, the vignette.
fn painted(painter: Painter<'_>, x: usize, y: usize, bgr: [u8; 3]) -> [u8; 3] {
    let mut pixel = [
        painter.lut.blue[usize::from(bgr[0])],
        painter.lut.green[usize::from(bgr[1])],
        painter.lut.red[usize::from(bgr[2])],
    ];
    if let Some(mix) = painter.mix {
        pixel = mix.apply(pixel);
    }
    if let Some(color) = painter.color {
        pixel = color.apply(pixel);
    }
    if let Some(vignette) = painter.vignette {
        pixel = vignette.apply(x, y, pixel);
    }
    pixel
}

fn paint_premultiplied(painter: Painter<'_>, x: usize, y: usize, from: &[u8], to: &mut [u8]) {
    let alpha = from[3];
    to[3] = alpha;
    match alpha {
        0 => {
            to[0] = from[0];
            to[1] = from[1];
            to[2] = from[2];
        }
        255 => {
            let [blue, green, red] = painted(painter, x, y, [from[0], from[1], from[2]]);
            to[0] = blue;
            to[1] = green;
            to[2] = red;
        }
        _ => {
            let straight = [
                unpremultiply(from[0], alpha),
                unpremultiply(from[1], alpha),
                unpremultiply(from[2], alpha),
            ];
            let [blue, green, red] = painted(painter, x, y, straight);
            to[0] = premultiply(blue, alpha);
            to[1] = premultiply(green, alpha);
            to[2] = premultiply(red, alpha);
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use super::super::{Geometry, geometry};
    use super::*;

    #[test]
    fn a_cancel_from_inside_a_band_stops_the_threads_taking_more() {
        let stride = 4096;
        let rows = 1024;
        let mut target = vec![0_u8; stride * rows];
        let cancel = CancelToken::new();
        let calls = AtomicUsize::new(0);
        let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
        let threads = worker_count(PARALLEL_MIN_PIXELS, stride, available);

        for_each_band(&mut target, stride, PARALLEL_MIN_PIXELS, &cancel, |_, _| {
            calls.fetch_add(1, Ordering::SeqCst);
            cancel.cancel();
        });

        // Each thread has at most the band it was taking when the first one canceled; there are four times as many.
        let calls = calls.load(Ordering::SeqCst);
        assert!((1..=threads).contains(&calls), "{calls} bands, {threads} threads");
    }

    #[test]
    fn a_cancel_stops_a_turned_picture_after_its_row_of_tiles() {
        // Turned: 64 x 96, so 2 tiles across and 3 down, on one thread.
        let source = PixelBuffer::allocate(96, 64, PixelLayout::Bgr32).expect("allocate");
        let shape = Geometry {
            turns: 1,
            ..Geometry::default()
        };
        let rect = whole(&source);
        for (canceled, expected) in [(false, 192), (true, 64)] {
            let cancel = CancelToken::new();
            let runs = AtomicUsize::new(0);
            let finish = |_: usize, _: usize, _: &mut [u8]| {
                runs.fetch_add(1, Ordering::SeqCst);
                if canceled {
                    cancel.cancel();
                }
            };

            geometry::reshape(&source, rect, shape, &finish, &cancel).expect("reshape");

            assert_eq!(runs.load(Ordering::SeqCst), expected, "canceled: {canceled}");
        }
    }

    #[test]
    fn every_run_of_a_shaped_picture_says_where_it_lies() {
        // Above the size that is split between threads, so a band does not start at row 0.
        let source = PixelBuffer::allocate(1280, 1024, PixelLayout::Bgr32).expect("allocate");
        for (turns, straighten) in [(0, 0), (1, 0), (2, 0), (3, 0), (0, 300)] {
            let shape = Geometry { turns, straighten };
            let (width, height) = geometry::straightened_size(source.width(), source.height(), straighten);
            let rect = CropRect {
                x: 0,
                y: 0,
                width,
                height,
            };
            let runs = Mutex::new(Vec::new());
            let finish = |left: usize, row: usize, run: &mut [u8]| {
                let mut runs = runs.lock().unwrap_or_else(PoisonError::into_inner);
                runs.push((left, row, run.len() / BYTES_PER_PIXEL as usize));
            };

            let shaped = geometry::reshape(&source, rect, shape, &finish, &CancelToken::none()).expect("reshape");

            let across = usize::try_from(shaped.width()).expect("width");
            let down = usize::try_from(shaped.height()).expect("height");
            assert!(across * down >= 1 << 20, "{across}x{down}");
            let mut covered = vec![0_u8; across * down];
            for (left, row, pixels) in runs.into_inner().unwrap_or_else(PoisonError::into_inner) {
                assert!(left + pixels <= across && row < down, "{left} {row} {pixels}");
                for seen in &mut covered[row * across + left..row * across + left + pixels] {
                    *seen += 1;
                }
            }
            assert!(
                covered.iter().all(|&seen| seen == 1),
                "turns {turns} straighten {straighten}"
            );
        }
    }
}
