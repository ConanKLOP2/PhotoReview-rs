//! Rust-only, no C# counterpart: saved filters, kept in `searches.json` (see [`json_store`](super::json_store) for the
//! sharing and damage rules).
//!
//! ```json
//! {"version": 1, "searches": [{"name": "Keepers", "scope": {"kind": "view"}, "match": "all",
//!   "rules": [{"field": "rating", "op": "atLeast", "value": 4}, {"field": "lens", "op": "in", "values": ["RF50"]}],
//!   "sort": {"key": "captureDate", "descending": true}}]}
//! ```
//!
//! Each search is read on its own. One that holds anything this build does not know (a key, a field, an operator, a
//! value, more rules or values than the limits) stays in the file as it is, is listed as [`SearchEntry::Newer`] and
//! is never run: leaving one condition out would widen the result, and the result may be deleted as a batch.
//!
//! Names are trimmed and compared ignoring case; of two stored searches with one name only the first is listed.

use std::collections::HashSet;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Map, Value, json};

use super::index::moved_path;
use super::json_store::{JsonStore, StoreError};
use super::meta::{CaptureDay, FlagValue, Stars, TextSearch};
use super::query::{CapturedRule, IsoRule, LastDays, MatchMode, PhotoKind, Query, RatingRule, Rule};
use super::view::{SortKey, SortSpec};
use crate::abstractions::FileSystem;
use crate::output::app_backup::StoreMerge;
use crate::text::{eq_ignore_case, ignore_case_key};
use crate::time::DateTimeUtc;

/// The longest name of a saved search, in characters.
pub const MAX_NAME_CHARS: usize = 100;
/// Searches in one file.
pub const MAX_SEARCHES: usize = 200;
/// Rules in one search.
pub const MAX_RULES: usize = 20;
/// Values in one rule, and folders in one scope.
pub const MAX_VALUES: usize = 50;

const VERSION: u64 = 1;
const SEARCHES: &str = "searches";
const NAME: &str = "name";
const SCOPE: &str = "scope";
const KIND: &str = "kind";
const FOLDERS: &str = "folders";
const MATCH: &str = "match";
const RULES: &str = "rules";
const SORT: &str = "sort";
const KEY: &str = "key";
const DESCENDING: &str = "descending";
const FIELD: &str = "field";
const OP: &str = "op";
const VALUE: &str = "value";
const VALUES: &str = "values";
const FROM: &str = "from";
const TO: &str = "to";
const COLLECTION: &str = "collection";

/// Where a saved search looks.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub enum Scope {
    /// The photos of the open folder.
    #[default]
    View,
    /// These folders, `1..=MAX_VALUES` of them.
    Folders(Vec<String>),
    /// Every folder of the library.
    Library,
}

/// A named filter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SavedSearch {
    pub name: String,
    pub scope: Scope,
    pub query: Query,
    /// `None` keeps the order of the view.
    pub sort: Option<SortSpec>,
}

/// One search of the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SearchEntry {
    Ready(SavedSearch),
    /// Made by a newer version of the app: it can be renamed and deleted, never run or replaced.
    Newer {
        name: String,
    },
}

impl SearchEntry {
    pub fn name(&self) -> &str {
        match self {
            Self::Ready(search) => &search.name,
            Self::Newer { name } => name,
        }
    }
}

/// Why a search cannot be saved.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Invalid {
    /// See [`search_name`].
    Name,
    /// A search without rules would be every photo, or none.
    NoRules,
    /// More than [`MAX_RULES`].
    TooManyRules,
    /// A rule or the scope holds no value, an empty text, or more than [`MAX_VALUES`] values.
    Value,
}

/// What [`SearchStore::save_as`] did. Only [`SaveOutcome::Saved`] wrote the file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SaveOutcome {
    Saved,
    /// Already stored exactly like this.
    Unchanged,
    /// Another search has the name. Ask, then save again with it as `replacing`.
    NameTaken(SavedSearch),
    /// The name belongs to a [`SearchEntry::Newer`].
    HeldByNewer,
    /// There are [`MAX_SEARCHES`] already.
    Full,
    Invalid(Invalid),
}

/// What [`SearchStore::rename`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RenameOutcome {
    Renamed,
    NotFound,
    /// Another search has the new name; nothing was written.
    NameTaken,
    /// See [`search_name`].
    InvalidName,
}

