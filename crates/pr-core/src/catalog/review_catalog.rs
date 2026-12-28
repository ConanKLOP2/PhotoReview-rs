//! Port of `PhotoReview.Core/Catalog/ReviewCatalog.cs` (C# baseline d92d6aae): the ordered image entries plus the current review position.
//! UI thread only: `ReviewCatalog` is `Send` but NOT `Sync` (interior `RefCell`/`Cell`); background consumers get an [`entries_snapshot`](ReviewCatalog::entries_snapshot).
//! With `debug_assertions`, a mutator called from a thread other than the bound one panics with the C# message ([`bind_to_current_thread`](ReviewCatalog::bind_to_current_thread)).
use std::cell::{Cell, RefCell};
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::thread::ThreadId;

use crate::abstractions::FileStat;
use crate::catalog::capture_groups;
use crate::catalog::compare::numbered_stem_base;
use crate::catalog::types::{
    CaptureGroup, CatalogEntry, JPEG_EXTENSIONS, RAW_EXTENSIONS, SUPPORTED_EXTENSIONS, WEBP_HEIC_EXTENSIONS,
    extension_in, get_extension, is_video_path,
};
use crate::catalog::view_state::{ViewState, entry_paths, expanded, rank_of, ranks};
use crate::model::RawPairMode;
use crate::text::dotnet_path::{get_directory_name, get_file_name, get_file_name_without_extension};
use crate::text::{eq_ignore_case, ignore_case_key, ordinal_upper};
use crate::time::DateTimeUtc;

/// `MaxRemovedBeforeRebuild`: after this many incremental removals the next lookup rebuilds the whole path index.
pub const MAX_REMOVED_BEFORE_REBUILD: usize = 64;

/// A path `get_full_path` could reject: only spaces, a NUL, or very long.
fn may_be_rejected(path: &str) -> bool {
    path.chars().all(|c| c == ' ')
        || path.contains('\0')
        // Far below the OS limit of 32 767 UTF-16 units: a longer path is left to `get_full_path`.
        || path.len() >= 4096
}

/// A file that arrived in the listed folder, for [`ReviewCatalog::add_files`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewFile {
    pub path: String,
    pub stat: FileStat,
}

/// What [`ReviewCatalog::add_files`] did: every given path is in exactly one of the lists.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Added {
    /// Files that got an entry of their own (for a capture that arrived whole, its representative).
    pub added: Vec<String>,
    /// Files that completed a capture: they share the entry of their partner.
    pub joined: Vec<String>,
    /// Blank, already listed, repeated in the call, or a video this list does not show.
    pub skipped: Vec<String>,
    /// The applied view listed and hid nothing any more, so it ended and the arrivals are shown unfiltered: a caller
    /// that still holds its filter has to apply it again.
    pub view_ended: bool,
}

/// One entry [`ReviewCatalog::add_files`] has to put into the list.
struct Arrival {
    entry: CatalogEntry,
    /// The entry path of the listed entry it takes the place of.
    replaces: Option<String>,
    /// What is left of a capture that stopped being one: placed by order, not where the capture stood.
    split: bool,
}

/// C# `ReviewCatalog`. Index-like values use `i32` with `-1` meaning "none" exactly like C# (`current_index`, `index_of`,
/// `remove`, `restore*`'s `index` parameter, which is clamped into `[0, count]` and may be negative); counts are `usize`.
#[derive(Debug)]
pub struct ReviewCatalog {
    // Shared with the sibling `catalog::rename` implementation; catalog mutation remains internal.
    pub(super) entries: Vec<CatalogEntry>,
    raw_pair_mode: RawPairMode,
    /// `None` = unbound (no owner check). C# `_ownerThreadId == 0`.
    owner_thread: Option<ThreadId>,
    /// `ignore_case_key(path)` -> position stored when the index was built (stale after incremental removals, see
    /// `removed_positions`). Holds the entry path AND, for a capture-group entry, each other image-member path.
    index_by_path: RefCell<HashMap<String, i32>>,
    index_dirty: Cell<bool>,
    /// Sorted positions (as stored in `index_by_path`) of entries removed since the last rebuild; the live index of a
    /// stored position is `stored - (number of removed positions below it)`.
    removed_positions: RefCell<Vec<i32>>,
    /// Two case-variant duplicate paths exist: a removal could unhide the second one, so removal must rebuild.
    index_has_duplicate_keys: Cell<bool>,
    index_rebuild_count: Cell<u32>,
    paths_cache: RefCell<Option<Arc<[String]>>>,
    structural_version: i32,
    /// Calls of [`reset`](Self::reset): whether the list was replaced since it was read.
    reset_count: u64,
    pub(super) current_index: i32,
    /// Rust-only filtered/sorted view (`catalog::view_state`).
    pub(super) view: ViewState,
    /// Rust-only: whether this list shows videos, so that an Undo may put one back into it.
    videos_listed: bool,
}

impl Default for ReviewCatalog {
    fn default() -> Self {
        Self::new()
    }
}

impl ReviewCatalog {
    /// `new ReviewCatalog()`: empty, `current_index == -1`, `structural_version == 0`, mode `Separate`, unbound,
    /// index dirty.
    pub fn new() -> Self {
        Self {
            entries: Vec::new(),
            raw_pair_mode: RawPairMode::Separate,
            owner_thread: None,
            index_by_path: RefCell::new(HashMap::new()),
            index_dirty: Cell::new(true),
            removed_positions: RefCell::new(Vec::new()),
            index_has_duplicate_keys: Cell::new(false),
            index_rebuild_count: Cell::new(0),
            paths_cache: RefCell::new(None),
            structural_version: 0,
            reset_count: 0,
            current_index: -1,
            view: ViewState::default(),
            videos_listed: false,
        }
    }

    /// Rust-only: whether [`restore`](Self::restore) and [`restore_members`](Self::restore_members) add entries for
    /// videos. Off by default: an undone video is then back on disk and gets no entry. Kept across `reset`.
    pub fn set_videos_listed(&mut self, videos_listed: bool) {
        self.videos_listed = videos_listed;
    }

    /// A restorable file this list does not show.
    fn is_hidden_video(&self, path: &str) -> bool {
        !self.videos_listed && is_video_path(path)
    }

