//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E4; ADR-D-2026-12-22): the pure state of edit mode, i.e.
//! which parameter a key changes and by how much, and which recipes still wait to be stored.

use std::collections::VecDeque;
use std::time::Duration;

use pr_core::edit::recipe::{
    CROP_OFFSET_LIMIT, CROP_SIZE_FULL, CropRecipe, EXPOSURE_LIMIT, EditRecipe, SLIDER_LIMIT, STRAIGHTEN_LIMIT,
};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::text::eq_ignore_case;

use crate::coordinators::develop::EditHandle;

/// How long after the last change the recipe is saved.
pub const EDIT_SAVE_DELAY: Duration = Duration::from_millis(500);

/// The crop ratios `[` and `]` walk, width to height; `(0, 0)` is the photo's own.
pub const CROP_RATIOS: [(i32, i32); 10] = [
    (0, 0),
    (1, 1),
    (5, 4),
    (4, 5),
    (4, 3),
    (3, 4),
    (3, 2),
    (2, 3),
    (16, 9),
    (9, 16),
];

/// A value edit mode changes, in the order Up and Down walk them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditParam {
    Exposure,
    Temperature,
    Tint,
    Contrast,
    Highlights,
    Shadows,
    Whites,
    Blacks,
    Vibrance,
    Saturation,
    /// The tone curve at 25, 50 and 75 % of the input.
    CurveLow,
    CurveMiddle,
    CurveHigh,
    /// The value is the index in [`CROP_RATIOS`], -1 for another ratio (only a file edited by hand has one).
    CropRatio,
    /// Thousandths of the largest rectangle of the ratio.
    CropSize,
    /// `-1000` left, `1000` right.
    CropX,
    /// `-1000` top, `1000` bottom.
    CropY,
    /// Hundredths of a degree, positive is clockwise.
    Straighten,
}

impl EditParam {
    /// In the order of the panel's rows and of Up and Down.
    pub const ALL: [Self; 18] = [
        Self::Exposure,
        Self::Temperature,
        Self::Tint,
        Self::Contrast,
        Self::Highlights,
        Self::Shadows,
        Self::Whites,
        Self::Blacks,
        Self::Vibrance,
        Self::Saturation,
        Self::CurveLow,
        Self::CurveMiddle,
        Self::CurveHigh,
        Self::CropRatio,
        Self::CropSize,
        Self::CropX,
        Self::CropY,
        Self::Straighten,
    ];

    /// The one above (`delta` below zero) or below; the first and the last stay.
    #[must_use]
    pub fn neighbour(self, delta: i32) -> Self {
        let at = Self::ALL.iter().position(|param| *param == self).unwrap_or(0);
        let to = match delta.signum() {
            -1 => at.saturating_sub(1),
            1 => at.saturating_add(1),
            _ => at,
        };
        Self::ALL.get(to).copied().unwrap_or(self)
    }

    /// The group Shift+Up and Shift+Down walk: first values, light, colour, curve, geometry. Each is a run of [`Self::ALL`].
    fn group(self) -> u8 {
        match self {
            Self::Exposure | Self::Temperature | Self::Tint | Self::Contrast => 0,
            Self::Highlights | Self::Shadows | Self::Whites | Self::Blacks => 1,
            Self::Vibrance | Self::Saturation => 2,
            Self::CurveLow | Self::CurveMiddle | Self::CurveHigh => 3,
            Self::CropRatio | Self::CropSize | Self::CropX | Self::CropY | Self::Straighten => 4,
        }
    }

    /// The first parameter of the group above (`delta` below zero) or below; in the first and the last group, itself.
    #[must_use]
    pub fn neighbour_group(self, delta: i32) -> Self {
        let group = match delta.signum() {
            -1 => self.group().checked_sub(1),
            1 => self.group().checked_add(1),
            _ => None,
        };
        group
            .and_then(|group| Self::ALL.into_iter().find(|param| param.group() == group))
            .unwrap_or(self)
    }