/// `name` as it is stored (trimmed); `None` when it is empty or longer than [`MAX_NAME_CHARS`].
#[must_use]
pub fn search_name(name: &str) -> Option<String> {
    let name = name.trim();
    (!name.is_empty() && name.chars().count() <= MAX_NAME_CHARS).then(|| name.to_owned())
}

/// The saved searches of `searches.json`. Every call may read or write; none belongs on the UI thread.
#[derive(Debug)]
pub struct SearchStore {
    store: JsonStore,
}

/// The folders a search names are moved by `map`; one made by a newer version stays as it is.
fn mapped_search(item: &Value, map: &dyn Fn(&str) -> String) -> Value {
    let Some(mut search) = parse_search(item) else {
        return item.clone();
    };
    let folders = match &mut search.scope {
        Scope::Folders(folders) => folders.as_mut_slice(),
        Scope::View | Scope::Library => &mut [],
    };
    let rules = search.query.rules.iter_mut().filter_map(|rule| match rule {
        Rule::FolderUnder(folder) => Some(folder),
        _ => None,
    });
    let mut changed = false;
    for folder in folders.iter_mut().chain(rules) {
        let moved = map(folder);
        if moved != *folder {
            *folder = moved;
            changed = true;
        }
    }
    if changed { search_json(&search) } else { item.clone() }
}

/// For a restore of a backup: searches under a new name are added; one whose name is taken by another stays out.
pub(crate) fn merge_backup(
    fields: &mut Map<String, Value>,
    incoming: &Map<String, Value>,
    map: &dyn Fn(&str) -> String,
) -> Result<StoreMerge, StoreError> {
    let mut merge = StoreMerge::default();
    let theirs = match incoming.get(SEARCHES) {
        Some(list) => list.as_array().ok_or(StoreError::Damaged)?.as_slice(),
        None => &[],
    };
    let mut ours = match fields.get(SEARCHES) {
        Some(list) => list.as_array().ok_or(StoreError::Damaged)?.clone(),
        None => Vec::new(),
    };
    for item in theirs {
        // One without a name cannot be listed here either.
        let Some(name) = stored_name(item) else {
            continue;
        };
        let item = mapped_search(item, map);
        match position(&ours, &ignore_case_key(name)).and_then(|at| ours.get(at)) {
            Some(own) => {
                let same = *own == item || parse_search(own).is_some_and(|own| parse_search(&item) == Some(own));
                if !same {
                    merge.conflicts.push(name.to_owned());
                }
            }
            None if ours.len() >= MAX_SEARCHES => merge.skipped.push(name.to_owned()),
            None => {
                ours.push(item);
                merge.added += 1;
            }
        }
    }
    if merge.added > 0 {
        fields.insert(SEARCHES.into(), ours.into());
    }
    Ok(merge)
}