    /// `BindToCurrentThread()`: remembers `std::thread::current().id()` as the owner.
    pub fn bind_to_current_thread(&mut self) {
        self.owner_thread = Some(std::thread::current().id());
    }

    /// `AssertOwnerThread(member)` (`[Conditional("DEBUG")]`): in builds with `debug_assertions`, panics when the catalog
    /// is bound to another thread than the caller. Unbound or same thread: nothing. Reads never check.
    pub(super) fn assert_owner_thread(&self, member: &str) {
        if !cfg!(debug_assertions) {
            return;
        }
        if let Some(owner) = self.owner_thread {
            let current = std::thread::current().id();
            if owner != current {
                panic!(
                    "ReviewCatalog.{member} called on thread {current:?}; the catalog is bound to thread {owner:?} (UI thread only, ADR 0005)."
                );
            }
        }
    }

    /// `StructuralVersion`: bumped (wrapping `i32`) whenever membership or order changes (Reset, Remove, Restore,
    /// RestoreMembers that restores/folds, ReplaceOrder, RemovePaths that removes). NOT bumped by `set_current` or
    /// `update_metadata`, nor by a call that returns false/empty without changing anything.
    pub fn structural_version(&self) -> i32 {
        self.structural_version
    }

    /// How often the list was replaced as a whole.
    pub fn reset_count(&self) -> u64 {
        self.reset_count
    }

    /// `Count`.
    pub fn count(&self) -> usize {
        self.entries.len()
    }

    /// `CurrentIndex`: `-1` when empty.
    pub fn current_index(&self) -> i32 {
        self.current_index
    }

    /// `Current`: the entry at `current_index` or `None` (empty catalog, or index out of range).
    pub fn current(&self) -> Option<&CatalogEntry> {
        usize::try_from(self.current_index)
            .ok()
            .and_then(|index| self.entries.get(index))
    }

    /// `Paths`: the entry paths in order (a capture-group entry contributes only its own representative path). Cached in
    /// an `Arc<[String]>` that is rebuilt after any structural change; a previously returned `Arc` is a snapshot and
    /// is never mutated.
    pub fn paths(&self) -> Arc<[String]> {
        let mut cache = self.paths_cache.borrow_mut();
        if let Some(cached) = cache.as_ref() {
            return Arc::clone(cached);
        }
        let built: Arc<[String]> = self.entries.iter().map(|e| e.path().to_owned()).collect();
        *cache = Some(Arc::clone(&built));
        built
    }

    /// False when [`compare::build_index`](crate::catalog::compare::build_index) over [`paths`](Self::paths) is certain to
    /// return an empty index without an error, so the caller can skip it: no entry has a ` (n)` stem
    /// ([`numbered_stem_base`]) and no path is one `get_full_path` could reject (only spaces, a NUL, or very long).
    /// No allocation, no `get_full_path`.
    pub fn needs_compare_index(&self) -> bool {
        self.entries.iter().any(|entry| {
            let path = entry.path();
            numbered_stem_base(get_file_name_without_extension(path)).is_some() || may_be_rejected(path)
        })
    }

    /// The part of [`paths`](Self::paths), in the same order, that
    /// [`compare::build_index`](crate::catalog::compare::build_index) needs: indexing it gives the same pairs and the
    /// same error. Kept: numbered stems, stems equal (OrdinalIgnoreCase) to the base of a numbered one, and the paths
    /// `get_full_path` could reject.
    pub fn compare_candidates(&self) -> Vec<String> {
        let bases: HashSet<String> = self
            .entries
            .iter()
            .filter_map(|entry| numbered_stem_base(get_file_name_without_extension(entry.path())))
            .map(ignore_case_key)
            .collect();
        // One buffer for the keys of all other stems.
        let mut key = String::new();
        self.entries
            .iter()
            .map(CatalogEntry::path)
            .filter(|path| {
                let stem = get_file_name_without_extension(path);
                if numbered_stem_base(stem).is_some() || may_be_rejected(path) {
                    return true;
                }
                key.clear();
                key.extend(stem.chars().map(ordinal_upper));
                bases.contains(&key)
            })
            .map(str::to_owned)
            .collect()
    }

    /// `PathAt(index)`: the path of entry `index`. Panics when out of range (C# `ArgumentOutOfRangeException`: a caller bug).
    pub fn path_at(&self, index: usize) -> &str {
        self.entries[index].path()
    }

    /// `IndexOf(path)`: index of the entry whose path, OR (capture group) whose other image-member path, equals `path`
    /// OrdinalIgnoreCase; the FIRST such entry wins; `-1` for blank or unknown paths and for paths of removed entries.
    pub fn index_of(&self, path: &str) -> i32 {
        if path.trim().is_empty() {
            return -1;
        }
        self.ensure_index();
        let stored = match self.index_by_path.borrow().get(&ignore_case_key(path)) {
            Some(&stored) => stored,
            None => return -1,
        };
        let removed = self.removed_positions.borrow();
        if removed.is_empty() {
            return stored;
        }
        match removed.binary_search(&stored) {
            Ok(_) => -1,
            // `Err(n)`: `n` removed positions lie below `stored`.
            Err(below) => stored - below as i32,
        }
    }

    /// `EnsureIndex()`: no-op when clean; else rebuild the path index (first occurrence wins).
    fn ensure_index(&self) {
        if !self.index_dirty.get() {
            return;
        }
        let mut map = self.index_by_path.borrow_mut();
        map.clear();
        self.removed_positions.borrow_mut().clear();
        let mut duplicates = false;
        self.index_rebuild_count.set(self.index_rebuild_count.get() + 1);
        for (i, entry) in self.entries.iter().enumerate() {
            let position = i as i32;
            if try_add(&mut map, entry.path(), position) {
                duplicates = true;
            }
            if let Some(group) = &entry.capture_group {
                for member in group.image_paths() {
                    if !eq_ignore_case(member, entry.path()) && try_add(&mut map, member, position) {
                        duplicates = true;
                    }
                }
            }
        }
        self.index_has_duplicate_keys.set(duplicates);
        self.index_dirty.set(false);
    }

