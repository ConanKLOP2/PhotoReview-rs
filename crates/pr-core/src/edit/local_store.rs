//! Rust-only, no C# counterpart: the [`Locals`] of the edited photos, one file per content in `edit-locals`, named by
//! the SHA-256 of its bytes (the format is described in [`local`](super::local)).
//!
//! A file is never changed, only written whole: two windows that save the same content write the same bytes, so no lock
//! is needed. Nothing is removed here.

use std::fmt::{self, Write as _};
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;

use super::local::{EncodeError, Locals, MAX_LOCALS_BYTES};
use crate::abstractions::FileSystem;
use crate::session::store::sha256;

const EXTENSION: &str = "json";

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
