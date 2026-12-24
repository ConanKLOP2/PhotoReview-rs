//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E4; ADR-D-2026-12-22): the pure state of edit mode, i.e.
//! which parameter a key changes and by how much, and which recipes still wait to be stored.

use std::collections::{HashMap, VecDeque};
use std::time::Duration;

use pr_core::edit::recipe::{CROP_OFFSET_LIMIT, CROP_SIZE_FULL, CropRecipe, EXPOSURE_LIMIT, EditRecipe, SLIDER_LIMIT};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::text::{eq_ignore_case, ignore_case_key};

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
    /// The value is the index in [`CROP_RATIOS`], -1 for another ratio (only a file edited by hand has one).
    CropRatio,
    /// Thousandths of the largest rectangle of the ratio.
    CropSize,
    /// `-1000` left, `1000` right.
    CropX,
    /// `-1000` top, `1000` bottom.
    CropY,
}

impl EditParam {
    /// In the order of the panel's rows and of Up and Down.
    pub const ALL: [Self; 8] = [
        Self::Exposure,
        Self::Temperature,
        Self::Tint,
        Self::Contrast,
        Self::CropRatio,
        Self::CropSize,
        Self::CropX,
        Self::CropY,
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

    /// The value of this parameter in `recipe`.
    pub fn value(self, recipe: &EditRecipe) -> i32 {
        let crop = recipe.crop.unwrap_or_default();
        match self {
            Self::Exposure => recipe.exposure,
            Self::Temperature => recipe.temperature,
            Self::Tint => recipe.tint,
            Self::Contrast => recipe.contrast,
            Self::CropRatio => CROP_RATIOS
                .iter()
                .position(|&ratio| ratio == (crop.ratio_width, crop.ratio_height))
                .and_then(|at| i32::try_from(at).ok())
                .unwrap_or(-1),
            Self::CropSize => crop.size,
            Self::CropX => crop.offset_x,
            Self::CropY => crop.offset_y,
        }
    }

    fn with(self, mut recipe: EditRecipe, value: i32) -> EditRecipe {
        match self {
            Self::Exposure => recipe.exposure = value,
            Self::Temperature => recipe.temperature = value,
            Self::Tint => recipe.tint = value,
            Self::Contrast => recipe.contrast = value,
            Self::CropRatio | Self::CropSize | Self::CropX | Self::CropY => {
                recipe.crop = Some(self.with_crop(recipe.crop.unwrap_or_default(), value));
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
            Self::Exposure | Self::Temperature | Self::Tint | Self::Contrast => {}
        }
        crop
    }

    /// One step in the direction of `delta`. Exposure 0.10 EV (`large`: 0.50), the other tone values 5 (`large`: 20),
    /// the crop ratio one entry, the crop size 1 % (`large`: 10 %), an offset 50 (`large`: 250).
    #[must_use]
    pub fn stepped(self, recipe: EditRecipe, delta: i32, large: bool) -> EditRecipe {
        let (small_step, large_step): (i32, i32) = match self {
            Self::Exposure => (10, 50),
            Self::Temperature | Self::Tint | Self::Contrast => (5, 20),
            Self::CropRatio => (1, 1),
            Self::CropSize => (10, 100),
            Self::CropX | Self::CropY => (50, 250),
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
            Self::Temperature | Self::Tint | Self::Contrast => (-SLIDER_LIMIT, SLIDER_LIMIT),
            Self::CropRatio => (0, i32::try_from(CROP_RATIOS.len() - 1).unwrap_or(0)),
            Self::CropSize => (1, CROP_SIZE_FULL),
            Self::CropX | Self::CropY => (-CROP_OFFSET_LIMIT, CROP_OFFSET_LIMIT),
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

/// Edit steps kept of one photo.
pub const EDIT_HISTORY_LIMIT: usize = 100;

#[derive(Debug)]
struct PhotoSteps {
    photo: String,
    /// The recipe before and after each change, oldest first.
    steps: VecDeque<(EditRecipe, EditRecipe)>,
}

/// The edit steps of this session, per photo (paths compared case-insensitively), for Ctrl+Z in Develop. Never stored.
#[derive(Debug, Default)]
pub struct EditHistory {
    photos: HashMap<String, PhotoSteps>,
}

impl EditHistory {
    /// A change of `photo` from `before` to `after`; the oldest step goes when the limit is reached.
    pub fn push(&mut self, photo: &str, before: EditRecipe, after: EditRecipe) {
        if before == after {
            return;
        }
        let entry = self.photos.entry(ignore_case_key(photo)).or_insert_with(|| PhotoSteps {
            photo: photo.to_owned(),
            steps: VecDeque::new(),
        });
        entry.steps.push_back((before, after));
        while entry.steps.len() > EDIT_HISTORY_LIMIT {
            entry.steps.pop_front();
        }
    }

    /// The recipe before the last change of `photo`, whose recipe is now `current`. A recipe that did not come from
    /// that change (another window, a replaced picture) ends the history of the photo.
    pub fn pop(&mut self, photo: &str, current: &EditRecipe) -> Option<EditRecipe> {
        let key = ignore_case_key(photo);
        let entry = self.photos.get_mut(&key)?;
        let &(before, after) = entry.steps.back()?;
        if after != *current {
            self.photos.remove(&key);
            return None;
        }
        entry.steps.pop_back();
        Some(before)
    }

    /// Drops the steps of `photo`.
    pub fn forget(&mut self, photo: &str) {
        self.photos.remove(&ignore_case_key(photo));
    }

    /// Files were renamed: the steps follow. Steps kept under a new name belong to a photo that is gone.
    pub fn rename(&mut self, renames: &PathKeyMap) {
        let keys: Vec<String> = self
            .photos
            .iter()
            .filter(|(_, entry)| renames.get(&entry.photo).is_some())
            .map(|(key, _)| key.clone())
            .collect();
        // All are taken out first: a rename can take the name of another one.
        let moved: Vec<PhotoSteps> = keys.iter().filter_map(|key| self.photos.remove(key)).collect();
        for (_, renamed) in renames.iter() {
            self.forget(renamed);
        }
        for mut entry in moved {
            if let Some(renamed) = renames.get(&entry.photo) {
                entry.photo.clone_from(renamed);
            }
            self.photos.insert(ignore_case_key(&entry.photo), entry);
        }
    }
}
