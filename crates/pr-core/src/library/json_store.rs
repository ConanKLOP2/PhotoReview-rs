//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, "Rust-only JSON stores"; ADR-D-2026-12-22): one JSON file
//! that several processes change, one per open folder.
//!
//! - every access takes the lock file `<name>.lock` (no sharing; closing the handle or ending the process releases
//!   it), retried for a bounded time;
//! - a change reloads the file, applies that one change and writes it with a durable atomic replace;
//! - a damaged file or a file of a newer version is read-only and never overwritten;
//! - a change that would make the file larger than it reads back is refused;
//! - unknown fields are kept: the caller gets the whole object and changes only what it knows.
//!
//! The typed accessors ([`JsonStore::read_typed`] and its siblings) follow the same rules without building a
//! [`Value`] tree, and write compact text. There the caller's type decides which unknown fields are kept.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::abstractions::{FileStat, FileSystem};

/// How long one access waits for another process to let go of the lock.
pub const DEFAULT_LOCK_WAIT: Duration = Duration::from_secs(2);
const LOCK_RETRY: Duration = Duration::from_millis(10);
/// How long a worker that takes a polled lock over and over stays away from it, so that another process gets a turn:
/// longer than one retry.
pub const LOCK_HANDOVER: Duration = Duration::from_millis(20);
const _: () = assert!(LOCK_HANDOVER.as_millis() > LOCK_RETRY.as_millis());
/// A larger file is not one of ours.
pub(crate) const MAX_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug)]
pub enum StoreError {
    /// Another process held the lock for the whole wait.
    Busy,
    /// Not a file of this store; it is left as it is.
    Damaged,
    /// Written by a newer version of the app; it is left as it is.
    Newer,
    /// The change would make a file that could not be read back; nothing is written.
    TooLarge,
    Io(io::Error),
}

impl fmt::Display for StoreError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Busy => f.write_str("another window kept the file locked"),
            Self::Damaged => f.write_str("the file is damaged and is left as it is"),
            Self::Newer => f.write_str("the file is from a newer version and is left as it is"),
            Self::TooLarge => f.write_str("the change would make the file too large and is not written"),
            Self::Io(error) => write!(f, "{error}"),
        }
    }
}

impl std::error::Error for StoreError {}

impl From<io::Error> for StoreError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

pub struct JsonStore {
    file_system: Arc<dyn FileSystem>,
    path: PathBuf,
    version: u64,
    lock_wait: Duration,
    max_bytes: u64,
}

impl fmt::Debug for JsonStore {
    /// `dyn FileSystem` has no `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("JsonStore")
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

impl JsonStore {
    /// `version`: the newest `version` field this build understands, and the one it writes.
    pub fn new(file_system: Arc<dyn FileSystem>, path: PathBuf, version: u64) -> Self {
        Self {
            file_system,
            path,
            version,
            lock_wait: DEFAULT_LOCK_WAIT,
            max_bytes: MAX_BYTES,
        }
    }

