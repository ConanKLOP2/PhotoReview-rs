//! Rust-only, no C# counterpart: the descriptions the photo analysis got, kept by path in `analysis-results.json` so
//! that a photo is not paid for twice (see [`json_store`](super::json_store) for the sharing and damage rules).
//!
//! The file is plain text on this PC and may describe private photos. It holds no key, picture, prompt or request.
//!
//! ```json
//! {"version": 1, "results": [{"path": "D:\\Photos\\1.jpg", "length": 123, "modified": "2026-12-01T10:00:00Z",
//!   "model": "claude-opus-5-6", "at": "2026-12-02T08:30:00Z", "language": "en",
//!   "description": {"title": "", "caption": "", "keywords": [], "technical": "", "aesthetic": "", "rating": 3},
//!   "cost": 16276000, "appliedKeywords": false, "appliedRating": false}]}
//! ```
//!
//! One entry per path, compared OrdinalIgnoreCase, and at most [`MAX_RESULTS`] of them. Each entry is read on its
//! own: its texts are cut to the limits of an answer again, and one that does not fit (a rating of 9, a path, model,
//! language or time that cannot be what was written) is not listed. It stays in the file until it is replaced,
//! forgotten or pushed out.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::json_store::{JsonStore, StoreError};
use crate::abstractions::{FileStat, FileSystem};
use crate::analysis::answer::Description;
use crate::file_actions::rename::PathKeyMap;
use crate::text::ignore_case_key;
use crate::text::untrusted::clean_text;
use crate::time::DateTimeUtc;

/// Entries in one file; the oldest go first.
pub const MAX_RESULTS: usize = 2000;
/// [`MAX_RESULTS`] entries with long texts and paths can pass the default limit of [`JsonStore`].
const MAX_BYTES: u64 = 64 * 1024 * 1024;
/// The longest path Windows takes.
const MAX_PATH_CHARS: usize = 32_767;
/// The longest model or language name.
const MAX_NAME_CHARS: usize = 64;

const VERSION: u64 = 1;
const RESULTS: &str = "results";
const PATH: &str = "path";
const LENGTH: &str = "length";
const MODIFIED: &str = "modified";
const MODEL: &str = "model";
const AT: &str = "at";
const LANGUAGE: &str = "language";
const DESCRIPTION: &str = "description";
const TITLE: &str = "title";
const CAPTION: &str = "caption";
const KEYWORDS: &str = "keywords";
const TECHNICAL: &str = "technical";
const AESTHETIC: &str = "aesthetic";
const RATING: &str = "rating";
const COST: &str = "cost";
const APPLIED_KEYWORDS: &str = "appliedKeywords";
const APPLIED_RATING: &str = "appliedRating";

/// What one photo was described as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredResult {
    pub path: String,
    /// The length of the file that was described.
    pub length: u64,
    /// Its last write time, as [`DateTimeUtc::to_json`] writes it.
    pub modified: String,
    pub model: String,
    /// When the answer came, UTC.
    pub at: String,
    pub language: String,
    pub description: Description,
    /// In nano-dollars.
    pub cost: u64,
    pub applied_keywords: bool,
    pub applied_rating: bool,
}

impl StoredResult {
    /// Whether the file `stat` was read from is still the one that was described.
    pub fn matches(&self, stat: &FileStat) -> bool {
        self.length == stat.length
            && DateTimeUtc::parse_json(&self.modified).is_some_and(|(at, _)| at == stat.last_write_utc)
    }
}

