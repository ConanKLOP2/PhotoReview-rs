//! Rust-only, no C# counterpart: the photos selected to be acted on together. A set of its own, not the survey marks.
//!
//! Pure module: no I/O. The set is empty or holds two or more photos, the shown one among them. It belongs to one
//! [`ListStamp`]: under any other stamp it reads as empty.

use std::collections::HashSet;

use pr_core::text::ignore_case_key;

/// The list a selection was made in.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ListStamp {
    /// The folder load epoch of the main view model.
    pub folder: i64,
    /// `ReviewCatalog::structural_version`: membership and order.
    pub list: i32,
}

/// A selecting gesture. The indexes are positions in the shown list.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SelectOp {
    /// Ctrl+click.
    Toggle(usize),
    /// Shift+click: the shown photo to the clicked one, replacing the set.
    Range(usize),
    /// Ctrl+A.
    All,
}

/// The selected photos, compared OrdinalIgnoreCase.
#[derive(Debug, Default)]
pub struct PhotoSelection {
    /// `None` exactly while `keys` is empty.
    stamp: Option<ListStamp>,
    keys: HashSet<String>,
    /// Changes whenever the set does.
    pub revision: u64,
}

// `len` depends on a stamp, so there is no parameterless `is_empty` to pair it with.
#[allow(clippy::len_without_is_empty)]
impl PhotoSelection {
    /// Applies `op` to the list `visible`, in which `current` is shown. Returns the index that must become current, if
    /// it changes: the nearest selected photo (the later one of two equally near) after the shown one is taken out.
    /// An index outside `visible` changes nothing.
    pub fn apply(&mut self, op: SelectOp, visible: &[String], current: usize, stamp: ListStamp) -> Option<usize> {
        let shown = visible.get(current)?;
        match op {
            SelectOp::Toggle(index) => {
                let key = ignore_case_key(visible.get(index)?);
                let mut keys = if self.contains(shown, stamp) {
                    self.keys.clone()
                } else {
                    HashSet::from([ignore_case_key(shown)])
                };
                let mut next = None;
                if !keys.insert(key.clone()) {
                    keys.remove(&key);
                    if index == current {
                        next = nearest(visible, &keys, current);
                    }
                }
                self.store(keys, stamp);
                next
            }
            SelectOp::Range(index) => {
                visible.get(index)?;
                let range = &visible[current.min(index)..=current.max(index)];
                self.store(keys_of(range), stamp);
                None
            }
            SelectOp::All => {
                self.store(keys_of(visible), stamp);
                None
            }
        }
    }

    /// `current` is shown now: clears unless it is selected and the stamp fits. True when cleared.
    pub fn follow(&mut self, current: &str, stamp: ListStamp) -> bool {
        !self.contains(current, stamp) && self.clear()
    }

    /// Selects exactly `paths`. Empty unless `current` is one of them and there are two or more.
    pub fn replace(&mut self, paths: &[String], current: &str, stamp: ListStamp) {
        let keys = keys_of(paths);
        if keys.contains(&ignore_case_key(current)) {
            self.store(keys, stamp);
        } else {
            self.clear();
        }
    }

    /// True when something was selected.
    pub fn clear(&mut self) -> bool {
        if self.keys.is_empty() {
            return false;
        }
        self.keys.clear();
        self.stamp = None;
        self.revision = self.revision.wrapping_add(1);
        true
    }

    pub fn contains(&self, path: &str, stamp: ListStamp) -> bool {
        self.stamp == Some(stamp) && self.keys.contains(&ignore_case_key(path))
    }

    pub fn len(&self, stamp: ListStamp) -> usize {
        if self.stamp == Some(stamp) { self.keys.len() } else { 0 }
    }

    /// The selected photos in the order and spelling of `visible`.
    pub fn ordered(&self, visible: &[String], stamp: ListStamp) -> Vec<String> {
        visible
            .iter()
            .filter(|path| self.contains(path, stamp))
            .cloned()
            .collect()
    }

    fn store(&mut self, keys: HashSet<String>, stamp: ListStamp) {
        if keys.len() < 2 {
            self.clear();
        } else if self.stamp != Some(stamp) || self.keys != keys {
            self.stamp = Some(stamp);
            self.keys = keys;
            self.revision = self.revision.wrapping_add(1);
        }
    }
}

fn keys_of(paths: &[String]) -> HashSet<String> {
    paths.iter().map(|path| ignore_case_key(path)).collect()
}

fn nearest(visible: &[String], keys: &HashSet<String>, from: usize) -> Option<usize> {
    visible
        .iter()
        .enumerate()
        .filter(|(_, path)| keys.contains(&ignore_case_key(path)))
        .map(|(index, _)| index)
        .min_by_key(|&index| (index.abs_diff(from), index < from))
}
