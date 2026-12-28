//! Rust-only, no C# counterpart: several stored versions of the edits of one photo, in the array `versions` of
//! `edits.json`. The current edit of a photo stays its entry in `edits`; a version is only stored settings.
//!
//! The file version is unchanged, and an older build keeps the array because it keeps the root keys it does not know.
//!
//! ```json
//! "versions": [{"path": "D:\\p\\1.jpg", "hash": "<64 hex>", "length": 123, "exposure": 50, "temperature": 0,
//!   "tint": 0, "contrast": 0, "develop": {"highlights": -40}, "id": 2, "name": "Warm", "removed": true}]
//! ```
//!
//! A version holds the local adjustments of its edit as an entry does, by the key `develop.locals`, and then with
//! `process` 3: an older build lists it but does not apply, export or replace it. One saved without any has the object
//! `no_masks`, a copy of its values as they were written; a record that an older build has written other values into no
//! longer matches the copy. A record with neither says nothing about local adjustments ([`LocalsChange::Keep`]).
//!
//! AI noise reduction is one of the values of a version, unlike of a preset: a version belongs to the photo its
//! denoised picture was made from. It is stored as in an entry, with `process` 7, and its picture counts as used.
//!
//! A record is known by its path, the fingerprint of its picture and its `id`, so records left behind at a path cannot
//! be taken for those of another picture there. An `id` starts at 2, is one above the highest of the picture and is
//! never used again: a removed version stays as a record with `removed`. A record this build cannot parse is skipped
//! and kept.
//!
//! A picture without any record at its path gets copies of the records it has at another path, on the first call that
//! names it: [`EditStore::versions`] or a change. A path whose file is missing, the one the picture just left, is taken
//! before one whose file is there. Of several such paths the one whose versions were added or changed last is taken: a
//! record that a change alters moves to the end of the array. A record that a backup brought has `imported` until it is
//! changed here: while there is a live one made here, it is not taken.
//!
//! A picture that is not a JPEG and is rewritten in place has another fingerprint: [`EditStore::carry_versions`] copies
//! its records to it.

use std::collections::{BTreeMap, HashSet};
use std::fmt;
use std::io;
use std::path::Path;

use serde_json::{Map, Value};

use super::develop_json::{self, NEWEST_VERSION_PROCESS};
use super::recipe::EditRecipe;
use super::store::{
    EditEntry, EditStore, Fingerprint, LocalsChange, PhotoIdentity, fill, fill_locals, hex, parse, parse_entry_up_to,
};
use crate::library::json_store::StoreError;
use crate::text::ignore_case_key;

/// Versions one photo can have, removed ones not counted.
pub const MAX_VERSIONS: usize = 16;
/// Characters of a name; the rest is cut off.
pub const MAX_NAME_CHARS: usize = 100;
/// Records are not added past this size of the file, which leaves room below the store's 16 MiB for ordinary saves.
pub const MAX_VERSIONED_BYTES: usize = 12 * 1024 * 1024;

const VERSIONS: &str = "versions";
const PATH: &str = "path";
const ID: &str = "id";
const NAME: &str = "name";
const REMOVED: &str = "removed";
const DEVELOP: &str = "develop";
const NO_MASKS: &str = "no_masks";
const IMPORTED: &str = "imported";
/// The keys of the values that `no_masks` copies.
const VALUES: [&str; 6] = ["exposure", "temperature", "tint", "contrast", "crop", DEVELOP];
const FIRST_ID: u64 = 2;

/// One stored version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub id: u64,
    pub name: String,
    /// Without the local adjustments, about which `locals` says.
    pub recipe: EditRecipe,
    /// The local adjustments of the version: those of the key, none ([`LocalsChange::Clear`]), or not stored
    /// ([`LocalsChange::Keep`]: applying it leaves those of the photo).
    pub locals: LocalsChange,
    /// `false`: its `develop` object is damaged or from a newer version. `recipe` then lacks those values: it must not
    /// be applied or exported.
    pub readable: bool,
}

#[derive(Debug)]
pub enum VersionError {
    /// The photo has [`MAX_VERSIONS`] versions.
    TooMany,
    /// The file would pass [`MAX_VERSIONED_BYTES`], or the ids of the photo are used up.
    Full,
    /// There is no such version.
    Missing,
    /// [`StoreError::Newer`] also stands for a `versions` value that is not an array, and for a replace of a version
    /// that is not [`Version::readable`].
    Store(StoreError),
}

