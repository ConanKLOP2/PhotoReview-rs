//! Rust-only, no C# counterpart (ADR-D-2026-12-26, export formats): output sharpening of an exported picture, applied
//! once it has its export size.
//!
//! An unsharp mask of the brightness alone: the difference between a pixel's luma and a small binomial blur of it, less a
//! threshold that leaves flat noise alone, limited so that hard edges get no wide halo, is added to red, green and blue
//! alike, so no colour fringe appears. Edge pixels repeat outwards. It keeps only a few rows beside the picture: a ring for each
//! thread and the luma around the borders between blocks of rows.
//!
//! **The constants are our own first guesses. They were not judged on real photos, screens or prints.**

use pr_core::edit::export_settings::Sharpening;
use pr_core::sync::CancelToken;

use crate::develop::raw_base::RgbU16;
use crate::develop::render::for_each_band;
use crate::pixels::{PixelBuffer, PixelBufferError, PixelLayout};

/// How one kind of output is sharpened. Levels are those of 8 bits.
struct Strength {
    /// One row of the blur; the weights add up to a power of two. It is applied across and then down.
    kernel: &'static [i32],
    /// Percent of the difference that is added.
    amount: i32,
    /// A difference up to this adds nothing; a larger one is reduced by it.
    threshold: i32,
    /// The most that is added or taken away.
    limit: i32,
}

/// Three pixels wide: a screen shows the pixels as they are, so only the softness of the resize is countered.
const SCREEN_KERNEL: &[i32] = &[1, 2, 1];
/// Five pixels wide: ink spreads on paper over more than one pixel of the file.
const PAPER_KERNEL: &[i32] = &[1, 4, 6, 4, 1];

const SCREEN: Strength = Strength {
    kernel: SCREEN_KERNEL,
    amount: 40,
    threshold: 2,
    limit: 24,
};
/// Matte paper takes up more ink than glossy, so it gets more.
const MATTE_PAPER: Strength = Strength {
    kernel: PAPER_KERNEL,
    amount: 90,
    threshold: 2,
    limit: 40,
};
const GLOSSY_PAPER: Strength = Strength {
    kernel: PAPER_KERNEL,
    amount: 60,
    threshold: 2,
    limit: 32,
};

fn strength(choice: Sharpening) -> Option<&'static Strength> {
    match choice {
        Sharpening::None => None,
        Sharpening::Screen => Some(&SCREEN),
        Sharpening::MattePaper => Some(&MATTE_PAPER),
        Sharpening::GlossyPaper => Some(&GLOSSY_PAPER),
    }
}

/// Rec. 709 weights in 256ths.
fn luma(red: i32, green: i32, blue: i32) -> i32 {
    (54 * red + 183 * green + 19 * blue + 128) >> 8
}

/// Rows of one block, the least a thread takes. The luma around every block border is read before any thread writes.
const BLOCK_ROWS: usize = 64;

/// The samples of a picture as the filter sees it.
trait Sample: Copy + Send + Sync {
    /// Samples of one pixel.
    const PIXEL: usize;
    /// The luma of the pixels of `row`, as many as `out` holds.
    fn read_luma(row: &[Self], out: &mut [i32]);
    /// Adds `delta` to the colours of the pixels of `row`.
    fn add(row: &mut [Self], delta: &[i32], premultiplied: bool);
}

/// Blue, green, red and alpha.
impl Sample for u8 {
    const PIXEL: usize = 4;

    fn read_luma(row: &[u8], out: &mut [i32]) {
        for (out, pixel) in out.iter_mut().zip(row.chunks_exact(4)) {
            *out = luma(pixel[2].into(), pixel[1].into(), pixel[0].into());
        }
    }

    fn add(row: &mut [u8], delta: &[i32], premultiplied: bool) {
        for (delta, pixel) in delta.iter().zip(row.chunks_exact_mut(4)) {
            // A premultiplied channel never exceeds its alpha.
            let top = if premultiplied { i32::from(pixel[3]) } else { 255 };
            for channel in &mut pixel[..3] {
                *channel = u8::try_from((i32::from(*channel) + delta).clamp(0, top)).unwrap_or(u8::MAX);
            }
        }
    }
}