    /// `InvalidateIndex()`: index dirty, paths cache dropped, `structural_version += 1` (wrapping).
    pub(super) fn invalidate_index(&mut self) {
        self.index_dirty.set(true);
        *self.paths_cache.borrow_mut() = None;
        self.structural_version = self.structural_version.wrapping_add(1);
    }

    /// `Reset(entries, rawPairMode, sidecarPaths)`: owner check; keep only entries with a non-blank path; group pairs;
    /// replace all entries; remember the mode; `current_index = 0` if non-empty else `-1`; `invalidate_index`.
    pub fn reset(&mut self, entries: Vec<CatalogEntry>, raw_pair_mode: RawPairMode, sidecar_paths: Option<&[String]>) {
        self.assert_owner_thread("Reset");
        self.reset_count = self.reset_count.wrapping_add(1);
        let fresh: Vec<CatalogEntry> = entries.into_iter().filter(|e| !e.path().trim().is_empty()).collect();
        self.entries = capture_groups::group_entries(&fresh, raw_pair_mode, sidecar_paths);
        self.raw_pair_mode = raw_pair_mode;
        self.view = ViewState::default();
        self.current_index = if self.entries.is_empty() { -1 } else { 0 };
        self.invalidate_index();
    }

    /// Rust-only: lists files that arrived, without a reload. Captures pair (or stop pairing) as a fresh load of all
    /// the files would. `order` is the order of the folder listing; `sidecars` are all the sidecars the caller knows
    /// for the files concerned, earlier ones included (the catalog keeps none): a listed capture they belong to takes
    /// its sidecar from them, also when `files` is empty. Without a view an entry goes to its place in
    /// the list; with one, a new entry is hidden and reported by [`take_unplaced`](Self::take_unplaced) so that the
    /// caller decides by its metadata. The current photo stays current.
    pub fn add_files(
        &mut self,
        files: &[NewFile],
        sidecars: &[String],
        order: impl Fn(&str, &str) -> Ordering,
    ) -> Added {
        self.assert_owner_thread("AddFiles");
        let mut result = Added::default();
        let mut known: HashSet<String> = self
            .entries
            .iter()
            .chain(&self.view.hidden)
            .flat_map(entry_paths)
            .map(ignore_case_key)
            .collect();
        let mut arriving: Vec<CatalogEntry> = Vec::with_capacity(files.len());
        for file in files {
            let fresh = !self.is_hidden_video(&file.path) && known.insert(ignore_case_key(&file.path));
            let Some(mut entry) = fresh.then(|| CatalogEntry::new(file.path.as_str()).ok()).flatten() else {
                result.skipped.push(file.path.clone());
                continue;
            };
            if let Ok(length) = i64::try_from(file.stat.length) {
                entry = entry.with_metadata(length, file.stat.last_write_utc, None, None);
            }
            arriving.push(entry);
        }
        let sidecars_changed = self.refresh_sidecars(sidecars);
        if arriving.is_empty() {
            if sidecars_changed {
                self.invalidate_index();
            }
            return result;
        }

        // A view that lists and hides nothing has nothing left to filter.
        if self.entries.is_empty() && self.view.hidden.is_empty() {
            result.view_ended = self.view.view_order.take().is_some();
            self.view.unplaced.clear();
        }
        let current = self.current().map(|entry| entry.path().to_owned());
        let arrivals = self.plan_arrivals(arriving, sidecars, &mut result);
        let replaced: HashSet<String> = arrivals
            .iter()
            .filter_map(|arrival| arrival.replaces.as_deref())
            .map(ignore_case_key)
            .collect();
        let base = match self.view.base_order.take() {
            Some(base) => base,
            None => self.base_with_removed(&order),
        };
        let unchanged = self
            .entries
            .iter()
            .chain(&self.view.hidden)
            .filter(|entry| !replaced.contains(&ignore_case_key(entry.path())));
        // A removed photo still has a slot in the base order; a listed entry overrides what it says.
        let base = merge_base_order(base, self.view.removed_entries().chain(unchanged), &arrivals, &order);

        if self.view_active() {
            for arrival in arrivals {
                let slot = match arrival.replaces.as_deref() {
                    Some(old) => self
                        .entries
                        .iter_mut()
                        .chain(self.view.hidden.iter_mut())
                        .find(|entry| entry.path() == old),
                    None => None,
                };
                match slot {
                    Some(slot) => {
                        let path = arrival.entry.path().to_owned();
                        let previous = std::mem::replace(slot, arrival.entry);
                        if previous.path() != path {
                            self.view.respell_stacks(&previous, &path);
                        }
                    }
                    None => {
                        self.view.unplaced.push(arrival.entry.path().to_owned());
                        self.view.hidden.push(arrival.entry);
                    }
                }
            }
        } else {
            self.entries
                .retain(|entry| !replaced.contains(&ignore_case_key(entry.path())));
            let map = ranks(&base);
            let rank = |entry: &CatalogEntry| rank_of(&map, entry).unwrap_or(usize::MAX);
            let mut pending: Vec<CatalogEntry> = arrivals.into_iter().map(|arrival| arrival.entry).collect();
            pending.sort_by_cached_key(rank);
            let mut merged = Vec::with_capacity(self.entries.len() + pending.len());
            let mut pending = pending.into_iter().peekable();
            for entry in std::mem::take(&mut self.entries) {
                if let Some(here) = rank_of(&map, &entry) {
                    while let Some(next) = pending.next_if(|next| rank(next) < here) {
                        merged.push(next);
                    }
                }
                merged.push(entry);
            }
            merged.extend(pending);
            self.entries = merged;
        }

        self.view.base_order = Some(base);
        self.invalidate_index();
        self.current_index = match current {
            Some(path) => self.index_of(&path),
            None if self.entries.is_empty() => -1,
            None => 0,
        };
        result
    }

