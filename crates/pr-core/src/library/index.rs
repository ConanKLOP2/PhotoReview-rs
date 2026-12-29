//! Rust-only, no C# counterpart: the index of the library folders. `library.json` holds the folders the user added;
//! `library-index\<16 hex>.json` holds the photos of one folder, so that a search reads no photo.
//!
//! [`diff`] is pure: it compares a stored [`Shard`] with a new listing and says which photos have to be read.
//! [`LibraryStore`] keeps both kinds of file under the [`JsonStore`] rules, with one difference: a shard is only a
//! cache, so a damaged one is built again, while a damaged `library.json` is never overwritten. A file of a newer
//! version is left alone in both cases. No position (GPS) is stored.
//!
//! [`LibraryFollow`] keeps the index in step with what the app itself does to photos, without reading one.
//!
//! A shard records the settings its values depend on ([`SettingsMarks`]). Label names are not among them: a label
//! is stored as the text the file holds, which the configured names do not change.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::json_store::{JsonStore, StoreError};
use super::meta::{ExifMeta, FlagValue, Loaded, PhotoMeta, SearchTexts, Stars, Texts, XmpMeta};
use crate::abstractions::{FileStat, FileSystem, Log};
use crate::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension, is_supported_with};
use crate::edit::export_name::{EXPORT_FOLDER, MERGED_FOLDER};
use crate::file_actions::companions::is_sidecar_owning_raw;
use crate::file_actions::rename::PathKeyMap;
use crate::metadata::{Flag, LabelNames, XmpChange, metadata_key};
use crate::session::store::Sha256;
use crate::text::dotnet_path::{get_directory_name, get_file_name, get_file_name_without_extension};
use crate::text::{eq_ignore_case, ignore_case_key};
use crate::time::DateTimeUtc;

/// How deep below a root a scan goes.
pub const MAX_DEPTH: usize = 16;
/// Photos of one folder that the index holds; the rest of a larger folder is left out and counted.
pub const MAX_PHOTOS_PER_FOLDER: usize = 50_000;

const VERSION: u64 = 1;
/// [`MAX_PHOTOS_PER_FOLDER`] records with long names and lens texts can pass the default limit of [`JsonStore`]. The
/// searched texts add at most 1,408 bytes a photo, twice that when every character has to be escaped.
const MAX_SHARD_BYTES: u64 = 192 * 1024 * 1024;

/// The settings the stored values depend on. With another value the photos it affects are read again.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettingsMarks {
    /// XMP inside JPEG files is read (`jpegXmp` of the metadata settings). Affects JPEG files only.
    #[serde(rename = "jpegXmp")]
    pub jpeg_xmp: bool,
}

/// What tells that a photo may have changed: its size and time, and those of the sidecar it shows.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PhotoStamps {
    pub file: FileStat,
    /// Of the `<base>.xmp` only when the photo takes its values from it, as
    /// [`read_photo_sidecar`](crate::metadata::read_photo_sidecar) decides; otherwise `None`, whatever lies beside
    /// it. A JPEG, for one, shows it only while a RAW other than DNG has its base name, so whoever builds the
    /// listing applies that rule to all file names of the folder, not to the listed photos alone. A stored value
    /// of a sidecar the photo stopped or started showing is read again only because this changes.
    pub sidecar: Option<FileStat>,
}

/// One photo of a listing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ListedPhoto {
    /// File name without the folder.
    pub name: String,
    /// `None` when the size or time of the photo, or of a sidecar that is there, could not be learned.
    pub stamps: Option<PhotoStamps>,
}

/// The photos a folder listing returned.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct FolderListing {
    pub photos: Vec<ListedPhoto>,
    /// The listing ended early (`SkippedKind::ListingInterrupted`): a photo that is not in it may still be there.
    pub interrupted: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
enum StoredFlag {
    #[serde(rename = "p")]
    Pick,
    #[serde(rename = "r")]
    Reject,
    #[serde(rename = "u")]
    Unflagged,
}

fn is_false(value: &bool) -> bool {
    !*value
}

fn is_zero(value: &u8) -> bool {
    *value == 0
}

fn stamp_of(stat: FileStat) -> (u64, i64) {
    (stat.length, stat.last_write_utc.ticks())
}

/// One photo of a shard. An unread record has no values: they are unknown, never "unrated" or "no EXIF".
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhotoRecord {
    #[serde(rename = "n")]
    name: String,
    #[serde(rename = "s")]
    size: u64,
    #[serde(rename = "t")]
    time: i64,
    /// Size and time of the sidecar.
    #[serde(rename = "sc", default, skip_serializing_if = "Option::is_none")]
    sidecar: Option<(u64, i64)>,
    /// The file was read and has no usable EXIF.
    #[serde(rename = "ne", default, skip_serializing_if = "is_false")]
    no_exif: bool,
    #[serde(rename = "c", default, skip_serializing_if = "Option::is_none")]
    camera: Option<String>,
    #[serde(rename = "l", default, skip_serializing_if = "Option::is_none")]
    lens: Option<String>,
    #[serde(rename = "i", default, skip_serializing_if = "Option::is_none")]
    iso: Option<i32>,
    #[serde(rename = "d", default, skip_serializing_if = "Option::is_none")]
    captured: Option<i64>,
    #[serde(rename = "r", default, skip_serializing_if = "is_zero")]
    rating: u8,
    #[serde(rename = "f", default, skip_serializing_if = "Option::is_none")]
    flag: Option<StoredFlag>,
    #[serde(rename = "b", default, skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(rename = "k", default, skip_serializing_if = "Vec::is_empty")]
    keywords: Vec<String>,
    /// Title, caption and creator; `None` in a record made before they were read, which is not "none".
    #[serde(rename = "tx", default, skip_serializing_if = "Option::is_none")]
    texts: Option<SearchTexts>,
    #[serde(rename = "u", default, skip_serializing_if = "is_false")]
    unread: bool,
}

impl PhotoRecord {
    /// A photo that is known by its listing alone.
    pub fn unread(name: String, stamps: Option<PhotoStamps>) -> Self {
        let (size, time) = stamps.map_or((0, 0), |stamps| stamp_of(stamps.file));
        Self {
            name,
            size,
            time,
            sidecar: stamps.and_then(|stamps| stamps.sidecar).map(stamp_of),
            unread: true,
            ..Self::default()
        }
    }

