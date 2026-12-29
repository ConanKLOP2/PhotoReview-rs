//! Rust-only, no C# counterpart: the backup of the app's own data, a folder the user can keep on a synced drive or a
//! USB stick and merge on another PC. It is not a live sync: the file locks of the stores do not work between machines.
//!
//! [`export`] makes a new folder `PhotoReview-backup-<date>` with the JSON stores, the files of local adjustments and
//! of edit pictures that `edits.json` names, and `manifest.json` last:
//!
//! ```json
//! {"format": 1, "app_version": "0.1.0", "created": "2026-12-28T10:00:00Z", "counts": {"edits": 2},
//!   "files": [{"name": "edits.json", "sha256": "<64 hex>", "length": 123}]}
//! ```
//!
//! [`plan`] and [`apply`] merge such a folder. Both check the manifest and every hash first. A merge only adds: what is
//! here stays, and a difference is listed. Each store is written under its lock, or not at all.
//!
//! Ratings and keywords are in XMP beside the photos and need no backup here. What is left out is in [`LEFT_OUT`]:
//! besides the journal, caches and credentials, also the AI descriptions, the folders of the library, every settings file
//! (label names and the metadata template among them), the XMP backups and the record of the assistant's changes.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::{Map, Value, json};

use crate::abstractions::FileSystem;
use crate::app_paths::AppPaths;
use crate::edit::blob_store::{BlobKey, BlobStore, MAX_BASE_BYTES};
use crate::edit::export_settings::{self, ExportStore};
use crate::edit::local::{Locals, MAX_LOCALS_BYTES};
use crate::edit::preset::{self, PresetStore};
use crate::edit::store::{self, EditStore};
use crate::io::physical::new_guid_n;
use crate::library::collections::{self, CollectionStore};
use crate::library::index::moved_path;
use crate::library::json_store::{JsonStore, MAX_BYTES, StoreError};
use crate::library::searches::{self, SearchStore};
use crate::library::stacks::{self, StackStore};
use crate::session::store::{Sha256, sha256};
use crate::sync::CancelToken;
use crate::time::DateTimeUtc;

/// The newest format of a backup folder this build reads, and the one it writes.
pub const FORMAT: u64 = 1;
const MANIFEST: &str = "manifest.json";
const FOLDER_PREFIX: &str = "PhotoReview-backup-";
const LOCALS_DIR: &str = "edit-locals";
const BLOBS_DIR: &str = "edit-blobs";
/// The newest `version` field of every store that is backed up.
const STORE_VERSION: u64 = 1;
/// The arrays of an `edits.json` that name files.
const EDIT_LISTS: [&str; 3] = ["edits", "versions", "develop_backup"];
const CHUNK: usize = 64 * 1024;
const MAX_FOLDERS_PER_DAY: u32 = 999;

/// One JSON store of the backup.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Part {
    Edits,
    Collections,
    Searches,
    Stacks,
    EditPresets,
    ExportPresets,
}

impl Part {
    pub const ALL: [Self; 6] = [
        Self::Edits,
        Self::Collections,
        Self::Searches,
        Self::Stacks,
        Self::EditPresets,
        Self::ExportPresets,
    ];

    /// The name of the file, in the backup as in the data folder.
    pub fn file_name(self) -> &'static str {
        match self {
            Self::Edits => "edits.json",
            Self::Collections => "collections.json",
            Self::Searches => "searches.json",
            Self::Stacks => "stacks.json",
            Self::EditPresets => "presets.json",
            Self::ExportPresets => "export.json",
        }
    }

    /// The array of the file that is counted.
    fn list_key(self) -> &'static str {
        match self {
            Self::Edits => "edits",
            Self::Collections => "collections",
            Self::Searches => "searches",
            Self::Stacks => "stacks",
            Self::EditPresets | Self::ExportPresets => "presets",
        }
    }

    fn local_file(self, paths: &AppPaths) -> PathBuf {
        match self {
            Self::Edits => paths.edits_file(),
            Self::Collections => paths.collections_file(),
            Self::Searches => paths.searches_file(),
            Self::Stacks => paths.stacks_file(),
            Self::EditPresets => paths.presets_file(),
            Self::ExportPresets => paths.export_file(),
        }
    }

    /// Runs `run` with the store of this part at its place in `paths`.
    fn with_store<T>(
        self,
        file_system: &Arc<dyn FileSystem>,
        paths: &AppPaths,
        run: impl FnOnce(&JsonStore) -> T,
    ) -> T {
        let fs = Arc::clone(file_system);
        let path = self.local_file(paths);
        match self {
            Self::Edits => run(EditStore::new(fs, path).json()),
            Self::Collections => run(CollectionStore::new(fs, path).json()),
            Self::Searches => run(SearchStore::new(fs, path).json()),
            Self::Stacks => run(StackStore::new(fs, path).json()),
            Self::EditPresets => run(PresetStore::new(fs, path).json()),
            Self::ExportPresets => run(ExportStore::new(fs, path).json()),
        }
    }
}

