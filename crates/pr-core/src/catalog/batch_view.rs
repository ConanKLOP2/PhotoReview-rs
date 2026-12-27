//! Rust-only (no C# counterpart, multi-select S6): a batch takes many photos out of [`ReviewCatalog`] before its file
//! work and puts back, with their full entries, the ones that failed or were undone.

use std::collections::{HashMap, HashSet};

use super::review_catalog::ReviewCatalog;
use super::view_state::{entry_paths, expanded, rank_of, ranks};
use crate::catalog::types::CatalogEntry;
use crate::text::ignore_case_key;

/// One entry [`ReviewCatalog::take_out`] removed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TakenOut {
    pub entry: CatalogEntry,
    /// The visible index it had; `-1` for a photo the view hid.
    pub index: i32,
}

impl ReviewCatalog {
    /// Removes the entries that hold any of `paths` (a capture goes whole, whichever member is named), shown ones
    /// first in list order. The current photo stays; when it goes, the next one left takes its place, else the
    /// previous one. Starts the base order, so [`put_back`](Self::put_back) knows each place. A collapsed stack that
    /// loses its shown photo lists its next one in that place, as with [`remove`](Self::remove).
    pub fn take_out(&mut self, paths: &[String]) -> Vec<TakenOut> {
        self.assert_owner_thread("TakeOut");
        let wanted: HashSet<String> = paths
            .iter()
            .filter(|path| !path.trim().is_empty())
            .map(|path| ignore_case_key(path))
            .collect();
        if !self
            .entries
            .iter()
            .chain(&self.view.hidden)
            .any(|entry| holds_any(entry, &wanted))
        {
            return Vec::new();
        }
        if self.view.base_order.is_none() {
            self.view.base_order = Some(expanded(&self.entries));
        }

        // The hidden ones first: a stack must not promote a photo that goes too.
        let (gone_hidden, kept_hidden): (Vec<CatalogEntry>, Vec<CatalogEntry>) = std::mem::take(&mut self.view.hidden)
            .into_iter()
            .partition(|entry| holds_any(entry, &wanted));
        self.view.hidden = kept_hidden;
        for entry in &gone_hidden {
            self.view.leave_stack(entry);
        }

        let gone = self.current().filter(|entry| holds_any(entry, &wanted)).cloned();
        let old_current = usize::try_from(self.current_index).unwrap_or(0);
        let mut taken: Vec<TakenOut> = Vec::new();
        let mut kept: Vec<CatalogEntry> = Vec::with_capacity(self.entries.len());
        let mut next_current: Option<usize> = None;
        for (i, mut entry) in std::mem::take(&mut self.entries).into_iter().enumerate() {
            if holds_any(&entry, &wanted) {
                let next = self.view.leave_stack(&entry);
                taken.push(TakenOut { entry, index: i as i32 });
                let Some(next) = next else {
                    continue;
                };
                entry = next;
            }
            if next_current.is_none() && i >= old_current {
                next_current = Some(kept.len());
            }
            kept.push(entry);
        }
        self.entries = kept;
        taken.extend(gone_hidden.into_iter().map(|entry| TakenOut { entry, index: -1 }));

        self.view.record_taken(taken.iter().map(|item| &item.entry));
        self.invalidate_index();
        self.current_index = match self.entries.len().checked_sub(1) {
            Some(last) => next_current.unwrap_or(last) as i32,
            None => -1,
        };
        let emptied = self.entries.is_empty() && !self.view.hidden.is_empty();
        self.drop_emptied_view(gone.as_ref());
        if emptied {
            // The view comes back with whichever of them returns.
            self.view.dropped_paths = taken
                .iter()
                .flat_map(|item| entry_paths(&item.entry))
                .map(str::to_owned)
                .collect();
        }
        taken
    }