impl fmt::Display for VersionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooMany => f.write_str("the photo has as many versions as it can have"),
            Self::Full => f.write_str("there is no room for another version"),
            Self::Missing => f.write_str("there is no such version"),
            Self::Store(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for VersionError {}

impl From<StoreError> for VersionError {
    fn from(error: StoreError) -> Self {
        Self::Store(error)
    }
}

/// A record this build can parse.
struct Record {
    entry: EditEntry,
    id: u64,
    name: String,
    removed: bool,
    locals: LocalsChange,
    imported: bool,
}

impl Record {
    fn is_of(&self, key: &str, fingerprint: Fingerprint) -> bool {
        self.entry.fingerprint == fingerprint && ignore_case_key(&self.entry.path) == key
    }
}

fn parse_record(item: &Value) -> Option<Record> {
    let entry = parse_entry_up_to(item, Some(NEWEST_VERSION_PROCESS))?;
    let fields = item.as_object()?;
    let locals = match entry.locals {
        Some(key) => LocalsChange::Set(key),
        None if fields.get(NO_MASKS) == Some(&values_of(fields)) => LocalsChange::Clear,
        None => LocalsChange::Keep,
    };
    Some(Record {
        entry,
        locals,
        imported: fields.get(IMPORTED).and_then(Value::as_bool).unwrap_or(false),
        id: fields.get(ID)?.as_u64().filter(|&id| id >= FIRST_ID)?,
        name: match fields.get(NAME) {
            None => String::new(),
            Some(name) => name.as_str()?.to_owned(),
        },
        removed: match fields.get(REMOVED) {
            None => false,
            Some(removed) => removed.as_bool()?,
        },
    })
}

/// The values of a record, for [`NO_MASKS`].
fn values_of(fields: &Map<String, Value>) -> Value {
    Value::Object(
        VALUES
            .iter()
            .filter_map(|&key| Some((key.to_owned(), fields.get(key)?.clone())))
            .collect(),
    )
}

/// Writes `recipe`, clamped, and what is known of its local adjustments into a record; `recipe.locals` is not looked at.
fn write_record(
    fields: &mut Map<String, Value>,
    path: &str,
    fingerprint: Fingerprint,
    recipe: &EditRecipe,
    locals: LocalsChange,
) {
    fill_locals(fields, locals);
    fill(fields, path, fingerprint, &recipe.clamped());
    if let Some(Value::Object(develop)) = fields.get_mut(DEVELOP) {
        develop_json::mark_version_locals(develop);
    }
    match locals {
        LocalsChange::Keep => {}
        LocalsChange::Set(_) => {
            fields.remove(NO_MASKS);
        }
        LocalsChange::Clear => {
            let values = values_of(fields);
            fields.insert(NO_MASKS.into(), values);
        }
    }
}

// What a record says about itself even when the rest of it cannot be parsed.

fn raw_key(item: &Value) -> Option<String> {
    item.get(PATH)?.as_str().map(ignore_case_key)
}

fn raw_picture(item: &Value) -> Option<(String, u64)> {
    let hash = item.get("hash")?.as_str()?.to_ascii_lowercase();
    Some((hash, item.get("length")?.as_u64()?))
}

fn raw_id(item: &Value) -> Option<u64> {
    item.get(ID)?.as_u64()
}

fn set_path(item: &mut Value, path: &str) {
    if let Some(fields) = item.as_object_mut() {
        fields.insert(PATH.into(), path.into());
    }
}

/// The id of a new record of `picture`; `None` when there is none left.
fn next_id(records: &[Value], picture: &(String, u64)) -> Option<u64> {
    records
        .iter()
        .filter(|item| raw_picture(item).as_ref() == Some(picture))
        .filter_map(raw_id)
        .max()
        .map_or(Some(FIRST_ID), |highest| highest.checked_add(1))
        .map(|id| id.max(FIRST_ID))
}

/// Whether there is any record of the picture at `path`, removed or unreadable ones included.
fn has_records(records: &[Value], path: &str, fingerprint: Fingerprint) -> bool {
    let key = ignore_case_key(path);
    let picture = (hex(&fingerprint.hash), fingerprint.length);
    records
        .iter()
        .any(|item| raw_picture(item).as_ref() == Some(&picture) && raw_key(item).as_ref() == Some(&key))
}

/// Gives the picture at `path` copies of the live records it has at another path, when `path` has none of it. The other
/// path is that of the last record, removed or not, whose path is in `missing` (the keys of paths without a file), else
/// that of the last live one. While a live record was made here, those of a backup are not looked at. Returns whether
/// records were added.
fn adopt(records: &mut Vec<Value>, path: &str, fingerprint: Fingerprint, missing: &HashSet<String>) -> bool {
    if has_records(records, path, fingerprint) {
        return false;
    }
    let mut of_picture: Vec<Record> = records
        .iter()
        .filter_map(parse_record)
        .filter(|record| record.entry.fingerprint == fingerprint)
        .collect();
    if of_picture.iter().any(|record| !record.imported && !record.removed) {
        of_picture.retain(|record| !record.imported);
    }
    let Some(source) = of_picture
        .iter()
        .rev()
        .find(|record| missing.contains(&ignore_case_key(&record.entry.path)))
        .or_else(|| of_picture.iter().rev().find(|record| !record.removed))
        .map(|record| ignore_case_key(&record.entry.path))
    else {
        return false;
    };
    let copies: Vec<Value> = records
        .iter()
        .filter(|item| parse_record(item).is_some_and(|record| !record.removed && record.is_of(&source, fingerprint)))
        .cloned()
        .map(|mut item| {
            set_path(&mut item, path);
            item
        })
        .collect();
    let added = !copies.is_empty();
    records.extend(copies);
    added
}

/// Gives the picture at `path`, when no path has a record of it, copies of the live records of the fingerprint that was
/// changed last at that path. Returns whether records were added.
fn carry(records: &mut Vec<Value>, path: &str, fingerprint: Fingerprint) -> bool {
    // A picture with records of its own elsewhere was moved here: `adopt` gives it those.
    let picture = (hex(&fingerprint.hash), fingerprint.length);
    if records.iter().any(|item| raw_picture(item).as_ref() == Some(&picture)) {
        return false;
    }
    let key = ignore_case_key(path);
    let Some(old) = records
        .iter()
        .rev()
        .filter_map(parse_record)
        .find(|record| ignore_case_key(&record.entry.path) == key)
        .map(|record| record.entry.fingerprint)
    else {
        return false;
    };
    let copies: Vec<Value> = records
        .iter()
        .filter(|item| parse_record(item).is_some_and(|record| !record.removed && record.is_of(&key, old)))
        .cloned()
        .map(|mut item| {
            if let Some(fields) = item.as_object_mut() {
                fields.insert("hash".into(), hex(&fingerprint.hash).into());
                fields.insert("length".into(), fingerprint.length.into());
            }
            item
        })
        .collect();
    let added = !copies.is_empty();
    records.extend(copies);
    added
}

/// How many versions of the picture at `path` are not removed.
fn live_count(records: &[Value], key: &str, fingerprint: Fingerprint) -> usize {
    records
        .iter()
        .filter_map(parse_record)
        .filter(|record| !record.removed && record.is_of(key, fingerprint))
        .map(|record| record.id)
        .collect::<HashSet<u64>>()
        .len()
}

/// Runs `edit` on the fields of the last record of that identity, removed or not, with what it parses to. A record it
/// alters moves to the end, which [`adopt`] reads as the latest change.
fn edit_record(
    records: &mut Vec<Value>,
    path: &str,
    fingerprint: Fingerprint,
    id: u64,
    edit: impl FnOnce(&mut Map<String, Value>, Record) -> Result<(), VersionError>,
) -> Result<(), VersionError> {
    let key = ignore_case_key(path);
    let (index, record) = records
        .iter()
        .enumerate()
        .rev()
        .find_map(|(index, item)| {
            let record = parse_record(item).filter(|record| record.id == id && record.is_of(&key, fingerprint))?;
            Some((index, record))
        })
        .ok_or(VersionError::Missing)?;
    let fields = records
        .get_mut(index)
        .and_then(Value::as_object_mut)
        .ok_or(VersionError::Missing)?;
    let before = fields.clone();
    edit(fields, record)?;
    if *fields != before {
        fields.remove(IMPORTED);
        let item = records.remove(index);
        records.push(item);
    }
    Ok(())
}

fn cut(name: &str) -> String {
    name.trim().chars().take(MAX_NAME_CHARS).collect()
}

/// The records at `from` become records of `to`, or are copied there with `keep`; they keep their ids. What `to` already
/// has of their pictures was left by a file that is gone: a record in the same words as an incoming one stands for it,
/// every other one is marked removed, under a new id when an incoming record needs its id. Returns whether records were
/// added.
fn transfer(records: &mut Vec<Value>, from: &str, to: &str, keep: bool) -> bool {
    let (from_key, to_key) = (ignore_case_key(from), ignore_case_key(to));
    let sources: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(_, item)| raw_key(item).as_ref() == Some(&from_key))
        .map(|(index, _)| index)
        .collect();
    if from_key == to_key {
        // A rename of the letter case only.
        if !keep {
            for index in sources {
                if let Some(item) = records.get_mut(index) {
                    set_path(item, to);
                }
            }
        }
        return false;
    }
    let without_path = |item: &Value| {
        let mut item = item.clone();
        if let Some(fields) = item.as_object_mut() {
            fields.remove(PATH);
        }
        item
    };
    let incoming: Vec<(usize, Value)> = sources
        .into_iter()
        .filter_map(|index| {
            let mut item = records.get(index)?.clone();
            set_path(&mut item, to);
            Some((index, item))
        })
        .collect();
    let pictures: HashSet<(String, u64)> = incoming.iter().filter_map(|(_, item)| raw_picture(item)).collect();
    let at_target: Vec<usize> = records
        .iter()
        .enumerate()
        .filter(|(_, item)| {
            raw_key(item).as_ref() == Some(&to_key)
                && raw_picture(item).is_some_and(|picture| pictures.contains(&picture))
        })
        .map(|(index, _)| index)
        .collect();
    let mut doubled = HashSet::new();
    let mut standing = HashSet::new();
    for (index, item) in &incoming {
        let words = without_path(item);
        let same = at_target
            .iter()
            .copied()
            .find(|&at| !standing.contains(&at) && records.get(at).is_some_and(|other| without_path(other) == words));
        if let Some(same) = same {
            standing.insert(same);
            doubled.insert(*index);
        }
    }
    for at in at_target.into_iter().filter(|at| !standing.contains(at)) {
        let Some((picture, id)) = records.get(at).map(|item| (raw_picture(item), raw_id(item))) else {
            continue;
        };
        let taken = id.is_some()
            && incoming
                .iter()
                .any(|(_, item)| raw_picture(item) == picture && raw_id(item) == id);
        let free = picture.filter(|_| taken).and_then(|picture| next_id(records, &picture));
        if let Some(fields) = records.get_mut(at).and_then(Value::as_object_mut) {
            if let Some(free) = free {
                fields.insert(ID.into(), free.into());
            }
            fields.insert(REMOVED.into(), true.into());
        }
    }
    let mut added = false;
    for (index, item) in incoming {
        if doubled.contains(&index) {
            continue;
        }
        if keep {
            records.push(item);
            added = true;
        } else if let Some(slot) = records.get_mut(index) {
            *slot = item;
        }
    }
    if !keep {
        let mut index = 0;
        records.retain(|_| {
            let stays = !doubled.contains(&index);
            index += 1;
            stays
        });
    }
    added
}