impl SearchStore {
    /// `path`: `AppPaths::searches_file`.
    pub fn new(file_system: Arc<dyn FileSystem>, path: PathBuf) -> Self {
        Self {
            store: JsonStore::new(file_system, path, VERSION),
        }
    }

    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.store = self.store.with_lock_wait(wait);
        self
    }

    /// The file itself, for the backup.
    pub(crate) fn json(&self) -> &JsonStore {
        &self.store
    }

    /// Every search, in file order. One without a name cannot be listed; it stays in the file. Without a file there is
    /// none, and nothing is created (no lock file either).
    pub fn load(&self) -> Result<Vec<SearchEntry>, StoreError> {
        if !self.store.exists() {
            return Ok(Vec::new());
        }
        let fields = self.store.read()?;
        let list = match fields.get(SEARCHES) {
            Some(list) => list.as_array().ok_or(StoreError::Damaged)?.as_slice(),
            None => &[],
        };
        let mut seen = HashSet::new();
        Ok(list
            .iter()
            .filter_map(|item| {
                let name = stored_name(item)?;
                seen.insert(ignore_case_key(name)).then(|| match parse_search(item) {
                    Some(search) => SearchEntry::Ready(search),
                    None => SearchEntry::Newer { name: name.to_owned() },
                })
            })
            .collect())
    }

    /// Adds `search`, or replaces the one of its name. A search is replaced only when `replacing` is what is stored
    /// now, so the caller has asked about exactly that. With `replacing` given and the name no longer stored, the
    /// search is added.
    pub fn save_as(&self, search: &SavedSearch, replacing: Option<&SavedSearch>) -> Result<SaveOutcome, StoreError> {
        let invalid = |why| Ok(SaveOutcome::Invalid(why));
        let Some(name) = search_name(&search.name) else {
            return invalid(Invalid::Name);
        };
        if search.query.rules.is_empty() {
            return invalid(Invalid::NoRules);
        }
        if search.query.rules.len() > MAX_RULES {
            return invalid(Invalid::TooManyRules);
        }
        let search = SavedSearch { name, ..search.clone() };
        let item = search_json(&search);
        // Nothing is written that would be read back as made by a newer version.
        if parse_search(&item).is_none() {
            return invalid(Invalid::Value);
        }
        let key = ignore_case_key(&search.name);
        let mut outcome = SaveOutcome::Saved;
        self.store.update(|fields| {
            let list = fields
                .entry(SEARCHES)
                .or_insert_with(|| Value::Array(Vec::new()))
                .as_array_mut()
                .ok_or(StoreError::Damaged)?;
            let Some(at) = position(list, &key) else {
                if list.len() >= MAX_SEARCHES {
                    outcome = SaveOutcome::Full;
                    return Ok(false);
                }
                list.push(item);
                return Ok(true);
            };
            let Some(stored) = list.get_mut(at) else {
                return Ok(false);
            };
            match parse_search(stored) {
                None => outcome = SaveOutcome::HeldByNewer,
                Some(old) if old == search => outcome = SaveOutcome::Unchanged,
                Some(old) if replacing != Some(&old) => outcome = SaveOutcome::NameTaken(old),
                Some(_) => {
                    *stored = item;
                    return Ok(true);
                }
            }
            Ok(false)
        })?;
        Ok(outcome)
    }

    /// Changes the name only, of a [`SearchEntry::Newer`] too. A change of case only is a rename.
    pub fn rename(&self, from: &str, to: &str) -> Result<RenameOutcome, StoreError> {
        let Some(to) = search_name(to) else {
            return Ok(RenameOutcome::InvalidName);
        };
        if !self.store.exists() {
            return Ok(RenameOutcome::NotFound);
        }
        let (from_key, to_key) = (ignore_case_key(from.trim()), ignore_case_key(&to));
        let mut outcome = RenameOutcome::NotFound;
        self.change(|list| {
            let Some(at) = position(list, &from_key) else {
                return false;
            };
            if to_key != from_key && position(list, &to_key).is_some() {
                outcome = RenameOutcome::NameTaken;
                return false;
            }
            let Some(item) = list.get_mut(at).and_then(Value::as_object_mut) else {
                return false;
            };
            outcome = RenameOutcome::Renamed;
            if item.get(NAME).and_then(Value::as_str) == Some(to.as_str()) {
                return false;
            }
            item.insert(NAME.into(), to.into());
            true
        })?;
        Ok(outcome)
    }

    /// Removes the search (never a photo). `false`: there was none.
    pub fn delete(&self, name: &str) -> Result<bool, StoreError> {
        if !self.store.exists() {
            return Ok(false);
        }
        let key = ignore_case_key(name.trim());
        let mut deleted = false;
        self.change(|list| {
            // Only the one that is listed: a second of the same name (another program wrote it) shows up afterwards.
            let Some(at) = position(list, &key) else {
                return false;
            };
            list.remove(at);
            deleted = true;
            true
        })?;
        Ok(deleted)
    }

    /// The collection `old` is now called `new`: the collection rules that name it follow. A search made by a newer
    /// version is left as it is. `false`: none named it.
    pub fn rename_collection(&self, old: &str, new: &str) -> Result<bool, StoreError> {
        if new.is_empty() || !self.store.exists() {
            return Ok(false);
        }
        let mut followed = false;
        self.change(|list| {
            for item in list.iter_mut().filter(|item| parse_search(item).is_some()) {
                let Some(rules) = item.get_mut(RULES).and_then(Value::as_array_mut) else {
                    continue;
                };
                for rule in rules.iter_mut().filter_map(Value::as_object_mut) {
                    let names_it = rule.get(FIELD).and_then(Value::as_str) == Some(COLLECTION)
                        && rule
                            .get(VALUE)
                            .and_then(Value::as_str)
                            .is_some_and(|name| name != new && eq_ignore_case(name, old));
                    if names_it {
                        rule.insert(VALUE.into(), new.into());
                        followed = true;
                    }
                }
            }
            followed
        })?;
        Ok(followed)
    }

    /// The folder `old` is now `new`: folder scopes and folder rules under it follow. A search made by a newer version
    /// is left as it is. `false`: none named it.
    pub fn move_folder(&self, old: &str, new: &str) -> Result<bool, StoreError> {
        if !self.store.exists() {
            return Ok(false);
        }
        let mut followed = false;
        self.change(|list| {
            for item in list {
                let Some(mut search) = parse_search(item) else {
                    continue;
                };
                let folders = match &mut search.scope {
                    Scope::Folders(folders) => folders.as_mut_slice(),
                    Scope::View | Scope::Library => &mut [],
                };
                let rules = search.query.rules.iter_mut().filter_map(|rule| match rule {
                    Rule::FolderUnder(folder) => Some(folder),
                    _ => None,
                });
                let mut changed = false;
                for folder in folders.iter_mut().chain(rules) {
                    if let Some(moved) = moved_path(folder, old, new) {
                        *folder = moved;
                        changed = true;
                    }
                }
                if changed {
                    *item = search_json(&search);
                    followed = true;
                }
            }
            followed
        })?;
        Ok(followed)
    }

    /// One locked change of the list; it is written when `change` returns `true`.
    fn change(&self, change: impl FnOnce(&mut Vec<Value>) -> bool) -> Result<(), StoreError> {
        self.store.update(|fields| match fields.get_mut(SEARCHES) {
            Some(list) => Ok(change(list.as_array_mut().ok_or(StoreError::Damaged)?)),
            None => Ok(false),
        })
    }
}