    /// The value of this parameter in `recipe`.
    pub fn value(self, recipe: &EditRecipe) -> i32 {
        // Ratio and offsets as the turned photo shows them: left and right are those of the screen.
        let crop = recipe.crop.unwrap_or_default().turned(recipe.geometry.turns);
        match self {
            Self::Exposure => recipe.exposure,
            Self::Temperature => recipe.temperature,
            Self::Tint => recipe.tint,
            Self::Contrast => recipe.contrast,
            Self::Highlights => recipe.develop.highlights,
            Self::Shadows => recipe.develop.shadows,
            Self::Whites => recipe.develop.whites,
            Self::Blacks => recipe.develop.blacks,
            Self::Vibrance => recipe.develop.vibrance,
            Self::Saturation => recipe.develop.saturation,
            Self::CurveLow => recipe.develop.curve[0],
            Self::CurveMiddle => recipe.develop.curve[1],
            Self::CurveHigh => recipe.develop.curve[2],
            Self::CropRatio => CROP_RATIOS
                .iter()
                .position(|&ratio| ratio == (crop.ratio_width, crop.ratio_height))
                .and_then(|at| i32::try_from(at).ok())
                .unwrap_or(-1),
            Self::CropSize => crop.size,
            Self::CropX => crop.offset_x,
            Self::CropY => crop.offset_y,
            Self::Straighten => recipe.geometry.straighten,
        }
    }

    fn with(self, mut recipe: EditRecipe, value: i32) -> EditRecipe {
        match self {
            Self::Exposure => recipe.exposure = value,
            Self::Temperature => recipe.temperature = value,
            Self::Tint => recipe.tint = value,
            Self::Contrast => recipe.contrast = value,
            Self::Highlights => recipe.develop.highlights = value,
            Self::Shadows => recipe.develop.shadows = value,
            Self::Whites => recipe.develop.whites = value,
            Self::Blacks => recipe.develop.blacks = value,
            Self::Vibrance => recipe.develop.vibrance = value,
            Self::Saturation => recipe.develop.saturation = value,
            Self::CurveLow => recipe.develop.curve[0] = value,
            Self::CurveMiddle => recipe.develop.curve[1] = value,
            Self::CurveHigh => recipe.develop.curve[2] = value,
            Self::Straighten => recipe.geometry.straighten = value,
            Self::CropRatio | Self::CropSize | Self::CropX | Self::CropY => {
                let turns = recipe.geometry.turns.rem_euclid(4);
                let shown = recipe.crop.unwrap_or_default().turned(turns);
                recipe.crop = Some(self.with_crop(shown, value).turned(4 - turns));
            }
        }
        // Drops a crop that keeps the whole photo.
        recipe.clamped()
    }

    fn with_crop(self, mut crop: CropRecipe, value: i32) -> CropRecipe {
        match self {
            Self::CropRatio => {
                let at = usize::try_from(value).unwrap_or(0).min(CROP_RATIOS.len() - 1);
                if let Some(&(width, height)) = CROP_RATIOS.get(at) {
                    crop.ratio_width = width;
                    crop.ratio_height = height;
                }
            }
            Self::CropSize => crop.size = value,
            Self::CropX => crop.offset_x = value,
            Self::CropY => crop.offset_y = value,
            Self::Exposure
            | Self::Temperature
            | Self::Tint
            | Self::Contrast
            | Self::Highlights
            | Self::Shadows
            | Self::Whites
            | Self::Blacks
            | Self::Vibrance
            | Self::Saturation
            | Self::CurveLow
            | Self::CurveMiddle
            | Self::CurveHigh
            | Self::Straighten => {}
        }
        crop
    }

    /// One step in the direction of `delta`. Exposure 0.10 EV (`large`: 0.50), the other tone and colour values 5
    /// (`large`: 20),
    /// the crop ratio one entry, the crop size 1 % (`large`: 10 %), an offset 50 (`large`: 250), the straighten angle
    /// 0.10 degrees (`large`: 1.00).
    #[must_use]
    pub fn stepped(self, recipe: EditRecipe, delta: i32, large: bool) -> EditRecipe {
        let (small_step, large_step): (i32, i32) = match self {
            Self::Exposure => (10, 50),
            Self::Temperature
            | Self::Tint
            | Self::Contrast
            | Self::Highlights
            | Self::Shadows
            | Self::Whites
            | Self::Blacks
            | Self::Vibrance
            | Self::Saturation
            | Self::CurveLow
            | Self::CurveMiddle
            | Self::CurveHigh => (5, 20),
            Self::CropRatio => (1, 1),
            Self::CropSize => (10, 100),
            Self::CropX | Self::CropY => (50, 250),
            Self::Straighten => (10, 100),
        };
        let step = if large { large_step } else { small_step };
        let change = step.saturating_mul(delta.signum());
        self.with(recipe, self.value(&recipe).saturating_add(change))
    }

