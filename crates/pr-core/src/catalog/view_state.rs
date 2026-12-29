//! Rust-only (no C# counterpart, docs/LIGHTROOM-PLAN.md L2): a filtered or sorted view inside [`ReviewCatalog`].
//!
//! `ReviewCatalog::entries` stays the visible list; filtered-out entries live in `hidden`. From the first `apply_view`,
//! `take_out` or `add_files` until `reset` or `replace_order`, `base_order` remembers the unfiltered order, removed
//! photos included, so an undo returns a photo to its place in that order and not to a visible index. Before that
//! nothing here changes any behaviour.

use std::collections::{HashMap, HashSet};

use super::review_catalog::ReviewCatalog;
use crate::catalog::stack_view::StackGroup;
use crate::catalog::types::CatalogEntry;
use crate::file_actions::rename::PathKeyMap;
use crate::text::{eq_ignore_case, ignore_case_key};

/// Removed entries whose size and time are kept for a later restore; the map is cleared when it is full.
const MAX_REMEMBERED_REMOVED: usize = 256;

/// What [`ReviewCatalog::apply_view`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ViewOutcome {
    Applied {
        shown: usize,
        hidden: usize,
    },
    /// Nothing would be visible: the view was not applied (an earlier one is cleared) and every photo is shown.
    Dropped,
}

#[derive(Debug, Default)]
pub(super) struct ViewState {
    /// Every image path (capture-group members adjacent) in unfiltered order; `None` before the first view or batch.
    pub(super) base_order: Option<Vec<String>>,
    /// The order of the visible list as applied; `Some` while a view is active.
    pub(super) view_order: Option<Vec<String>>,
    /// Filtered-out entries; non-empty only while a view is active.
    pub(super) hidden: Vec<CatalogEntry>,
    /// Removed entries by `ignore_case_key(path)`.
    removed: HashMap<String, CatalogEntry>,
    /// The view was dropped because a removal emptied the visible list; read once.
    dropped: bool,
    /// The image paths of the entries whose removal dropped the view.
    pub(super) dropped_paths: Vec<String>,
    /// Entries the applied view never ordered: shown ones put back (see [`ReviewCatalog::place_in_view`]) and hidden
    /// ones `add_files` brought.
    pub(super) unplaced: Vec<String>,
    /// The collapsed stacks of the applied view (see [`ReviewCatalog::set_stack_groups`]).
    stacks: Vec<StackGroup>,
}

/// The entry path, then the other image members of its capture group.
pub(super) fn entry_paths(entry: &CatalogEntry) -> impl Iterator<Item = &str> {
    std::iter::once(entry.path()).chain(
        entry
            .capture_group
            .iter()
            .flat_map(|group| group.image_paths())
            .map(String::as_str)
            .filter(|member| !eq_ignore_case(member, entry.path())),
    )
}

pub(super) fn expanded(entries: &[CatalogEntry]) -> Vec<String> {
    entries.iter().flat_map(entry_paths).map(str::to_owned).collect()
}

/// `ignore_case_key(path)` -> first position in `order`.
pub(super) fn ranks(order: &[String]) -> HashMap<String, usize> {
    let mut map = HashMap::with_capacity(order.len());
    for (rank, path) in order.iter().enumerate() {
        map.entry(ignore_case_key(path)).or_insert(rank);
    }
    map
}

pub(super) fn rank_of(map: &HashMap<String, usize>, entry: &CatalogEntry) -> Option<usize> {
    entry_paths(entry).find_map(|path| map.get(&ignore_case_key(path)).copied())
}

/// Position of the first entry ranked after `rank`, else the end.
fn position_after(entries: &[CatalogEntry], map: &HashMap<String, usize>, rank: usize) -> usize {
    entries
        .iter()
        .position(|entry| rank_of(map, entry).is_some_and(|other| other > rank))
        .unwrap_or(entries.len())
}

impl ViewState {
    pub(super) fn hidden_position(&self, path: &str) -> Option<usize> {
        self.hidden
            .iter()
            .position(|entry| entry_paths(entry).any(|p| eq_ignore_case(p, path)))
    }

    pub(super) fn record_removed(&mut self, entry: &CatalogEntry) {
        if self.removed.len() >= MAX_REMEMBERED_REMOVED {
            self.removed.clear();
        }
        self.removed.insert(ignore_case_key(entry.path()), entry.clone());
    }