/// What a backup does not hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LeftOut {
    Journal,
    Sessions,
    Caches,
    Logs,
    Credentials,
    /// What the user allowed the AI tools and the assistant access.
    Consent,
    FaceData,
    /// `config.json`, the workspace layout and the settings file of every feature, with the colour label names and the
    /// metadata template.
    Settings,
    WatermarkPictures,
    /// What the AI tools said about photos, and what was spent on it.
    AiResults,
    /// The folders added to the library.
    LibraryFolders,
    /// The record of the changes the assistant made, which undoes them.
    ChangeHistory,
    /// The copies of XMP files made before they were changed.
    XmpBackups,
}

pub const LEFT_OUT: &[LeftOut] = &[
    LeftOut::Journal,
    LeftOut::Sessions,
    LeftOut::Caches,
    LeftOut::Logs,
    LeftOut::Credentials,
    LeftOut::Consent,
    LeftOut::FaceData,
    LeftOut::Settings,
    LeftOut::WatermarkPictures,
    LeftOut::AiResults,
    LeftOut::LibraryFolders,
    LeftOut::ChangeHistory,
    LeftOut::XmpBackups,
];

/// How much a backup holds.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Counts {
    pub edits: usize,
    pub versions: usize,
    pub collections: usize,
    pub searches: usize,
    pub stacks: usize,
    pub edit_presets: usize,
    pub export_presets: usize,
    pub locals: usize,
    pub blobs: usize,
}

impl Counts {
    fn add_store(&mut self, part: Part, fields: &Map<String, Value>) {
        let length = |key: &str| fields.get(key).and_then(Value::as_array).map_or(0, Vec::len);
        let count = length(part.list_key());
        match part {
            Part::Edits => {
                self.edits = count;
                self.versions = length("versions");
            }
            Part::Collections => self.collections = count,
            Part::Searches => self.searches = count,
            Part::Stacks => self.stacks = count,
            Part::EditPresets => self.edit_presets = count,
            Part::ExportPresets => self.export_presets = count,
        }
    }

    fn to_json(self) -> Value {
        json!({
            "edits": self.edits,
            "versions": self.versions,
            "collections": self.collections,
            "searches": self.searches,
            "stacks": self.stacks,
            "edit_presets": self.edit_presets,
            "export_presets": self.export_presets,
            "locals": self.locals,
            "blobs": self.blobs,
        })
    }
}

/// Why there is no backup, or nothing was merged.
#[derive(Debug)]
pub enum BackupError {
    /// The folder has no manifest: not a backup, or one that was not finished.
    NotABackup,
    /// Made by a newer version of the app.
    Newer,
    /// The named file is missing, changed or not readable.
    Damaged(String),
    /// A store could not be read for the export.
    Store(Part, StoreError),
    Io(io::Error),
    /// The export was cancelled; what it had written is removed.
    Canceled,
}

impl fmt::Display for BackupError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotABackup => f.write_str("the folder is not a finished backup"),
            Self::Newer => f.write_str("the backup is from a newer version"),
            Self::Damaged(name) => write!(f, "the backup is damaged: {name}"),
            Self::Store(part, error) => write!(f, "{}: {error}", part.file_name()),
            Self::Io(error) => write!(f, "{error}"),
            Self::Canceled => f.write_str("the backup was cancelled"),
        }
    }
}

impl std::error::Error for BackupError {}

impl From<io::Error> for BackupError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

/// What [`export`] made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportReport {
    pub folder: PathBuf,
    pub counts: Counts,
    /// Files of edits that are named and could not be copied: gone or damaged.
    pub missing_files: usize,
    /// Stores that are damaged or from a newer version, and so not in the backup.
    pub unreadable: Vec<Part>,
    pub left_out: &'static [LeftOut],
}

/// A change of folder for the paths of a backup, such as `D:\Photos` to `E:\Photos`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrefixChange {
    pub from: String,
    pub to: String,
}

/// What a merge adds to one store, and what it leaves.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct StoreMerge {
    pub added: usize,
    /// Kept as they are here, although the backup says something else.
    pub conflicts: Vec<String>,
    /// Not added: there is no room, or this build cannot read them.
    pub skipped: Vec<String>,
}

/// Why a store got nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PartFailure {
    Busy,
    Damaged,
    Newer,
    /// The merged file would pass its limit.
    TooLarge,
    Io(String),
}

impl From<StoreError> for PartFailure {
    fn from(error: StoreError) -> Self {
        match error {
            StoreError::Busy => Self::Busy,
            StoreError::Damaged => Self::Damaged,
            StoreError::Newer => Self::Newer,
            StoreError::TooLarge => Self::TooLarge,
            StoreError::Io(error) => Self::Io(error.to_string()),
        }
    }
}

/// The merge of one store.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartReport {
    pub part: Part,
    /// Entries, members or presets.
    pub added: usize,
    /// Versions of edits.
    pub versions: usize,
    pub conflicts: Vec<String>,
    pub skipped: Vec<String>,
    /// Nothing of the store was changed.
    pub failed: Option<PartFailure>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeReport {
    /// The stores the backup holds.
    pub parts: Vec<PartReport>,
    /// Files that added edits name and that are neither in the backup nor here.
    pub missing_files: usize,
}

