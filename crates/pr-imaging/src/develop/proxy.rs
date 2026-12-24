//! The reduced copy that stands in for a large image while a slider is dragged (Rust-only): every `factor` x `factor` block
//! of the source becomes its average. The blocks of the last column and row may be smaller, so no pixel is left out.
//! For `Pbgra32` the premultiplied values are averaged, so no colour exceeds its alpha.

use crate::pixels::{BYTES_PER_PIXEL, PixelBuffer, PixelBufferError};

use super::render::worker_count;

/// Most pixels rendered at each move of a drag; a larger image is reduced to this first.
pub const LIVE_PIXELS: i64 = 4_000_000;

const PIXEL: usize = BYTES_PER_PIXEL as usize;

/// A copy of `src` of at most `max_pixels` pixels (at least one), reduced by the smallest whole factor that gets there, or
/// `None` when `src` is no larger. `Err` only for a disposed source or when the new buffer cannot be allocated.
pub fn shrink(src: &PixelBuffer, max_pixels: i64) -> Result<Option<PixelBuffer>, PixelBufferError> {
    let source = src.bytes()?;
    let width = usize::try_from(src.width()).unwrap_or(0);
    let height = usize::try_from(src.height()).unwrap_or(0);
    let limit = u64::try_from(max_pixels).unwrap_or(0).max(1);
    let count = |factor: usize| (width.div_ceil(factor) as u64) * (height.div_ceil(factor) as u64);
    let pixels = count(1);
    if pixels <= limit {
        return Ok(None);
    }
    // The square root never overshoots the factor; the blocks at the edges may ask for one or two more.
    let mut factor = usize::try_from((pixels / limit).isqrt()).unwrap_or(1).max(1);
    while count(factor) > limit {
        factor += 1;
    }
    // Neither side is longer than the source's, so both fit an `i32`.
    let side = |length: usize| i32::try_from(length.div_ceil(factor)).unwrap_or(i32::MAX);
    let mut dst = PixelBuffer::allocate(side(width), side(height), src.layout())?;
    let stride = usize::try_from(dst.stride()).unwrap_or(0);
    let rows = usize::try_from(dst.height()).unwrap_or(1);
    let blocks = Blocks {
        source,
        stride: usize::try_from(src.stride()).unwrap_or(0),
        width,
        factor,
    };
    let target = dst.bytes_mut()?;
    let available = std::thread::available_parallelism().map_or(1, std::num::NonZeroUsize::get);
    // The work is in the source pixels.
    let threads = worker_count(i64::try_from(pixels).unwrap_or(i64::MAX), stride, available);
    if threads <= 1 {
        blocks.average(0, target, stride);
    } else {
        let band_rows = rows.div_ceil(threads).max(1);
        std::thread::scope(|scope| {
            for (index, band) in target.chunks_mut(stride.saturating_mul(band_rows)).enumerate() {
                let blocks = &blocks;
                scope.spawn(move || blocks.average(index.saturating_mul(band_rows), band, stride));
            }
        });
    }
    Ok(Some(dst))
}

/// The source cut into squares of `factor` pixels.
struct Blocks<'a> {
    source: &'a [u8],
    stride: usize,
    width: usize,
    factor: usize,
}

impl Blocks<'_> {
    /// Fills `band`, whole rows of `stride` bytes of the result starting at row `first_row`.
    fn average(&self, first_row: usize, band: &mut [u8], stride: usize) {
        // `chunks_exact(0)` panics.
        if stride == 0 || self.stride == 0 || self.factor == 0 {
            return;
        }
        let mut sums = vec![[0u64; PIXEL]; stride / PIXEL];
        for (row, line) in band.chunks_exact_mut(stride).enumerate() {
            sums.fill([0; PIXEL]);
            let top = (first_row + row) * self.factor;
            let mut rows = 0u64;
            for from in self.source.chunks_exact(self.stride).skip(top).take(self.factor) {
                rows += 1;
                let Some(from) = from.get(..self.width * PIXEL) else {
                    return;
                };
                for (sum, block) in sums.iter_mut().zip(from.chunks(self.factor * PIXEL)) {
                    for pixel in block.chunks_exact(PIXEL) {
                        for (total, &value) in sum.iter_mut().zip(pixel) {
                            *total += u64::from(value);
                        }
                    }
                }
            }
            for (column, (sum, to)) in sums.iter().zip(line.chunks_exact_mut(PIXEL)).enumerate() {
                let columns = self.width.saturating_sub(column * self.factor).min(self.factor) as u64;
                let count = (rows * columns).max(1);
                for (to, &total) in to.iter_mut().zip(sum) {
                    *to = u8::try_from((total + count / 2) / count).unwrap_or(u8::MAX);
                }
            }
        }
    }
}