    /// The remembered removed entries, in no particular order.
    pub(super) fn removed_entries(&self) -> impl Iterator<Item = &CatalogEntry> {
        self.removed.values()
    }

    /// [`record_removed`](Self::record_removed) for a batch: the limit never cuts one batch in two.
    pub(super) fn record_taken<'a>(&mut self, entries: impl ExactSizeIterator<Item = &'a CatalogEntry>) {
        if self.removed.len() + entries.len() > MAX_REMEMBERED_REMOVED {
            self.removed.clear();
        }
        for entry in entries {
            self.removed.insert(ignore_case_key(entry.path()), entry.clone());
        }
    }

    /// `gone` left the list. A stack that folded it away gets shorter; when it was the shown one of a stack, the next
    /// member still hidden is taken out of `hidden` and returned: it has to stand where `gone` stood.
    pub(super) fn leave_stack(&mut self, gone: &CatalogEntry) -> Option<CatalogEntry> {
        let is_gone = |path: &str| entry_paths(gone).any(|own| eq_ignore_case(own, path));
        let at = self
            .stacks
            .iter()
            .position(|stack| is_gone(&stack.shown) || stack.others.iter().any(|path| is_gone(path)))?;
        let mut stack = self.stacks.remove(at);
        let was_shown = is_gone(&stack.shown);
        stack.others.retain(|path| !is_gone(path));
        let mut next = None;
        while was_shown && next.is_none() && !stack.others.is_empty() {
            let path = stack.others.remove(0);
            if let Some(hidden) = self.hidden_position(&path) {
                let entry = self.hidden.remove(hidden);
                stack.shown = entry.path().to_owned();
                next = Some(entry);
            }
        }
        // Behind the paths of `gone`, so an undo puts it back in front of its successor.
        if let (Some(entry), Some(order)) = (&next, self.view_order.as_mut()) {
            order.retain(|path| !entry_paths(entry).any(|own| eq_ignore_case(own, path)));
            if let Some(last) = order.iter().rposition(|path| is_gone(path)) {
                for (offset, path) in entry_paths(entry).enumerate() {
                    order.insert(last + 1 + offset, path.to_owned());
                }
            }
        }
        if (!was_shown || next.is_some()) && !stack.others.is_empty() {
            self.stacks.insert(at, stack);
        }
        next
    }

    /// The entry `old` goes on as the file `new` (its pair lost a half).
    pub(super) fn respell_stacks(&mut self, old: &CatalogEntry, new: &str) {
        for stack in &mut self.stacks {
            for path in std::iter::once(&mut stack.shown).chain(&mut stack.others) {
                if entry_paths(old).any(|own| eq_ignore_case(own, path)) {
                    new.clone_into(path);
                }
            }
        }
    }

    /// A restored entry gets back the size, time and dimensions it had when it was removed. Only with a base order.
    pub(super) fn fill_stats(&self, entry: &mut CatalogEntry) {
        if self.base_order.is_none() {
            return;
        }
        if let Some(old) = self.removed.get(&ignore_case_key(entry.path())) {
            entry.length = old.length;
            entry.last_write_utc = old.last_write_utc;
            entry.width = old.width;
            entry.height = old.height;
        }
    }

    /// `old_paths`: the image paths the renamed entries had. A removed photo that held one of their new names loses its
    /// slot, else the order would list that name twice.
    pub(super) fn rekey(&mut self, renames: &PathKeyMap, old_paths: &[String]) {
        let targets: HashSet<String> = old_paths
            .iter()
            .filter_map(|old| renames.get(old))
            .map(|new| ignore_case_key(new))
            .collect();
        for order in self.base_order.iter_mut().chain(self.view_order.iter_mut()) {
            order.retain(|path| renames.get(path).is_some() || !targets.contains(&ignore_case_key(path)));
        }
        let orders = self.base_order.iter_mut().chain(self.view_order.iter_mut());
        for path in orders.flatten() {
            if let Some(new) = renames.get(path) {
                path.clone_from(new);
            }
        }
        let stacked = self
            .stacks
            .iter_mut()
            .flat_map(|stack| std::iter::once(&mut stack.shown).chain(&mut stack.others));
        for path in self.unplaced.iter_mut().chain(stacked) {
            if let Some(new) = renames.get(path) {
                path.clone_from(new);
            }
        }
        for (from, to) in renames.iter() {
            if let Some(entry) = self.removed.remove(&ignore_case_key(from)) {
                if let Ok(entry) = entry.with_path(to.clone()) {
                    self.removed.insert(ignore_case_key(to), entry);
                }
            }
        }
    }
}