/// What [`apply`] would do, as things are now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Plan {
    pub folder: PathBuf,
    pub prefix: Option<PrefixChange>,
    pub created: String,
    pub app_version: String,
    /// What the backup holds.
    pub counts: Counts,
    pub merge: MergeReport,
}

fn hex(hash: &[u8; 32]) -> String {
    hash.iter().fold(String::with_capacity(64), |mut text, byte| {
        // Writing into a String cannot fail.
        let _ = write!(text, "{byte:02x}");
        text
    })
}

fn invalid() -> io::Error {
    io::Error::from(io::ErrorKind::InvalidData)
}

/// The content of a file of at most `max` bytes.
fn read_limited(file_system: &dyn FileSystem, path: &Path, max: u64) -> io::Result<Vec<u8>> {
    let stream = file_system.open_read_shared(path, CHUNK)?;
    let mut bytes = Vec::new();
    stream.take(max.saturating_add(1)).read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max {
        return Err(invalid());
    }
    Ok(bytes)
}

/// Reads `path` once, writing what is read to `sink`; returns its hash and length.
fn pass(file_system: &dyn FileSystem, path: &Path, sink: &mut dyn Write) -> io::Result<(String, u64)> {
    let mut stream = file_system.open_read_shared(path, CHUNK)?;
    let mut hasher = Sha256::new();
    let mut chunk = vec![0u8; CHUNK];
    let mut length = 0u64;
    loop {
        let read = match stream.read(&mut chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        length = length.saturating_add(read as u64);
        if length > MAX_BASE_BYTES {
            return Err(invalid());
        }
        let part = chunk.get(..read).unwrap_or_default();
        hasher.update(part);
        sink.write_all(part)?;
    }
    Ok((hex(&hasher.finalize()), length))
}

/// Copies `source` to the new file `destination`, flushed to disk; returns the hash and length of what was copied.
fn copy_stream(file_system: &dyn FileSystem, source: &Path, destination: &Path) -> io::Result<(String, u64)> {
    // Opening for append would add to a file that is already there, and it is not this run's to change or remove.
    refuse_existing(file_system, destination)?;
    let mut stream = file_system.open_append(destination, true)?;
    let copied = pass(file_system, source, &mut *stream).and_then(|copied| {
        stream.flush()?;
        if let Some(file) = stream.as_file_mut() {
            file.sync_all()?;
        }
        Ok(copied)
    });
    if copied.is_err() {
        drop(stream);
        let _ = file_system.delete(destination);
    }
    copied
}

/// An error when something is at `destination`: what this run writes, it must have made itself, so that it can remove it.
fn refuse_existing(file_system: &dyn FileSystem, destination: &Path) -> io::Result<()> {
    if file_system.file_exists(destination) {
        return Err(io::Error::from(io::ErrorKind::AlreadyExists));
    }
    Ok(())
}

/// The file at `path` is there and holds the content of the name `key`.
fn holds(file_system: &dyn FileSystem, path: &Path, key: &str) -> bool {
    pass(file_system, path, &mut io::sink()).is_ok_and(|(hash, _)| hash == key)
}

/// Every text in `value` that is written as the name of a stored file, wherever it stands.
fn keys_in(value: &Value, keys: &mut BTreeSet<String>) {
    match value {
        Value::String(text) => {
            if BlobKey::parse(text).is_some() {
                keys.insert(text.clone());
            }
        }
        Value::Array(items) => items.iter().for_each(|item| keys_in(item, keys)),
        Value::Object(fields) => fields.values().for_each(|item| keys_in(item, keys)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}

/// The keys an entry or version names for sure: of its local adjustments, and of its denoised picture and camera
/// profile.
fn references(item: &Value) -> (Option<&str>, [Option<&str>; 2]) {
    let develop = item.get("develop");
    let locals = develop
        .and_then(|develop| develop.get("locals"))
        .and_then(Value::as_str);
    let base = develop
        .and_then(|develop| develop.get("ai_noise"))
        .and_then(|noise| noise.get("base"))
        .and_then(Value::as_str);
    let profile = develop
        .and_then(|develop| develop.get("camera_profile"))
        .and_then(Value::as_str);
    (locals, [base, profile])
}

fn parse_json(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice(bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)).ok()
}

/// The pictures the content of a file of local adjustments names; none when it cannot be read.
fn pictures_of(bytes: &[u8]) -> Vec<String> {
    Locals::decode(bytes)
        .map(|locals| locals.blobs().map(|(_, key, _)| key.to_hex()).collect())
        .unwrap_or_default()
}

/// Every name of a stored file in the entries and versions of an `edits.json`.
fn edit_keys(fields: &Map<String, Value>) -> BTreeSet<String> {
    let mut keys = BTreeSet::new();
    for value in EDIT_LISTS.iter().filter_map(|&list| fields.get(list)) {
        keys_in(value, &mut keys);
    }
    keys
}

/// The parser of the store has its say, as on both sides of a backup. A store that is merely full is taken.
fn check_content(part: Part, fields: &Map<String, Value>) -> Result<(), StoreError> {
    match merge_part(part, &mut Map::new(), fields, &|path| path.to_owned()) {
        Ok(_) | Err(StoreError::TooLarge) => Ok(()),
        Err(error) => Err(error),
    }
}

// ---- export ----

/// A new folder for a backup under `chosen`; an existing one is never used.
fn new_folder(file_system: &dyn FileSystem, chosen: &Path, now: DateTimeUtc) -> io::Result<PathBuf> {
    let (year, month, day) = now.date();
    let base = format!("{FOLDER_PREFIX}{year:04}-{month:02}-{day:02}");
    file_system.create_directory(chosen)?;
    for number in 1..=MAX_FOLDERS_PER_DAY {
        let name = if number == 1 {
            base.clone()
        } else {
            format!("{base} ({number})")
        };
        let folder = chosen.join(name);
        // Fails when something is there, so two exports cannot share a folder.
        match std::fs::create_dir(&folder) {
            Ok(()) => return Ok(folder),
            Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::from(io::ErrorKind::AlreadyExists))
}

/// The files of a backup being written.
struct Writer<'a> {
    file_system: &'a dyn FileSystem,
    folder: PathBuf,
    files: Vec<Value>,
    cancel: &'a CancelToken,
}

impl Writer<'_> {
    fn listed(&mut self, name: String, hash: &str, length: u64) {
        self.files.push(json!({"name": name, "sha256": hash, "length": length}));
    }

    fn text(&mut self, name: String, text: &str) -> io::Result<()> {
        let destination = self.folder.join(&name);
        refuse_existing(self.file_system, &destination)?;
        self.file_system.write_all_text_atomic(&destination, text, true)?;
        self.listed(name, &hex(&sha256(text.as_bytes())), text.len() as u64);
        Ok(())
    }

    /// The file of local adjustments of `key`; `None` when there is none or it is damaged.
    fn locals(&mut self, source: &Path, key: &str) -> io::Result<Option<Vec<u8>>> {
        let bytes = match read_limited(self.file_system, source, MAX_LOCALS_BYTES as u64) {
            Ok(bytes) => bytes,
            Err(error) if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::InvalidData) => {
                return Ok(None);
            }
            Err(error) => return Err(error),
        };
        if hex(&sha256(&bytes)) != key {
            return Ok(None);
        }
        let Ok(text) = std::str::from_utf8(&bytes) else {
            return Ok(None);
        };
        self.text(format!("{LOCALS_DIR}/{key}.json"), text)?;
        Ok(Some(bytes))
    }

    /// The edit picture of `key`; `false` when there is none or it is damaged.
    fn blob(&mut self, source: &Path, key: &str) -> io::Result<bool> {
        if !self.file_system.file_exists(source) {
            return Ok(false);
        }
        let name = format!("{BLOBS_DIR}/{key}.blob");
        let destination = self.folder.join(&name);
        // A failed copy removes its own file; a listed one is removed by `discard`.
        let (hash, length) = copy_stream(self.file_system, source, &destination)?;
        if hash != key {
            self.file_system.delete(&destination)?;
            return Ok(false);
        }
        self.listed(name, &hash, length);
        Ok(true)
    }

    /// Copies every file `edits` leads to. Returns how many named ones could not be copied.
    fn edit_files(&mut self, paths: &AppPaths, edits: &Map<String, Value>, counts: &mut Counts) -> io::Result<usize> {
        let mut keys = BTreeSet::new();
        for value in edits.values() {
            keys_in(value, &mut keys);
        }
        let mut wanted_locals = HashSet::new();
        let mut wanted_blobs = HashSet::new();
        for list in EDIT_LISTS {
            for item in edits.get(list).and_then(Value::as_array).into_iter().flatten() {
                let (locals, blobs) = references(item);
                wanted_locals.extend(locals.map(str::to_owned));
                wanted_blobs.extend(blobs.into_iter().flatten().map(str::to_owned));
            }
        }
        self.file_system.create_directory(&self.folder.join(LOCALS_DIR))?;
        self.file_system.create_directory(&self.folder.join(BLOBS_DIR))?;
        let mut blob_keys = keys.clone();
        for key in &keys {
            if self.cancel.is_canceled() {
                break;
            }
            let source = paths.edit_locals_dir().join(format!("{key}.json"));
            let Some(bytes) = self.locals(&source, key)? else {
                continue;
            };
            counts.locals += 1;
            wanted_locals.remove(key);
            if let Some(value) = parse_json(&bytes) {
                keys_in(&value, &mut blob_keys);
            }
            wanted_blobs.extend(pictures_of(&bytes));
        }
        for key in &blob_keys {
            if self.cancel.is_canceled() {
                break;
            }
            let source = paths.edit_blobs_dir().join(format!("{key}.blob"));
            if self.blob(&source, key)? {
                counts.blobs += 1;
                wanted_blobs.remove(key);
            }
        }
        Ok(wanted_locals.len() + wanted_blobs.len())
    }

    /// Writes the files of `documents` and last the manifest. Returns what was taken and how many named files could
    /// not be.
    fn write(
        &mut self,
        paths: &AppPaths,
        documents: &[(Part, Map<String, Value>)],
        now: DateTimeUtc,
    ) -> Result<(Counts, usize), BackupError> {
        let mut counts = Counts::default();
        let mut missing_files = 0;
        for (part, fields) in documents {
            if self.cancel.is_canceled() {
                break;
            }
            counts.add_store(*part, fields);
            let text = serde_json::to_string_pretty(fields).map_err(io::Error::other)?;
            self.text(part.file_name().to_owned(), &text)?;
            if *part == Part::Edits {
                missing_files = self.edit_files(paths, fields, &mut counts)?;
            }
        }
        // Without a manifest the folder is not a backup, so nothing half written is ever taken for one.
        if self.cancel.is_canceled() {
            return Err(BackupError::Canceled);
        }
        let manifest = json!({
            "format": FORMAT,
            "app_version": env!("CARGO_PKG_VERSION"),
            "created": now.to_json(),
            "counts": counts.to_json(),
            "files": self.files,
        });
        let text = serde_json::to_string_pretty(&manifest).map_err(io::Error::other)?;
        let manifest = self.folder.join(MANIFEST);
        refuse_existing(self.file_system, &manifest)?;
        self.file_system.write_all_text_atomic(&manifest, &text, true)?;
        Ok((counts, missing_files))
    }

    /// Removes what this writer made, and the folders that are then empty: a file someone else put there stays.
    fn discard(&self) {
        for name in self
            .files
            .iter()
            .filter_map(|file| file.get("name").and_then(Value::as_str))
        {
            // What cannot be removed stays in a folder without a manifest, which is not a backup.
            let _ = self.file_system.delete(&self.folder.join(name));
        }
        for folder in [
            self.folder.join(LOCALS_DIR),
            self.folder.join(BLOBS_DIR),
            self.folder.clone(),
        ] {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

/// Writes a backup into a new folder under `chosen`. Each store is read under its lock; the manifest is written last,
/// so a folder without one is not a backup. It reads and writes many files: call it on a worker only.
pub fn export(
    file_system: &Arc<dyn FileSystem>,
    paths: &AppPaths,
    chosen: &Path,
    now: DateTimeUtc,
) -> Result<ExportReport, BackupError> {
    export_cancellable(file_system, paths, chosen, now, &CancelToken::new())
}

/// [`export`] that `cancel` stops between two files; the new folder's own files are then removed.
pub fn export_cancellable(
    file_system: &Arc<dyn FileSystem>,
    paths: &AppPaths,
    chosen: &Path,
    now: DateTimeUtc,
    cancel: &CancelToken,
) -> Result<ExportReport, BackupError> {
    let mut documents = Vec::new();
    let mut unreadable = Vec::new();
    for part in Part::ALL {
        if !file_system.file_exists(&part.local_file(paths)) {
            continue;
        }
        match part.with_store(file_system, paths, JsonStore::read) {
            // What the import would refuse as a whole must not get into the backup.
            Ok(fields) if check_content(part, &fields).is_ok() => documents.push((part, fields)),
            Ok(_) | Err(StoreError::Damaged | StoreError::Newer) => unreadable.push(part),
            Err(error) => return Err(BackupError::Store(part, error)),
        }
    }
    if cancel.is_canceled() {
        return Err(BackupError::Canceled);
    }
    let mut writer = Writer {
        file_system: file_system.as_ref(),
        folder: new_folder(file_system.as_ref(), chosen, now)?,
        files: Vec::new(),
        cancel,
    };
    let (counts, missing_files) = writer.write(paths, &documents, now).inspect_err(|_| writer.discard())?;
    Ok(ExportReport {
        folder: writer.folder,
        counts,
        missing_files,
        unreadable,
        left_out: LEFT_OUT,
    })
}

// ---- import ----

/// A backup whose manifest and hashes hold.
struct Backup {
    folder: PathBuf,
    created: String,
    app_version: String,
    counts: Counts,
    documents: Vec<(Part, Map<String, Value>)>,
    locals: HashMap<String, Held>,
    blobs: HashSet<String>,
}

/// What a file of local adjustments of a backup names.
struct Held {
    /// Every name of a stored file in it, to copy what the backup has.
    any: BTreeSet<String>,
    /// The pictures it cannot be shown without.
    pictures: Vec<String>,
}

/// The key in `name` when it is a stored file of `folder`.
fn key_in_name<'a>(name: &'a str, folder: &str, extension: &str) -> Option<&'a str> {
    let key = name
        .strip_prefix(folder)?
        .strip_prefix('/')?
        .strip_suffix(extension)?
        .strip_suffix('.')?;
    BlobKey::parse(key).map(|_| key)
}

fn read_backup(file_system: &dyn FileSystem, folder: &Path) -> Result<Backup, BackupError> {
    let damaged = |name: &str| BackupError::Damaged(name.to_owned());
    let manifest = match read_limited(file_system, &folder.join(MANIFEST), MAX_BYTES) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(BackupError::NotABackup),
        Err(error) if error.kind() == io::ErrorKind::InvalidData => return Err(damaged(MANIFEST)),
        Err(error) => return Err(error.into()),
    };
    let manifest = parse_json(&manifest).ok_or_else(|| damaged(MANIFEST))?;
    match manifest.get("format").and_then(Value::as_u64) {
        Some(format) if format <= FORMAT => {}
        Some(_) => return Err(BackupError::Newer),
        None => return Err(damaged(MANIFEST)),
    }
    let text = |key: &str| manifest.get(key).and_then(Value::as_str).unwrap_or_default().to_owned();
    let mut backup = Backup {
        folder: folder.to_path_buf(),
        created: text("created"),
        app_version: text("app_version"),
        counts: Counts::default(),
        documents: Vec::new(),
        locals: HashMap::new(),
        blobs: HashSet::new(),
    };
    let files = manifest
        .get("files")
        .and_then(Value::as_array)
        .ok_or_else(|| damaged(MANIFEST))?;
    let mut seen = HashSet::new();
    for file in files {
        let (Some(name), Some(hash), Some(length)) = (
            file.get("name").and_then(Value::as_str),
            file.get("sha256").and_then(Value::as_str),
            file.get("length").and_then(Value::as_u64),
        ) else {
            return Err(damaged(MANIFEST));
        };
        if !seen.insert(name) {
            return Err(damaged(MANIFEST));
        }
        let fits = |found: &str, size: u64| found == hash && size == length;
        // Only these names are read, so a manifest cannot lead outside the folder.
        if let Some(part) = Part::ALL.into_iter().find(|part| part.file_name() == name) {
            let bytes = read_limited(file_system, &folder.join(name), MAX_BYTES).map_err(|_| damaged(name))?;
            if !fits(&hex(&sha256(&bytes)), bytes.len() as u64) {
                return Err(damaged(name));
            }
            let Some(Value::Object(fields)) = parse_json(&bytes) else {
                return Err(damaged(name));
            };
            match fields.get("version").and_then(Value::as_u64) {
                Some(version) if version <= STORE_VERSION => {}
                Some(_) => return Err(BackupError::Newer),
                None => return Err(damaged(name)),
            }
            // Before anything is changed.
            match check_content(part, &fields) {
                Ok(()) => {}
                Err(StoreError::Newer) => return Err(BackupError::Newer),
                Err(_) => return Err(damaged(name)),
            }
            backup.counts.add_store(part, &fields);
            backup.documents.push((part, fields));
        } else if let Some(key) = key_in_name(name, LOCALS_DIR, "json") {
            let bytes =
                read_limited(file_system, &folder.join(name), MAX_LOCALS_BYTES as u64).map_err(|_| damaged(name))?;
            let found = hex(&sha256(&bytes));
            if !fits(&found, bytes.len() as u64) || found != key {
                return Err(damaged(name));
            }
            let mut any = BTreeSet::new();
            if let Some(value) = parse_json(&bytes) {
                keys_in(&value, &mut any);
            }
            let pictures = pictures_of(&bytes);
            backup.locals.insert(key.to_owned(), Held { any, pictures });
        } else if let Some(key) = key_in_name(name, BLOBS_DIR, "blob") {
            let (found, size) = pass(file_system, &folder.join(name), &mut io::sink()).map_err(|_| damaged(name))?;
            if !fits(&found, size) || found != key {
                return Err(damaged(name));
            }
            backup.blobs.insert(key.to_owned());
        } else {
            return Err(damaged(MANIFEST));
        }
    }
    backup.counts.locals = backup.locals.len();
    backup.counts.blobs = backup.blobs.len();
    Ok(backup)
}