/// Red, green and blue.
impl Sample for u16 {
    const PIXEL: usize = 3;

    fn read_luma(row: &[u16], out: &mut [i32]) {
        for (out, pixel) in out.iter_mut().zip(row.chunks_exact(3)) {
            *out = luma(pixel[0].into(), pixel[1].into(), pixel[2].into());
        }
    }

    fn add(row: &mut [u16], delta: &[i32], _: bool) {
        for (delta, pixel) in delta.iter().zip(row.chunks_exact_mut(3)) {
            for channel in pixel {
                *channel = u16::try_from((i32::from(*channel) + delta).clamp(0, 65_535)).unwrap_or(u16::MAX);
            }
        }
    }
}

/// The index of `at` moved by `offset`, repeating the edge.
fn clamped(at: usize, offset: usize, radius: usize, length: usize) -> usize {
    (at + offset).saturating_sub(radius).min(length - 1)
}

/// `out[x]`: the blur of `row` around `x`.
fn blur_across<const N: usize>(row: &[i32], kernel: &[i32; N], out: &mut [i32]) {
    let width = row.len();
    let radius = N / 2;
    let edge = |x: usize| {
        let taps = kernel.iter().enumerate();
        taps.map(|(offset, weight)| weight * row[clamped(x, offset, radius, width)])
            .sum()
    };
    let inner = radius.min(width)..width.saturating_sub(radius).max(radius.min(width));
    for (x, soft) in out.iter_mut().enumerate().take(inner.start) {
        *soft = edge(x);
    }
    for (soft, taps) in out[inner.clone()].iter_mut().zip(row.windows(N)) {
        *soft = taps.iter().zip(kernel).map(|(value, weight)| value * weight).sum();
    }
    for (x, soft) in out.iter_mut().enumerate().skip(inner.end) {
        *soft = edge(x);
    }
}

/// The picture and what is done to it. `N` is the width of the kernel and `TOTAL` the sum of its weights in both
/// directions.
struct Filter<'a, const N: usize, const TOTAL: i32> {
    kernel: [i32; N],
    strength: &'a Strength,
    /// The value of one 8-bit level.
    scale: i32,
    width: usize,
    height: usize,
    /// Samples from one row to the next.
    stride: usize,
    premultiplied: bool,
}

impl<const N: usize, const TOTAL: i32> Filter<'_, N, TOTAL> {
    const RADIUS: usize = N / 2;

    /// The rows kept beside the block border `row`.
    fn around(&self, row: usize) -> std::ops::Range<usize> {
        row - Self::RADIUS..(row + Self::RADIUS).min(self.height)
    }

    fn apply<T: Sample>(&self, data: &mut [T]) {
        let width = self.width;
        // The luma of the rows beside every block border, as they were.
        let borders: Vec<Vec<i32>> = (BLOCK_ROWS..self.height)
            .step_by(BLOCK_ROWS)
            .map(|border| {
                let rows = self.around(border);
                let mut kept = vec![0; rows.len() * width];
                for (y, out) in rows.zip(kept.chunks_exact_mut(width)) {
                    T::read_luma(&data[y * self.stride..], out);
                }
                kept
            })
            .collect();
        let block = self.stride * BLOCK_ROWS;
        let pixels = i64::try_from(width.saturating_mul(self.height)).unwrap_or(i64::MAX);
        for_each_band(data, block, pixels, &CancelToken::none(), |first, band| {
            for (index, rows) in (first..).zip(band.chunks_mut(block)) {
                self.block(index * BLOCK_ROWS, rows, &borders);
            }
        });
    }

    /// Filters `rows`, the block that starts at row `top`.
    fn block<T: Sample>(&self, top: usize, rows: &mut [T], borders: &[Vec<i32>]) {
        let (width, height, stride, radius) = (self.width, self.height, self.stride, Self::RADIUS);
        let end = (top + BLOCK_ROWS).min(height);
        // Row `y` is at `y % N`. A row is read before anything is added to it, at most `radius` rows ahead of the one
        // being written, so the ring holds the values of the picture as it was.
        let mut plain = vec![vec![0i32; width]; N];
        let mut blurred = vec![vec![0i32; width]; N];
        let mut delta = vec![0i32; width];
        let mut read = top.saturating_sub(radius);
        let divisor = 100 * TOTAL.unsigned_abs();
        let threshold = self.strength.threshold * self.scale * TOTAL;
        let amount = self.strength.amount.unsigned_abs();
        let limit = (self.strength.limit * self.scale).unsigned_abs();
        for y in top..end {
            while read < height && read <= y + radius {
                let row = &mut plain[read % N];
                if (top..end).contains(&read) {
                    T::read_luma(&rows[(read - top) * stride..], row);
                } else {
                    let border = if read < top { top } else { end };
                    let at = (read - self.around(border).start) * width;
                    row.copy_from_slice(&borders[border / BLOCK_ROWS - 1][at..][..width]);
                }
                blur_across(row, &self.kernel, &mut blurred[read % N]);
                read += 1;
            }
            // `delta` first holds the blur down the columns.
            delta.fill(0);
            for (offset, &weight) in self.kernel.iter().enumerate() {
                let taps = &blurred[clamped(y, offset, radius, height) % N];
                for (soft, &tap) in delta.iter_mut().zip(taps) {
                    *soft += weight * tap;
                }
            }
            for (delta, &value) in delta.iter_mut().zip(&plain[y % N]) {
                // At most 65535 * 256 either way, and that times an amount below 100 fits an `i32`.
                let difference = value * TOTAL - *delta;
                let over = (difference.abs() - threshold).max(0).unsigned_abs();
                let added = ((over * amount + divisor / 2) / divisor).min(limit) as i32;
                *delta = if difference < 0 { -added } else { added };
            }
            T::add(&mut rows[(y - top) * stride..], &delta, self.premultiplied);
        }
    }
}