impl ReviewCatalog {
    pub fn view_active(&self) -> bool {
        self.view.view_order.is_some()
    }

    /// True once a view was applied or photos were taken out since the last `reset`/`replace_order`: restores then
    /// follow the base order.
    pub fn tracks_base_order(&self) -> bool {
        self.view.base_order.is_some()
    }

    pub fn hidden_count(&self) -> usize {
        self.view.hidden.len()
    }

    pub fn hidden_entries(&self) -> &[CatalogEntry] {
        &self.view.hidden
    }

    /// True once after a removal emptied the visible list and so dropped the view (the caller tells the user).
    pub fn take_view_dropped(&mut self) -> bool {
        std::mem::take(&mut self.view.dropped)
    }

    /// The image paths of the photos whose removal dropped the view last.
    pub fn dropped_paths(&self) -> &[String] {
        &self.view.dropped_paths
    }

    /// True while a photo put back or added has no place in the order of the applied view.
    pub fn has_unplaced(&self) -> bool {
        !self.view.unplaced.is_empty()
    }

    /// Those photos; they are not reported again.
    pub fn take_unplaced(&mut self) -> Vec<String> {
        std::mem::take(&mut self.view.unplaced)
    }

    /// Moves the shown entries of `paths` to their place in `order`; the other photos stay where they are and the
    /// current photo stays current. True when the visible list changed.
    pub fn place_in_view(&mut self, paths: &[String], order: &[String]) -> bool {
        self.assert_owner_thread("PlaceInView");
        if !self.view_active() {
            return false;
        }
        let current = self.current().map(|entry| entry.path().to_owned());
        let before = self.paths();
        let map = ranks(order);
        let mut moved = Vec::new();
        for path in paths {
            let at = self
                .entries
                .iter()
                .position(|entry| entry_paths(entry).any(|p| eq_ignore_case(p, path)));
            if let Some(at) = at {
                moved.push(self.entries.remove(at));
            }
        }
        moved.sort_by_key(|entry| rank_of(&map, entry).unwrap_or(usize::MAX));
        for entry in moved {
            let rank = rank_of(&map, &entry).unwrap_or(usize::MAX);
            // A later restore finds the entry in the view order.
            if let Some(view) = self.view.view_order.as_mut() {
                view.retain(|p| !entry_paths(&entry).any(|own| eq_ignore_case(own, p)));
                let at = view
                    .iter()
                    .position(|p| map.get(&ignore_case_key(p)).is_some_and(|&other| other > rank))
                    .unwrap_or(view.len());
                for (offset, path) in entry_paths(&entry).enumerate() {
                    view.insert(at + offset, path.to_owned());
                }
            }
            let at = position_after(&self.entries, &map, rank);
            self.entries.insert(at, entry);
        }
        self.invalidate_index();
        self.current_index = current.map_or(-1, |path| self.index_of(&path));
        before != self.paths()
    }

    /// Visible and hidden entries in unfiltered order (the planner's input).
    pub fn base_entries(&self) -> Vec<CatalogEntry> {
        self.base_entry_refs().into_iter().cloned().collect()
    }

    /// The entries of [`base_entry_refs`](Self::base_entry_refs) in no particular order, for counting: nothing is
    /// collected or sorted.
    pub fn all_entries(&self) -> impl Iterator<Item = &CatalogEntry> {
        self.entries.iter().chain(&self.view.hidden)
    }

    /// [`base_entries`](Self::base_entries) without copying the entries.
    pub fn base_entry_refs(&self) -> Vec<&CatalogEntry> {
        let mut all: Vec<&CatalogEntry> = self.entries.iter().chain(&self.view.hidden).collect();
        if let Some(base) = &self.view.base_order {
            let map = ranks(base);
            // Stable: entries unknown to the base order keep their place at the end.
            all.sort_by_cached_key(|entry| rank_of(&map, entry).unwrap_or(usize::MAX));
        }
        all
    }

    /// The remembered base order, removed photos included; empty before the first view or batch.
    pub fn base_paths(&self) -> &[String] {
        self.view.base_order.as_deref().unwrap_or_default()
    }