/// What one merge of one store did, with the items of edits that name files.
#[derive(Default)]
struct Merged {
    merge: StoreMerge,
    versions: usize,
    items: Vec<Value>,
}

impl Merged {
    fn changes(&self) -> bool {
        self.merge.added > 0 || self.versions > 0
    }
}

fn merge_part(
    part: Part,
    fields: &mut Map<String, Value>,
    incoming: &Map<String, Value>,
    map: &dyn Fn(&str) -> String,
) -> Result<Merged, StoreError> {
    let merge = match part {
        Part::Edits => {
            let edits = store::merge_backup(fields, incoming, map)?;
            return Ok(Merged {
                merge: StoreMerge {
                    added: edits.entries,
                    conflicts: edits.conflicts,
                    skipped: edits.skipped,
                },
                versions: edits.versions,
                items: edits.added,
            });
        }
        Part::Collections => collections::merge_backup(fields, incoming, map)?,
        Part::Searches => searches::merge_backup(fields, incoming, map)?,
        Part::Stacks => stacks::merge_backup(fields, incoming, map)?,
        Part::EditPresets => preset::merge_backup(fields, incoming)?,
        Part::ExportPresets => export_settings::merge_backup(fields, incoming)?,
    };
    Ok(Merged {
        merge,
        ..Merged::default()
    })
}

