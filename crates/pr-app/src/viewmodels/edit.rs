//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E4; ADR-D-2026-12-22): the pure state of edit mode, i.e.
//! which parameter a key changes and by how much, and which recipes still wait to be stored.

use std::collections::VecDeque;
use std::time::Duration;

use pr_core::edit::recipe::EditRecipe;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::text::eq_ignore_case;
use pr_imaging::develop::ToneRecipe;

use crate::coordinators::develop::EditHandle;

/// How long after the last change the recipe is saved.
pub const EDIT_SAVE_DELAY: Duration = Duration::from_millis(500);

/// A value edit mode changes, in the order Up and Down walk them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditParam {
    Exposure,
    Temperature,
    Tint,
    Contrast,
}

impl EditParam {
    /// In the order of the panel's rows and of Up and Down.
    pub const ALL: [Self; 4] = [Self::Exposure, Self::Temperature, Self::Tint, Self::Contrast];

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
        match self {
            Self::Exposure => recipe.exposure,
            Self::Temperature => recipe.temperature,
            Self::Tint => recipe.tint,
            Self::Contrast => recipe.contrast,
        }
    }

    fn with(self, mut recipe: EditRecipe, value: i32) -> EditRecipe {
        match self {
            Self::Exposure => recipe.exposure = value,
            Self::Temperature => recipe.temperature = value,
            Self::Tint => recipe.tint = value,
            Self::Contrast => recipe.contrast = value,
        }
        recipe.clamped()
    }

    /// One step in the direction of `delta`: exposure 0.10 EV (`large`: 0.50), the others 5 (`large`: 20).
    #[must_use]
    pub fn stepped(self, recipe: EditRecipe, delta: i32, large: bool) -> EditRecipe {
        let step: i32 = match (self, large) {
            (Self::Exposure, false) => 10,
            (Self::Exposure, true) => 50,
            (_, false) => 5,
            (_, true) => 20,
        };
        let change = step.saturating_mul(delta.signum());
        self.with(recipe, self.value(&recipe).saturating_add(change))
    }

    /// `recipe` with this parameter back at zero.
    #[must_use]
    pub fn cleared(self, recipe: EditRecipe) -> EditRecipe {
        self.with(recipe, 0)
    }
}

/// The part of a recipe that is shown (the crop is not yet, plan PR E7).
pub fn tone_of(recipe: &EditRecipe) -> ToneRecipe {
    ToneRecipe {
        exposure: recipe.exposure,
        temperature: recipe.temperature,
        tint: recipe.tint,
        contrast: recipe.contrast,
    }
    .clamped()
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