    /// File name without the folder.
    pub fn name(&self) -> &str {
        &self.name
    }

    pub fn is_unread(&self) -> bool {
        self.unread
    }

    /// Whether title, caption and creator are known. A read record without them is from an older index.
    pub fn has_texts(&self) -> bool {
        self.texts.is_some()
    }

    /// Bytes of the file when it was listed; 0 when that was not known.
    pub fn size(&self) -> u64 {
        self.size
    }

    /// Whether the record was made from files with these stamps.
    pub fn matches(&self, stamps: &PhotoStamps) -> bool {
        (self.size, self.time) == stamp_of(stamps.file) && self.sidecar == stamps.sidecar.map(stamp_of)
    }

    /// The values as the filter and sort planner takes them; both `Pending` while unread.
    pub fn meta(&self) -> PhotoMeta {
        if self.unread {
            return PhotoMeta::default();
        }
        let exif = (!self.no_exif).then(|| ExifMeta {
            camera: self.camera.clone(),
            lens: self.lens.clone(),
            iso: self.iso,
            captured: self.captured.and_then(DateTimeUtc::from_ticks),
        });
        let xmp = XmpMeta {
            rating: Stars::from_value(i64::from(self.rating)),
            flag: match self.flag {
                Some(StoredFlag::Pick) => FlagValue::Pick,
                Some(StoredFlag::Reject) => FlagValue::Reject,
                Some(StoredFlag::Unflagged) => FlagValue::Unflagged,
                None => FlagValue::Unknown,
            },
            label: self.label.clone(),
            keywords: self.keywords.clone().into(),
            texts: self.texts.clone().map_or(Texts::Unknown, Texts::from),
        };
        PhotoMeta {
            exif: Loaded::Ready(exif),
            xmp: Loaded::Ready(xmp),
        }
    }

    /// Stores what was read from the photo. Only for a read that succeeded: after an error the record stays unread.
    pub fn set_read(&mut self, exif: Option<&ExifMeta>, xmp: &XmpMeta) {
        self.no_exif = exif.is_none();
        self.camera = exif.and_then(|exif| exif.camera.clone());
        self.lens = exif.and_then(|exif| exif.lens.clone());
        self.iso = exif.and_then(|exif| exif.iso);
        self.captured = exif.and_then(|exif| exif.captured).map(DateTimeUtc::ticks);
        self.set_xmp(xmp);
        self.unread = false;
    }

    /// Replaces rating, flag, label, keywords and texts. An unread record stays unread.
    pub fn set_xmp(&mut self, xmp: &XmpMeta) {
        self.rating = xmp.rating.value();
        self.flag = match xmp.flag {
            FlagValue::Pick => Some(StoredFlag::Pick),
            FlagValue::Reject => Some(StoredFlag::Reject),
            FlagValue::Unflagged => Some(StoredFlag::Unflagged),
            FlagValue::Unknown => None,
        };
        self.label.clone_from(&xmp.label);
        self.keywords = xmp.keywords.to_vec();
        self.texts = xmp.texts.stored();
    }

    /// Lays a change that was written to the file over the values.
    fn apply(&mut self, change: &XmpChange) {
        match change {
            XmpChange::Rating(rating) => self.rating = rating.stars(),
            XmpChange::Flag(flag) => {
                self.flag = Some(match flag {
                    Flag::Picked => StoredFlag::Pick,
                    Flag::Rejected => StoredFlag::Reject,
                    Flag::Unflagged => StoredFlag::Unflagged,
                });
            }
            // A written label comes with its exact text; the names matter for no other.
            XmpChange::Label(label) => {
                self.label = label
                    .as_ref()
                    .map(|label| LabelNames::default().text_of(label).to_owned());
            }
            XmpChange::Keywords(edit) => {
                self.keywords
                    .retain(|word| !edit.remove.iter().any(|removed| eq_ignore_case(removed, word)));
                for word in &edit.add {
                    if !self.keywords.iter().any(|held| eq_ignore_case(held, word)) {
                        self.keywords.push(word.clone());
                    }
                }
            }
            // A write gives the changes it made, without conditions; with one, what the file holds is not known.
            XmpChange::Text(edit) if !edit.only_if.is_empty() => self.texts = None,
            XmpChange::Text(edit) => {
                if let Some(texts) = &mut self.texts {
                    for (field, values) in &edit.set {
                        texts.set(*field, values);
                    }
                }
            }
        }
    }

    /// Drops the values and keeps name and stamps.
    pub fn set_unread(&mut self) {
        *self = Self {
            name: std::mem::take(&mut self.name),
            size: self.size,
            time: self.time,
            sidecar: self.sidecar,
            unread: true,
            ..Self::default()
        };
    }
}

fn is_no_batch(value: &u32) -> bool {
    *value == 0
}

/// Why the index of a folder may not list its files. A scan that lists the folder completely clears it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Staleness {
    /// Changes of the app that are noted and not written: left above zero when the app ended in between.
    #[serde(rename = "pending", default, skip_serializing_if = "is_no_batch")]
    pub pending: u32,
    /// A photo came into the folder of which the index knows nothing.
    #[serde(rename = "reread", default, skip_serializing_if = "is_false")]
    pub reread: bool,
}

impl Staleness {
    pub fn is_fresh(&self) -> bool {
        self.pending == 0 && !self.reread
    }
}

/// The index of one folder.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shard {
    /// The full path of the folder.
    pub folder: String,
    pub marks: SettingsMarks,
    #[serde(rename = "stale", default, skip_serializing_if = "Staleness::is_fresh")]
    pub stale: Staleness,
    /// Counts what [`LibraryFollow`] wrote here, so that a scan notices that it ran past one.
    #[serde(rename = "gen", default, skip_serializing_if = "is_no_batch")]
    pub changes: u32,
    pub photos: Vec<PhotoRecord>,
}

/// The head of a [`Shard`], read without building one of its photos.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct ShardHead {
    pub folder: String,
    #[serde(default)]
    pub stale: Staleness,
}

impl ShardHead {
    /// As [`Shard::needs_update`].
    pub fn needs_update(&self) -> bool {
        !self.stale.is_fresh()
    }
}

impl Shard {
    /// Whether only another scan can tell what the folder holds now.
    pub fn needs_update(&self) -> bool {
        !self.stale.is_fresh()
    }
}

