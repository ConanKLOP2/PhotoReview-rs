//! Rust-only, no C# counterpart: the [`Locals`] of the edited photos, one file per content in `edit-locals`, named by
//! the SHA-256 of its bytes (the format is described in [`local`](super::local)).
//!
//! A file is never changed, only written whole: two windows that save the same content write the same bytes, so writing
//! needs no lock. Every saved change of a brush leaves a file behind; [`LocalStore::remove_unused`] takes away those that
//! `edits.json` no longer names. It does so under the lock of that file, so a writer of a reference has to call
//! [`LocalStore::restore`] under the same lock ([`EditStore::save_with_check`]).

use std::collections::HashSet;
use std::fmt::{self, Write as _};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use serde_json::Value;

use super::local::{EncodeError, Locals, MAX_LOCALS_BYTES};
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

    /// Removes files that `edits` names nowhere: not in its entries, their backups, its versions or any other value.
    /// Only files with the name of a key, written more than [`UNUSED_LOCALS_AGE_DAYS`] before `now`, that are no link and
    /// are not in a linked folder, at most [`MAX_REMOVED_PER_RUN`] of them; the lock of `edits` is held from reading it to
    /// the last removal. Without `edits.json`, or with one that is damaged or from a newer version, nothing is removed.
    /// Returns how many files were removed. It reads files: call it on a worker only.
    pub fn remove_unused(&self, edits: &EditStore, now: DateTimeUtc) -> Result<usize, StoreError> {
        if !edits.store.exists() || self.is_link(&self.folder) {
            return Ok(0);
        }
        let files = match self.file_system.enumerate_files(&self.folder, "*.json") {
            Ok(files) => files,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(0),
            Err(error) => return Err(error.into()),
        };
        let age = UNUSED_LOCALS_AGE_DAYS * 86_400 * TICKS_PER_SECOND;
        // Listed and aged before the lock: other windows wait for it only as long as the removal takes.
        let old: Vec<(LocalsKey, PathBuf)> = files
            .into_iter()
            .filter_map(|path| {
                let name = path.file_name()?.to_str()?;
                let key = LocalsKey::parse(name.strip_suffix(EXTENSION)?.strip_suffix('.')?)?;
                let written = self.file_system.get_file_stat(&path)?.last_write_utc;
                // `MIN` stands for a time that could not be read.
                let is_old = written != DateTimeUtc::MIN && now.ticks().saturating_sub(written.ticks()) > age;
                (is_old && !self.is_link(&path)).then_some((key, path))
            })
            .collect();
        if old.is_empty() {
            return Ok(0);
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
            let unused = old.iter().filter(|(key, _)| !named.contains(key));
            for (_, path) in unused.take(MAX_REMOVED_PER_RUN) {
                if self.file_system.delete(path).is_ok() {
                    removed += 1;
                }
            }
            Ok(false)
        })?;
        Ok(removed)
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

/// Every text in `value` that is a key, wherever it stands: a reference this build does not know of counts too.
fn keys_in(value: &Value, keys: &mut HashSet<LocalsKey>) {
    match value {
        Value::String(text) => keys.extend(LocalsKey::parse(text)),
        Value::Array(items) => items.iter().for_each(|item| keys_in(item, keys)),
        Value::Object(fields) => fields.values().for_each(|item| keys_in(item, keys)),
        Value::Null | Value::Bool(_) | Value::Number(_) => {}
    }
}