/// Sharpens the `width` x `height` picture `data`, rows of `stride` samples; `scale` is the value of one 8-bit level.
fn filter<T: Sample>(
    data: &mut [T],
    (width, height, stride): (usize, usize, usize),
    strength: &Strength,
    scale: i32,
    premultiplied: bool,
) {
    if width == 0 || height == 0 || stride < width * T::PIXEL {
        return;
    }
    match *strength.kernel {
        [a, b, c] => Filter::<3, 16> {
            kernel: [a, b, c],
            strength,
            scale,
            width,
            height,
            stride,
            premultiplied,
        }
        .apply(data),
        [a, b, c, d, e] => Filter::<5, 256> {
            kernel: [a, b, c, d, e],
            strength,
            scale,
            width,
            height,
            stride,
            premultiplied,
        }
        .apply(data),
        // Both kernels are above.
        _ => {}
    }
}

/// Sharpens `picture` in place for `choice`; [`Sharpening::None`] leaves it as it is.
pub fn sharpen(picture: &mut PixelBuffer, choice: Sharpening) -> Result<(), PixelBufferError> {
    let Some(strength) = strength(choice) else {
        return Ok(());
    };
    let size = |side: i32| usize::try_from(side).unwrap_or(0);
    let (width, height) = (size(picture.width()), size(picture.height()));
    picture.renew_id();
    let stride = size(picture.stride());
    let premultiplied = picture.layout() == PixelLayout::Pbgra32;
    filter(
        picture.bytes_mut()?,
        (width, height, stride),
        strength,
        1,
        premultiplied,
    );
    Ok(())
}