/// What a scan of one folder has to do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanPlan {
    /// The photos of the folder after this scan, by name. Those in [`read`](Self::read) are unread, or lack only their
    /// texts, until the caller fills them, so the list can be written at any point of the scan.
    pub records: Vec<PhotoRecord>,
    /// Indices into [`records`](Self::records) of the photos to read.
    pub read: Vec<usize>,
    /// Names of stored photos that are gone. Empty after an interrupted listing.
    pub dropped: Vec<String>,
    /// Listed photos left out because of [`MAX_PHOTOS_PER_FOLDER`].
    pub over_limit: usize,
}

/// Takes the stored record of `name` (OrdinalIgnoreCase, the same spelling first) out of `stored`.
fn take(stored: &mut HashMap<String, Vec<usize>>, records: &[PhotoRecord], name: &str) -> Option<usize> {
    let candidates = stored.get_mut(&ignore_case_key(name))?;
    let same = candidates
        .iter()
        .position(|&index| records.get(index).is_some_and(|record| record.name == name));
    let at = same.unwrap_or(0);
    (at < candidates.len()).then(|| candidates.remove(at))
}

/// Compares the stored index of a folder (`None`: no usable one) with a listing of it.
///
/// A record is kept when it was read, size and time of the photo and of its sidecar are unchanged, and no setting it
/// depends on changed; one without texts is read once more. After an interrupted listing the stored photos that were not
/// listed stay. A full folder keeps the photos it already holds before it takes new ones.
pub fn diff(old: Option<&Shard>, listing: &FolderListing, marks: SettingsMarks) -> ScanPlan {
    let previous = old.map_or(&[][..], |shard| shard.photos.as_slice());
    let marks_changed = old.is_some_and(|shard| shard.marks != marks);
    let stale = |name: &str| marks_changed && extension_in(JPEG_EXTENSIONS, get_extension(name));

    let mut stored: HashMap<String, Vec<usize>> = HashMap::with_capacity(previous.len());
    for (index, record) in previous.iter().enumerate() {
        stored.entry(ignore_case_key(&record.name)).or_default().push(index);
    }
    let mut listed: Vec<(&ListedPhoto, Option<usize>)> = listing
        .photos
        .iter()
        .map(|photo| (photo, take(&mut stored, previous, &photo.name)))
        .collect();
    listed.sort_by_cached_key(|(photo, known)| (known.is_none(), ignore_case_key(&photo.name)));
    let mut unlisted: Vec<usize> = stored.into_values().flatten().collect();
    unlisted.sort_unstable();

    let held = if listing.interrupted { unlisted.len() } else { 0 };
    let room = MAX_PHOTOS_PER_FOLDER.saturating_sub(held);
    let over_limit = listed.len().saturating_sub(room);
    listed.truncate(room);

    // (record, has to be read)
    let mut entries: Vec<(PhotoRecord, bool)> = listed
        .into_iter()
        .map(|(photo, known)| {
            let kept = known
                .and_then(|index| previous.get(index))
                .filter(|record| !record.unread && !stale(&photo.name))
                .filter(|record| photo.stamps.is_some_and(|stamps| record.matches(&stamps)));
            match kept {
                Some(record) => {
                    let mut record = record.clone();
                    record.name.clone_from(&photo.name);
                    let read = !record.has_texts();
                    (record, read)
                }
                None => (PhotoRecord::unread(photo.name.clone(), photo.stamps), true),
            }
        })
        .collect();

    let missing = unlisted.into_iter().filter_map(|index| previous.get(index));
    let mut dropped = Vec::new();
    if listing.interrupted {
        entries.extend(missing.map(|record| {
            let mut record = record.clone();
            // Kept under the new marks, its old values would count as current from now on.
            if stale(&record.name) {
                record.set_unread();
            }
            (record, false)
        }));
    } else {
        dropped.extend(missing.map(|record| record.name.clone()));
    }
    entries.sort_by_cached_key(|(record, _)| record_order(record));

    let read = entries
        .iter()
        .enumerate()
        .filter_map(|(index, (_, read))| read.then_some(index))
        .collect();
    ScanPlan {
        records: entries.into_iter().map(|(record, _)| record).collect(),
        read,
        dropped,
        over_limit,
    }
}

fn record_order(record: &PhotoRecord) -> (String, String) {
    (ignore_case_key(&record.name), record.name.clone())
}

/// The same folder has the same key however its path is spelled: letter case, `/` or `\`, a trailing separator.
fn folder_key(folder: &str) -> String {
    ignore_case_key(folder.replace('/', "\\").trim_end_matches('\\'))
}

/// Whether `folder` is `root` or lies below it, however the two are spelled.
pub fn is_within(folder: &str, root: &str) -> bool {
    let (folder, root) = (folder_key(folder), folder_key(root));
    !root.is_empty()
        && folder
            .strip_prefix(&root)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('\\'))
}

/// `path` with the folder `old` at its start replaced by `new`; `None` when it is not `old` or below it.
pub fn moved_path(path: &str, old: &str, new: &str) -> Option<String> {
    if !is_within(path, old) {
        return None;
    }
    let skip = old.replace('/', "\\").trim_end_matches('\\').split('\\').count();
    let mut moved = new.trim_end_matches(['\\', '/']).to_owned();
    for part in path
        .replace('/', "\\")
        .split('\\')
        .skip(skip)
        .filter(|part| !part.is_empty())
    {
        moved.push('\\');
        moved.push_str(part);
    }
    // A drive is a folder only with its separator.
    if moved.ends_with(':') {
        moved.push('\\');
    }
    Some(moved)
}

/// The file name of the shard of `folder`: 16 hex digits of the SHA-256 of its key, and `.json`.
pub fn shard_file_name(folder: &str) -> String {
    let mut hasher = Sha256::new();
    hasher.update(folder_key(folder).as_bytes());
    let mut name: String = hasher
        .finalize()
        .iter()
        .take(8)
        .map(|byte| format!("{byte:02x}"))
        .collect();
    name.push_str(".json");
    name
}

/// `library.json`. Fields a later build adds are kept.
#[derive(Default, Serialize, Deserialize)]
struct RootsFile {
    /// Read here so that it is not among `other`; the store writes it.
    #[serde(rename = "version", default, skip_serializing)]
    _version: u64,
    #[serde(default)]
    roots: Vec<Root>,
    #[serde(flatten)]
    other: Map<String, Value>,
}