/// The entry `item` holds; `None` when it is not one this build lists.
fn parse_entry(item: &Value) -> Option<StoredResult> {
    let text = |name: &str| item.get(name).and_then(Value::as_str);
    let flag = |name: &str| item.get(name).map_or(Some(false), Value::as_bool);
    let time = |name: &str| text(name).filter(|at| DateTimeUtc::parse_json(at).is_some());
    let name = |key: &str| text(key).filter(|name| clean_text(name, MAX_NAME_CHARS) == *name);
    let path = text(PATH).filter(|path| !path.is_empty() && path.chars().count() <= MAX_PATH_CHARS)?;

    let description = item.get(DESCRIPTION)?;
    let part = |name: &str| description.get(name).and_then(Value::as_str).map(str::to_owned);
    let keywords = description
        .get(KEYWORDS)?
        .as_array()?
        .iter()
        .map(|word| word.as_str().map(str::to_owned))
        .collect::<Option<Vec<_>>>()?;
    let description = Description {
        title: part(TITLE)?,
        caption: part(CAPTION)?,
        keywords,
        technical: part(TECHNICAL)?,
        aesthetic: part(AESTHETIC)?,
        rating: u8::try_from(description.get(RATING)?.as_u64()?).ok()?,
    }
    .within_limits()?;

    Some(StoredResult {
        path: path.to_owned(),
        length: item.get(LENGTH)?.as_u64()?,
        modified: time(MODIFIED)?.to_owned(),
        model: name(MODEL)?.to_owned(),
        at: time(AT)?.to_owned(),
        language: name(LANGUAGE)?.to_owned(),
        description,
        cost: item.get(COST)?.as_u64()?,
        applied_keywords: flag(APPLIED_KEYWORDS)?,
        applied_rating: flag(APPLIED_RATING)?,
    })
}

fn entry_json(result: &StoredResult) -> Value {
    let description = &result.description;
    json!({
        PATH: result.path,
        LENGTH: result.length,
        MODIFIED: result.modified,
        MODEL: result.model,
        AT: result.at,
        LANGUAGE: result.language,
        DESCRIPTION: {
            TITLE: description.title,
            CAPTION: description.caption,
            KEYWORDS: description.keywords,
            TECHNICAL: description.technical,
            AESTHETIC: description.aesthetic,
            RATING: description.rating,
        },
        COST: result.cost,
        APPLIED_KEYWORDS: result.applied_keywords,
        APPLIED_RATING: result.applied_rating,
    })
}

/// The path of an entry as it is compared, whether or not the rest of it can be read.
fn path_key(item: &Value) -> Option<String> {
    item.get(PATH).and_then(Value::as_str).map(ignore_case_key)
}

/// Drops the oldest entries over [`MAX_RESULTS`]; one without a readable time is the oldest of all.
fn trim(list: &mut Vec<Value>) {
    let Some(excess) = list.len().checked_sub(MAX_RESULTS).filter(|excess| *excess > 0) else {
        return;
    };
    let at = |item: &Value| {
        item.get(AT)
            .and_then(Value::as_str)
            .and_then(DateTimeUtc::parse_json)
            .map_or(DateTimeUtc::MIN, |(at, _)| at)
    };
    let mut order: Vec<(DateTimeUtc, usize)> = list.iter().enumerate().map(|(index, item)| (at(item), index)).collect();
    order.sort_unstable();
    let gone: HashSet<usize> = order.into_iter().take(excess).map(|(_, index)| index).collect();
    *list = std::mem::take(list)
        .into_iter()
        .enumerate()
        .filter(|(index, _)| !gone.contains(index))
        .map(|(_, item)| item)
        .collect();
}

/// The paths of the entries, and the stat of the file that holds them.
type Listed = Option<(FileStat, HashSet<String>)>;

/// The results of `analysis-results.json`. Every call may read or write; none belongs on the UI thread.
#[derive(Debug)]
pub struct AnalysisResults {
    store: JsonStore,
    /// Set when [`restat`](Self::restat) parsed the file and left it as it was.
    listed: Mutex<Listed>,
}

