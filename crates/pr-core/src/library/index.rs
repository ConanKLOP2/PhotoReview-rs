//! Rust-only, no C# counterpart: the index of the library folders. `library.json` holds the folders the user added;
//! `library-index\<16 hex>.json` holds the photos of one folder, so that a search reads no photo.
//!
//! [`diff`] is pure: it compares a stored [`Shard`] with a new listing and says which photos have to be read.
//! [`LibraryStore`] keeps both kinds of file under the [`JsonStore`] rules, with one difference: a shard is only a
//! cache, so a damaged one is built again, while a damaged `library.json` is never overwritten. A file of a newer
//! version is left alone in both cases. No position (GPS) is stored.
//!
//! A shard records the settings its values depend on ([`SettingsMarks`]). Label names are not among them: a label
//! is stored as the text the file holds, which the configured names do not change.

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::json_store::{JsonStore, StoreError};
use super::meta::{ExifMeta, FlagValue, Loaded, PhotoMeta, Stars, XmpMeta};
use crate::abstractions::{FileStat, FileSystem, Log};
use crate::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension};
use crate::session::store::Sha256;
use crate::text::ignore_case_key;
use crate::time::DateTimeUtc;

/// Photos of one folder that the index holds; the rest of a larger folder is left out and counted.
pub const MAX_PHOTOS_PER_FOLDER: usize = 50_000;

const VERSION: u64 = 1;
/// [`MAX_PHOTOS_PER_FOLDER`] records with long names and lens texts can pass the default limit of [`JsonStore`].
const MAX_SHARD_BYTES: u64 = 64 * 1024 * 1024;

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

    /// Replaces rating, flag, label and keywords. An unread record stays unread.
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

/// The index of one folder.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shard {
    /// The full path of the folder.
    pub folder: String,
    pub marks: SettingsMarks,
    pub photos: Vec<PhotoRecord>,
}

/// What a scan of one folder has to do.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ScanPlan {
    /// The photos of the folder after this scan, by name. Those in [`read`](Self::read) are unread until the caller
    /// fills them, so the list can be written at any point of the scan.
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
/// depends on changed. After an interrupted listing the stored photos that were not listed stay. A full folder keeps
/// the photos it already holds before it takes new ones.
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
                    (record, false)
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
    entries.sort_by_cached_key(|(record, _)| (ignore_case_key(&record.name), record.name.clone()));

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
        let store =
            JsonStore::new(Arc::clone(&self.file_system), path.to_path_buf(), VERSION).with_max_bytes(MAX_SHARD_BYTES);
        match store.read_typed::<Shard>() {
            Ok(Some(shard)) => {
                let name = shard_file_name(&shard.folder);
                if path.file_name().and_then(|file| file.to_str()) == Some(name.as_str()) {
                    Ok(Some(shard))
                } else {
                    self.log.warn(&format!(
                        "library index {} holds {}: ignored",
                        path.display(),
                        shard.folder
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
}