    /// Gives the listed captures that `sidecars` speak of the sidecar a fresh load would choose. True when one changed.
    fn refresh_sidecars(&mut self, sidecars: &[String]) -> bool {
        let keys: HashSet<(String, String)> = sidecars
            .iter()
            .filter(|path| eq_ignore_case(get_extension(path), ".xmp"))
            .map(|path| folder_key(path, get_file_name_without_extension(path)))
            .collect();
        if keys.is_empty() {
            return false;
        }
        let mut changed = false;
        for entry in self.entries.iter_mut().chain(self.view.hidden.iter_mut()) {
            let Some(group) = &entry.capture_group else {
                continue;
            };
            // `<base>.xmp` or `<file>.<ext>.xmp`.
            let concerned = group.image_paths().iter().any(|member| {
                keys.contains(&folder_key(member, get_file_name_without_extension(member)))
                    || keys.contains(&folder_key(member, get_file_name(member)))
            });
            if !concerned {
                continue;
            }
            let rebuilt = capture_groups::build(group.image_paths(), Some(sidecars)).pop();
            if let Some(rebuilt) = rebuilt.filter(|rebuilt| rebuilt != group) {
                entry.capture_group = Some(rebuilt);
                changed = true;
            }
        }
        changed
    }

    /// The first base order, made after removals: the listed paths, with the remembered removed photos at their place
    /// by `order`, so that an undo finds it.
    fn base_with_removed(&self, order: &impl Fn(&str, &str) -> Ordering) -> Vec<String> {
        let listed = expanded(&self.entries);
        let mut known: HashSet<String> = listed.iter().map(|path| ignore_case_key(path)).collect();
        let mut removed: Vec<&CatalogEntry> = self.view.removed_entries().collect();
        removed.sort_by(|a, b| order(a.path(), b.path()));
        let gone: Vec<Arrival> = removed
            .into_iter()
            .filter(|entry| {
                let unlisted = !entry_paths(entry).any(|path| known.contains(&ignore_case_key(path)));
                if unlisted {
                    known.extend(entry_paths(entry).map(ignore_case_key));
                }
                unlisted
            })
            .map(|entry| Arrival {
                entry: entry.clone(),
                replaces: None,
                split: false,
            })
            .collect();
        merge_base_order(listed, self.entries.iter(), &gone, order)
    }

    /// The entries that `arriving` adds or changes, by the pairing rule of [`capture_groups::build`].
    fn plan_arrivals(&self, arriving: Vec<CatalogEntry>, sidecars: &[String], result: &mut Added) -> Vec<Arrival> {
        let mut arrivals = Vec::with_capacity(arriving.len());
        let keys: HashSet<(String, String)> = if self.raw_pair_mode == RawPairMode::Separate {
            HashSet::new()
        } else {
            arriving.iter().filter_map(|entry| pairing_key(entry.path())).collect()
        };
        // The listed entries that share a folder and base name with an arriving JPEG or RAW.
        let near: Vec<&CatalogEntry> = if keys.is_empty() {
            Vec::new()
        } else {
            self.entries
                .iter()
                .chain(&self.view.hidden)
                .filter(|entry| entry_paths(entry).any(|path| pairing_key(path).is_some_and(|key| keys.contains(&key))))
                .collect()
        };
        let candidates: Vec<String> = if keys.is_empty() {
            Vec::new()
        } else {
            near.iter()
                .copied()
                .flat_map(entry_paths)
                .chain(arriving.iter().map(CatalogEntry::path))
                .map(str::to_owned)
                .collect()
        };
        let groups = capture_groups::build(&candidates, Some(sidecars));
        let mut group_of: HashMap<String, usize> = HashMap::with_capacity(groups.len() * 2);
        for (at, group) in groups.iter().enumerate() {
            for member in group.image_paths() {
                group_of.insert(ignore_case_key(member), at);
            }
        }

        // A capture that now has a second JPEG or RAW is one no longer.
        for old in near.iter().filter(|entry| entry.capture_group.is_some()) {
            for member in entry_paths(old) {
                if eq_ignore_case(member, old.path()) {
                    let mut entry = (*old).clone();
                    entry.capture_group = None;
                    arrivals.push(Arrival {
                        entry,
                        replaces: Some(old.path().to_owned()),
                        split: true,
                    });
                } else if let Ok(mut entry) = CatalogEntry::new(member) {
                    self.view.fill_stats(&mut entry);
                    arrivals.push(Arrival {
                        entry,
                        replaces: None,
                        split: true,
                    });
                }
            }
        }

        let arriving_at: HashMap<String, &CatalogEntry> = arriving
            .iter()
            .map(|entry| (ignore_case_key(entry.path()), entry))
            .collect();
        for group in &groups {
            // Pairs only exist in a pairing mode, so the representative lookup cannot fail.
            let Ok(representative) = group.get_representative_path(self.raw_pair_mode) else {
                continue;
            };
            let old = near.iter().copied().find(|entry| {
                entry.capture_group.is_none() && group.image_paths().iter().any(|m| eq_ignore_case(m, entry.path()))
            });
            let source = old
                .filter(|entry| eq_ignore_case(entry.path(), representative))
                .or_else(|| arriving_at.get(&ignore_case_key(representative)).copied());
            if let Some(source) = source {
                let mut entry = source.clone();
                entry.capture_group = Some(group.clone());
                arrivals.push(Arrival {
                    entry,
                    replaces: old.map(|old| old.path().to_owned()),
                    split: false,
                });
            }
        }
        let paired_with_listed: HashSet<usize> = near
            .iter()
            .filter(|entry| entry.capture_group.is_none())
            .filter_map(|entry| group_of.get(&ignore_case_key(entry.path())).copied())
            .collect();

        for entry in &arriving {
            let path = entry.path();
            match group_of.get(&ignore_case_key(path)) {
                None => {
                    result.added.push(path.to_owned());
                    arrivals.push(Arrival {
                        entry: entry.clone(),
                        replaces: None,
                        split: false,
                    });
                }
                Some(&at) => {
                    let is_representative = groups[at]
                        .get_representative_path(self.raw_pair_mode)
                        .is_ok_and(|representative| eq_ignore_case(representative, path));
                    if is_representative && !paired_with_listed.contains(&at) {
                        result.added.push(path.to_owned());
                    } else {
                        result.joined.push(path.to_owned());
                    }
                }
            }
        }
        arrivals
    }

    /// `Find(path)`: the entry `index_of(path)` points to.
    pub fn find(&self, path: &str) -> Option<&CatalogEntry> {
        usize::try_from(self.index_of(path))
            .ok()
            .and_then(|index| self.entries.get(index))
    }