    pub fn in_base_order(&self, path: &str) -> bool {
        self.base_paths().iter().any(|p| eq_ignore_case(p, path))
    }

    /// The path of the listed entry before `path` in the unfiltered order (hidden ones count).
    pub fn previous_path_in_order(&self, path: &str) -> Option<String> {
        let Some(base) = &self.view.base_order else {
            let index = usize::try_from(self.index_of(path)).ok()?;
            return Some(self.entries.get(index.checked_sub(1)?)?.path().to_owned());
        };
        let map = ranks(base);
        // Each entry with its sort key in `base_entry_refs`: (rank, position before the sort).
        let keyed: Vec<((usize, usize), &CatalogEntry)> = self
            .entries
            .iter()
            .chain(&self.view.hidden)
            .enumerate()
            .map(|(position, entry)| ((rank_of(&map, entry).unwrap_or(usize::MAX), position), entry))
            .collect();
        let source = keyed
            .iter()
            .filter(|(_, entry)| entry_paths(entry).any(|p| eq_ignore_case(p, path)))
            .map(|&(key, _)| key)
            .min()?;
        keyed
            .iter()
            .filter(|&&(key, _)| key < source)
            .max_by_key(|&&(key, _)| key)
            .map(|(_, entry)| entry.path().to_owned())
    }

    /// Gives photos the base order does not know (removed before the first view) a place: next to a known one of
    /// `paths`, else after `after`, else (`None`) at the front. No-op without a base order.
    pub fn remember_base_position(&mut self, paths: &[String], after: Option<&str>) {
        self.assert_owner_thread("RememberBasePosition");
        let Some(base) = self.view.base_order.as_mut() else {
            return;
        };
        let find = |base: &[String], path: &str| base.iter().position(|p| eq_ignore_case(p, path));
        let mut at = match paths.iter().find_map(|path| find(base, path)) {
            Some(known) => known + 1,
            None => after.map_or(0, |after| find(base, after).map_or(base.len(), |i| i + 1)),
        };
        for path in paths {
            if find(base, path).is_none() {
                base.insert(at, path.clone());
                at += 1;
            }
        }
    }

    /// Remembers the collapsed stacks of the view just applied, so that removing a shown photo (`remove`,
    /// `remove_paths`, `take_out`) lists the next one of its stack in its place. Only a shown photo that is listed and
    /// members the view hides are kept. Every `apply_view`, `clear_view` and `reset` forgets them; after `restore` or
    /// `put_back` the caller arranges again.
    pub fn set_stack_groups(&mut self, groups: &[StackGroup]) {
        self.assert_owner_thread("SetStackGroups");
        let mut stacks = Vec::new();
        for group in groups.iter().filter(|group| group.collapsed) {
            if self.index_of(&group.shown) < 0 {
                continue;
            }
            let mut stack = group.clone();
            stack.others.retain(|path| self.view.hidden_position(path).is_some());
            if !stack.others.is_empty() {
                stacks.push(stack);
            }
        }
        self.view.stacks = stacks;
    }

    /// The collapsed stacks as they are now.
    pub fn stack_groups(&self) -> &[StackGroup] {
        &self.view.stacks
    }