/// The trimmed name of a stored item, whatever else the item holds.
fn stored_name(item: &Value) -> Option<&str> {
    let name = item.get(NAME)?.as_str()?.trim();
    (!name.is_empty()).then_some(name)
}

fn is_called(item: &Value, key: &str) -> bool {
    stored_name(item).is_some_and(|name| ignore_case_key(name) == key)
}

fn position(list: &[Value], key: &str) -> Option<usize> {
    list.iter().position(|item| is_called(item, key))
}

fn only_keys(object: &Map<String, Value>, known: &[&str]) -> bool {
    object.keys().all(|key| known.contains(&key.as_str()))
}

/// `None` when this build does not understand every part of `item`.
fn parse_search(item: &Value) -> Option<SavedSearch> {
    let object = item.as_object()?;
    if !only_keys(object, &[NAME, SCOPE, MATCH, RULES, SORT]) {
        return None;
    }
    let rules = object.get(RULES)?.as_array()?;
    if !(1..=MAX_RULES).contains(&rules.len()) {
        return None;
    }
    let match_mode = match object.get(MATCH)?.as_str()? {
        "all" => MatchMode::All,
        "any" => MatchMode::Any,
        _ => return None,
    };
    Some(SavedSearch {
        name: search_name(object.get(NAME)?.as_str()?)?,
        scope: parse_scope(object.get(SCOPE)?)?,
        query: Query {
            match_mode,
            rules: list_of(rules, parse_rule)?,
        },
        sort: match object.get(SORT) {
            Some(sort) => Some(parse_sort(sort)?),
            None => None,
        },
    })
}

fn parse_scope(value: &Value) -> Option<Scope> {
    let object = value.as_object()?;
    if !only_keys(object, &[KIND, FOLDERS]) {
        return None;
    }
    let folders = match object.get(FOLDERS) {
        Some(folders) => folders.as_array()?.as_slice(),
        None => &[],
    };
    match (object.get(KIND)?.as_str()?, folders.len()) {
        ("view", 0) => Some(Scope::View),
        ("library", 0) => Some(Scope::Library),
        ("folders", 1..=MAX_VALUES) => list_of(folders, text).map(Scope::Folders),
        _ => None,
    }
}

fn parse_sort(value: &Value) -> Option<SortSpec> {
    let object = value.as_object()?;
    if !only_keys(object, &[KEY, DESCENDING]) {
        return None;
    }
    let key = match object.get(KEY)?.as_str()? {
        "name" => SortKey::Name,
        "captureDate" => SortKey::CaptureDate,
        "rating" => SortKey::Rating,
        "iso" => SortKey::Iso,
        "camera" => SortKey::Camera,
        "lens" => SortKey::Lens,
        _ => return None,
    };
    Some(SortSpec {
        key,
        descending: object.get(DESCENDING)?.as_bool()?,
    })
}