/// What a record holds apart from where it is, its id and whether it was removed.
fn words_of(item: &Value) -> Value {
    let mut item = item.clone();
    if let Some(fields) = item.as_object_mut() {
        for key in [PATH, ID, REMOVED, IMPORTED] {
            fields.remove(key);
        }
    }
    item
}

/// For a restore of a backup: the live records of `theirs` that `records` does not hold at their (mapped) path are
/// added, under a new id where theirs is taken by another. A record removed here stays removed. Returns the added
/// records, marked `imported`, and the paths of those that could not be added. The added ones are put first: the order
/// of the array says which records changed last ([`adopt`], [`carry`]), and those are the local ones.
pub(super) fn merge_records(
    records: &mut Vec<Value>,
    theirs: &[Value],
    map: &dyn Fn(&str) -> String,
) -> (Vec<Value>, Vec<String>) {
    let mut added = Vec::new();
    let mut skipped = Vec::new();
    for item in theirs {
        let Some(record) = parse_record(item) else {
            skipped.push(item.get(PATH).and_then(Value::as_str).map(map).unwrap_or_default());
            continue;
        };
        if record.removed {
            continue;
        }
        let path = map(&record.entry.path);
        let key = ignore_case_key(&path);
        let mut item = item.clone();
        set_path(&mut item, &path);
        let words = words_of(&item);
        let picture = raw_picture(&item);
        let same_place =
            |other: &Value| raw_picture(other) == picture && raw_key(other).as_deref() == Some(key.as_str());
        if records
            .iter()
            .any(|other| same_place(other) && words_of(other) == words)
        {
            continue;
        }
        if live_count(records, &key, record.entry.fingerprint) >= MAX_VERSIONS {
            skipped.push(path);
            continue;
        }
        // The same id of the picture at another path stands for the same version only with the same content.
        let taken = records.iter().any(|other| {
            raw_picture(other) == picture
                && raw_id(other) == Some(record.id)
                && (same_place(other) || words_of(other) != words)
        });
        if taken {
            let free = picture.as_ref().and_then(|picture| next_id(records, picture));
            let Some((free, fields)) = free.zip(item.as_object_mut()) else {
                skipped.push(path);
                continue;
            };
            fields.insert(ID.into(), free.into());
        }
        if let Some(fields) = item.as_object_mut() {
            fields.insert(IMPORTED.into(), true.into());
        }
        records.push(item.clone());
        added.push(item);
    }
    records.rotate_right(added.len());
    (added, skipped)
}