    /// `UpdateMetadata(path, length, lastWriteUtc, width, height)`: false when the path is unknown or is only a
    /// capture-group member path (the stat belongs to ONE file); no version bump, no index change.
    pub fn update_metadata(
        &mut self,
        path: &str,
        length: i64,
        last_write_utc: DateTimeUtc,
        width: Option<i32>,
        height: Option<i32>,
    ) -> bool {
        self.assert_owner_thread("UpdateMetadata");
        let Ok(index) = usize::try_from(self.index_of(path)) else {
            // A photo the view hides still gets its stat.
            if let Some(entry) = self.view.hidden.iter_mut().find(|e| eq_ignore_case(e.path(), path)) {
                *entry = entry.with_metadata(length, last_write_utc, width, height);
                return true;
            }
            return false;
        };
        if !eq_ignore_case(self.entries[index].path(), path) {
            return false;
        }
        self.entries[index] = self.entries[index].with_metadata(length, last_write_utc, width, height);
        true
    }

    /// `SetCurrent(index)`: empty catalog and `index == -1` => `-1`, true; `0 <= index < count` => set, true; else false.
    pub fn set_current(&mut self, index: i32) -> bool {
        self.assert_owner_thread("SetCurrent");
        if self.entries.is_empty() && index == -1 {
            self.current_index = -1;
            return true;
        }
        if index >= 0 && (index as usize) < self.entries.len() {
            self.current_index = index;
            return true;
        }
        false
    }

    /// `Remove(path)`: returns the new `current_index`. Incremental fast path keeps the index stale and records the
    /// stored position in the sorted `removed_positions`.
    pub fn remove(&mut self, path: &str) -> i32 {
        self.assert_owner_thread("Remove");
        let removed = self.index_of(path);
        let Ok(removed_at) = usize::try_from(removed) else {
            if let Some(at) = self.view.hidden_position(path) {
                let gone = self.view.hidden.remove(at);
                self.view.record_removed(&gone);
                // A hidden photo is never the shown one of a stack, so nothing takes its place.
                self.view.leave_stack(&gone);
            }
            return self.current_index;
        };
        let gone = self.entries[removed_at].clone();
        self.view.record_removed(&gone);
        if let Some(next) = self.view.leave_stack(&gone) {
            // The same place, so the current index stays.
            self.entries[removed_at] = next;
            self.invalidate_index();
            return self.current_index;
        }

        let stored = if !self.index_has_duplicate_keys.get()
            && self.removed_positions.borrow().len() < MAX_REMOVED_BEFORE_REBUILD
        {
            self.index_by_path.borrow().get(&ignore_case_key(path)).copied()
        } else {
            None
        };
        if let Some(stored) = stored {
            {
                let mut positions = self.removed_positions.borrow_mut();
                let at = positions.binary_search(&stored).unwrap_or_else(|e| e);
                positions.insert(at, stored);
            }
            self.entries.remove(removed_at);
            *self.paths_cache.borrow_mut() = None;
            self.structural_version = self.structural_version.wrapping_add(1);
        } else {
            self.entries.remove(removed_at);
            self.invalidate_index();
        }

        if self.entries.is_empty() {
            self.current_index = -1;
            self.drop_emptied_view(Some(&gone));
            return self.current_index;
        }

        let current = self.current_index;
        if current >= 0 && removed < current {
            self.current_index = current - 1;
            return self.current_index;
        }
        if current >= 0 && removed > current {
            return current;
        }
        let next = removed.max(0).min(self.entries.len() as i32 - 1);
        self.current_index = next;
        next
    }

    /// `Restore(path, index)`: false for a blank path, a video this list does not show
    /// ([`set_videos_listed`](Self::set_videos_listed)) or an already listed one (hidden included); else insert at
    /// `clamp(index, 0, count)`, or at the base-order place once a view was applied.
    pub fn restore(&mut self, path: &str, index: i32) -> bool {
        self.assert_owner_thread("Restore");
        if path.trim().is_empty() || self.is_hidden_video(path) {
            return false;
        }
        if self.is_listed(path) {
            return false;
        }
        let Ok(entry) = CatalogEntry::new(path) else {
            return false;
        };
        self.insert_restored(entry, index);
        self.invalidate_index();
        true
    }

    /// Replaces the visible entry at `path` with a standalone `survivor` entry, in place (the survivor of a capture
    /// whose other member is gone). The list is never empty in between, so a view stays. False when `path` is not
    /// visible or `survivor` is blank.
    pub fn degrade_entry(&mut self, path: &str, survivor: &str) -> bool {
        self.assert_owner_thread("DegradeEntry");
        let Ok(at) = usize::try_from(self.index_of(path)) else {
            return false;
        };
        let Ok(mut entry) = CatalogEntry::new(survivor) else {
            return false;
        };
        self.view.record_removed(&self.entries[at]);
        self.view.fill_stats(&mut entry);
        self.view.respell_stacks(&self.entries[at], survivor);
        self.entries[at] = entry;
        self.invalidate_index();
        true
    }

    /// Visible or hidden.
    fn is_listed(&self, path: &str) -> bool {
        self.index_of(path) >= 0 || self.view.hidden_position(path).is_some()
    }

    /// A capture that is being put back together must see its members: show the hidden ones.
    fn unhide_members(&mut self, group: &CaptureGroup) {
        for member in group.image_paths() {
            if let Some(at) = self.view.hidden_position(member) {
                let entry = self.view.hidden.remove(at);
                let end = self.entries.len() as i32;
                let at = self.restore_position(&entry, end);
                self.entries.insert(at, entry);
                if self.current_index < 0 {
                    self.current_index = at as i32;
                } else if at as i32 <= self.current_index {
                    self.current_index += 1;
                }
                self.invalidate_index();
            }
        }
    }