    /// Lists the taken entries again at their places and returns how many. A lone photo that is a member of a returning
    /// capture is replaced by the capture; an entry with a path that is otherwise listed is left out. The current photo
    /// stays current.
    pub fn put_back(&mut self, entries: Vec<TakenOut>) -> usize {
        self.assert_owner_thread("PutBack");
        // Path key -> whether the entry listing it is a lone photo.
        let mut listed: HashMap<String, bool> = HashMap::new();
        for entry in self.entries.iter().chain(&self.view.hidden) {
            for path in entry_paths(entry) {
                listed
                    .entry(ignore_case_key(path))
                    .or_insert(entry.capture_group.is_none());
            }
        }
        let mut replaced: HashSet<String> = HashSet::new();
        let mut back: Vec<TakenOut> = Vec::with_capacity(entries.len());
        for item in entries {
            let keys: Vec<String> = entry_paths(&item.entry).map(ignore_case_key).collect();
            let grouped = item.entry.capture_group.is_some();
            if keys
                .iter()
                .any(|key| listed.get(key).is_some_and(|&lone| !(grouped && lone)))
            {
                continue;
            }
            for key in keys {
                if listed.insert(key.clone(), false).is_some() {
                    replaced.insert(key);
                }
            }
            back.push(item);
        }
        if back.is_empty() {
            return 0;
        }
        let count = back.len();
        let current = self.current().map(|entry| entry.path().to_owned());
        if !replaced.is_empty() {
            self.entries
                .retain(|entry| !replaced.contains(&ignore_case_key(entry.path())));
            self.view
                .hidden
                .retain(|entry| !replaced.contains(&ignore_case_key(entry.path())));
        }
        self.place_taken(back);
        self.invalidate_index();
        self.current_index = current.map_or(0, |path| self.index_of(&path));
        count
    }

    /// The batch form of `restore_position`: by the applied view order, else by the base order, else by the index.
    fn place_taken(&mut self, back: Vec<TakenOut>) {
        if self.view.base_order.is_none() {
            merge_by_index(&mut self.entries, back);
            return;
        }
        let mut rest = back;
        if let Some(order) = &self.view.view_order {
            let map = ranks(order);
            rest = merge_by_rank(&mut self.entries, rest, &map);
            // The view never ordered these: their place by the base order is only right without a sort.
            self.view
                .unplaced
                .extend(rest.iter().map(|item| item.entry.path().to_owned()));
        }
        let map = ranks(self.base_paths());
        let unknown = merge_by_rank(&mut self.entries, rest, &map);
        if unknown.is_empty() {
            return;
        }
        let keys: HashSet<String> = unknown.iter().map(|item| ignore_case_key(item.entry.path())).collect();
        merge_by_index(&mut self.entries, unknown);
        let added: Vec<(Vec<String>, Option<String>)> = self
            .entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| keys.contains(&ignore_case_key(entry.path())))
            .map(|(i, entry)| {
                let after = i.checked_sub(1).map(|i| self.entries[i].path().to_owned());
                (entry_paths(entry).map(str::to_owned).collect(), after)
            })
            .collect();
        for (paths, after) in added {
            self.remember_base_position(&paths, after.as_deref());
        }
    }
}

fn holds_any(entry: &CatalogEntry, keys: &HashSet<String>) -> bool {
    entry_paths(entry).any(|path| keys.contains(&ignore_case_key(path)))
}

/// Puts each entry that `map` ranks before the first listed one ranked after it; returns those `map` does not know.
fn merge_by_rank(entries: &mut Vec<CatalogEntry>, back: Vec<TakenOut>, map: &HashMap<String, usize>) -> Vec<TakenOut> {
    let mut ranked: Vec<(usize, CatalogEntry)> = Vec::with_capacity(back.len());
    let mut unknown: Vec<TakenOut> = Vec::new();
    for item in back {
        match rank_of(map, &item.entry) {
            Some(rank) => ranked.push((rank, item.entry)),
            None => unknown.push(item),
        }
    }
    if ranked.is_empty() {
        return unknown;
    }
    ranked.sort_by_key(|(rank, _)| *rank);
    let mut ranked = ranked.into_iter().peekable();
    for entry in std::mem::take(entries) {
        if let Some(rank) = rank_of(map, &entry) {
            while let Some((_, returning)) = ranked.next_if(|(own, _)| *own < rank) {
                entries.push(returning);
            }
        }
        entries.push(entry);
    }
    entries.extend(ranked.map(|(_, entry)| entry));
    unknown
}

/// Puts each entry at the index it had, or at the end of a list that is now shorter.
fn merge_by_index(entries: &mut Vec<CatalogEntry>, mut back: Vec<TakenOut>) {
    back.sort_by_key(|item| item.index);
    let mut back = back.into_iter().peekable();
    for entry in std::mem::take(entries) {
        while let Some(item) = back.next_if(|item| usize::try_from(item.index).unwrap_or(0) <= entries.len()) {
            entries.push(item.entry);
        }
        entries.push(entry);
    }
    entries.extend(back.map(|item| item.entry));
}