impl AnalysisResults {
    /// `path`: `AppPaths::analysis_results_file`.
    pub fn new(file_system: Arc<dyn FileSystem>, path: PathBuf) -> Self {
        Self {
            store: JsonStore::new(file_system, path, VERSION).with_max_bytes(MAX_BYTES),
            listed: Mutex::new(None),
        }
    }

    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.store = self.store.with_lock_wait(wait);
        self
    }

    /// Every result, in file order. Without a file there is none, and nothing is created (no lock file either).
    pub fn load(&self) -> Result<Vec<StoredResult>, StoreError> {
        if !self.store.exists() {
            return Ok(Vec::new());
        }
        let fields = self.store.read()?;
        let list = match fields.get(RESULTS) {
            Some(list) => list.as_array().ok_or(StoreError::Damaged)?.as_slice(),
            None => &[],
        };
        let mut seen = HashSet::new();
        Ok(list
            .iter()
            .filter_map(parse_entry)
            .filter(|result| seen.insert(ignore_case_key(&result.path)))
            .collect())
    }

    /// Rewrites the file as it is, or writes an empty one, to learn before anything is paid for that a result can be
    /// kept: a read-only file loads but cannot be replaced.
    pub fn check_writable(&self) -> Result<(), StoreError> {
        self.change(|_| true)
    }

    /// Adds `results`, each in place of the entry of its path. Of two for one path the later one counts.
    pub fn put(&self, results: &[StoredResult]) -> Result<(), StoreError> {
        if results.is_empty() {
            return Ok(());
        }
        let mut keys = HashSet::new();
        let mut new: Vec<Value> = results
            .iter()
            .rev()
            .filter(|result| keys.insert(ignore_case_key(&result.path)))
            .map(entry_json)
            .collect();
        new.reverse();
        self.change(|list| {
            list.retain(|item| path_key(item).is_none_or(|key| !keys.contains(&key)));
            list.extend(new);
            trim(list);
            true
        })
    }

    /// Takes back what [`mark_applied`](Self::mark_applied) recorded, for a write that failed afterwards.
    pub fn mark_not_applied(&self, path: &str, keywords: bool, rating: bool) -> Result<(), StoreError> {
        self.mark_not_applied_many(&[path.to_owned()], keywords, rating)
    }

    /// [`mark_not_applied`](Self::mark_not_applied) for every path of `paths`, in one write.
    pub fn mark_not_applied_many(&self, paths: &[String], keywords: bool, rating: bool) -> Result<(), StoreError> {
        self.set_marks(paths, keywords, rating, false)
    }

    /// Records that the keywords or the rating of the result of `path` were written to the photo. A mark is only set
    /// here; [`mark_not_applied`](Self::mark_not_applied) clears it and a new [`put`](Self::put) replaces it.
    pub fn mark_applied(&self, path: &str, keywords: bool, rating: bool) -> Result<(), StoreError> {
        self.mark_applied_many(&[path.to_owned()], keywords, rating)
    }

    /// [`mark_applied`](Self::mark_applied) for every path of `paths`, in one write.
    pub fn mark_applied_many(&self, paths: &[String], keywords: bool, rating: bool) -> Result<(), StoreError> {
        self.set_marks(paths, keywords, rating, true)
    }

    /// Sets the chosen marks of the entries of `paths` to `value`; a mark that is not there counts as not set.
    /// Writes nothing when none changes and creates nothing when there is no file.
    fn set_marks(&self, paths: &[String], keywords: bool, rating: bool, value: bool) -> Result<(), StoreError> {
        if paths.is_empty() || !self.store.exists() {
            return Ok(());
        }
        let keys: HashSet<String> = paths.iter().map(|path| ignore_case_key(path)).collect();
        let marks = [(APPLIED_KEYWORDS, keywords), (APPLIED_RATING, rating)];
        self.change(|list| {
            let mut changed = false;
            for item in list
                .iter_mut()
                .filter(|item| path_key(item).is_some_and(|key| keys.contains(&key)))
            {
                let Some(item) = item.as_object_mut() else {
                    continue;
                };
                for (name, _) in marks.into_iter().filter(|(_, chosen)| *chosen) {
                    if (item.get(name).and_then(Value::as_bool) == Some(true)) != value {
                        item.insert(name.into(), value.into());
                        changed = true;
                    }
                }
            }
            changed
        })
    }

    /// The file of `path` was rewritten without changing the picture (a rating written into a JPEG): the result made
    /// for `before` now belongs to `after`. One that did not match `before` stays as it is.
    pub fn restat(&self, path: &str, before: &FileStat, after: &FileStat) -> Result<(), StoreError> {
        let matches_before = |item: &Map<String, Value>| {
            item.get(LENGTH).and_then(Value::as_u64) == Some(before.length)
                && item
                    .get(MODIFIED)
                    .and_then(Value::as_str)
                    .and_then(DateTimeUtc::parse_json)
                    .is_some_and(|(at, _)| at == before.last_write_utc)
        };
        self.change_entry(path, |item| {
            if !matches_before(item) {
                return false;
            }
            item.insert(LENGTH.into(), after.length.into());
            item.insert(MODIFIED.into(), after.last_write_utc.to_json().into());
            true
        })
    }

    /// Moves the results of renamed or moved files (old path to new) along with them. The entry of a new path goes
    /// away when a result comes to it, and stays when none does.
    pub fn rename(&self, renames: &PathKeyMap) -> Result<(), StoreError> {
        if renames.is_empty() || !self.store.exists() {
            return Ok(());
        }
        self.change(|list| {
            let path = |item: &Value| item.get(PATH).and_then(Value::as_str).map(str::to_owned);
            let taken: HashSet<String> = list
                .iter()
                .filter_map(|item| renames.get(&path(item)?).map(|to| ignore_case_key(to)))
                .collect();
            if taken.is_empty() {
                return false;
            }
            list.retain(|item| {
                path(item).is_none_or(|path| renames.contains_key(&path) || !taken.contains(&ignore_case_key(&path)))
            });
            for item in list.iter_mut() {
                let to = path(item).and_then(|path| renames.get(&path));
                if let (Some(to), Some(item)) = (to, item.as_object_mut()) {
                    item.insert(PATH.into(), to.clone().into());
                }
            }
            true
        })
    }

    /// Removes the results of `paths`, or all of them.
    pub fn forget(&self, paths: Option<&[String]>) -> Result<(), StoreError> {
        if !self.store.exists() {
            return Ok(());
        }
        let gone: Option<HashSet<String>> = paths.map(|paths| paths.iter().map(|path| ignore_case_key(path)).collect());
        self.change(|list| {
            let before = list.len();
            match &gone {
                Some(gone) => list.retain(|item| path_key(item).is_none_or(|key| !gone.contains(&key))),
                None => list.clear(),
            }
            list.len() != before
        })
    }

    fn listed(&self) -> MutexGuard<'_, Listed> {
        self.listed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The file is still the one last parsed, and that one held no entry of `key`.
    fn known_absent(&self, key: &str) -> Result<bool, StoreError> {
        // Under the lock, so that a write in progress is waited for.
        let _lock = self.store.lock()?;
        Ok(self
            .listed()
            .as_ref()
            .is_some_and(|(stat, keys)| !keys.contains(key) && self.store.stat() == Some(*stat)))
    }

    /// `change` on the entry of `path`, when there is one. Nothing is created when there is no file, and a file known
    /// to have no such entry is not parsed again.
    fn change_entry(
        &self,
        path: &str,
        mut change: impl FnMut(&mut Map<String, Value>) -> bool,
    ) -> Result<(), StoreError> {
        if !self.store.exists() {
            return Ok(());
        }
        let key = ignore_case_key(path);
        if self.known_absent(&key)? {
            return Ok(());
        }
        self.change(|list| {
            // Taken under the lock, so it belongs to the content parsed here.
            let stat = self.store.stat();
            let mut keys = HashSet::new();
            let mut changed = false;
            for item in list.iter_mut() {
                let Some(item_key) = path_key(item) else {
                    continue;
                };
                let entry = if item_key == key { item.as_object_mut() } else { None };
                if let Some(entry) = entry {
                    changed |= change(entry);
                }
                keys.insert(item_key);
            }
            // A changed list is about to be written, and the stat of that file is not known.
            *self.listed() = stat.filter(|_| !changed).map(|stat| (stat, keys));
            changed
        })
    }

    fn change(&self, change: impl FnOnce(&mut Vec<Value>) -> bool) -> Result<(), StoreError> {
        self.store.update(|fields| {
            let list = fields
                .entry(RESULTS)
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or(StoreError::Damaged)?;
            // Content written now can have the length and time of the file it replaces, where times are coarse.
            *self.listed() = None;
            Ok(change(list))
        })
    }
}