    /// `RestoreMembers(paths, index, group, rawEnabled)` (undo of a recycle/move of a plain photo or a whole capture).
    /// True when at least one entry was restored or re-formed.
    pub fn restore_members(
        &mut self,
        paths: &[String],
        index: i32,
        group: Option<&CaptureGroup>,
        raw_enabled: bool,
    ) -> bool {
        self.assert_owner_thread("RestoreMembers");
        let group = if raw_enabled { group } else { None };
        let mut seen_keys: HashSet<String> = HashSet::new();
        let mut all: Vec<String> = Vec::new();
        for path in paths {
            if path.trim().is_empty() {
                continue;
            }
            if seen_keys.insert(ignore_case_key(path)) {
                all.push(path.clone());
            }
        }
        if let Some(group) = group {
            self.unhide_members(group);
        }
        let reformed = self.try_reform_group(&all, group);
        if reformed {
            if let Some(group) = group {
                all.retain(|path| !group.image_paths().iter().any(|member| eq_ignore_case(member, path)));
            }
        }
        let unique: Vec<String> = all
            .iter()
            .filter(|path| Self::is_restorable_image(path, raw_enabled) && !self.is_hidden_video(path))
            .filter(|path| !self.is_listed(path))
            .cloned()
            .collect();
        if unique.is_empty() {
            return reformed;
        }

        let mut groups: Vec<CaptureGroup> = Vec::new();
        if self.raw_pair_mode != RawPairMode::Separate {
            let present: HashSet<String> = unique.iter().map(|p| ignore_case_key(p)).collect();
            let mut explicit_added = false;
            if let Some(group) = group {
                if group
                    .image_paths()
                    .iter()
                    .all(|p| present.contains(&ignore_case_key(p)))
                {
                    groups.push(group.clone());
                    explicit_added = true;
                }
            }
            let rest: Vec<String> = unique
                .iter()
                .filter(|path| match group {
                    Some(group) if explicit_added => {
                        !group.image_paths().iter().any(|member| eq_ignore_case(member, path))
                    }
                    _ => true,
                })
                .cloned()
                .collect();
            let xmps: Vec<String> = all
                .iter()
                .filter(|path| eq_ignore_case(get_extension(path), ".xmp"))
                .cloned()
                .collect();
            groups.extend(capture_groups::build(&rest, Some(&xmps)));
        }

        let mut group_by_member: HashMap<String, usize> = HashMap::new();
        for (position, candidate) in groups.iter().enumerate() {
            group_by_member.insert(ignore_case_key(candidate.jpeg_path()), position);
            group_by_member.insert(ignore_case_key(candidate.raw_path()), position);
        }

        let mut emitted: HashSet<CaptureGroup> = HashSet::new();
        let mut restored: Vec<CatalogEntry> = Vec::with_capacity(unique.len());
        for path in &unique {
            match group_by_member.get(&ignore_case_key(path)) {
                None => {
                    if let Ok(entry) = CatalogEntry::new(path.as_str()) {
                        restored.push(entry);
                    }
                }
                Some(&owner_at) => {
                    let owner = &groups[owner_at];
                    if emitted.insert(owner.clone()) {
                        // Groups only exist in a pairing mode, so the representative lookup cannot fail.
                        if let Ok(representative) = owner.get_representative_path(self.raw_pair_mode) {
                            if let Ok(mut entry) = CatalogEntry::new(representative) {
                                entry.capture_group = Some(owner.clone());
                                restored.push(entry);
                            }
                        }
                    }
                }
            }
        }

        if self.tracks_base_order() {
            for entry in restored {
                self.insert_restored(entry, index);
            }
            self.invalidate_index();
            return true;
        }
        let insert_at = index.clamp(0, self.entries.len() as i32);
        let restored_count = restored.len() as i32;
        let tail = self.entries.split_off(insert_at as usize);
        self.entries.extend(restored);
        self.entries.extend(tail);
        self.invalidate_index();
        if self.current_index < 0 {
            self.current_index = insert_at;
        } else if insert_at <= self.current_index {
            self.current_index += restored_count;
        }
        true
    }

    /// `TryReformGroup(restoredPaths, group)`: folds a partially restored capture back into one grouped entry.
    fn try_reform_group(&mut self, restored_paths: &[String], group: Option<&CaptureGroup>) -> bool {
        let Some(group) = group else {
            return false;
        };
        if self.raw_pair_mode == RawPairMode::Separate {
            return false;
        }
        let mut standalone: Vec<usize> = Vec::new();
        for member in group.image_paths() {
            match usize::try_from(self.index_of(member)) {
                Ok(at) => {
                    if self.entries[at].capture_group.is_some() {
                        return false;
                    }
                    standalone.push(at);
                }
                Err(_) => {
                    let listed = restored_paths.iter().any(|p| eq_ignore_case(p, member));
                    if !listed || !Self::is_restorable_image(member, true) {
                        return false;
                    }
                }
            }
        }
        if standalone.is_empty() {
            return false;
        }

        standalone.sort_unstable();
        let slot = standalone[0];
        let Ok(representative) = group.get_representative_path(self.raw_pair_mode) else {
            return false;
        };
        let current_entry = usize::try_from(self.current_index)
            .ok()
            .filter(|c| standalone.contains(c))
            .map(|c| self.entries[c].clone());
        let keep_existing = current_entry.is_some();
        let existing = current_entry.unwrap_or_else(|| self.entries[slot].clone());
        let replacement = if keep_existing || eq_ignore_case(existing.path(), representative) {
            let mut kept = existing;
            kept.capture_group = Some(group.clone());
            kept
        } else {
            match CatalogEntry::new(representative) {
                Ok(mut fresh) => {
                    self.view.fill_stats(&mut fresh);
                    fresh.capture_group = Some(group.clone());
                    fresh
                }
                Err(_) => return false,
            }
        };
        self.entries[slot] = replacement;
        for i in (1..standalone.len()).rev() {
            let removed = standalone[i];
            self.entries.remove(removed);
            if self.current_index == removed as i32 {
                self.current_index = slot as i32;
            } else if self.current_index > removed as i32 {
                self.current_index -= 1;
            }
        }
        self.invalidate_index();
        true
    }

    /// `IsRestorableImage(path, rawEnabled)`: supported or WebP/HEIC extension, or RAW when `raw_enabled`. Rust-only:
    /// a video is restorable too; whether it gets an entry is [`set_videos_listed`](Self::set_videos_listed).
    fn is_restorable_image(path: &str, raw_enabled: bool) -> bool {
        let extension = get_extension(path);
        extension_in(SUPPORTED_EXTENSIONS, extension)
            || extension_in(WEBP_HEIC_EXTENSIONS, extension)
            || (raw_enabled && extension_in(RAW_EXTENSIONS, extension))
            || is_video_path(path)
    }

