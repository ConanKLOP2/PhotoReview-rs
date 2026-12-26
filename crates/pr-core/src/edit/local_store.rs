//! Rust-only, no C# counterpart: the [`Locals`] of the edited photos, one file per content in `edit-locals`, named by
//! the SHA-256 of its bytes (the format is described in [`local`](super::local)).
//!
//! A file is never changed, only written whole: two windows that save the same content write the same bytes, so writing
//! needs no lock. Every saved change of a brush leaves a file behind; [`LocalStore::remove_unused`] takes away those that
//! `edits.json` no longer names. It does so under the lock of that file, so a writer of a reference has to call
//! [`LocalStore::restore`] under the same lock ([`EditStore::save_with_check`]).
//!
//! Content with pictures ([`Locals::blobs`]) is written and read with their [`BlobStore`]: [`LocalStore::put_with`],
//! [`LocalStore::restore_with`], [`LocalStore::get_with`]. The pictures are written first, so a stored file never names
//! one that was not.

use std::collections::{HashMap, HashSet};
use std::fmt::{self, Write as _};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::blob_store::{self, Blob, BlobKey, BlobKind, BlobStore};
use super::local::{EncodeError, Locals, MAX_LOCALS_BYTES, Shape};
use super::store::{EditStore, parse};
use crate::abstractions::FileSystem;
use crate::library::json_store::StoreError;
use crate::session::store::sha256;
use crate::text::eq_ignore_case;
use crate::time::{DateTimeUtc, TICKS_PER_SECOND};

const EXTENSION: &str = "json";

/// A file that is named nowhere is removed only when it was written longer ago than this.
pub const UNUSED_LOCALS_AGE_DAYS: i64 = 30;
/// Most files one [`LocalStore::remove_unused`] takes away.
pub const MAX_REMOVED_PER_RUN: usize = 200;
/// A temporary file among the pictures that was last written longer ago than this has no writer any more.
const STALE_TEMP_AGE_DAYS: i64 = 1;

/// The name of a stored content: the SHA-256 of its file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct LocalsKey([u8; 32]);

impl LocalsKey {
    /// The key of a file holding `bytes`.
    pub fn of(bytes: &[u8]) -> Self {
        Self(sha256(bytes))
    }

    /// The key written by [`Self::to_hex`]; `None` for anything else than 64 lower-case hex digits.
    pub fn parse(text: &str) -> Option<Self> {
        let digits = text.as_bytes();
        if digits.len() != 64 || !digits.iter().all(|digit| matches!(digit, b'0'..=b'9' | b'a'..=b'f')) {
            return None;
        }
        let mut hash = [0u8; 32];
        for (byte, pair) in hash.iter_mut().zip(digits.chunks_exact(2)) {
            *byte = u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()?;
        }
        Some(Self(hash))
    }

    pub fn to_hex(self) -> String {
        self.0.iter().fold(String::with_capacity(64), |mut text, byte| {
            // Writing into a String cannot fail.
            let _ = write!(text, "{byte:02x}");
            text
        })
    }
}

/// Why [`LocalStore::put`] stored nothing.
#[derive(Debug)]
pub enum PutError {
    Encode(EncodeError),
    Io(io::Error),
}