    /// Replaces the 16 MiB limit, for a store whose documents are larger.
    #[must_use]
    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_bytes = max_bytes;
        self
    }

    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.lock_wait = wait;
        self
    }

    /// Whether the file is there at all; takes no lock and creates nothing.
    pub fn exists(&self) -> bool {
        self.file_system.file_exists(&self.path)
    }

    /// Length and write time of the file, to tell whether it is the one read before; takes no lock.
    pub(super) fn stat(&self) -> Option<FileStat> {
        self.file_system.get_file_stat(&self.path)
    }

    /// The object of the file; empty when there is no file.
    pub fn read(&self) -> Result<Map<String, Value>, StoreError> {
        let _lock = self.lock()?;
        self.load()
    }

    /// Reload, apply `change`, and write when it returns `true`. An `Err` of `change` writes nothing.
    pub fn update(
        &self,
        change: impl FnOnce(&mut Map<String, Value>) -> Result<bool, StoreError>,
    ) -> Result<(), StoreError> {
        let _lock = self.lock()?;
        let mut fields = self.load()?;
        if !change(&mut fields)? {
            return Ok(());
        }
        fields.insert("version".into(), self.version.into());
        let text = serde_json::to_string_pretty(&Value::Object(fields)).map_err(io::Error::other)?;
        self.write(&text)
    }

    /// The document as `T`; `None` when there is no file.
    pub fn read_typed<T: DeserializeOwned>(&self) -> Result<Option<T>, StoreError> {
        let _lock = self.lock()?;
        self.load_typed()
    }

    /// Reload as `T` (its default when there is no file), apply `change`, and write when it returns `true`.
    /// A damaged or newer file is an error and stays as it is. `T` must not serialize a `version` field: the store
    /// writes it.
    pub fn update_typed<T: Serialize + DeserializeOwned + Default>(
        &self,
        change: impl FnOnce(&mut T) -> bool,
    ) -> Result<(), StoreError> {
        let _lock = self.lock()?;
        let mut document = self.load_typed::<T>()?.unwrap_or_default();
        if !change(&mut document) {
            return Ok(());
        }
        self.write_typed(&document)
    }

    /// As [`Self::update_typed`], but a damaged file counts as none and is written over; a newer one stays. For
    /// documents the user loses little with.
    pub fn update_or_replace_typed<T: Serialize + DeserializeOwned + Default>(
        &self,
        change: impl FnOnce(&mut T) -> bool,
    ) -> Result<(), StoreError> {
        let _lock = self.lock()?;
        let mut document = match self.load_typed::<T>() {
            Ok(document) => document.unwrap_or_default(),
            Err(StoreError::Damaged) => T::default(),
            Err(error) => return Err(error),
        };
        if !change(&mut document) {
            return Ok(());
        }
        self.write_typed(&document)
    }

    /// Write `value` over whatever is there, a damaged file included; a file of a newer version stays as it is.
    /// For documents that can be built again. `T` as in [`Self::update_typed`].
    pub fn replace_typed<T: Serialize>(&self, value: &T) -> Result<(), StoreError> {
        let _lock = self.lock()?;
        match self.bytes() {
            Ok(Some(bytes)) => {
                if let Err(StoreError::Newer) = self.check_head(without_bom(&bytes)) {
                    return Err(StoreError::Newer);
                }
            }
            Ok(None) | Err(StoreError::Damaged) => {}
            Err(error) => return Err(error),
        }
        self.write_typed(value)
    }

    /// Deletes the file when `unwanted` says so about what it holds now, read and deleted under one lock. `false`
    /// when it stays or there is none. A damaged or newer file is an error and stays.
    pub fn delete_typed_if<T: DeserializeOwned>(&self, unwanted: impl FnOnce(&T) -> bool) -> Result<bool, StoreError> {
        let _lock = self.lock()?;
        match self.load_typed::<T>()? {
            Some(document) if unwanted(&document) => {
                self.file_system.delete(&self.path)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    fn write_typed<T: Serialize>(&self, value: &T) -> Result<(), StoreError> {
        #[derive(Serialize)]
        struct Document<'a, B: Serialize> {
            version: u64,
            #[serde(flatten)]
            body: &'a B,
        }
        let document = Document {
            version: self.version,
            body: value,
        };
        let text = serde_json::to_string(&document).map_err(io::Error::other)?;
        self.write(&text)
    }

    fn write(&self, text: &str) -> Result<(), StoreError> {
        // Written larger, the file would read as damaged from then on.
        if text.len() as u64 > self.max_bytes {
            return Err(StoreError::TooLarge);
        }
        self.file_system.write_all_text_atomic(&self.path, text, true)?;
        Ok(())
    }

    /// The content of the file; `None` when there is none.
    fn bytes(&self) -> Result<Option<Vec<u8>>, StoreError> {
        let stream = match self.file_system.open_read_shared(&self.path, 64 * 1024) {
            Ok(stream) => stream,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        stream.take(self.max_bytes.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > self.max_bytes {
            return Err(StoreError::Damaged);
        }
        Ok(Some(bytes))
    }

    /// The version alone, so that a newer file is told from a damaged one whatever its shape.
    fn check_head(&self, text: &[u8]) -> Result<(), StoreError> {
        #[derive(Deserialize)]
        struct Head {
            version: u64,
        }
        // serde would also take an array for a struct.
        if text.iter().find(|byte| !byte.is_ascii_whitespace()) != Some(&b'{') {
            return Err(StoreError::Damaged);
        }
        match serde_json::from_slice::<Head>(text) {
            Ok(head) if head.version <= self.version => Ok(()),
            Ok(_) => Err(StoreError::Newer),
            Err(_) => Err(StoreError::Damaged),
        }
    }

    fn load_typed<T: DeserializeOwned>(&self) -> Result<Option<T>, StoreError> {
        let Some(bytes) = self.bytes()? else {
            return Ok(None);
        };
        let text = without_bom(&bytes);
        self.check_head(text)?;
        serde_json::from_slice(text).map(Some).map_err(|_| StoreError::Damaged)
    }

    fn load(&self) -> Result<Map<String, Value>, StoreError> {
        let Some(bytes) = self.bytes()? else {
            return Ok(Map::new());
        };
        // Strict UTF-8: a lossy read would write mangled paths back.
        let Ok(Value::Object(fields)) = serde_json::from_slice(without_bom(&bytes)) else {
            return Err(StoreError::Damaged);
        };
        match fields.get("version").map(Value::as_u64) {
            Some(Some(version)) if version <= self.version => Ok(fields),
            Some(Some(_)) => Err(StoreError::Newer),
            _ => Err(StoreError::Damaged),
        }
    }

    pub(super) fn lock(&self) -> Result<File, StoreError> {
        let mut name = self.path.clone().into_os_string();
        name.push(".lock");
        lock_file(self.file_system.as_ref(), Path::new(&name), self.lock_wait)?.ok_or(StoreError::Busy)
    }
}

/// The lock file `path`, held until the returned handle is closed or the process ends. `None`: someone else held it for
/// all of `wait`. A file that cannot be created or opened is an error.
pub(crate) fn lock_file(file_system: &dyn FileSystem, path: &Path, wait: Duration) -> io::Result<Option<File>> {
    if let Some(folder) = path.parent().filter(|folder| !folder.as_os_str().is_empty()) {
        file_system.create_directory(folder)?;
    }
    let started = Instant::now();
    loop {
        match open_exclusive(path) {
            Ok(file) => return Ok(Some(file)),
            Err(error) if is_sharing_violation(&error) => {
                if started.elapsed() >= wait {
                    return Ok(None);
                }
                thread::sleep(LOCK_RETRY);
            }
            Err(error) => return Err(error),
        }
    }
}

fn without_bom(bytes: &[u8]) -> &[u8] {
    bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes)
}

/// `std::fs::File::lock` needs Rust 1.89, above the declared `rust-version`; a handle that shares nothing does it.
fn open_exclusive(path: &Path) -> io::Result<File> {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(0);
    }
    options.open(path)
}

/// `ERROR_SHARING_VIOLATION`.
fn is_sharing_violation(error: &io::Error) -> bool {
    cfg!(windows) && error.raw_os_error() == Some(32)
}