/// When a file that is there counts as the one of its name.
#[derive(Clone, Copy)]
enum Check {
    /// Its bytes are read and compared.
    Content,
    /// Being there is enough: it was checked before the lock was taken.
    Presence,
}

/// Where the files of edits come from and go to.
struct Files<'a> {
    file_system: &'a Arc<dyn FileSystem>,
    paths: &'a AppPaths,
    backup: &'a Backup,
}

/// The files of the backup that some edits lead to.
struct Wanted {
    /// Every name the edits hold themselves, in the backup or not.
    named: BTreeSet<String>,
    locals: Vec<String>,
    blobs: BTreeSet<String>,
}

impl Files<'_> {
    fn is_there(&self, path: &Path, key: &str, check: Check) -> bool {
        match check {
            Check::Content => holds(self.file_system.as_ref(), path, key),
            Check::Presence => self.file_system.file_exists(path),
        }
    }

    fn locals_file(&self, key: &str) -> PathBuf {
        self.paths.edit_locals_dir().join(format!("{key}.json"))
    }

    /// Makes sure the files of the backup that `named` leads to are in the data folder. Intact ones are left as they
    /// are.
    fn install(&self, named: BTreeSet<String>, check: Check) -> io::Result<Wanted> {
        let mut locals = Vec::new();
        let mut blobs = named.clone();
        for key in &named {
            let Some(held) = self.backup.locals.get(key) else {
                continue;
            };
            self.install_locals(key, check)?;
            blobs.extend(held.any.iter().cloned());
            locals.push(key.clone());
        }
        blobs.retain(|key| self.backup.blobs.contains(key));
        for key in &blobs {
            self.install_blob(key, check)?;
        }
        Ok(Wanted { named, locals, blobs })
    }

    /// Under the lock of `edits.json`, which the removal of unused files holds too: what it took since `wanted` was
    /// copied is put back, and the files of `items` that were not known then are copied. The backup, which can be on a
    /// slow drive, is read only for a file that is not there.
    fn put_back(&self, wanted: &Wanted, items: &[Value]) -> io::Result<()> {
        for key in &wanted.locals {
            self.install_locals(key, Check::Presence)?;
        }
        for key in &wanted.blobs {
            self.install_blob(key, Check::Presence)?;
        }
        let mut named = BTreeSet::new();
        for item in items {
            keys_in(item, &mut named);
        }
        named.retain(|key| !wanted.named.contains(key));
        self.install(named, Check::Presence)?;
        Ok(())
    }

    fn install_locals(&self, key: &str, check: Check) -> io::Result<()> {
        let destination = self.locals_file(key);
        if matches!(check, Check::Presence) && self.file_system.file_exists(&destination) {
            return Ok(());
        }
        let source = self.backup.folder.join(LOCALS_DIR).join(format!("{key}.json"));
        let bytes = read_limited(self.file_system.as_ref(), &source, MAX_LOCALS_BYTES as u64)?;
        if hex(&sha256(&bytes)) != key {
            return Err(invalid());
        }
        if !self.is_there(&destination, key, check) {
            let text = String::from_utf8(bytes).map_err(|_| invalid())?;
            self.file_system.create_directory(&self.paths.edit_locals_dir())?;
            self.file_system.write_all_text_atomic(&destination, &text, true)?;
        }
        Ok(())
    }

    fn install_blob(&self, key: &str, check: Check) -> io::Result<()> {
        let folder = self.paths.edit_blobs_dir();
        let name = format!("{key}.blob");
        let destination = folder.join(&name);
        if self.is_there(&destination, key, check) {
            // An old file that nothing named yet must not be swept before the reference is written.
            if let Some(key) = BlobKey::parse(key) {
                BlobStore::new(Arc::clone(self.file_system), folder).touch(key);
            }
            return Ok(());
        }
        let fs = self.file_system.as_ref();
        fs.create_directory(&folder)?;
        let temp = folder.join(format!("{}.tmp", new_guid_n()));
        let source = self.backup.folder.join(BLOBS_DIR).join(name);
        let result = copy_stream(fs, &source, &temp).and_then(|(hash, _)| {
            if hash != key {
                return Err(invalid());
            }
            // A damaged file of the name; a move never overwrites.
            if fs.file_exists(&destination) {
                fs.delete(&destination)?;
            }
            fs.move_file(&temp, &destination)
        });
        // Gone when it was moved into place.
        if fs.file_exists(&temp) {
            let _ = fs.delete(&temp);
        }
        result
    }

    /// How many files the added `items` name, themselves or through their local adjustments, that are neither in the
    /// backup nor here.
    fn missing(&self, items: &[Value]) -> usize {
        let mut missing = HashSet::new();
        let blob = |key: &str, missing: &mut HashSet<String>| {
            let file = self.paths.edit_blobs_dir().join(format!("{key}.blob"));
            if !self.backup.blobs.contains(key) && !self.file_system.file_exists(&file) {
                missing.insert(key.to_owned());
            }
        };
        for item in items {
            let (locals, blobs) = references(item);
            for key in blobs.into_iter().flatten() {
                blob(key, &mut missing);
            }
            let Some(key) = locals else {
                continue;
            };
            if let Some(held) = self.backup.locals.get(key) {
                held.pictures.iter().for_each(|picture| blob(picture, &mut missing));
            } else if let Ok(bytes) = read_limited(
                self.file_system.as_ref(),
                &self.locals_file(key),
                MAX_LOCALS_BYTES as u64,
            ) {
                pictures_of(&bytes)
                    .iter()
                    .for_each(|picture| blob(picture, &mut missing));
            } else {
                missing.insert(key.to_owned());
            }
        }
        missing.len()
    }

    /// The merge of one store: a dry run on what is here, and with `write` the files and then the change.
    fn merge(
        &self,
        part: Part,
        incoming: &Map<String, Value>,
        map: &dyn Fn(&str) -> String,
        write: bool,
    ) -> Result<Merged, StoreError> {
        part.with_store(self.file_system, self.paths, |store| {
            let mut fields = if store.exists() { store.read()? } else { Map::new() };
            let dry = merge_part(part, &mut fields, incoming, map)?;
            if dry.changes() {
                // As the store will measure it.
                let text = serde_json::to_string_pretty(&fields).map_err(io::Error::other)?;
                if text.len() as u64 > MAX_BYTES {
                    return Err(StoreError::TooLarge);
                }
            }
            if !write {
                return Ok(dry);
            }
            // `fields` now holds what is here and what is added: a lost or damaged file of either is restored.
            let wanted = self.install(edit_keys(&fields), Check::Content)?;
            // Nothing to add: the store is not written.
            if !dry.changes() {
                return Ok(dry);
            }
            let mut merged = Merged::default();
            store.update(|fields| {
                merged = merge_part(part, fields, incoming, map)?;
                self.put_back(&wanted, &merged.items)?;
                Ok(merged.changes())
            })?;
            Ok(merged)
        })
    }

    fn merge_all(&self, prefix: Option<&PrefixChange>, write: bool, cancel: &CancelToken) -> MergeReport {
        let map = |path: &str| {
            prefix
                .filter(|change| !change.to.is_empty())
                .and_then(|change| moved_path(path, &change.from, &change.to))
                .unwrap_or_else(|| path.to_owned())
        };
        let mut report = MergeReport::default();
        for (part, incoming) in &self.backup.documents {
            if cancel.is_canceled() {
                break;
            }
            let (merged, failed) = match self.merge(*part, incoming, &map, write) {
                Ok(merged) => (merged, None),
                Err(error) => (Merged::default(), Some(error.into())),
            };
            report.missing_files += self.missing(&merged.items);
            report.parts.push(PartReport {
                part: *part,
                added: merged.merge.added,
                versions: merged.versions,
                conflicts: merged.merge.conflicts,
                skipped: merged.merge.skipped,
                failed,
            });
        }
        report
    }
}