/// [`sharpen`] of a picture of 16 bits a channel: the same strengths with every level times 257.
pub fn sharpen16(picture: &mut RgbU16, choice: Sharpening) -> Result<(), PixelBufferError> {
    let Some(strength) = strength(choice) else {
        return Ok(());
    };
    let size = |side: i32| usize::try_from(side).unwrap_or(0);
    let (width, height) = (size(picture.width()), size(picture.height()));
    filter(picture.data_mut(), (width, height, width * 3), strength, 257, false);
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The filter as first written: one thread, `i64`, a division by a total known only at run time.
    fn reference(luma: &[i64], width: usize, height: usize, strength: &Strength, scale: i64) -> Vec<i64> {
        let kernel = strength.kernel;
        let radius = kernel.len() / 2;
        let across: i64 = kernel.iter().map(|&weight| i64::from(weight)).sum();
        let total = across * across;
        let mut out = Vec::new();
        for y in 0..height {
            for x in 0..width {
                let mut soft = 0;
                for (down, &first) in kernel.iter().enumerate() {
                    for (over, &second) in kernel.iter().enumerate() {
                        let at = clamped(y, down, radius, height) * width + clamped(x, over, radius, width);
                        soft += i64::from(first) * i64::from(second) * luma[at];
                    }
                }
                let difference = luma[y * width + x] * total - soft;
                let over = (difference.abs() - i64::from(strength.threshold) * scale * total).max(0);
                let divisor = 100 * total;
                let added = ((over * i64::from(strength.amount) + divisor / 2) / divisor)
                    .min(i64::from(strength.limit) * scale);
                out.push(if difference < 0 { -added } else { added });
            }
        }
        out
    }

    /// Noise in the first half of the values, black and white in the second, where the sums are largest.
    fn value(index: usize, top: u32) -> u32 {
        let mixed = u32::try_from(index).unwrap_or(0).wrapping_mul(2_654_435_761) >> 7;
        if index % 2000 < 1000 {
            mixed % (top + 1)
        } else {
            top * (mixed & 1)
        }
    }

    const SIZES: [(usize, usize); 9] = [
        (1, 1),
        (2, 3),
        (3, 2),
        (6, 7),
        (37, 63),
        (21, 64),
        (33, 65),
        (19, 131),
        (1103, 977),
    ];
    const CHOICES: [Sharpening; 3] = [Sharpening::Screen, Sharpening::MattePaper, Sharpening::GlossyPaper];

    #[test]
    fn the_bytes_are_those_of_the_plain_filter() {
        for (width, height) in SIZES {
            for layout in [PixelLayout::Bgr32, PixelLayout::Pbgra32] {
                for choice in CHOICES {
                    let size = |side: usize| i32::try_from(side).unwrap();
                    let mut picture = PixelBuffer::allocate(size(width), size(height), layout).unwrap();
                    for (index, byte) in picture.bytes_mut().unwrap().iter_mut().enumerate() {
                        *byte = value(index, 255) as u8;
                    }
                    let before = picture.bytes().unwrap().to_vec();
                    let luma: Vec<i64> = before
                        .chunks_exact(4)
                        .map(|pixel| i64::from(luma(pixel[2].into(), pixel[1].into(), pixel[0].into())))
                        .collect();
                    let delta = reference(&luma, width, height, strength(choice).unwrap(), 1);
                    let mut expected = before;
                    for (pixel, delta) in expected.chunks_exact_mut(4).zip(delta) {
                        let top = if layout == PixelLayout::Pbgra32 {
                            i64::from(pixel[3])
                        } else {
                            255
                        };
                        for channel in &mut pixel[..3] {
                            *channel = (i64::from(*channel) + delta).clamp(0, top) as u8;
                        }
                    }

                    sharpen(&mut picture, choice).unwrap();

                    assert!(
                        picture.bytes().unwrap() == expected,
                        "{width}x{height} {layout:?} {choice:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_deep_samples_are_those_of_the_plain_filter() {
        for (width, height) in SIZES {
            for choice in CHOICES {
                let before: Vec<u16> = (0..width * height * 3).map(|i| value(i / 3, 65_535) as u16).collect();
                let luma: Vec<i64> = before
                    .chunks_exact(3)
                    .map(|pixel| i64::from(luma(pixel[0].into(), pixel[1].into(), pixel[2].into())))
                    .collect();
                let delta = reference(&luma, width, height, strength(choice).unwrap(), 257);
                let expected: Vec<u16> = before
                    .iter()
                    .enumerate()
                    .map(|(index, &sample)| (i64::from(sample) + delta[index / 3]).clamp(0, 65_535) as u16)
                    .collect();
                let size = |side: usize| i32::try_from(side).unwrap();
                let mut picture = RgbU16::new(size(width), size(height), before).unwrap();

                sharpen16(&mut picture, choice).unwrap();

                assert!(picture.data() == expected, "{width}x{height} {choice:?}");
            }
        }
    }
}