/// The version records of the object of an `edits.json`.
pub(super) fn records(fields: &Map<String, Value>) -> Result<&[Value], StoreError> {
    match fields.get(VERSIONS) {
        None => Ok(&[]),
        Some(Value::Array(records)) => Ok(records),
        Some(_) => Err(StoreError::Newer),
    }
}

pub(super) fn put_records(fields: &mut Map<String, Value>, records: Vec<Value>) {
    fields.insert(VERSIONS.into(), records.into());
}

/// The path and fingerprint of every version that is not removed.
pub(super) fn live(fields: &Map<String, Value>) -> impl Iterator<Item = (String, Fingerprint)> + '_ {
    fields
        .get(VERSIONS)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(parse_record)
        .filter(|record| !record.removed)
        .map(|record| (record.entry.path, record.entry.fingerprint))
}

impl EditStore {
    /// The versions of the picture at `path` that are not removed, by id. Writes only to give the picture the versions
    /// it has at another path (see the module); when the file has no room for them they are listed all the same and not
    /// written, and a change of them is [`VersionError::Full`]. Call it, and every other method about versions, off the
    /// UI thread: looking for the files can block on an unreachable share.
    pub fn versions(&self, path: &str, fingerprint: Fingerprint) -> Result<Vec<Version>, VersionError> {
        if !self.store.exists() {
            return Ok(Vec::new());
        }
        let key = ignore_case_key(path);
        let missing = self.missing_sources(path, fingerprint)?;
        let mut listed = Vec::new();
        let written = self.change_versions(|records| {
            let added = adopt(records, path, fingerprint, &missing);
            let by_id: BTreeMap<u64, Record> = records
                .iter()
                .filter_map(parse_record)
                .filter(|record| record.is_of(&key, fingerprint))
                .map(|record| (record.id, record))
                .collect();
            listed = by_id
                .into_values()
                .filter(|record| !record.removed)
                .map(|record| Version {
                    id: record.id,
                    name: record.name,
                    recipe: record.entry.recipe,
                    locals: record.locals,
                    readable: record.entry.readable,
                })
                .collect();
            Ok(((), added))
        });
        match written {
            Ok(()) | Err(VersionError::Full) => Ok(listed),
            Err(error) => Err(error),
        }
    }

