//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, "Rust-only JSON stores"; ADR-D-2026-12-22): one JSON file
//! that several processes change, one per open folder.
//!
//! - every access takes the lock file `<name>.lock` (no sharing; closing the handle or ending the process releases
//!   it), retried for a bounded time;
//! - a change reloads the file, applies that one change and writes it with a durable atomic replace;
//! - a damaged file or a file of a newer version is read-only and never overwritten;
//! - a change that would make the file larger than it reads back is refused;
//! - unknown fields are kept: the caller gets the whole object and changes only what it knows.

use std::fmt;
use std::fs::{File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Map, Value};

use crate::abstractions::FileSystem;

/// How long one access waits for another process to let go of the lock.
pub const DEFAULT_LOCK_WAIT: Duration = Duration::from_secs(2);
const LOCK_RETRY: Duration = Duration::from_millis(10);
/// A larger file is not one of ours.
const MAX_BYTES: u64 = 16 * 1024 * 1024;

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
        }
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
        // Written larger, the file would read as damaged from then on.
        if text.len() as u64 > MAX_BYTES {
            return Err(StoreError::TooLarge);
        }
        self.file_system.write_all_text_atomic(&self.path, &text, true)?;
        Ok(())
    }

    fn load(&self) -> Result<Map<String, Value>, StoreError> {
        let stream = match self.file_system.open_read_shared(&self.path, 64 * 1024) {
            Ok(stream) => stream,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Map::new()),
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        stream.take(MAX_BYTES + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(StoreError::Damaged);
        }
        let text = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(&bytes);
        // Strict UTF-8: a lossy read would write mangled paths back.
        let Ok(Value::Object(fields)) = serde_json::from_slice(text) else {
            return Err(StoreError::Damaged);
        };
        match fields.get("version").map(Value::as_u64) {
            Some(Some(version)) if version <= self.version => Ok(fields),
            Some(Some(_)) => Err(StoreError::Newer),
            _ => Err(StoreError::Damaged),
        }
    }

    fn lock(&self) -> Result<File, StoreError> {
        let mut name = self.path.clone().into_os_string();
        name.push(".lock");
        if let Some(folder) = self.path.parent().filter(|folder| !folder.as_os_str().is_empty()) {
            self.file_system.create_directory(folder)?;
        }
        let started = Instant::now();
        loop {
            match open_exclusive(Path::new(&name)) {
                Ok(file) => return Ok(file),
                Err(error) if is_sharing_violation(&error) => {
                    if started.elapsed() >= self.lock_wait {
                        return Err(StoreError::Busy);
                    }
                    thread::sleep(LOCK_RETRY);
                }
                Err(error) => return Err(error.into()),
            }
        }
    }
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