    /// `recipe` with this parameter at `value`, kept inside its range. A negative crop ratio (a ratio of no list entry)
    /// changes nothing.
    #[must_use]
    pub fn set_to(self, recipe: EditRecipe, value: i32) -> EditRecipe {
        if self == Self::CropRatio && value < 0 {
            return recipe;
        }
        self.with(recipe, value)
    }

    /// `recipe` with this parameter back where it changes nothing.
    #[must_use]
    pub fn cleared(self, recipe: EditRecipe) -> EditRecipe {
        let neutral = match self {
            Self::CropSize => CROP_SIZE_FULL,
            _ => 0,
        };
        self.with(recipe, neutral)
    }

    /// The lowest and highest value a slider offers.
    #[must_use]
    pub fn range(self) -> (i32, i32) {
        match self {
            Self::Exposure => (-EXPOSURE_LIMIT, EXPOSURE_LIMIT),
            Self::Temperature
            | Self::Tint
            | Self::Contrast
            | Self::Highlights
            | Self::Shadows
            | Self::Whites
            | Self::Blacks
            | Self::Vibrance
            | Self::Saturation
            | Self::CurveLow
            | Self::CurveMiddle
            | Self::CurveHigh => (-SLIDER_LIMIT, SLIDER_LIMIT),
            Self::CropRatio => (0, i32::try_from(CROP_RATIOS.len() - 1).unwrap_or(0)),
            Self::CropSize => (1, CROP_SIZE_FULL),
            Self::CropX | Self::CropY => (-CROP_OFFSET_LIMIT, CROP_OFFSET_LIMIT),
            Self::Straighten => (-STRAIGHTEN_LIMIT, STRAIGHTEN_LIMIT),
        }
    }
}

/// A recipe to store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingSave {
    pub photo: String,
    pub handle: EditHandle,
}

/// The saves not finished: one runs at a time, and only the latest recipe of a photo waits.
#[derive(Debug, Default)]
pub struct SaveQueue {
    pending: VecDeque<PendingSave>,
    running: Option<PendingSave>,
}

impl SaveQueue {
    /// Queues `save`; it replaces one of the same photo that has not started.
    pub fn push(&mut self, save: PendingSave) {
        match self
            .pending
            .iter_mut()
            .find(|waiting| eq_ignore_case(&waiting.photo, &save.photo))
        {
            Some(waiting) => *waiting = save,
            None => self.pending.push_back(save),
        }
    }

    /// The save to run now; `None` while one runs or nothing waits.
    pub fn start(&mut self) -> Option<PendingSave> {
        if self.running.is_some() {
            return None;
        }
        let next = self.pending.pop_front()?;
        self.running = Some(next.clone());
        Some(next)
    }

    /// The running save ended.
    pub fn finish(&mut self) -> Option<PendingSave> {
        self.running.take()
    }

    /// The newest recipe of `photo` that may not be in the store yet.
    pub fn latest(&self, photo: &str) -> Option<EditHandle> {
        self.pending
            .iter()
            .chain(self.running.iter())
            .find(|save| eq_ignore_case(&save.photo, photo))
            .map(|save| save.handle)
    }

    /// A save of `photo` waits or runs.
    pub fn has(&self, photo: &str) -> bool {
        self.latest(photo).is_some()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty() && self.running.is_none()
    }

    /// Files were renamed: what waits is stored under the new name.
    pub fn rename(&mut self, renames: &PathKeyMap) {
        for save in self.pending.iter_mut().chain(self.running.iter_mut()) {
            if let Some(renamed) = renames.get(&save.photo) {
                save.photo.clone_from(renamed);
            }
        }
    }
}