    /// [`Self::add_version_with`] that says nothing about local adjustments.
    pub fn add_version(
        &self,
        path: &str,
        fingerprint: Fingerprint,
        name: &str,
        recipe: &EditRecipe,
    ) -> Result<u64, VersionError> {
        self.add_version_with(path, fingerprint, name, recipe, LocalsChange::Keep, &|| Ok(()))
    }

    /// Stores `recipe`, clamped, as a new version of the picture at `path` and returns its id; `recipe.locals` is not
    /// looked at. The file of a key that is set must be stored first. `check` runs under the lock of the file, before
    /// the change, as in [`Self::save_with_check`]; its error writes nothing.
    pub fn add_version_with(
        &self,
        path: &str,
        fingerprint: Fingerprint,
        name: &str,
        recipe: &EditRecipe,
        locals: LocalsChange,
        check: &dyn Fn() -> io::Result<()>,
    ) -> Result<u64, VersionError> {
        let missing = self.missing_sources(path, fingerprint)?;
        self.change_versions(|records| {
            check().map_err(StoreError::Io)?;
            adopt(records, path, fingerprint, &missing);
            if live_count(records, &ignore_case_key(path), fingerprint) >= MAX_VERSIONS {
                return Err(VersionError::TooMany);
            }
            let picture = (hex(&fingerprint.hash), fingerprint.length);
            let id = next_id(records, &picture).ok_or(VersionError::Full)?;
            let mut fields = Map::new();
            write_record(&mut fields, path, fingerprint, recipe, locals);
            fields.insert(ID.into(), id.into());
            fields.insert(NAME.into(), cut(name).into());
            records.push(Value::Object(fields));
            Ok((id, true))
        })
    }