#[derive(Serialize, Deserialize)]
struct Root {
    path: String,
    /// Ticks of the end of the last update of the index.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    updated: Option<i64>,
    #[serde(flatten)]
    other: Map<String, Value>,
}

/// One folder the user added to the library.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryRoot {
    pub path: String,
    /// When its index was last brought up to date; `None` before the first update.
    pub updated: Option<DateTimeUtc>,
}

/// The files of the library. Every call may read or write; none belongs on the UI thread.
pub struct LibraryStore {
    file_system: Arc<dyn FileSystem>,
    log: Arc<dyn Log>,
    roots_file: PathBuf,
    index_dir: PathBuf,
}

impl fmt::Debug for LibraryStore {
    /// `dyn FileSystem` and `dyn Log` have no `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LibraryStore")
            .field("roots_file", &self.roots_file)
            .field("index_dir", &self.index_dir)
            .finish_non_exhaustive()
    }
}

impl LibraryStore {
    /// `roots_file` and `index_dir`: `AppPaths::library_file` and `AppPaths::library_index_dir`.
    pub fn new(file_system: Arc<dyn FileSystem>, log: Arc<dyn Log>, roots_file: PathBuf, index_dir: PathBuf) -> Self {
        Self {
            file_system,
            log,
            roots_file,
            index_dir,
        }
    }

    fn roots_store(&self) -> JsonStore {
        JsonStore::new(Arc::clone(&self.file_system), self.roots_file.clone(), VERSION)
    }

    fn shard_store(&self, folder: &str) -> JsonStore {
        let path = self.index_dir.join(shard_file_name(folder));
        JsonStore::new(Arc::clone(&self.file_system), path, VERSION).with_max_bytes(MAX_SHARD_BYTES)
    }

    /// The folders of the library, in the order they were added. Without `library.json` nothing is read or created.
    pub fn roots(&self) -> Result<Vec<String>, StoreError> {
        let store = self.roots_store();
        if !store.exists() {
            return Ok(Vec::new());
        }
        let file = store.read_typed::<RootsFile>()?.unwrap_or_default();
        Ok(file.roots.into_iter().map(|root| root.path).collect())
    }

    /// Adds `folder`; `false` when it is already a root.
    pub fn add_root(&self, folder: &str) -> Result<bool, StoreError> {
        let key = folder_key(folder);
        let mut added = false;
        self.roots_store().update_typed(|file: &mut RootsFile| {
            added = !file.roots.iter().any(|root| folder_key(&root.path) == key);
            if added {
                file.roots.push(Root {
                    path: folder.to_owned(),
                    updated: None,
                    other: Map::new(),
                });
            }
            added
        })?;
        Ok(added)
    }

    /// Whether a scan of `roots` walks `folder`: a root holds it, and on the way down from that root it is not too
    /// deep, not output of the app and not a hidden or system folder. Asks the file system for attributes.
    pub fn scan_reaches(&self, roots: &[String], folder: &str) -> bool {
        roots.iter().filter(|root| is_within(folder, root)).any(|root| {
            let skip = root.replace('/', "\\").trim_end_matches('\\').split('\\').count();
            let folder = folder.replace('/', "\\");
            let below: Vec<&str> = folder.split('\\').skip(skip).filter(|part| !part.is_empty()).collect();
            let mut path = PathBuf::from(root);
            below.len() <= MAX_DEPTH
                && below.iter().all(|part| {
                    path.push(part);
                    !eq_ignore_case(part, EXPORT_FOLDER)
                        && !eq_ignore_case(part, MERGED_FOLDER)
                        // A folder whose attributes cannot be read is taken as an ordinary one.
                        && !matches!(self.file_system.is_hidden_or_system(&path), Ok(true))
                })
        })
    }

    /// Removes `folder` from the roots; `false` when it was none. Deletes no photo and no shard.
    pub fn remove_root(&self, folder: &str) -> Result<bool, StoreError> {
        let store = self.roots_store();
        if !store.exists() {
            return Ok(false);
        }
        let key = folder_key(folder);
        let mut removed = false;
        store.update_typed(|file: &mut RootsFile| {
            let before = file.roots.len();
            file.roots.retain(|root| folder_key(&root.path) != key);
            removed = file.roots.len() != before;
            removed
        })?;
        Ok(removed)
    }

    /// Whether there is a `library.json`. Reads no file.
    pub fn has_roots_file(&self) -> bool {
        self.roots_store().exists()
    }

    /// [`roots`](Self::roots) with the time of the last update of each.
    pub fn root_entries(&self) -> Result<Vec<LibraryRoot>, StoreError> {
        let store = self.roots_store();
        if !store.exists() {
            return Ok(Vec::new());
        }
        let file = store.read_typed::<RootsFile>()?.unwrap_or_default();
        Ok(file
            .roots
            .into_iter()
            .map(|root| LibraryRoot {
                updated: root.updated.and_then(DateTimeUtc::from_ticks),
                path: root.path,
            })
            .collect())
    }

    /// Notes that the index of the root `folder` was brought up to date at `at`. Nothing when it is no root.
    pub fn set_updated(&self, folder: &str, at: DateTimeUtc) -> Result<(), StoreError> {
        let store = self.roots_store();
        if !store.exists() {
            return Ok(());
        }
        let key = folder_key(folder);
        store.update_typed(|file: &mut RootsFile| {
            let mut changed = false;
            for root in file.roots.iter_mut().filter(|root| folder_key(&root.path) == key) {
                root.updated = Some(at.ticks());
                changed = true;
            }
            changed
        })
    }

    /// The folder `old` is now `new`: every root that is `old` or below it follows, in one write. A root that is then
    /// there twice is kept once.
    pub fn move_roots(&self, old: &str, new: &str) -> Result<(), StoreError> {
        let store = self.roots_store();
        if !store.exists() {
            return Ok(());
        }
        store.update_typed(|file: &mut RootsFile| {
            let mut changed = false;
            for root in &mut file.roots {
                if let Some(path) = moved_path(&root.path, old, new) {
                    root.path = path;
                    changed = true;
                }
            }
            if changed {
                let mut seen = HashSet::new();
                file.roots.retain(|root| seen.insert(folder_key(&root.path)));
            }
            changed
        })
    }