fn parse_rule(value: &Value) -> Option<Rule> {
    let object = value.as_object()?;
    let field = object.get(FIELD)?.as_str()?;
    let op = object.get(OP)?.as_str()?;
    let operands: &[&str] = match (field, op) {
        ("exif", "missing") => &[],
        ("rating" | "flag" | "label" | "keyword" | "camera" | "lens" | "iso" | "captured", "in") => &[VALUES],
        ("iso" | "captured", "between") => &[FROM, TO],
        _ => &[VALUE],
    };
    if !object
        .keys()
        .all(|key| key == FIELD || key == OP || operands.contains(&key.as_str()))
    {
        return None;
    }
    let one = || object.get(VALUE);
    let many = || {
        object
            .get(VALUES)?
            .as_array()
            .filter(|values| (1..=MAX_VALUES).contains(&values.len()))
    };
    let from = || object.get(FROM);
    let to = || object.get(TO);
    Some(match (field, op) {
        ("rating", "atLeast") => Rule::Rating(RatingRule::AtLeast(stars(one()?)?)),
        ("rating", "atMost") => Rule::Rating(RatingRule::AtMost(stars(one()?)?)),
        ("rating", "equals") => Rule::Rating(RatingRule::Equals(stars(one()?)?)),
        ("rating", "in") => Rule::Rating(RatingRule::In(list_of(many()?, stars)?)),
        ("flag", "in") => Rule::Flag(list_of(many()?, flag)?),
        ("label", "in") => Rule::Label(list_of(many()?, label)?),
        ("keyword", "in") => Rule::Keyword(list_of(many()?, label)?),
        ("camera", "in") => Rule::Camera(list_of(many()?, string)?),
        ("lens", "in") => Rule::Lens(list_of(many()?, string)?),
        ("iso", "atLeast") => Rule::Iso(IsoRule::AtLeast(int(one()?)?)),
        ("iso", "atMost") => Rule::Iso(IsoRule::AtMost(int(one()?)?)),
        ("iso", "between") => Rule::Iso(IsoRule::Between(int(from()?)?, int(to()?)?)),
        ("iso", "in") => Rule::Iso(IsoRule::In(list_of(many()?, int)?)),
        ("captured", "between") => Rule::Captured(CapturedRule::Between(day(from()?)?, day(to()?)?)),
        ("captured", "in") => Rule::Captured(CapturedRule::Days(list_of(many()?, day)?)),
        ("captured", "lastDays") => {
            let days = u16::try_from(one()?.as_u64()?).ok()?;
            Rule::Captured(CapturedRule::LastDays(LastDays::new(days)?))
        }
        ("exif", "missing") => Rule::MissingExif,
        ("name", "contains") => Rule::NameContains(text(one()?)?),
        ("title", "contains") => Rule::Text(TextSearch::Title, text(one()?)?),
        ("caption", "contains") => Rule::Text(TextSearch::Caption, text(one()?)?),
        ("creator", "contains") => Rule::Text(TextSearch::Creator, text(one()?)?),
        ("folder", "under") => Rule::FolderUnder(text(one()?)?),
        ("kind", "is") => Rule::Kind(match one()?.as_str()? {
            "jpeg" => PhotoKind::Jpeg,
            "raw" => PhotoKind::Raw,
            "other" => PhotoKind::Other,
            _ => return None,
        }),
        ("edited", "is") => Rule::Edited(one()?.as_bool()?),
        (COLLECTION, "is") => Rule::Collection(text(one()?)?),
        _ => return None,
    })
}

fn list_of<T>(values: &[Value], parse: fn(&Value) -> Option<T>) -> Option<Vec<T>> {
    values.iter().map(parse).collect()
}

fn string(value: &Value) -> Option<String> {
    value.as_str().map(str::to_owned)
}

/// A text that an empty string would turn into "every photo" or "no photo".
fn text(value: &Value) -> Option<String> {
    string(value).filter(|text| !text.is_empty())
}

fn label(value: &Value) -> Option<Option<String>> {
    if value.is_null() {
        Some(None)
    } else {
        string(value).map(Some)
    }
}

fn int(value: &Value) -> Option<i32> {
    i32::try_from(value.as_i64()?).ok()
}

fn stars(value: &Value) -> Option<Stars> {
    let number = value.as_u64().filter(|n| *n <= u64::from(Stars::MAX.value()))?;
    i64::try_from(number).ok().map(Stars::from_value)
}

fn flag(value: &Value) -> Option<FlagValue> {
    let name = value.as_str()?;
    FlagValue::ALL.into_iter().find(|flag| flag_name(*flag) == name)
}

fn flag_name(flag: FlagValue) -> &'static str {
    match flag {
        FlagValue::Pick => "pick",
        FlagValue::Reject => "reject",
        FlagValue::Unflagged => "unflagged",
        FlagValue::Unknown => "unknown",
    }
}