    /// [`Self::replace_version_with`] that leaves what the version says about local adjustments.
    pub fn replace_version(
        &self,
        path: &str,
        fingerprint: Fingerprint,
        id: u64,
        recipe: &EditRecipe,
    ) -> Result<(), VersionError> {
        self.replace_version_with(path, fingerprint, id, recipe, LocalsChange::Keep, &|| Ok(()))
    }

    /// Stores `recipe` in place of that of a version, with `locals` and `check` as in [`Self::add_version_with`]. Keys
    /// of the record that this build does not know are kept.
    pub fn replace_version_with(
        &self,
        path: &str,
        fingerprint: Fingerprint,
        id: u64,
        recipe: &EditRecipe,
        locals: LocalsChange,
        check: &dyn Fn() -> io::Result<()>,
    ) -> Result<(), VersionError> {
        let missing = self.missing_sources(path, fingerprint)?;
        self.change_versions(|records| {
            check().map_err(StoreError::Io)?;
            let added = adopt(records, path, fingerprint, &missing);
            edit_record(records, path, fingerprint, id, |fields, record| {
                if record.removed {
                    return Err(VersionError::Missing);
                }
                if !record.entry.readable {
                    return Err(StoreError::Newer.into());
                }
                write_record(fields, path, fingerprint, recipe, locals);
                Ok(())
            })?;
            Ok(((), added))
        })
    }

    pub fn rename_version(
        &self,
        path: &str,
        fingerprint: Fingerprint,
        id: u64,
        name: &str,
    ) -> Result<(), VersionError> {
        let missing = self.missing_sources(path, fingerprint)?;
        self.change_versions(|records| {
            let added = adopt(records, path, fingerprint, &missing);
            edit_record(records, path, fingerprint, id, |fields, record| {
                if record.removed {
                    return Err(VersionError::Missing);
                }
                fields.insert(NAME.into(), cut(name).into());
                Ok(())
            })?;
            Ok(((), added))
        })
    }

    /// Removes a version, or with `removed` false brings it back. Its record and id stay either way.
    pub fn set_version_removed(
        &self,
        path: &str,
        fingerprint: Fingerprint,
        id: u64,
        removed: bool,
    ) -> Result<(), VersionError> {
        let missing = self.missing_sources(path, fingerprint)?;
        self.change_versions(|records| {
            let added = adopt(records, path, fingerprint, &missing);
            let live = live_count(records, &ignore_case_key(path), fingerprint);
            edit_record(records, path, fingerprint, id, |fields, record| {
                if removed {
                    fields.insert(REMOVED.into(), true.into());
                } else if record.removed {
                    if live >= MAX_VERSIONS {
                        return Err(VersionError::TooMany);
                    }
                    fields.remove(REMOVED);
                }
                Ok(())
            })?;
            Ok(((), added))
        })
    }