    /// [`remove_root`](Self::remove_root), then deletes the indexes of the folders under it that no other root holds.
    /// An index that cannot be read or deleted stays: a search looks only under roots. Deletes no photo.
    pub fn remove_root_and_index(&self, folder: &str) -> Result<bool, StoreError> {
        if !self.remove_root(folder)? {
            return Ok(false);
        }
        let others = self.roots()?;
        for file in self.shard_files()? {
            let Ok(Some(shard)) = self.read_shard_file(&file) else {
                continue;
            };
            if is_within(&shard.folder, folder)
                && !others.iter().any(|root| is_within(&shard.folder, root))
                && let Err(error) = self.delete_shard_file(&file)
            {
                self.log
                    .warn(&format!("library index {} was not deleted: {error}", file.display()));
            }
        }
        Ok(true)
    }

    /// Deletes one of [`shard_files`](Self::shard_files).
    pub fn delete_shard_file(&self, path: &Path) -> io::Result<()> {
        self.file_system.delete(path)
    }

    /// Deletes one of [`shard_files`](Self::shard_files) when `unwanted` says so about the index it holds under its
    /// lock, so that one another window has just written is judged as it is now. `false` when it stays.
    pub fn delete_shard_file_if(&self, path: &Path, unwanted: impl FnOnce(&Shard) -> bool) -> Result<bool, StoreError> {
        self.file_store(path).delete_typed_if(unwanted)
    }

    fn file_store(&self, path: &Path) -> JsonStore {
        JsonStore::new(Arc::clone(&self.file_system), path.to_path_buf(), VERSION).with_max_bytes(MAX_SHARD_BYTES)
    }

