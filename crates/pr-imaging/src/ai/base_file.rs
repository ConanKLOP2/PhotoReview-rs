//! The stored denoised picture of a RAW: a prefix with the scale and highlight mode of its samples, then a 16-bit RGB
//! PNG; and how it is mixed into the decoded sensor data.

use super::StepError;
use crate::raw_linear::{HighlightMode, LinearImage};

/// Bytes before the PNG.
pub const PREFIX_LEN: usize = 12;
const MAGIC: [u8; 4] = *b"PRDN";
const VERSION: u8 = 1;
/// Display white is 1.0. The model has seen nothing above it, so from here up to white the original comes back.
const FADE_FROM: f32 = 0.9;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BaseInfo {
    /// The scale of the samples, as [`LinearImage::scale`] is read.
    pub scale: f32,
    /// How the data the picture was made from was decoded.
    pub highlight: HighlightMode,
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
        bytes[8..].copy_from_slice(&self.scale.to_le_bytes());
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
        (scale.is_finite() && scale > 0.0).then_some(Self { scale, highlight })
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