/// Checks the backup in `folder` and says what [`apply`] would do with it; writes nothing of the data. It reads every
/// file of the backup: call it on a worker only.
pub fn plan(
    file_system: &Arc<dyn FileSystem>,
    paths: &AppPaths,
    folder: &Path,
    prefix: Option<PrefixChange>,
) -> Result<Plan, BackupError> {
    let backup = read_backup(file_system.as_ref(), folder)?;
    let files = Files {
        file_system,
        paths,
        backup: &backup,
    };
    let merge = files.merge_all(prefix.as_ref(), false, &CancelToken::new());
    Ok(Plan {
        folder: backup.folder.clone(),
        prefix,
        created: backup.created.clone(),
        app_version: backup.app_version.clone(),
        counts: backup.counts,
        merge,
    })
}

/// Merges the backup of `plan`. The backup is checked again and each store is merged with what it holds now, so the
/// report can differ from the plan. A failure of one store is in its [`PartReport`]; the others go on.
pub fn apply(file_system: &Arc<dyn FileSystem>, paths: &AppPaths, plan: &Plan) -> Result<MergeReport, BackupError> {
    apply_cancellable(file_system, paths, plan, &CancelToken::new())
}

/// [`apply`] that `cancel` stops between two stores; the report holds the stores that were merged.
pub fn apply_cancellable(
    file_system: &Arc<dyn FileSystem>,
    paths: &AppPaths,
    plan: &Plan,
    cancel: &CancelToken,
) -> Result<MergeReport, BackupError> {
    let backup = read_backup(file_system.as_ref(), &plan.folder)?;
    let files = Files {
        file_system,
        paths,
        backup: &backup,
    };
    Ok(files.merge_all(plan.prefix.as_ref(), true, cancel))
}