    /// Shows the listed photos in that order and hides all the others. Unknown paths and repeats are ignored. The
    /// current photo stays when it is shown; else the next shown one in the unfiltered order, else the previous one.
    pub fn apply_view(&mut self, visible: &[String]) -> ViewOutcome {
        self.assert_owner_thread("ApplyView");
        // An unread "dropped" notice is stale once the caller applies a new view.
        self.view.dropped = false;
        self.view.unplaced.clear();
        self.view.stacks.clear();
        if self.entries.is_empty() && self.view.hidden.is_empty() {
            return ViewOutcome::Applied { shown: 0, hidden: 0 };
        }
        let all = self.base_entries();
        let mut by_path: HashMap<String, usize> = HashMap::new();
        for (i, entry) in all.iter().enumerate() {
            for path in entry_paths(entry) {
                by_path.entry(ignore_case_key(path)).or_insert(i);
            }
        }
        let mut taken = vec![false; all.len()];
        let mut picked: Vec<usize> = Vec::new();
        for path in visible {
            if let Some(&i) = by_path.get(&ignore_case_key(path))
                && !std::mem::replace(&mut taken[i], true)
            {
                picked.push(i);
            }
        }
        if picked.is_empty() {
            self.clear_view();
            return ViewOutcome::Dropped;
        }

        let current = self
            .current()
            .and_then(|entry| by_path.get(&ignore_case_key(entry.path())).copied())
            .unwrap_or(0);
        let target = (current..all.len())
            .chain((0..current).rev())
            .find(|&i| taken[i])
            .and_then(|i| picked.iter().position(|&p| p == i))
            .unwrap_or(0);

        if self.view.base_order.is_none() {
            self.view.base_order = Some(expanded(&all));
        }
        self.view.hidden = all
            .iter()
            .zip(&taken)
            .filter(|(_, taken)| !**taken)
            .map(|(entry, _)| entry.clone())
            .collect();
        self.entries = picked.iter().map(|&i| all[i].clone()).collect();
        self.view.view_order = Some(expanded(&self.entries));
        self.current_index = target as i32;
        self.invalidate_index();
        ViewOutcome::Applied {
            shown: self.entries.len(),
            hidden: self.view.hidden.len(),
        }
    }

    /// Shows every photo again in the unfiltered order; the current photo stays. False when no view is active.
    pub fn clear_view(&mut self) -> bool {
        self.assert_owner_thread("ClearView");
        self.view.stacks.clear();
        if !self.view_active() {
            return false;
        }
        let current = self.current().map(|entry| entry.path().to_owned());
        self.entries = self.base_entries();
        self.view.hidden.clear();
        self.view.view_order = None;
        self.view.unplaced.clear();
        self.invalidate_index();
        let index = current.map_or(-1, |path| self.index_of(&path));
        self.current_index = if index >= 0 {
            index
        } else if self.entries.is_empty() {
            -1
        } else {
            0
        };
        true
    }

    /// A removal emptied the visible list while photos are hidden: show everything, standing at the photo that
    /// followed `gone` in the unfiltered order (else the last one).
    pub(super) fn drop_emptied_view(&mut self, gone: Option<&CatalogEntry>) {
        if !self.entries.is_empty() || self.view.hidden.is_empty() {
            return;
        }
        let map = ranks(self.base_paths());
        let rank = gone.and_then(|entry| rank_of(&map, entry));
        self.clear_view();
        self.view.dropped = true;
        self.view.dropped_paths = gone.map_or_else(Vec::new, |entry| entry_paths(entry).map(str::to_owned).collect());
        let next = rank.map_or(0, |rank| position_after(&self.entries, &map, rank));
        self.current_index = next.min(self.entries.len().saturating_sub(1)) as i32;
    }

    /// Where a restored entry goes: `fallback` (clamped) without a base order; else by the applied view order, else
    /// by the base order. An entry neither knows goes to `fallback` and joins the base order there.
    pub(super) fn restore_position(&mut self, entry: &CatalogEntry, fallback: i32) -> usize {
        let clamped = fallback.clamp(0, self.entries.len() as i32) as usize;
        let Some(base) = &self.view.base_order else {
            return clamped;
        };
        if let Some(order) = &self.view.view_order {
            let map = ranks(order);
            if let Some(rank) = rank_of(&map, entry) {
                return position_after(&self.entries, &map, rank);
            }
            // The view never ordered it: its place by the base order below is only right without a sort.
            self.view.unplaced.push(entry.path().to_owned());
        }
        let map = ranks(base);
        if let Some(rank) = rank_of(&map, entry) {
            return position_after(&self.entries, &map, rank);
        }
        let after = clamped
            .checked_sub(1)
            .and_then(|i| self.entries.get(i))
            .map(|previous| previous.path().to_owned());
        let paths: Vec<String> = entry_paths(entry).map(str::to_owned).collect();
        self.remember_base_position(&paths, after.as_deref());
        clamped
    }

    /// Inserts one entry at its restore position and keeps the current photo current.
    pub(super) fn insert_restored(&mut self, mut entry: CatalogEntry, fallback: i32) {
        self.view.fill_stats(&mut entry);
        let at = self.restore_position(&entry, fallback);
        self.entries.insert(at, entry);
        let at = at as i32;
        if self.current_index < 0 {
            self.current_index = at;
        } else if at <= self.current_index {
            self.current_index += 1;
        }
    }
}
