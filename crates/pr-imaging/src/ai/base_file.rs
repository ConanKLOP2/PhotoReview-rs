//! The stored denoised picture of a RAW: a prefix with the scale and highlight mode of its samples and a mark of the
//! sensor data it was made from, then a 16-bit RGB PNG; and how it is mixed into the decoded sensor data.

use super::StepError;
use crate::raw_linear::{HighlightMode, LinearImage};

/// Cells along each side of the grid of a [`SourceMark`].
const GRID: usize = 16;
const CELLS: usize = GRID * GRID * 3;
/// Magic, version, highlight mode, two zero bytes and the two scales.
const HEAD_LEN: usize = 16;
/// Bytes before the PNG.
pub const PREFIX_LEN: usize = HEAD_LEN + 2 * CELLS;
const MAGIC: [u8; 4] = *b"PRDN";
const VERSION: u8 = 2;
/// How far a cell mean may be from the marked one, in linear light with `1.0` = display white: a fixed part and a part
/// of the larger of the two.
const MEAN_SLACK: f32 = 0.000_2;
const MEAN_SHARE: f32 = 0.005;
/// Display white is 1.0. The model has seen nothing above it, so from here up to white the original comes back.
const FADE_FROM: f32 = 0.9;

/// The mean of each channel in each cell of a grid over the decoded sensor data. It tells another photo that now has
/// the path, size and camera of the old one; another program's change of metadata leaves it as it is.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SourceMark {
    /// [`LinearImage::scale`] of the data.
    scale: f32,
    means: [u16; CELLS],
}

impl SourceMark {
    #[must_use]
    pub fn of(image: &LinearImage) -> Self {
        let width = usize::try_from(image.width).unwrap_or(0).max(1);
        let height = usize::try_from(image.height).unwrap_or(0).max(1);
        let mut sums = [0u64; CELLS];
        let mut counts = [0u64; CELLS];
        for (y, row) in image.rgb.chunks_exact(width.saturating_mul(3)).enumerate().take(height) {
            let first = (y * GRID / height) * GRID * 3;
            for (x, pixel) in row.chunks_exact(3).enumerate() {
                let cell = first + (x * GRID / width) * 3;
                for (channel, &value) in pixel.iter().enumerate() {
                    sums[cell + channel] += u64::from(value);
                    counts[cell + channel] += 1;
                }
            }
        }
        let means = std::array::from_fn(|cell| {
            let count = counts[cell];
            // A mean of `u16` values fits one.
            (sums[cell] + count / 2)
                .checked_div(count)
                .map_or(0, |mean| u16::try_from(mean).unwrap_or(u16::MAX))
        });
        Self {
            scale: image.scale,
            means,
        }
    }

    /// Whether `other` is the mark of the same sensor data, decoded again.
    #[must_use]
    pub fn fits(&self, other: &Self) -> bool {
        let linear = |mean: u16, scale: f32| f32::from(mean) / 65_535.0 * scale;
        self.means.iter().zip(&other.means).all(|(&mine, &theirs)| {
            let (mine, theirs) = (linear(mine, self.scale), linear(theirs, other.scale));
            (mine - theirs).abs() <= MEAN_SLACK + MEAN_SHARE * mine.max(theirs)
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BaseInfo {
    /// The scale of the samples, as [`LinearImage::scale`] is read.
    pub scale: f32,
    /// How the data the picture was made from was decoded.
    pub highlight: HighlightMode,
    /// The data the picture was made from.
    pub source: SourceMark,
}

impl BaseInfo {
    #[must_use]
    pub fn encode(self) -> [u8; PREFIX_LEN] {
        let mut bytes = [0u8; PREFIX_LEN];
        bytes[..4].copy_from_slice(&MAGIC);
        bytes[4] = VERSION;
        bytes[5] = match self.highlight {
            HighlightMode::Clip => 0,
            HighlightMode::Blend => 1,
        };
        bytes[8..12].copy_from_slice(&self.scale.to_le_bytes());
        bytes[12..HEAD_LEN].copy_from_slice(&self.source.scale.to_le_bytes());
        for (to, mean) in bytes[HEAD_LEN..].chunks_exact_mut(2).zip(self.source.means) {
            to.copy_from_slice(&mean.to_le_bytes());
        }
        bytes
    }

    /// `None` for anything [`Self::encode`] does not write.
    #[must_use]
    pub fn parse(content: &[u8]) -> Option<Self> {
        let bytes: &[u8; PREFIX_LEN] = content.get(..PREFIX_LEN)?.try_into().ok()?;
        if bytes[..4] != MAGIC || bytes[4] != VERSION || bytes[6..8] != [0, 0] {
            return None;
        }
        let highlight = match bytes[5] {
            0 => HighlightMode::Clip,
            1 => HighlightMode::Blend,
            _ => return None,
        };
        let scale = f32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]);
        let decoded = f32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]);
        let means = std::array::from_fn(|cell| {
            let at = HEAD_LEN + 2 * cell;
            u16::from_le_bytes([bytes[at], bytes[at + 1]])
        });
        let usable = |value: f32| value.is_finite() && value > 0.0;
        (usable(scale) && usable(decoded)).then_some(Self {
            scale,
            highlight,
            source: SourceMark { scale: decoded, means },
        })
    }
}

/// Mixes whole rows of the denoised picture, from row `first_row`, into `image` in place:
/// `original + (denoised - original) * strength`, fading to the original towards display white. A `strength` of 0 leaves
/// `image` as it is; above 100 counts as 100.
pub fn mix_rows(
    image: &mut LinearImage,
    first_row: usize,
    denoised: &[u16],
    scale: f32,
    strength: u8,
) -> Result<(), StepError> {
    let row = usize::try_from(image.width)
        .ok()
        .and_then(|width| width.checked_mul(3))
        .filter(|&row| row > 0 && denoised.len() % row == 0)
        .ok_or(StepError::Shape)?;
    let start = first_row.checked_mul(row).ok_or(StepError::Shape)?;
    let end = start.checked_add(denoised.len()).ok_or(StepError::Shape)?;
    let unit = image.scale / 65_535.0;
    let to_input = scale / image.scale;
    let target = image.rgb.get_mut(start..end).ok_or(StepError::Shape)?;
    if strength == 0 {
        return Ok(());
    }
    let strength = f32::from(strength.min(100)) / 100.0;
    for (pixel, from) in target.chunks_exact_mut(3).zip(denoised.chunks_exact(3)) {
        let brightest = pixel[0].max(pixel[1]).max(pixel[2]);
        let below_white = (1.0 - f32::from(brightest) * unit) / (1.0 - FADE_FROM);
        let share = strength * below_white.clamp(0.0, 1.0);
        if share > 0.0 {
            for (value, &other) in pixel.iter_mut().zip(from) {
                let original = f32::from(*value);
                let mixed = original + (f32::from(other) * to_input - original) * share;
                *value = mixed.round().clamp(0.0, 65_535.0) as u16;
            }
        }
    }
    Ok(())
}