    /// `ReplaceOrder(newOrder)`: applies the order Explorer reported; false (nothing changes) unless it is a true
    /// permutation of the entry paths (after collapsing a member order in a pairing mode).
    pub fn replace_order(&mut self, new_order: &[String]) -> bool {
        self.assert_owner_thread("ReplaceOrder");
        if self.view_active() {
            return false;
        }
        let collapsed = if self.raw_pair_mode != RawPairMode::Separate {
            self.try_collapse_member_order(new_order)
        } else {
            None
        };
        let effective: &[String] = collapsed.as_deref().unwrap_or(new_order);
        if effective.len() != self.entries.len() {
            return false;
        }

        // First wins: two entries with one key leave the second unreachable, so no order is a permutation of them.
        let mut position_by_key: HashMap<String, usize> = HashMap::with_capacity(self.entries.len());
        for (i, entry) in self.entries.iter().enumerate() {
            position_by_key.entry(ignore_case_key(entry.path())).or_insert(i);
        }
        let mut used = vec![false; self.entries.len()];
        let mut positions: Vec<usize> = Vec::with_capacity(self.entries.len());
        for path in effective {
            match position_by_key.get(&ignore_case_key(path)) {
                Some(&i) if !used[i] => {
                    used[i] = true;
                    positions.push(i);
                }
                _ => return false,
            }
        }

        let current_path = self.current().map(|e| e.path().to_owned());
        self.entries = positions.iter().map(|&i| self.entries[i].clone()).collect();
        // The old unfiltered order is gone.
        self.view.base_order = None;
        self.invalidate_index();

        let fallback = if self.entries.is_empty() { -1 } else { 0 };
        self.current_index = match current_path {
            Some(path) => {
                let new_index = self.index_of(&path);
                if new_index >= 0 { new_index } else { fallback }
            }
            None => fallback,
        };
        true
    }

    /// `TryCollapseMemberOrder(memberOrder, out collapsedOrder)`: a list naming every image member collapses to the
    /// representatives in first-seen order.
    fn try_collapse_member_order(&self, member_order: &[String]) -> Option<Vec<String>> {
        let mut representative_by_member: HashMap<String, &str> = HashMap::new();
        let mut expected: HashSet<String> = HashSet::new();
        for entry in &self.entries {
            match &entry.capture_group {
                Some(group) => {
                    for path in group.image_paths() {
                        expected.insert(ignore_case_key(path));
                        representative_by_member
                            .entry(ignore_case_key(path))
                            .or_insert_with(|| entry.path());
                    }
                }
                None => {
                    expected.insert(ignore_case_key(entry.path()));
                    representative_by_member
                        .entry(ignore_case_key(entry.path()))
                        .or_insert_with(|| entry.path());
                }
            }
        }

        if member_order.len() != expected.len() {
            return None;
        }
        let mut seen_members: HashSet<String> = HashSet::new();
        let mut seen_representatives: HashSet<String> = HashSet::new();
        let mut result: Vec<String> = Vec::with_capacity(self.entries.len());
        for path in member_order {
            let key = ignore_case_key(path);
            if !expected.contains(&key) || !seen_members.insert(key.clone()) {
                return None;
            }
            let representative = representative_by_member.get(&key)?;
            if seen_representatives.insert(ignore_case_key(representative)) {
                result.push((*representative).to_owned());
            }
        }
        if result.len() != self.entries.len() {
            return None;
        }
        Some(result)
    }

    /// `RemovePaths(paths)`: removes unreadable files, returns the paths actually removed in catalog order.
    pub fn remove_paths(&mut self, paths: &[String]) -> Vec<String> {
        self.assert_owner_thread("RemovePaths");
        let doomed: HashSet<String> = paths
            .iter()
            .filter(|p| !p.trim().is_empty())
            .map(|p| ignore_case_key(p))
            .collect();
        if doomed.is_empty() || self.entries.is_empty() {
            return Vec::new();
        }
        let is_doomed = |p: &str| doomed.contains(&ignore_case_key(p));

        let mut removed: Vec<String> = Vec::new();
        let mut kept: Vec<CatalogEntry> = Vec::with_capacity(self.entries.len());
        let old_current = self.current_index;
        let gone = self.current().cloned();
        let mut next_current: i32 = -1;
        // The hidden ones first: a stack must not promote a photo that goes too.
        let mut removed_hidden: Vec<String> = Vec::new();
        let mut gone_hidden: Vec<CatalogEntry> = Vec::new();
        let mut kept_hidden: Vec<CatalogEntry> = Vec::with_capacity(self.view.hidden.len());
        for original in std::mem::take(&mut self.view.hidden) {
            match prune_entry(&original, &is_doomed, &mut removed_hidden) {
                Some(entry) => {
                    if entry.path() != original.path() {
                        self.view.respell_stacks(&original, entry.path());
                    }
                    kept_hidden.push(entry);
                }
                None => gone_hidden.push(original),
            }
        }
        self.view.hidden = kept_hidden;
        for original in &gone_hidden {
            self.view.leave_stack(original);
        }
        for (i, original) in self.entries.iter().enumerate() {
            let entry = match prune_entry(original, &is_doomed, &mut removed) {
                Some(entry) => {
                    if entry.path() != original.path() {
                        self.view.respell_stacks(original, entry.path());
                    }
                    entry
                }
                None => {
                    self.view.record_removed(original);
                    match self.view.leave_stack(original) {
                        Some(next) => next,
                        None => continue,
                    }
                }
            };
            if next_current < 0 && old_current >= 0 && i as i32 >= old_current {
                next_current = kept.len() as i32;
            }
            kept.push(entry);
        }
        for original in &gone_hidden {
            self.view.record_removed(original);
        }
        removed.append(&mut removed_hidden);

        if removed.is_empty() {
            return Vec::new();
        }
        self.entries = kept;
        self.invalidate_index();
        self.current_index = if self.entries.is_empty() {
            -1
        } else if old_current < 0 {
            0
        } else if next_current >= 0 {
            next_current
        } else {
            self.entries.len() as i32 - 1
        };
        self.drop_emptied_view(gone.as_ref());
        removed
    }

