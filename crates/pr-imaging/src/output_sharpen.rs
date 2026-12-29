//! Rust-only, no C# counterpart (ADR-D-2026-12-26, export formats): output sharpening of an exported picture, applied
//! once it has its export size.
//!
//! An unsharp mask of the brightness alone: the difference between a pixel's luma and a small binomial blur of it, less a
//! threshold that leaves flat noise alone, limited so that hard edges get no wide halo, is added to red, green and blue
//! alike, so no colour fringe appears. Edge pixels repeat outwards. It keeps only a few rows beside the picture.
//!
//! **The constants are our own first guesses. They were not judged on real photos, screens or prints.**

use pr_core::edit::export_settings::Sharpening;

use crate::develop::raw_base::RgbU16;
use crate::pixels::{PixelBuffer, PixelBufferError, PixelLayout};

/// How one kind of output is sharpened. Levels are those of 8 bits.
struct Strength {
    /// One row of the blur; the weights add up to a power of two. It is applied across and then down.
    kernel: &'static [i64],
    /// Percent of the difference that is added.
    amount: i64,
    /// A difference up to this adds nothing; a larger one is reduced by it.
    threshold: i64,
    /// The most that is added or taken away.
    limit: i64,
}

/// Three pixels wide: a screen shows the pixels as they are, so only the softness of the resize is countered.
const SCREEN_KERNEL: &[i64] = &[1, 2, 1];
/// Five pixels wide: ink spreads on paper over more than one pixel of the file.
const PAPER_KERNEL: &[i64] = &[1, 4, 6, 4, 1];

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
fn luma(red: i64, green: i64, blue: i64) -> i64 {
    (54 * red + 183 * green + 19 * blue + 128) >> 8
}

/// The picture as the filter sees it. `y` is below the height, and the slices are one width long.
trait Rows {
    fn read_luma(&self, y: usize, out: &mut [i64]) -> Result<(), PixelBufferError>;
    fn add(&mut self, y: usize, delta: &[i64]) -> Result<(), PixelBufferError>;
}

/// The index of `at` moved by `offset`, repeating the edge.
fn clamped(at: usize, offset: usize, radius: usize, length: usize) -> usize {
    (at + offset).saturating_sub(radius).min(length - 1)
}

/// `scale`: the value of one 8-bit level.
fn filter(
    rows: &mut dyn Rows,
    width: usize,
    height: usize,
    strength: &Strength,
    scale: i64,
) -> Result<(), PixelBufferError> {
    if width == 0 || height == 0 {
        return Ok(());
    }
    let kernel = strength.kernel;
    let size = kernel.len();
    let radius = size / 2;
    let across: i64 = kernel.iter().sum();
    let total = across * across;
    // Row `y` is at `y % size`. A row is read before anything is added to it, at most `radius` rows ahead of the one
    // being written, so the ring holds the values of the picture as it was.
    let mut plain = vec![vec![0i64; width]; size];
    let mut blurred = vec![vec![0i64; width]; size];
    let mut delta = vec![0i64; width];
    let mut read = 0;
    for y in 0..height {
        while read < height && read <= y + radius {
            let (row, soft) = (&mut plain[read % size], &mut blurred[read % size]);
            rows.read_luma(read, row)?;
            for (x, soft) in soft.iter_mut().enumerate() {
                *soft = kernel
                    .iter()
                    .enumerate()
                    .map(|(offset, weight)| weight * row[clamped(x, offset, radius, width)])
                    .sum();
            }
            read += 1;
        }
        for (x, delta) in delta.iter_mut().enumerate() {
            let soft: i64 = kernel
                .iter()
                .enumerate()
                .map(|(offset, weight)| weight * blurred[clamped(y, offset, radius, height) % size][x])
                .sum();
            let difference = plain[y % size][x] * total - soft;
            let over = (difference.abs() - strength.threshold * scale * total).max(0);
            let divisor = 100 * total;
            let added = ((over * strength.amount + divisor / 2) / divisor).min(strength.limit * scale);
            *delta = if difference < 0 { -added } else { added };
        }
        rows.add(y, &delta)?;
    }
    Ok(())
}

struct Bytes<'a>(&'a mut PixelBuffer);

impl Rows for Bytes<'_> {
    fn read_luma(&self, y: usize, out: &mut [i64]) -> Result<(), PixelBufferError> {
        let row = self.0.get_row(i32::try_from(y).unwrap_or(i32::MAX))?;
        for (out, pixel) in out.iter_mut().zip(row.chunks_exact(4)) {
            *out = luma(pixel[2].into(), pixel[1].into(), pixel[0].into());
        }
        Ok(())
    }

    fn add(&mut self, y: usize, delta: &[i64]) -> Result<(), PixelBufferError> {
        let premultiplied = self.0.layout() == PixelLayout::Pbgra32;
        let row = self.0.get_row_mut(i32::try_from(y).unwrap_or(i32::MAX))?;
        for (delta, pixel) in delta.iter().zip(row.chunks_exact_mut(4)) {
            // A premultiplied channel never exceeds its alpha.
            let top = if premultiplied { i64::from(pixel[3]) } else { 255 };
            for channel in &mut pixel[..3] {
                *channel = u8::try_from((i64::from(*channel) + delta).clamp(0, top)).unwrap_or(u8::MAX);
            }
        }
        Ok(())
    }
}

struct Deep<'a> {
    picture: &'a mut RgbU16,
    width: usize,
}

impl Rows for Deep<'_> {
    fn read_luma(&self, y: usize, out: &mut [i64]) -> Result<(), PixelBufferError> {
        let line = self.width * 3;
        for (out, pixel) in out
            .iter_mut()
            .zip(self.picture.data()[y * line..][..line].chunks_exact(3))
        {
            *out = luma(pixel[0].into(), pixel[1].into(), pixel[2].into());
        }
        Ok(())
    }

    fn add(&mut self, y: usize, delta: &[i64]) -> Result<(), PixelBufferError> {
        let line = self.width * 3;
        let row = &mut self.picture.data_mut()[y * line..][..line];
        for (delta, pixel) in delta.iter().zip(row.chunks_exact_mut(3)) {
            for channel in pixel {
                *channel = u16::try_from((i64::from(*channel) + delta).clamp(0, 65_535)).unwrap_or(u16::MAX);
            }
        }
        Ok(())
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
    filter(&mut Bytes(picture), width, height, strength, 1)
}

/// [`sharpen`] of a picture of 16 bits a channel: the same strengths with every level times 257.
pub fn sharpen16(picture: &mut RgbU16, choice: Sharpening) -> Result<(), PixelBufferError> {
    let Some(strength) = strength(choice) else {
        return Ok(());
    };
    let size = |side: i32| usize::try_from(side).unwrap_or(0);
    let (width, height) = (size(picture.width()), size(picture.height()));
    filter(&mut Deep { picture, width }, width, height, strength, 257)
}