impl fmt::Display for PutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Encode(error) => write!(f, "{error}"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for PutError {}

/// Why [`LocalStore::get`] has no content.
#[derive(Debug)]
pub enum GetError {
    /// There is no file of this key.
    Missing,
    /// The file does not hold the bytes of its name, or is larger than any stored content.
    Damaged,
    /// The bytes are intact but not something this build reads ([`Unreadable`](super::local::Unreadable)).
    Unreadable,
    Io(io::Error),
}

impl fmt::Display for GetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Missing => f.write_str("the local adjustments are missing"),
            Self::Damaged => f.write_str("the local adjustments are damaged"),
            Self::Unreadable => f.write_str("the local adjustments are from a newer version or damaged"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for GetError {}

pub struct LocalStore {
    file_system: Arc<dyn FileSystem>,
    folder: PathBuf,
}

impl fmt::Debug for LocalStore {
    /// `dyn FileSystem` has no `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LocalStore")
            .field("folder", &self.folder)
            .finish_non_exhaustive()
    }
}

impl LocalStore {
    /// `folder` is [`AppPaths::edit_locals_dir`](crate::app_paths::AppPaths::edit_locals_dir); it is created by the
    /// first [`Self::put`].
    pub fn new(file_system: Arc<dyn FileSystem>, folder: PathBuf) -> Self {
        Self { file_system, folder }
    }

    /// The file of `key`.
    pub fn path(&self, key: LocalsKey) -> PathBuf {
        self.folder.join(format!("{}.{EXTENSION}", key.to_hex()))
    }

    /// Stores `locals` durably and returns their key. A file of that key with other bytes is replaced; one with the
    /// same bytes is left alone.
    pub fn put(&self, locals: &Locals) -> Result<LocalsKey, PutError> {
        let text = locals.encode().map_err(PutError::Encode)?;
        let key = LocalsKey::of(text.as_bytes());
        let path = self.path(key);
        if self.holds(key) {
            return Ok(key);
        }
        self.file_system.create_directory(&self.folder).map_err(PutError::Io)?;
        match self.file_system.write_all_text_atomic(&path, &text, true) {
            Ok(()) => Ok(key),
            // Another window may have put the same bytes there while this write failed.
            Err(_) if self.holds(key) => Ok(key),
            Err(error) => Err(PutError::Io(error)),
        }
    }

    /// Stores `locals`, whose key [`Self::put`] gave, again when its file is gone. Call it under the lock of
    /// `edits.json` before a reference to `key` is written.
    pub fn restore(&self, key: LocalsKey, locals: &Locals) -> io::Result<()> {
        if self.file_system.file_exists(&self.path(key)) {
            return Ok(());
        }
        self.put(locals).map(drop).map_err(io::Error::other)
    }

    /// [`Self::put`] after the pictures `locals` names. A picture that is loaded is stored as [`BlobStore::put`] does;
    /// one that is not must be there already. Nothing is written for content without a stored form.
    pub fn put_with(&self, blobs: &BlobStore, locals: &Locals) -> Result<LocalsKey, PutError> {
        locals.encode().map_err(PutError::Encode)?;
        for (kind, key, pixels) in locals.blobs() {
            match pixels {
                Some(blob) => {
                    let wrong = || PutError::Io(io::Error::from(io::ErrorKind::InvalidInput));
                    if blob.kind != kind {
                        return Err(wrong());
                    }
                    let stored = blobs.put(blob).map_err(|error| match error {
                        blob_store::PutError::Invalid => wrong(),
                        blob_store::PutError::Io(error) => PutError::Io(error),
                    })?;
                    if stored != key {
                        return Err(wrong());
                    }
                }
                None if blobs.exists(key) => {}
                None => return Err(PutError::Io(io::Error::from(io::ErrorKind::NotFound))),
            }
        }
        self.put(locals)
    }

    /// [`Self::restore`] of content whose pictures are restored before it; call it where that is called.
    pub fn restore_with(&self, blobs: &BlobStore, key: LocalsKey, locals: &Locals) -> io::Result<()> {
        for (_, blob_key, pixels) in locals.blobs() {
            match pixels {
                Some(blob) => blobs.restore(blob_key, blob)?,
                None if blobs.exists(blob_key) => {}
                None => return Err(io::Error::from(io::ErrorKind::NotFound)),
            }
        }
        self.restore(key, locals)
    }

    /// [`Self::get`] with every picture loaded. A picture that cannot be has the error its own file would have.
    pub fn get_with(&self, blobs: &BlobStore, key: LocalsKey) -> Result<Locals, GetError> {
        let mut locals = self.get(key)?;
        for mask in &mut locals.masks {
            if let Shape::Picture(picture) = &mask.shape {
                let pixels = load(blobs, picture.key, BlobKind::Mask)?;
                if let Shape::Picture(picture) = &mut Arc::make_mut(mask).shape {
                    picture.pixels = Some(pixels);
                }
            }
        }
        for removal in &mut locals.removals {
            let pixels = load(blobs, removal.patch, BlobKind::Patch)?;
            Arc::make_mut(removal).pixels = Some(pixels);
        }
        Ok(locals)
    }

    /// Removes files that `edits` names nowhere: not in its entries, their backups, its versions or any other value.
    /// Only files with the name of a key, written more than [`UNUSED_LOCALS_AGE_DAYS`] before `now`, that are no link and
    /// are not in a linked folder, at most [`MAX_REMOVED_PER_RUN`] of them; the lock of `edits` is held from reading it to
    /// the last removal. Without `edits.json`, or with one that is damaged or from a newer version, nothing is removed.
    /// Returns how many files were removed. It reads files: call it on a worker only.
    pub fn remove_unused(&self, edits: &EditStore, now: DateTimeUtc) -> Result<usize, StoreError> {
        self.sweep(edits, None, now)
    }

    /// [`Self::remove_unused`] that also removes pictures of `blobs`, under the same lock, age and link rules and at most
    /// [`MAX_REMOVED_PER_RUN`] of them. A picture stays when `edits` or any file of local adjustments that is still there
    /// names it; when one of those files cannot be read, no picture is removed. Temporary files a write or job left
    /// behind among the pictures go after a day, with or without `edits`. Returns how many files were
    /// removed.
    pub fn remove_unused_with_blobs(
        &self,
        edits: &EditStore,
        blobs: &BlobStore,
        now: DateTimeUtc,
    ) -> Result<usize, StoreError> {
        let temps = self.remove_stale_temps(blobs.folder(), now);
        Ok(temps + self.sweep(edits, Some(blobs), now)?)
    }

    /// No key names a temporary file, so neither `edits.json` nor its lock is needed. A failure leaves it for later.
    fn remove_stale_temps(&self, folder: &Path, now: DateTimeUtc) -> usize {
        if self.is_link(folder) {
            return 0;
        }
        let Ok(files) = self.file_system.enumerate_files(folder, "*.tmp") else {
            return 0;
        };
        let age = STALE_TEMP_AGE_DAYS * 86_400 * TICKS_PER_SECOND;
        files
            .into_iter()
            .filter(|path| {
                let written = self.file_system.get_file_stat(path).map(|stat| stat.last_write_utc);
                // `MIN` stands for a time that could not be read.
                let is_old = written.is_some_and(|written| {
                    written != DateTimeUtc::MIN && now.ticks().saturating_sub(written.ticks()) > age
                });
                is_old && !self.is_link(path)
            })
            .take(MAX_REMOVED_PER_RUN)
            .filter(|path| self.file_system.delete(path).is_ok())
            .count()
    }

    fn sweep(&self, edits: &EditStore, blobs: Option<&BlobStore>, now: DateTimeUtc) -> Result<usize, StoreError> {
        if !edits.store.exists() || self.is_link(&self.folder) {
            return Ok(0);
        }
        let files = match self.file_system.enumerate_files(&self.folder, "*.json") {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error.into()),
        };
        // Listed and aged before the lock: other windows wait for it only as long as the removal takes.
        let old = self.old_files(files.clone(), EXTENSION, now);
        let old_blobs = match blobs {
            Some(blobs) if !self.is_link(blobs.folder()) => {
                match self.file_system.enumerate_files(blobs.folder(), "*.blob") {
                    Ok(files) => self.old_files(files, "blob", now),
                    Err(error) if error.kind() == io::ErrorKind::NotFound => Vec::new(),
                    Err(error) => return Err(error.into()),
                }
            }
            _ => Vec::new(),
        };
        if old.is_empty() && old_blobs.is_empty() {
            return Ok(0);
        }
        // What each file of local adjustments names, read before the lock: a file never changes its content.
        let mut read = HashMap::new();
        if !old_blobs.is_empty() {
            for path in &files {
                if let Some(key) = key_of_file(path, EXTENSION)
                    && let Ok(locals) = self.get(key)
                {
                    read.insert(key, blobs_of(&locals));
                }
            }
        }
        let mut removed = 0;
        edits.store.update(|fields| {
            // The file went away since it was asked for.
            if fields.is_empty() {
                return Ok(false);
            }
            parse(fields)?;
            let mut named = HashSet::new();
            for value in fields.values() {
                keys_in(value, &mut named);
            }
            removed += self.delete_unnamed(&old, &named);
            if !old_blobs.is_empty()
                && let Some(used) = self.named_by_files(&read)
            {
                named.extend(used);
                removed += self.delete_unnamed(&old_blobs, &named);
            }
            Ok(false)
        })?;
        Ok(removed)
    }

    /// Those of `files` with the name of a key that are no link and old enough to be removed.
    fn old_files(&self, files: Vec<PathBuf>, extension: &str, now: DateTimeUtc) -> Vec<(LocalsKey, PathBuf)> {
        let age = UNUSED_LOCALS_AGE_DAYS * 86_400 * TICKS_PER_SECOND;
        files
            .into_iter()
            .filter_map(|path| {
                let key = key_of_file(&path, extension)?;
                let written = self.file_system.get_file_stat(&path)?.last_write_utc;
                // `MIN` stands for a time that could not be read.
                let is_old = written != DateTimeUtc::MIN && now.ticks().saturating_sub(written.ticks()) > age;
                (is_old && !self.is_link(&path)).then_some((key, path))
            })
            .collect()
    }

    fn delete_unnamed(&self, old: &[(LocalsKey, PathBuf)], named: &HashSet<LocalsKey>) -> usize {
        let unused = old.iter().filter(|(key, _)| !named.contains(key));
        unused
            .take(MAX_REMOVED_PER_RUN)
            .filter(|(_, path)| self.file_system.delete(path).is_ok())
            .count()
    }

    /// The pictures the files that are there now name; `None` when that cannot be told of each of them. `read` holds
    /// what was read before.
    fn named_by_files(&self, read: &HashMap<LocalsKey, Vec<LocalsKey>>) -> Option<HashSet<LocalsKey>> {
        let files = self.file_system.enumerate_files(&self.folder, "*.json").ok()?;
        let mut named = HashSet::new();
        for path in files {
            let Some(key) = key_of_file(&path, EXTENSION) else {
                continue;
            };
            match read.get(&key) {
                Some(blobs) => named.extend(blobs.iter().copied()),
                None => named.extend(blobs_of(&self.get(key).ok()?)),
            }
        }
        Some(named)
    }

    /// `path` itself is a symlink or junction (links above it do not count), or that cannot be told.
    fn is_link(&self, path: &Path) -> bool {
        let (Some(parent), Some(name)) = (path.parent(), path.file_name()) else {
            return true;
        };
        let real = self.file_system.resolve_real_path(path);
        let parent = self.file_system.resolve_real_path(parent);
        match (real, parent) {
            (Ok(real), Ok(parent)) => !eq_ignore_case(&real.to_string_lossy(), &parent.join(name).to_string_lossy()),
            _ => true,
        }
    }

    /// The content of `key`, checked against it.
    pub fn get(&self, key: LocalsKey) -> Result<Locals, GetError> {
        let bytes = self.bytes(key)?;
        Locals::decode(&bytes).map_err(|_| GetError::Unreadable)
    }

    fn holds(&self, key: LocalsKey) -> bool {
        self.bytes(key).is_ok()
    }

    /// The bytes of the file of `key`, only when they are the ones it names.
    fn bytes(&self, key: LocalsKey) -> Result<Vec<u8>, GetError> {
        let stream = match self.file_system.open_read_shared(&self.path(key), 64 * 1024) {
            Ok(stream) => stream,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Err(GetError::Missing),
            Err(error) => return Err(GetError::Io(error)),
        };
        let mut bytes = Vec::new();
        stream
            .take((MAX_LOCALS_BYTES as u64).saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(GetError::Io)?;
        if bytes.len() > MAX_LOCALS_BYTES || LocalsKey::of(&bytes) != key {
            return Err(GetError::Damaged);
        }
        Ok(bytes)
    }
}

/// The key in the name of a stored file of `extension`.
fn key_of_file(path: &Path, extension: &str) -> Option<LocalsKey> {
    let name = path.file_name()?.to_str()?;
    LocalsKey::parse(name.strip_suffix(extension)?.strip_suffix('.')?)
}

/// The pictures `locals` names, their keys written as those of the files here are.
fn blobs_of(locals: &Locals) -> Vec<LocalsKey> {
    locals
        .blobs()
        .filter_map(|(_, key, _)| LocalsKey::parse(&key.to_hex()))
        .collect()
}

fn load(blobs: &BlobStore, key: BlobKey, kind: BlobKind) -> Result<Arc<Blob>, GetError> {
    let blob = blobs.get(key).map_err(|error| match error {
        blob_store::GetError::Missing => GetError::Missing,
        blob_store::GetError::Damaged => GetError::Damaged,
        blob_store::GetError::Unreadable => GetError::Unreadable,
        blob_store::GetError::Io(error) => GetError::Io(error),
    })?;
    if blob.kind != kind {
        return Err(GetError::Unreadable);
    }
    Ok(Arc::new(blob))
}

/// Every text in `value` that is a key, wherever it stands: a reference this build does not know of counts too.
fn keys_in(value: &Value, keys: &mut HashSet<LocalsKey>) {
    match value {
        Value::String(text) => keys.extend(LocalsKey::parse(text)),
        Value::Array(items) => items.iter().for_each(|item| keys_in(item, keys)),
        Value::Object(fields) => fields.values().for_each(|item| keys_in(item, keys)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}
