//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E1): the values of one quick edit. All integers, so that a
//! recipe compares exactly and survives a round trip through its file.

/// Exposure is in hundredths of an EV: ±2 EV.
pub const EXPOSURE_LIMIT: i32 = 200;
/// Limit of temperature, tint and contrast, either way.
pub const SLIDER_LIMIT: i32 = 100;
/// Crop units per side of the oriented (as displayed) image, so a crop does not depend on the decoded size.
pub const CROP_UNITS: u32 = 100_000;

/// A rectangle of the oriented image, in [`CROP_UNITS`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crop {
    pub left: u32,
    pub top: u32,
    pub width: u32,
    pub height: u32,
}

impl Crop {
    /// The crop moved and shrunk into the frame; `None` when it is empty or the full frame.
    pub fn clamped(self) -> Option<Self> {
        if self.width == 0 || self.height == 0 {
            return None;
        }
        let width = self.width.min(CROP_UNITS);
        let height = self.height.min(CROP_UNITS);
        if width == CROP_UNITS && height == CROP_UNITS {
            return None;
        }
        Some(Self {
            left: self.left.min(CROP_UNITS.saturating_sub(width)),
            top: self.top.min(CROP_UNITS.saturating_sub(height)),
            width,
            height,
        })
    }
}

/// One quick edit; the default changes nothing.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct EditRecipe {
    /// Hundredths of an EV.
    pub exposure: i32,
    pub temperature: i32,
    pub tint: i32,
    pub contrast: i32,
    pub crop: Option<Crop>,
}

impl EditRecipe {
    /// Every value inside its range.
    #[must_use]
    pub fn clamped(self) -> Self {
        Self {
            exposure: self.exposure.clamp(-EXPOSURE_LIMIT, EXPOSURE_LIMIT),
            temperature: self.temperature.clamp(-SLIDER_LIMIT, SLIDER_LIMIT),
            tint: self.tint.clamp(-SLIDER_LIMIT, SLIDER_LIMIT),
            contrast: self.contrast.clamp(-SLIDER_LIMIT, SLIDER_LIMIT),
            crop: self.crop.and_then(Crop::clamped),
        }
    }

    /// Whether showing the photo with this recipe is showing the photo.
    pub fn is_neutral(&self) -> bool {
        self.clamped() == Self::default()
    }
}