    /// The stored index of `folder`. `None` when there is none to use: no file, a damaged one, or one of another
    /// folder with the same file name; the last two are logged. A file of a newer version is an error.
    pub fn read_shard(&self, folder: &str) -> Result<Option<Shard>, StoreError> {
        let store = self.shard_store(folder);
        if !store.exists() {
            return Ok(None);
        }
        match store.read_typed::<Shard>() {
            Ok(Some(shard)) if folder_key(&shard.folder) == folder_key(folder) => Ok(Some(shard)),
            Ok(Some(shard)) => {
                self.log
                    .warn(&format!("library index of {folder} holds {}: ignored", shard.folder));
                Ok(None)
            }
            Ok(None) => Ok(None),
            Err(StoreError::Damaged) => {
                self.log
                    .warn(&format!("library index of {folder} is damaged and will be built again"));
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// The files that may hold the index of a folder; none before the first scan.
    pub fn shard_files(&self) -> io::Result<Vec<PathBuf>> {
        if !self.file_system.directory_exists(&self.index_dir) {
            return Ok(Vec::new());
        }
        self.file_system.enumerate_files(&self.index_dir, "*.json")
    }

    /// The index in one of [`shard_files`](Self::shard_files). `None` when there is none to use: the file is gone or
    /// damaged, or its name is not the one of the folder it holds; the last two are logged. A file of a newer version
    /// is an error.
    pub fn read_shard_file(&self, path: &Path) -> Result<Option<Shard>, StoreError> {
        self.read_named(path, |shard: &Shard| &shard.folder)
    }

    /// [`read_shard_file`](Self::read_shard_file) for the head alone: a damaged photo record goes unnoticed.
    pub fn read_shard_head(&self, path: &Path) -> Result<Option<ShardHead>, StoreError> {
        self.read_named(path, |head: &ShardHead| &head.folder)
    }

    fn read_named<T: DeserializeOwned>(
        &self,
        path: &Path,
        folder: impl Fn(&T) -> &str,
    ) -> Result<Option<T>, StoreError> {
        match self.file_store(path).read_typed::<T>() {
            Ok(Some(index)) => {
                let name = shard_file_name(folder(&index));
                if path.file_name().and_then(|file| file.to_str()) == Some(name.as_str()) {
                    Ok(Some(index))
                } else {
                    self.log.warn(&format!(
                        "library index {} holds {}: ignored",
                        path.display(),
                        folder(&index)
                    ));
                    Ok(None)
                }
            }
            Ok(None) => Ok(None),
            Err(StoreError::Damaged) => {
                self.log
                    .warn(&format!("library index {} is damaged: ignored", path.display()));
                Ok(None)
            }
            Err(error) => Err(error),
        }
    }

    /// Writes the index of `shard.folder`, over a damaged one too; one of a newer version stays.
    pub fn write_shard(&self, shard: &Shard) -> Result<(), StoreError> {
        self.shard_store(&shard.folder).replace_typed(shard)
    }

    /// Writes the index a scan made, as [`write_shard`](Self::write_shard) does. `seen` is [`Shard::changes`] of the
    /// index stored before the folder was listed (0 without one). With another count now, the app changed the folder
    /// while the scan ran, so the written index still asks for an update.
    pub fn write_scan(&self, shard: &Shard, seen: u32) -> Result<(), StoreError> {
        let written = self.shard_store(&shard.folder).update_typed(|held: &mut Shard| {
            let mut next = shard.clone();
            if held.changes != seen {
                next.stale = Staleness {
                    pending: held.stale.pending,
                    reread: true,
                };
            }
            next.changes = held.changes;
            *held = next;
            true
        });
        match written {
            // A damaged index is built again.
            Err(StoreError::Damaged) => self.write_shard(shard),
            other => other,
        }
    }

    /// Changes the stored index of `folder` under its lock. Without one, `change` gets a shard with an empty
    /// [`folder`](Shard::folder). Written when `change` returns `true`.
    fn update_shard(&self, folder: &str, change: impl FnOnce(&mut Shard) -> bool) -> Result<(), StoreError> {
        self.shard_store(folder).update_typed(|shard: &mut Shard| {
            let other = !shard.folder.is_empty() && folder_key(&shard.folder) != folder_key(folder);
            !other && change(shard)
        })
    }
}

/// A photo that left `from`, where the index holds it, and is at `to` now.
struct Moved {
    from: String,
    to: String,
}

/// One write to a photo.
struct Written {
    path: String,
    /// `None`: what the file holds now is not known.
    change: Option<XmpChange>,
    /// It is in the sidecar, which the other files of the base name show too.
    in_sidecar: bool,
}

#[derive(Default)]
struct Pending {
    /// By the key of `to`.
    moves: HashMap<String, Moved>,
    /// In the order of the writes: two paths may write one sidecar.
    values: Vec<Written>,
    /// RAW photos that were recycled.
    recycled: Vec<String>,
    /// The folders whose index counts this as pending, by folder key.
    marked: HashMap<String, String>,
    /// Folders no root holds, by folder key: nothing about them is noted. Kept until the next flush or
    /// [`LibraryFollow::forget_outside`], after either of which the roots are asked again.
    outside: HashSet<String>,
    /// Folders [`LibraryFollow::mark`] leaves alone until the next flush: their index could not be written, or the
    /// roots could not be read.
    failed: HashSet<String>,
    /// A [`LibraryFollow::claim_mark`] was answered and its mark has not begun.
    mark_claimed: bool,
    flushing: bool,
}

impl Pending {
    fn is_empty(&self) -> bool {
        self.moves.is_empty() && self.values.is_empty() && self.recycled.is_empty() && self.marked.is_empty()
    }

    /// Where the photos of the noted changes were and are.
    fn paths(&self) -> impl Iterator<Item = &str> {
        self.moves
            .values()
            .flat_map(|moved| [moved.from.as_str(), moved.to.as_str()])
            .chain(self.values.iter().map(|written| written.path.as_str()))
            .chain(self.recycled.iter().map(String::as_str))
    }

    /// The folders that a mark has still to count, as (folder key, folder).
    fn unmarked(&self) -> impl Iterator<Item = (String, String)> {
        self.paths()
            .filter_map(get_directory_name)
            .map(|folder| (folder_key(&folder), folder))
            .filter(|(key, _)| {
                !self.marked.contains_key(key) && !self.outside.contains(key) && !self.failed.contains(key)
            })
    }

    /// Whether `path` lies in a folder that is known to be outside every root.
    fn is_outside(&self, path: &str) -> bool {
        !self.outside.is_empty()
            && get_directory_name(path).is_some_and(|folder| self.outside.contains(&folder_key(&folder)))
    }

    fn note(&mut self, written: Written) {
        if !self.is_outside(&written.path) {
            self.values.push(written);
        }
    }
}

/// What a flush does in one folder.
#[derive(Default)]
struct FolderWork<'a> {
    folder: String,
    /// (number of the move, file name)
    out: Vec<(usize, String)>,
    into: Vec<(usize, String)>,
    values: Vec<&'a Written>,
    /// Names of recycled RAW photos.
    recycled: Vec<String>,
    marked: bool,
}

fn work_of<'w, 'a>(work: &'w mut HashMap<String, FolderWork<'a>>, folder: &str) -> &'w mut FolderWork<'a> {
    work.entry(folder_key(folder)).or_insert_with(|| FolderWork {
        folder: folder.to_owned(),
        ..FolderWork::default()
    })
}

/// A record that was taken out of a shard, with the marks it was read under.
type Taken = Option<(PhotoRecord, SettingsMarks)>;

fn under_a_root(roots: &[String], folder: &str) -> bool {
    roots.iter().any(|root| is_within(folder, root))
}

/// The folder of `path` when a root holds it.
fn held_folder(roots: &[String], path: &str) -> Option<String> {
    get_directory_name(path).filter(|folder| under_a_root(roots, folder))
}

fn same_base(first: &str, second: &str) -> bool {
    eq_ignore_case(
        get_file_name_without_extension(first),
        get_file_name_without_extension(second),
    )
}

/// Whether another RAW of the base name of `name`, not among `recycled`, is in `photos`.
fn other_raw(photos: &[PhotoRecord], name: &str, recycled: &[String]) -> bool {
    photos.iter().any(|record| {
        is_sidecar_owning_raw(&record.name)
            && same_base(&record.name, name)
            && !recycled.iter().any(|gone| eq_ignore_case(gone, &record.name))
    })
}

/// Whether the sidecar a moved photo showed went with it, as
/// [`find_companions`](crate::file_actions::companions::find_companions) decides. `stays`: the records that did not
/// move.
fn takes_sidecar(stays: &[PhotoRecord], recycled: &[String], moved: &Moved, moves: &[Moved]) -> bool {
    let name = get_file_name(&moved.from);
    if is_sidecar_owning_raw(name) {
        return !other_raw(stays, name, recycled);
    }
    if !extension_in(JPEG_EXTENSIONS, get_extension(name)) {
        return !stays.iter().any(|record| same_base(&record.name, name));
    }
    // A JPEG shows a sidecar only beside a RAW, which owns it: it has it still when that RAW goes the same way.
    let folder = |path: &str| get_directory_name(path).map(|folder| folder_key(&folder));
    moves.iter().any(|other| {
        let raw = get_file_name(&other.from);
        is_sidecar_owning_raw(raw)
            && !eq_ignore_case(get_extension(raw), ".dng")
            && same_base(raw, name)
            && same_base(get_file_name(&other.to), get_file_name(&moved.to))
            && folder(&other.from) == folder(&moved.from)
            && folder(&other.to) == folder(&moved.to)
    })
}

/// The photo `gone` left the folder of `shard`. A RAW took its sidecar along, unless another RAW stays: the images
/// that showed it are read again. `true` when a record changed.
fn lose_sidecar(shard: &mut Shard, gone: &str, recycled: &[String]) -> bool {
    if !is_sidecar_owning_raw(gone) || other_raw(&shard.photos, gone, recycled) {
        return false;
    }
    let mut changed = false;
    for record in &mut shard.photos {
        if !record.unread
            && record.sidecar.is_some()
            && !is_sidecar_owning_raw(&record.name)
            && same_base(&record.name, gone)
        {
            record.set_unread();
            changed = true;
        }
    }
    shard.stale.reread |= changed;
    changed
}

fn position(photos: &[PhotoRecord], name: &str) -> Option<usize> {
    photos
        .iter()
        .position(|record| record.name == name)
        .or_else(|| photos.iter().position(|record| eq_ignore_case(&record.name, name)))
}

/// The part of a flush that adds to the index of one folder. `false` when nothing changed.
fn put_into(
    shard: &mut Shard,
    work: &FolderWork<'_>,
    arrivals: Vec<(&str, Taken)>,
    unmark: bool,
    create: bool,
) -> bool {
    let mut changed = false;
    if shard.folder.is_empty() {
        let marks = arrivals
            .iter()
            .find_map(|(_, taken)| taken.as_ref().map(|(_, marks)| *marks));
        let Some(marks) = marks.filter(|_| create) else {
            return false;
        };
        shard.folder.clone_from(&work.folder);
        shard.marks = marks;
        // The other photos of this folder were never listed.
        shard.stale.reread = true;
        changed = true;
    }
    for (name, taken) in arrivals {
        let held = position(&shard.photos, name);
        let Some((mut record, marks)) = taken else {
            // A record of this name is of a file that has left.
            if let Some(record) = held.and_then(|at| shard.photos.get_mut(at)) {
                record.set_unread();
                name.clone_into(&mut record.name);
                changed = true;
            }
            if !shard.stale.reread {
                shard.stale.reread = true;
                changed = true;
            }
            continue;
        };
        // A record of this name is of a file that has left: Recycle leaves it.
        if let Some(at) = held {
            shard.photos.remove(at);
            changed = true;
        }
        if marks != shard.marks && extension_in(JPEG_EXTENSIONS, get_extension(name)) {
            record.set_unread();
        }
        name.clone_into(&mut record.name);
        // Its sidecar stayed behind, or it was never read: only an update tells what it shows.
        if record.unread && record.sidecar.is_some() && !shard.stale.reread {
            shard.stale.reread = true;
            changed = true;
        }
        if shard.photos.len() < MAX_PHOTOS_PER_FOLDER {
            shard.photos.push(record);
            changed = true;
        }
    }
    for written in &work.values {
        let name = get_file_name(&written.path);
        let key = metadata_key(name);
        for record in &mut shard.photos {
            if record.unread {
                continue;
            }
            let own = eq_ignore_case(&record.name, name);
            let shares = metadata_key(&record.name) == key;
            if own || (written.in_sidecar && shares) {
                match &written.change {
                    Some(change) => record.apply(change),
                    None => record.set_unread(),
                }
                changed = true;
            }
        }
    }
    if unmark && shard.stale.pending > 0 {
        shard.stale.pending -= 1;
        changed = true;
    }
    if changed {
        shard.changes = shard.changes.wrapping_add(1);
        shard.photos.sort_by_cached_key(record_order);
    }
    changed
}

/// Sets `flushing` back, also when a write panics: a window close waits for it.
struct Flushing<'a>(&'a LibraryFollow);

impl Drop for Flushing<'_> {
    fn drop(&mut self) {
        self.0.pending().flushing = false;
    }
}