/// `yyyy-MM-dd` and nothing else.
fn day(value: &Value) -> Option<CaptureDay> {
    let text = value.as_str().filter(|text| text.len() == 10)?;
    DateTimeUtc::parse_json(text).map(|(at, _)| CaptureDay::of(at))
}

fn day_text(day: CaptureDay) -> String {
    let (year, month, day) = day.date();
    format!("{year:04}-{month:02}-{day:02}")
}

fn search_json(search: &SavedSearch) -> Value {
    let scope = match &search.scope {
        Scope::View => json!({KIND: "view"}),
        Scope::Folders(folders) => json!({KIND: "folders", FOLDERS: folders}),
        Scope::Library => json!({KIND: "library"}),
    };
    let match_mode = match search.query.match_mode {
        MatchMode::All => "all",
        MatchMode::Any => "any",
    };
    let rules: Vec<Value> = search.query.rules.iter().map(rule_json).collect();
    let mut item = json!({NAME: search.name, SCOPE: scope, MATCH: match_mode, RULES: rules});
    if let (Some(sort), Some(object)) = (search.sort, item.as_object_mut()) {
        let key = match sort.key {
            SortKey::Name => "name",
            SortKey::CaptureDate => "captureDate",
            SortKey::Rating => "rating",
            SortKey::Iso => "iso",
            SortKey::Camera => "camera",
            SortKey::Lens => "lens",
        };
        object.insert(SORT.into(), json!({KEY: key, DESCENDING: sort.descending}));
    }
    item
}

fn rule_json(rule: &Rule) -> Value {
    let one = |field: &str, op: &str, value: Value| json!({FIELD: field, OP: op, VALUE: value});
    let many = |field: &str, values: Value| json!({FIELD: field, OP: "in", VALUES: values});
    let range = |field: &str, from: Value, to: Value| json!({FIELD: field, OP: "between", FROM: from, TO: to});
    match rule {
        Rule::Rating(RatingRule::AtLeast(stars)) => one("rating", "atLeast", stars.value().into()),
        Rule::Rating(RatingRule::AtMost(stars)) => one("rating", "atMost", stars.value().into()),
        Rule::Rating(RatingRule::Equals(stars)) => one("rating", "equals", stars.value().into()),
        Rule::Rating(RatingRule::In(stars)) => many("rating", stars.iter().map(|s| s.value()).collect()),
        Rule::Flag(flags) => many("flag", flags.iter().map(|flag| flag_name(*flag)).collect()),
        Rule::Label(labels) => many("label", json!(labels)),
        Rule::Keyword(words) => many("keyword", json!(words)),
        Rule::Camera(cameras) => many("camera", json!(cameras)),
        Rule::Lens(lenses) => many("lens", json!(lenses)),
        Rule::Iso(IsoRule::AtLeast(iso)) => one("iso", "atLeast", (*iso).into()),
        Rule::Iso(IsoRule::AtMost(iso)) => one("iso", "atMost", (*iso).into()),
        Rule::Iso(IsoRule::Between(low, high)) => range("iso", (*low).into(), (*high).into()),
        Rule::Iso(IsoRule::In(isos)) => many("iso", json!(isos)),
        Rule::Captured(CapturedRule::Between(first, last)) => {
            range("captured", day_text(*first).into(), day_text(*last).into())
        }
        Rule::Captured(CapturedRule::Days(days)) => many("captured", days.iter().map(|d| day_text(*d)).collect()),
        Rule::Captured(CapturedRule::LastDays(days)) => one("captured", "lastDays", days.get().into()),
        Rule::MissingExif => json!({FIELD: "exif", OP: "missing"}),
        Rule::NameContains(part) => one("name", "contains", part.as_str().into()),
        Rule::Text(field, part) => {
            let field = match field {
                TextSearch::Title => "title",
                TextSearch::Caption => "caption",
                TextSearch::Creator => "creator",
            };
            one(field, "contains", part.as_str().into())
        }
        Rule::FolderUnder(folder) => one("folder", "under", folder.as_str().into()),
        Rule::Kind(kind) => {
            let kind = match kind {
                PhotoKind::Jpeg => "jpeg",
                PhotoKind::Raw => "raw",
                PhotoKind::Other => "other",
            };
            one("kind", "is", kind.into())
        }
        Rule::Edited(edited) => one("edited", "is", (*edited).into()),
        Rule::Collection(name) => one(COLLECTION, "is", name.as_str().into()),
    }
}