    /// Whether any record, removed or unreadable ones included, is stored under `path`: whether a move or a copy of
    /// that file has versions to take along. Writes nothing.
    pub fn has_version_records(&self, path: &str) -> Result<bool, StoreError> {
        if !self.store.exists() {
            return Ok(false);
        }
        let fields = self.store.read()?;
        let key = ignore_case_key(path);
        let mut records = fields.get(VERSIONS).and_then(Value::as_array).into_iter().flatten();
        Ok(records.any(|item| raw_key(item).as_ref() == Some(&key)))
    }

    /// For a move or rename the app made, and for its undo: the versions at `from` go to `to`. Records left at `to` of
    /// the same picture are retired (marked removed), so the undo takes them along but shows none of them.
    pub fn follow_versions(&self, from: &str, to: &str) -> Result<(), VersionError> {
        if !self.store.exists() {
            return Ok(());
        }
        self.change_versions(|records| Ok(((), transfer(records, from, to, false))))
    }

    /// For a copy the app made: `to` gets its own copy of the versions at `from`.
    pub fn copy_versions(&self, from: &str, to: &str) -> Result<(), VersionError> {
        if !self.store.exists() {
            return Ok(());
        }
        self.change_versions(|records| Ok(((), transfer(records, from, to, true))))
    }

    /// For a file that was rewritten in place ([`Match::Changed`](super::store::Match::Changed), or
    /// [`Match::None`](super::store::Match::None) when its edit was reset): the versions stored at `path` under the old
    /// fingerprint are copied to the new one, so the old file, put back, still has them. Nothing for a JPEG (other image
    /// data there is another picture) or when the new fingerprint has a record at any path. Call it before the entry is
    /// written under the new fingerprint. [`VersionError::Full`] when there is no room for them.
    pub fn carry_versions(&self, path: &str, identity: &PhotoIdentity) -> Result<(), VersionError> {
        if identity.jpeg || !self.store.exists() {
            return Ok(());
        }
        self.change_versions(|records| Ok(((), carry(records, path, identity.fingerprint))))
    }

    /// The keys of the paths of the picture's records that have no file, for `adopt`; empty when it will not copy. Call
    /// it before the lock of a change: other windows must not wait for an unreachable share.
    fn missing_sources(&self, path: &str, fingerprint: Fingerprint) -> Result<HashSet<String>, VersionError> {
        if !self.store.exists() {
            return Ok(HashSet::new());
        }
        let fields = self.store.read()?;
        let Some(records) = fields.get(VERSIONS).and_then(Value::as_array) else {
            return Ok(HashSet::new());
        };
        if has_records(records, path, fingerprint) {
            return Ok(HashSet::new());
        }
        Ok(records
            .iter()
            .filter_map(parse_record)
            .filter(|record| record.entry.fingerprint == fingerprint)
            .filter(|record| !self.file_system.file_exists(Path::new(&record.entry.path)))
            .map(|record| ignore_case_key(&record.entry.path))
            .collect())
    }

    /// One locked change of the records. `change` also says whether it added records. An `Err` writes nothing, and so
    /// does a change that leaves the records as they were.
    fn change_versions<T>(
        &self,
        change: impl FnOnce(&mut Vec<Value>) -> Result<(T, bool), VersionError>,
    ) -> Result<T, VersionError> {
        let mut outcome = None;
        self.store.update(|fields| {
            // A file whose entries are damaged is left as it is.
            parse(fields)?;
            let before = match fields.get(VERSIONS) {
                None => Vec::new(),
                Some(Value::Array(records)) => records.clone(),
                Some(_) => return Err(StoreError::Newer),
            };
            let mut records = before.clone();
            let (value, added) = match change(&mut records) {
                Ok(done) => done,
                Err(error) => {
                    outcome = Some(Err(error));
                    return Ok(false);
                }
            };
            if records == before {
                outcome = Some(Ok(value));
                return Ok(false);
            }
            fields.insert(VERSIONS.into(), records.into());
            // Measured as the store writes it.
            if added && serde_json::to_string_pretty(fields).map_err(io::Error::other)?.len() > MAX_VERSIONED_BYTES {
                outcome = Some(Err(VersionError::Full));
                return Ok(false);
            }
            outcome = Some(Ok(value));
            Ok(true)
        })?;
        // `update` runs the change whenever it succeeds.
        outcome.unwrap_or(Err(VersionError::Store(StoreError::Busy)))
    }
}