/// What one window did to photos that the index does not hold yet: moves and renames, and written ratings, flags,
/// labels and keywords. Noting is memory only. [`mark`](Self::mark) and [`flush`](Self::flush) write and may wait for
/// each other and for a locked file, so they belong neither on the UI thread nor in the job of a file action or a
/// write; what fails there is logged and goes no further.
pub struct LibraryFollow {
    store: Arc<LibraryStore>,
    pending: Mutex<Pending>,
    /// One writer at a time, so that a mark and a flush do not cross.
    writing: Mutex<()>,
}

impl fmt::Debug for LibraryFollow {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LibraryFollow")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl LibraryFollow {
    pub fn new(store: Arc<LibraryStore>) -> Self {
        Self {
            store,
            pending: Mutex::default(),
            writing: Mutex::default(),
        }
    }

    fn pending(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `old path -> new path` of the photos one Move, Rename or Undo took along.
    pub fn moved(&self, moves: &PathKeyMap) {
        let mut pending = self.pending();
        // All old names are taken before a new one is entered: two files of one rename may swap names.
        let mut taken = Vec::new();
        let mut sources: HashMap<String, &str> = HashMap::new();
        let mut destinations = HashSet::new();
        for (from, to) in moves.iter() {
            if !is_supported_with(get_file_name(from), true, true) {
                continue;
            }
            let key = ignore_case_key(from);
            let origin = pending
                .moves
                .remove(&key)
                .map_or_else(|| from.clone(), |moved| moved.from);
            sources.insert(key, to.as_str());
            destinations.insert(ignore_case_key(to));
            taken.push((origin, to.clone()));
        }
        // What was written goes with its photo; what was written to a file that had the new name before is dropped.
        pending.values.retain_mut(|written| {
            let key = ignore_case_key(&written.path);
            match sources.get(&key) {
                Some(to) => {
                    (*to).clone_into(&mut written.path);
                    true
                }
                None => !destinations.contains(&key),
            }
        });
        for (from, to) in taken {
            let key = ignore_case_key(&to);
            // Nothing to follow from a folder outside the roots to another one.
            if from == to || (pending.is_outside(&from) && pending.is_outside(&to)) {
                pending.moves.remove(&key);
            } else {
                pending.moves.insert(key, Moved { from, to });
            }
        }
    }

    /// `change` was written to `photo`; only after the write succeeded. `in_sidecar`: it is in the sidecar, so the
    /// other files of the base name that show it get it too.
    pub fn changed(&self, photo: &str, change: &XmpChange, in_sidecar: bool) {
        self.pending().note(Written {
            path: photo.to_owned(),
            change: Some(change.clone()),
            in_sidecar,
        });
    }

    /// A write to `photo` ended so that what its files hold is not known: the next flush makes it, and the files of its
    /// base name, photos to read again.
    pub fn doubted(&self, photo: &str) {
        self.pending().note(Written {
            path: photo.to_owned(),
            change: None,
            in_sidecar: true,
        });
    }

    /// The photos at `paths` were recycled: the sidecar of a RAW among them went with it, so what the index holds of
    /// an image that showed it is no longer what that image shows.
    pub fn recycled(&self, paths: &[String]) {
        let mut pending = self.pending();
        for path in paths {
            if is_sidecar_owning_raw(path)
                && is_supported_with(get_file_name(path), true, true)
                && !pending.is_outside(path)
            {
                pending.recycled.push(path.clone());
            }
        }
    }

    /// Asks the roots again about the folders found outside them: the user may have added one since. Memory only.
    pub fn forget_outside(&self) {
        self.pending().outside.clear();
    }

    /// Whether something noted is not written yet.
    pub fn is_outstanding(&self) -> bool {
        let pending = self.pending();
        pending.flushing || !pending.is_empty()
    }

    /// Whether the caller should now run [`mark`](Self::mark), on a job of its own: something noted lies in a folder
    /// that is not counted yet, and no earlier `true` is still waiting for its mark. Memory only.
    pub fn claim_mark(&self) -> bool {
        let mut pending = self.pending();
        let claim = !pending.mark_claimed && pending.unmarked().next().is_some();
        pending.mark_claimed |= claim;
        claim
    }

    /// Counts what is noted as pending in the index of every folder it concerns, once per folder until the next
    /// [`flush`](Self::flush): the noted changes are lost in a crash. What no root holds is forgotten, and later
    /// changes there are not noted. A folder that could not be written is not tried again before that flush. A scan
    /// that ends between this and the flush clears the count, and later changes of that folder are counted again only
    /// after the flush.
    pub fn mark(&self) {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let folders: HashMap<String, String> = {
            let mut pending = self.pending();
            pending.mark_claimed = false;
            pending.unmarked().collect()
        };
        if folders.is_empty() {
            return;
        }
        let Some(roots) = self.roots() else {
            self.pending().failed.extend(folders.into_keys());
            return;
        };
        let (folders, outside): (Vec<_>, Vec<_>) = folders
            .into_iter()
            .partition(|(_, folder)| under_a_root(&roots, folder));
        {
            // One lock: a change noted after it sees the folder as outside, one noted before is dropped here.
            let mut pending = self.pending();
            pending.outside.extend(outside.into_iter().map(|(key, _)| key));
            pending.moves.retain(|_, moved| {
                held_folder(&roots, &moved.from).is_some() || held_folder(&roots, &moved.to).is_some()
            });
            pending
                .values
                .retain(|written| held_folder(&roots, &written.path).is_some());
            pending.recycled.retain(|path| held_folder(&roots, path).is_some());
        }
        for (key, folder) in folders {
            // A folder that was never scanned has nothing to mark.
            let marked = if self.store.shard_store(&folder).exists() {
                self.store.update_shard(&folder, |shard| {
                    shard.stale.pending = shard.stale.pending.saturating_add(1);
                    shard.changes = shard.changes.wrapping_add(1);
                    true
                })
            } else {
                Ok(())
            };
            match marked {
                Ok(()) => {
                    self.pending().marked.insert(key, folder);
                }
                Err(error) => {
                    self.pending().failed.insert(key);
                    self.failed(&folder, &error);
                }
            }
        }
    }

    /// Writes what is noted into the index: the records move with their photos (a record that leaves every root is
    /// dropped), written values are laid over them, and the folders stop counting it as pending.
    pub fn flush(&self) {
        let _writing = self.writing.lock().unwrap_or_else(PoisonError::into_inner);
        let (moves, values, recycled, marked) = {
            let mut pending = self.pending();
            pending.outside.clear();
            pending.failed.clear();
            if pending.is_empty() {
                return;
            }
            pending.flushing = true;
            (
                std::mem::take(&mut pending.moves),
                std::mem::take(&mut pending.values),
                std::mem::take(&mut pending.recycled),
                std::mem::take(&mut pending.marked),
            )
        };
        let _flushing = Flushing(self);
        let Some(roots) = self.roots() else {
            return;
        };
        let moves: Vec<Moved> = moves.into_values().collect();

        let mut work: HashMap<String, FolderWork<'_>> = HashMap::new();
        for (number, moved) in moves.iter().enumerate() {
            if let Some(folder) = held_folder(&roots, &moved.from) {
                let name = get_file_name(&moved.from).to_owned();
                work_of(&mut work, &folder).out.push((number, name));
            }
            if let Some(folder) = held_folder(&roots, &moved.to) {
                let name = get_file_name(&moved.to).to_owned();
                work_of(&mut work, &folder).into.push((number, name));
            }
        }
        for written in &values {
            if let Some(folder) = held_folder(&roots, &written.path) {
                work_of(&mut work, &folder).values.push(written);
            }
        }
        for path in &recycled {
            if let Some(folder) = held_folder(&roots, path) {
                let name = get_file_name(path).to_owned();
                work_of(&mut work, &folder).recycled.push(name);
            }
        }
        for folder in marked.values() {
            work_of(&mut work, folder).marked = true;
        }

        // Every record is taken out before one is put in: names may have been swapped.
        let mut records: Vec<Taken> = moves.iter().map(|_| None).collect();
        let mut failed = false;
        for folder in work
            .values()
            .filter(|folder| !folder.out.is_empty() || !folder.recycled.is_empty())
        {
            let result = self.store.update_shard(&folder.folder, |shard| {
                let mut changed = false;
                for (number, name) in &folder.out {
                    if let Some(at) = position(&shard.photos, name)
                        && let Some(slot) = records.get_mut(*number)
                    {
                        *slot = Some((shard.photos.remove(at), shard.marks));
                        changed = true;
                    }
                }
                // With all of them out, what stays tells which sidecars stayed too.
                for (number, _) in &folder.out {
                    if let Some(moved) = moves.get(*number)
                        && let Some(Some((record, _))) = records.get_mut(*number)
                        && record.sidecar.is_some()
                        && !takes_sidecar(&shard.photos, &folder.recycled, moved, &moves)
                    {
                        record.set_unread();
                    }
                }
                let left = folder.out.iter().map(|(_, name)| name).chain(&folder.recycled);
                for name in left {
                    changed |= lose_sidecar(shard, name, &folder.recycled);
                }
                if changed {
                    shard.changes = shard.changes.wrapping_add(1);
                }
                changed
            });
            if let Err(error) = result {
                failed = true;
                self.failed(&folder.folder, &error);
            }
        }
        // Destinations first: after a failure no folder stops counting.
        let mut order: Vec<&FolderWork<'_>> = work.values().collect();
        order.sort_by_key(|folder| folder.into.is_empty());
        for folder in order {
            let unmark = folder.marked && !failed;
            if folder.into.is_empty() && folder.values.is_empty() && !unmark {
                continue;
            }
            let arrivals: Vec<(&str, Taken)> = folder
                .into
                .iter()
                .map(|(number, name)| (name.as_str(), records.get_mut(*number).and_then(Option::take)))
                .collect();
            // Only an arrival creates an index, and none in a folder that no scan would clear it in again.
            let create = !folder.into.is_empty() && self.store.scan_reaches(&roots, &folder.folder);
            let result = self.store.update_shard(&folder.folder, |shard| {
                put_into(shard, folder, arrivals, unmark, create)
            });
            if let Err(error) = result {
                failed = true;
                self.failed(&folder.folder, &error);
            }
        }
    }

    fn roots(&self) -> Option<Vec<String>> {
        self.store
            .roots()
            .map_err(|error| {
                self.store
                    .log
                    .warn(&format!("library index did not follow the files: {error}"));
            })
            .ok()
    }

    fn failed(&self, folder: &str, error: &StoreError) {
        self.store
            .log
            .warn(&format!("library index of {folder} did not follow the files: {error}"));
    }
}