    /// `EntriesSnapshot()`: a clone of every entry (metadata included) for consumers off the UI thread.
    pub fn entries_snapshot(&self) -> Vec<CatalogEntry> {
        self.entries.clone()
    }

    /// [`entries_snapshot`](Self::entries_snapshot) as a shared slice, built with one allocation (the preload feed).
    pub fn shared_snapshot(&self) -> Arc<[CatalogEntry]> {
        Arc::from(self.entries.as_slice())
    }

    /// `IndexRebuildCountForTests`: how many times the path index was rebuilt from scratch.
    #[doc(hidden)]
    pub fn index_rebuild_count_for_tests(&self) -> u32 {
        self.index_rebuild_count.get()
    }
}

/// The folder and base name a JPEG or RAW pairs by (see [`capture_groups::build`]); `None` for other files.
fn pairing_key(path: &str) -> Option<(String, String)> {
    let extension = get_extension(path);
    if !extension_in(JPEG_EXTENSIONS, extension) && !extension_in(RAW_EXTENSIONS, extension) {
        return None;
    }
    Some(folder_key(path, get_file_name_without_extension(path)))
}

/// The folder of `path` and `name`, both compared OrdinalIgnoreCase.
fn folder_key(path: &str, name: &str) -> (String, String) {
    let directory = get_directory_name(path).unwrap_or_default();
    (ignore_case_key(&directory), ignore_case_key(name))
}

/// `base` with the paths of `arrivals` in it, the paths of one entry adjacent. A path the order already has (a photo
/// removed earlier) keeps its place. Others go before the first entry that `order` puts after them; an entry counts
/// as its first file in that order, where a fresh load lists a capture.
fn merge_base_order<'a>(
    base: Vec<String>,
    unchanged: impl Iterator<Item = &'a CatalogEntry>,
    arrivals: &'a [Arrival],
    order: &impl Fn(&str, &str) -> Ordering,
) -> Vec<String> {
    let first = |entry: &'a CatalogEntry| entry_paths(entry).min_by(|a, b| order(a, b)).unwrap_or(entry.path());
    let mut anchors: HashMap<String, &str> = HashMap::new();
    for entry in unchanged.chain(arrivals.iter().map(|arrival| &arrival.entry)) {
        let anchor = first(entry);
        for path in entry_paths(entry) {
            anchors.insert(ignore_case_key(path), anchor);
        }
    }

    let known = ranks(&base);
    let is_known = |path: &str| known.contains_key(&ignore_case_key(path));
    // Paths that leave their old slot; those that follow a path that stays; blocks still to be placed.
    let mut moving: HashSet<String> = HashSet::new();
    let mut followers: HashMap<String, Vec<String>> = HashMap::new();
    let mut pending: Vec<(&str, Vec<String>)> = Vec::new();
    for arrival in arrivals {
        let anchor = first(&arrival.entry);
        let stays = if arrival.split {
            None
        } else if is_known(anchor) {
            Some(anchor)
        } else if arrival.replaces.is_none() {
            entry_paths(&arrival.entry).find(|path| is_known(path))
        } else {
            None
        };
        let others: Vec<String> = entry_paths(&arrival.entry)
            .filter(|path| !stays.is_some_and(|stays| eq_ignore_case(stays, path)))
            .map(str::to_owned)
            .collect();
        moving.extend(others.iter().map(|path| ignore_case_key(path)));
        match stays {
            Some(stays) => {
                followers.insert(ignore_case_key(stays), others);
            }
            None => pending.push((anchor, others)),
        }
    }
    pending.sort_by(|a, b| order(a.0, b.0));

    let mut merged = Vec::with_capacity(base.len() + moving.len());
    let mut pending = pending.into_iter().peekable();
    for path in base {
        let key = ignore_case_key(&path);
        if moving.contains(&key) {
            continue;
        }
        let here = anchors.get(&key).copied().unwrap_or(path.as_str());
        while let Some((_, block)) = pending.next_if(|(anchor, _)| order(anchor, here) == Ordering::Less) {
            merged.extend(block);
        }
        merged.push(path);
        if let Some(block) = followers.remove(&key) {
            merged.extend(block);
        }
    }
    merged.extend(pending.flat_map(|(_, block)| block));
    merged
}

/// The entry that stays after `RemovePaths`, or `None` when it goes; the removed paths are appended to `removed`.
fn prune_entry(
    original: &CatalogEntry,
    is_doomed: &impl Fn(&str) -> bool,
    removed: &mut Vec<String>,
) -> Option<CatalogEntry> {
    let mut entry = original.clone();
    let mut entry_doomed = is_doomed(entry.path());
    if let Some(group) = &original.capture_group {
        let members = group.image_paths();
        let bad: Vec<&String> = members.iter().filter(|p| is_doomed(p)).collect();
        if bad.len() == members.len() {
            removed.push(entry.path().to_owned());
            removed.extend(
                bad.iter()
                    .filter(|p| !eq_ignore_case(p, entry.path()))
                    .map(|p| (*p).clone()),
            );
            return None;
        }
        if !bad.is_empty() {
            // Degrade in place: the readable partner stays reachable as a standalone entry.
            let survivor = members.iter().find(|p| !is_doomed(p));
            removed.extend(bad.iter().map(|p| (*p).clone()));
            if let Some(survivor) = survivor {
                if eq_ignore_case(entry.path(), survivor) {
                    entry.capture_group = None;
                } else if let Ok(fresh) = CatalogEntry::new(survivor.as_str()) {
                    entry = fresh;
                } else {
                    entry.capture_group = None;
                }
            }
            entry_doomed = false;
        }
    }
    if entry_doomed {
        removed.push(entry.path().to_owned());
        return None;
    }
    Some(entry)
}

/// `Dictionary.TryAdd` with the OrdinalIgnoreCase key: returns true when the key ALREADY existed (nothing added).
fn try_add(map: &mut HashMap<String, i32>, path: &str, position: i32) -> bool {
    match map.entry(ignore_case_key(path)) {
        std::collections::hash_map::Entry::Occupied(_) => true,
        std::collections::hash_map::Entry::Vacant(slot) => {
            slot.insert(position);
            false
        }
    }
}
