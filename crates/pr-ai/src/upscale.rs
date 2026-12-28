//! Rust-only (no C# counterpart): upscaling with a local model, over tiles. Pure; the caller runs the model.
//!
//! The model takes 1x3x320x320 RGB values of 0 to 1 and answers 1x3x1280x1280. The picture is cut into cores of 240
//! pixels, each given to the model with 40 pixels around it (the network sees 34 pixels around a pixel), the pixels at
//! the edge of the picture repeated. The core of the answer is written straight into the 8-bit target.

use pr_core::sync::CancelToken;

/// The side of the square the model takes.
pub const INPUT_SIDE: usize = 320;
/// The side of the part of a tile that is kept.
pub const CORE: usize = 240;
/// What the model sees beyond the core, on each side.
pub const BORDER: usize = 40;
/// How much the model enlarges.
pub const SCALE: usize = 4;
/// The side of the square the model answers.
pub const OUTPUT_SIDE: usize = INPUT_SIDE * SCALE;
/// The most pixels of an enlarged picture.
pub const MAX_PIXELS: u64 = 400_000_000;
/// The longest side of an enlarged picture: what a JPEG takes.
const MAX_SIDE: u64 = 65_535;

/// The size of a `width` x `height` picture enlarged `factor` times; `None` for another factor than 2 or 4, an empty
/// picture, or a result that is too large.
#[must_use]
pub fn target_size(width: u32, height: u32, factor: u32) -> Option<(u32, u32)> {
    if !matches!(factor, 2 | 4) || width == 0 || height == 0 {
        return None;
    }
    let wide = u64::from(width).checked_mul(u64::from(factor))?;
    let high = u64::from(height).checked_mul(u64::from(factor))?;
    if wide > MAX_SIDE || high > MAX_SIDE || wide.checked_mul(high)? > MAX_PIXELS {
        return None;
    }
    Some((u32::try_from(wide).ok()?, u32::try_from(high).ok()?))
}

/// The picture to enlarge: rows of B, G, R and a fourth byte, without padding.
#[derive(Debug, Clone, Copy)]
pub struct Source<'a> {
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
    /// The fourth byte is an alpha the colours are multiplied with; otherwise it says nothing.
    pub premultiplied: bool,
}

/// Why there is no enlarged picture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EnlargeError<E> {
    /// A factor, a source or a target of an unusable size.
    Size,
    /// The model did not answer a tile of 1280 x 1280.
    Answer,
    /// An answer that is not a finite number.
    NotFinite,
    Canceled,
    Model(E),
}

fn byte_length(width: u32, height: u32) -> Option<usize> {
    let pixels = u64::from(width).checked_mul(u64::from(height))?;
    usize::try_from(pixels.checked_mul(4)?).ok()
}

/// The input of the tile whose core starts at (`left`, `top`).
fn tile_input(pixels: &[u8], (width, height): (usize, usize), (left, top): (usize, usize)) -> Vec<f32> {
    let plane = INPUT_SIDE * INPUT_SIDE;
    let mut data = vec![0.0_f32; 3 * plane];
    for y in 0..INPUT_SIDE {
        let from_y = (top + y).saturating_sub(BORDER).min(height - 1);
        for x in 0..INPUT_SIDE {
            let from_x = (left + x).saturating_sub(BORDER).min(width - 1);
            let at = (from_y * width + from_x) * 4;
            // B, G, R in memory; R, G, B for the model.
            for (channel, offset) in [2, 1, 0].into_iter().enumerate() {
                data[channel * plane + y * INPUT_SIDE + x] = f32::from(pixels[at + offset]) / 255.0;
            }
        }
    }
    data
}

/// Writes `source` enlarged `factor` times (2 or 4) into `target`, four bytes a pixel as the source. `run` gives the
/// model's answer to one input; `progress` is told after each tile how many of how many are done. 2x averages the
/// 2 x 2 blocks of the model's 4x. The alpha is that of the nearest source pixel.
pub fn enlarge<E>(
    source: &Source<'_>,
    factor: u32,
    target: &mut [u8],
    cancel: &CancelToken,
    run: &mut dyn FnMut(Vec<f32>) -> Result<Vec<f32>, E>,
    progress: &mut dyn FnMut(usize, usize),
) -> Result<(), EnlargeError<E>> {
    let (wide, high) = target_size(source.width, source.height, factor).ok_or(EnlargeError::Size)?;
    if byte_length(source.width, source.height) != Some(source.pixels.len())
        || byte_length(wide, high) != Some(target.len())
    {
        return Err(EnlargeError::Size);
    }
    let side = |length: u32| usize::try_from(length).map_err(|_| EnlargeError::Size);
    let (width, height, factor) = (side(source.width)?, side(source.height)?, side(factor)?);
    let row = width * factor * 4;
    // Pixels of the model's answer that make one of the target, each way.
    let step = SCALE / factor;
    let plane = OUTPUT_SIDE * OUTPUT_SIDE;
    let total = width.div_ceil(CORE) * height.div_ceil(CORE);
    let mut done = 0;
    for top in (0..height).step_by(CORE) {
        for left in (0..width).step_by(CORE) {
            if cancel.is_canceled() {
                return Err(EnlargeError::Canceled);
            }
            let answer = run(tile_input(source.pixels, (width, height), (left, top))).map_err(EnlargeError::Model)?;
            if answer.len() != 3 * plane {
                return Err(EnlargeError::Answer);
            }
            for y in 0..CORE.min(height - top) * factor {
                for x in 0..CORE.min(width - left) * factor {
                    let mut colour = [0_u8; 3];
                    let at = (BORDER * SCALE + y * step) * OUTPUT_SIDE + BORDER * SCALE + x * step;
                    for (channel, byte) in colour.iter_mut().enumerate() {
                        let mut sum = 0.0_f32;
                        for below in 0..step {
                            for right in 0..step {
                                sum += answer[channel * plane + at + below * OUTPUT_SIDE + right];
                            }
                        }
                        if !sum.is_finite() {
                            return Err(EnlargeError::NotFinite);
                        }
                        let value = sum / if step == 1 { 1.0 } else { 4.0 };
                        // In range after the clamp.
                        *byte = (value.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
                    }
                    let alpha = if source.premultiplied {
                        source.pixels[((top + y / factor) * width + left + x / factor) * 4 + 3]
                    } else {
                        255
                    };
                    let [red, green, blue] = colour.map(|byte| byte.min(alpha));
                    let to = (top * factor + y) * row + (left * factor + x) * 4;
                    target[to..to + 4].copy_from_slice(&[blue, green, red, alpha]);
                }
            }
            done += 1;
            progress(done, total);
        }
    }
    Ok(())
}
