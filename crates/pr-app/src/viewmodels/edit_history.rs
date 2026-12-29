//! Rust-only, no C# counterpart: the edit steps of this session, per photo, that Ctrl+Z takes back and redo and jump
//! walk again. Never stored.
//!
//! A photo is its path (compared case-insensitively) and the picture in it. A history whose picture or current recipe
//! is not the one asked about did not lead to what is on screen (another window, a replaced file), so it ends.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::Fingerprint;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::text::ignore_case_key;

/// Edit steps kept of one photo.
pub const EDIT_HISTORY_LIMIT: usize = 100;

/// A number no timeline had before, never 0.
fn next_revision() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    LAST.fetch_add(1, Ordering::Relaxed).wrapping_add(1)
}

#[derive(Debug)]
struct Timeline {
    photo: String,
    of: Fingerprint,
    /// The recipes the photo had, oldest first; one more than there are steps.
    states: Vec<EditRecipe>,
    /// The index of the current one; the states after it can be redone.
    at: usize,
    /// The wheel made the newest step, on this spot: its next notch changes that step instead of adding one.
    notched: Option<usize>,
    /// Changes whenever the photo, the states or `at` do, and is unique among all timelines.
    revision: u64,
}

impl Timeline {
    fn leads_to(&self, of: Fingerprint, current: &EditRecipe) -> bool {
        self.of == of && self.states.get(self.at) == Some(current)
    }

    fn move_to(&mut self, state: usize) -> Option<EditRecipe> {
        let recipe = self.states.get(state)?.clone();
        self.at = state;
        self.notched = None;
        self.revision = next_revision();
        Some(recipe)
    }
}

/// The histories of this session.
#[derive(Debug, Default)]
pub struct EditHistory {
    photos: HashMap<String, Timeline>,
}

impl EditHistory {
    /// A change of `photo`, which shows the picture `of`, from `before` to `after`. What could be redone is gone; the
    /// oldest step goes when the limit is reached.
    pub fn push(&mut self, photo: &str, of: Fingerprint, before: EditRecipe, after: EditRecipe) {
        if before == after {
            return;
        }
        let entry = self.photos.entry(ignore_case_key(photo)).or_insert_with(|| Timeline {
            photo: photo.to_owned(),
            of,
            states: vec![before.clone()],
            at: 0,
            notched: None,
            revision: 0,
        });
        if !entry.leads_to(of, &before) {
            entry.of = of;
            entry.states = vec![before];
            entry.at = 0;
        }
        entry.states.truncate(entry.at + 1);
        entry.states.push(after);
        if entry.states.len() > EDIT_HISTORY_LIMIT + 1 {
            entry.states.remove(0);
        }
        entry.at = entry.states.len() - 1;
        entry.notched = None;
        entry.revision = next_revision();
    }

    /// As [`Self::push`] for a wheel notch on `spot`: notches that follow each other are one step, which goes when they
    /// lead back to where they began.
    pub fn push_notch(&mut self, photo: &str, of: Fingerprint, before: EditRecipe, after: EditRecipe, spot: usize) {
        let key = ignore_case_key(photo);
        if let Some(entry) = self.photos.get_mut(&key)
            && entry.notched == Some(spot)
            && entry.leads_to(of, &before)
        {
            // A move in the history ends the notches, so `at` is the newest state.
            if entry.at.checked_sub(1).and_then(|back| entry.states.get(back)) == Some(&after) {
                entry.states.pop();
                entry.at -= 1;
                entry.notched = None;
            } else if let Some(newest) = entry.states.get_mut(entry.at) {
                *newest = after;
            }
            entry.revision = next_revision();
            return;
        }
        self.push(photo, of, before, after);
        if let Some(entry) = self.photos.get_mut(&key) {
            entry.notched = Some(spot);
        }
    }

    /// The camera match of `photo` was measured: every state that waited for it holds it, so that no step loses it.
    pub fn fill_camera_match(&mut self, photo: &str, of: Fingerprint, found: i32) {
        let Some(entry) = self.photos.get_mut(&ignore_case_key(photo)) else {
            return;
        };
        if entry.of != of {
            return;
        }
        for state in entry.states.iter_mut().filter(|state| state.raw.needs_camera_match()) {
            state.raw.base_exposure = Some(found);
            entry.revision = next_revision();
        }
    }

    /// The next notch of the wheel begins a step of its own.
    pub fn end_notches(&mut self) {
        for entry in self.photos.values_mut() {
            entry.notched = None;
        }
    }

    /// The recipe before the last change of `photo`, whose recipe is now `current`; `None` at the oldest state.
    pub fn undo(&mut self, photo: &str, of: Fingerprint, current: &EditRecipe) -> Option<EditRecipe> {
        let entry = self.live(photo, of, current)?;
        let to = entry.at.checked_sub(1)?;
        entry.move_to(to)
    }

    /// The recipe the last undo or jump back left; `None` at the newest state.
    pub fn redo(&mut self, photo: &str, of: Fingerprint, current: &EditRecipe) -> Option<EditRecipe> {
        let entry = self.live(photo, of, current)?;
        entry.move_to(entry.at + 1)
    }

    /// The recipe at `state` of [`Self::view`], without adding a step.
    /// `expected` is the recipe the row showed; another one at `state` is refused.
    pub fn jump(
        &mut self,
        photo: &str,
        of: Fingerprint,
        current: &EditRecipe,
        state: usize,
        expected: &EditRecipe,
    ) -> Option<EditRecipe> {
        let entry = self.live(photo, of, current)?;
        if entry.states.get(state) != Some(expected) {
            return None;
        }
        entry.move_to(state)
    }

    /// The states of `photo`, oldest first, and the index of the current one; `None` without a history that leads to
    /// `current`.
    #[must_use]
    pub fn view(&self, photo: &str, of: Fingerprint, current: &EditRecipe) -> Option<(&[EditRecipe], usize)> {
        let entry = self.photos.get(&ignore_case_key(photo))?;
        entry
            .leads_to(of, current)
            .then_some((entry.states.as_slice(), entry.at))
    }

    /// Tells apart what [`Self::view`] would answer, without copying a state: 0 for `None`.
    #[must_use]
    pub fn stamp(&self, photo: &str, of: Fingerprint, current: &EditRecipe) -> u64 {
        self.photos
            .get(&ignore_case_key(photo))
            .filter(|entry| entry.leads_to(of, current))
            .map_or(0, |entry| entry.revision)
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
        let moved: Vec<Timeline> = keys.iter().filter_map(|key| self.photos.remove(key)).collect();
        for (_, renamed) in renames.iter() {
            self.forget(renamed);
        }
        for mut entry in moved {
            if let Some(renamed) = renames.get(&entry.photo) {
                entry.photo.clone_from(renamed);
                entry.revision = next_revision();
            }
            self.photos.insert(ignore_case_key(&entry.photo), entry);
        }
    }

    /// The history of `photo`, ended when it does not lead to `current` of the picture `of`.
    fn live(&mut self, photo: &str, of: Fingerprint, current: &EditRecipe) -> Option<&mut Timeline> {
        let key = ignore_case_key(photo);
        if !self.photos.get(&key)?.leads_to(of, current) {
            self.photos.remove(&key);
            return None;
        }
        self.photos.get_mut(&key)
    }
}
