//! Rust-only (P-473): the cleanup of a failed Copy (group and single) removes only files the copy proved to be its
//! own. A file that another program puts over a copy before the service first looks at it can have the same size and
//! time, so only the identity from the copy tells it apart. The fake disk plays the part of that identity.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use pr_core::abstractions::{AppendStream, CopyCreationProof, FileIdentity, FileStat, FileSystem, ReadSeek};
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::service::FileActionService;
use pr_core::file_actions::types::CaptureGroupActionResult;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::model::{FileOperationType, JournalState};
use pr_core::sync::CancelToken;
use pr_test_support::{FakeClock, FakeFileSystem, TempRoot};

use crate::common_file_actions::{LAST_WRITE_TICKS, ScenarioBin, fixture_paths, group, single, stamp};

const JPEG: &str = r"C:\photos\IMG_0001.JPG";
const RAW: &str = r"C:\photos\IMG_0001.CR3";
const JPEG_COPY: &str = r"C:\photos\sel\IMG_0001.JPG";
const RAW_COPY: &str = r"C:\photos\sel\IMG_0001.CR3";

/// What happens to a copy right after it is made, before the service stats it.
#[derive(Clone, Copy)]
enum After {
    /// Another program puts its own file there, with the source's time.
    Replaced(usize),
    /// The copy itself is cut short.
    Truncated(usize),
    /// Another program overwrites the copy in place: same identity, a later time.
    Rewritten(usize),
}

struct IdentityFs {
    disk: Arc<FakeFileSystem>,
    identities: Mutex<HashMap<PathBuf, FileIdentity>>,
    next: AtomicU64,
    /// Destination whose copy fails without creating anything.
    refused: Option<&'static str>,
    after: Option<(&'static str, After)>,
}

impl IdentityFs {
    fn new(refused: Option<&'static str>, after: Option<(&'static str, After)>) -> Self {
        let disk = Arc::new(FakeFileSystem::new());
        disk.add_dir(r"C:\data");
        disk.add_file_at(JPEG, &[b'j'; 40], stamp(LAST_WRITE_TICKS));
        disk.add_file_at(RAW, &[b'r'; 60], stamp(LAST_WRITE_TICKS));
        Self {
            disk,
            identities: Mutex::new(HashMap::new()),
            next: AtomicU64::new(1),
            refused,
            after,
        }
    }

    fn give_identity(&self, path: &Path) -> FileIdentity {
        let identity = FileIdentity {
            volume: 1,
            index: self.next.fetch_add(1, Ordering::SeqCst),
        };
        self.identities
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .insert(path.to_path_buf(), identity);
        identity
    }
}

impl FileSystem for IdentityFs {
    fn file_exists(&self, path: &Path) -> bool {
        self.disk.file_exists(path)
    }
    fn directory_exists(&self, path: &Path) -> bool {
        self.disk.directory_exists(path)
    }
    fn get_file_stat(&self, path: &Path) -> Option<FileStat> {
        self.disk.get_file_stat(path)
    }
    fn try_get_file_stat(&self, path: &Path) -> io::Result<Option<FileStat>> {
        self.disk.try_get_file_stat(path)
    }
    fn move_file(&self, source: &Path, destination: &Path) -> io::Result<()> {
        self.disk.move_file(source, destination)
    }
    fn copy_file(&self, source: &Path, destination: &Path) -> io::Result<()> {
        self.disk.copy_file(source, destination)
    }

    fn try_copy_new_with_proof(
        &self,
        source: &Path,
        destination: &Path,
        proof: &CopyCreationProof,
    ) -> io::Result<bool> {
        if self.refused.is_some_and(|refused| destination == Path::new(refused)) {
            return Err(io::Error::other("copy failed"));
        }
        self.disk.copy_file(source, destination)?;
        proof.mark_created();
        proof.record_identity(self.give_identity(destination));
        if let Some((target, after)) = self.after
            && destination == Path::new(target)
        {
            match after {
                After::Replaced(length) => {
                    self.disk
                        .add_file_at(destination, &vec![b'f'; length], stamp(LAST_WRITE_TICKS));
                    self.give_identity(destination);
                }
                After::Truncated(length) => {
                    self.disk
                        .add_file_at(destination, &vec![b'j'; length], stamp(LAST_WRITE_TICKS));
                }
                After::Rewritten(length) => {
                    // Three seconds later: outside the two-second tolerance.
                    self.disk
                        .add_file_at(destination, &vec![b'f'; length], stamp(LAST_WRITE_TICKS + 30_000_000));
                }
            }
        }
        Ok(true)
    }

    fn delete(&self, path: &Path) -> io::Result<()> {
        self.disk.delete(path)
    }

    fn delete_created_copy(&self, path: &Path, identity: Option<FileIdentity>, _: &FileStat) -> io::Result<bool> {
        let current = self
            .identities
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(path)
            .copied();
        if identity.is_none() || identity != current {
            return Ok(false);
        }
        self.disk.delete(path).map(|()| true)
    }

    fn open_read_shared(&self, path: &Path, buffer_size: usize) -> io::Result<Box<dyn ReadSeek>> {
        self.disk.open_read_shared(path, buffer_size)
    }
    fn open_append(&self, path: &Path, durable: bool) -> io::Result<Box<dyn AppendStream>> {
        self.disk.open_append(path, durable)
    }
    fn write_all_text_atomic(&self, path: &Path, text: &str, durable: bool) -> io::Result<()> {
        self.disk.write_all_text_atomic(path, text, durable)
    }
    fn read_all_text(&self, path: &Path) -> io::Result<String> {
        self.disk.read_all_text(path)
    }
    fn enumerate_files(&self, directory: &Path, pattern: &str) -> io::Result<Vec<PathBuf>> {
        self.disk.enumerate_files(directory, pattern)
    }
    fn enumerate_directories(&self, directory: &Path) -> io::Result<Vec<PathBuf>> {
        self.disk.enumerate_directories(directory)
    }
    fn create_directory(&self, path: &Path) -> io::Result<()> {
        self.disk.create_directory(path)
    }
}

fn service(fs: &Arc<IdentityFs>) -> (FileActionService, Arc<OperationJournal>) {
    let clock = Arc::new(FakeClock::new());
    let journal = Arc::new(OperationJournal::new(&fixture_paths(), fs.clone(), clock.clone()));
    let bin = Arc::new(ScenarioBin::new(fs.disk.clone()));
    (FileActionService::new(journal.clone(), fs.clone(), clock, bin), journal)
}

fn last_state(journal: &OperationJournal) -> Option<JournalState> {
    let mut last = None;
    journal
        .read_entries(&mut |entry| last = Some(entry.state))
        .expect("read journal");
    last
}

/// Copies the pair and returns the result with the last journal state.
fn copy_pair(fs: &Arc<IdentityFs>) -> (CaptureGroupActionResult, Option<JournalState>) {
    let (service, journal) = service(fs);
    let request = group(JPEG, RAW, None, FileOperationType::Copy, Some("sel"));
    let result = service.execute_group(&request, &CancelToken::none());
    (result, last_state(&journal))
}

/// Copies the JPEG alone (the single-file path) and returns whether it succeeded, with the last journal state.
fn copy_one(fs: &Arc<IdentityFs>) -> (bool, Option<JournalState>) {
    let (service, journal) = service(fs);
    let request = single(JPEG, FileOperationType::Copy, Some("sel"));
    let result = service.execute(&request, &CancelToken::none());
    (result.succeeded, last_state(&journal))
}

#[test]
fn group_copy_rollback_removes_the_copy_it_can_prove_is_its_own() {
    let fs = Arc::new(IdentityFs::new(Some(RAW_COPY), None));
    let (result, state) = copy_pair(&fs);
    assert!(!result.succeeded);
    assert_eq!(fs.disk.file_content(JPEG_COPY), None);
    assert_eq!(state, Some(JournalState::Dismissed));
}

#[test]
fn group_copy_rollback_keeps_a_file_that_replaced_a_copy_with_the_same_size_and_time() {
    let fs = Arc::new(IdentityFs::new(Some(RAW_COPY), Some((JPEG_COPY, After::Replaced(40)))));
    let (result, state) = copy_pair(&fs);
    assert!(!result.succeeded);
    assert_eq!(fs.disk.file_content(JPEG_COPY), Some(vec![b'f'; 40]));
    assert_eq!(state, Some(JournalState::Failed), "a kept file stays for Recovery");
}

#[test]
fn group_copy_rollback_keeps_a_file_that_replaced_the_in_flight_copy() {
    // Shorter than the source: the size check fails on this member, with the foreign file's own stat recorded.
    let fs = Arc::new(IdentityFs::new(None, Some((RAW_COPY, After::Replaced(10)))));
    let (result, state) = copy_pair(&fs);
    assert!(!result.succeeded);
    assert_eq!(fs.disk.file_content(RAW_COPY), Some(vec![b'f'; 10]));
    assert_eq!(fs.disk.file_content(JPEG_COPY), None, "the proven copy still goes");
    assert_eq!(state, Some(JournalState::Failed));
}

#[test]
fn group_copy_rollback_removes_its_own_short_in_flight_copy() {
    let fs = Arc::new(IdentityFs::new(None, Some((RAW_COPY, After::Truncated(10)))));
    let (result, state) = copy_pair(&fs);
    assert!(!result.succeeded);
    assert_eq!(fs.disk.file_content(RAW_COPY), None);
    assert_eq!(fs.disk.file_content(JPEG_COPY), None);
    assert_eq!(state, Some(JournalState::Dismissed));
}

#[test]
fn group_copy_rollback_keeps_a_copy_overwritten_in_place() {
    let fs = Arc::new(IdentityFs::new(Some(RAW_COPY), Some((JPEG_COPY, After::Rewritten(40)))));
    let (result, state) = copy_pair(&fs);
    assert!(!result.succeeded);
    assert_eq!(fs.disk.file_content(JPEG_COPY), Some(vec![b'f'; 40]));
    assert_eq!(state, Some(JournalState::Failed));
}

#[test]
fn group_copy_rollback_keeps_an_in_flight_copy_overwritten_in_place() {
    let fs = Arc::new(IdentityFs::new(None, Some((RAW_COPY, After::Rewritten(10)))));
    let (result, state) = copy_pair(&fs);
    assert!(!result.succeeded);
    assert_eq!(fs.disk.file_content(RAW_COPY), Some(vec![b'f'; 10]));
    assert_eq!(state, Some(JournalState::Failed));
}

#[test]
fn single_copy_cleanup_keeps_a_file_that_replaced_the_copy() {
    let fs = Arc::new(IdentityFs::new(None, Some((JPEG_COPY, After::Replaced(10)))));
    let (succeeded, state) = copy_one(&fs);
    assert!(!succeeded);
    assert_eq!(fs.disk.file_content(JPEG_COPY), Some(vec![b'f'; 10]));
    assert_eq!(state, Some(JournalState::Failed));
}

#[test]
fn single_copy_cleanup_keeps_a_copy_overwritten_in_place() {
    let fs = Arc::new(IdentityFs::new(None, Some((JPEG_COPY, After::Rewritten(10)))));
    let (succeeded, state) = copy_one(&fs);
    assert!(!succeeded);
    assert_eq!(fs.disk.file_content(JPEG_COPY), Some(vec![b'f'; 10]));
    assert_eq!(state, Some(JournalState::Failed));
}

#[test]
fn single_copy_cleanup_removes_its_own_short_copy() {
    let fs = Arc::new(IdentityFs::new(None, Some((JPEG_COPY, After::Truncated(10)))));
    let (succeeded, state) = copy_one(&fs);
    assert!(!succeeded);
    assert_eq!(fs.disk.file_content(JPEG_COPY), None);
    assert_eq!(state, Some(JournalState::Failed));
}

/// As [`copy_one`] through `execute_copy_as`, the copy under a chosen name.
fn copy_as(fs: &Arc<IdentityFs>, name: &str) -> (bool, Option<JournalState>) {
    let (service, journal) = service(fs);
    let result = service.execute_copy_as(JPEG, r"C:\photos\sel", name, &CancelToken::none());
    (result.succeeded, last_state(&journal))
}

#[test]
fn copy_as_cleanup_removes_its_own_short_copy() {
    let target = r"C:\photos\sel\holiday.jpg";
    let fs = Arc::new(IdentityFs::new(None, Some((target, After::Truncated(10)))));
    let (succeeded, state) = copy_as(&fs, "holiday.jpg");
    assert!(!succeeded);
    assert_eq!(fs.disk.file_content(target), None);
    assert_eq!(fs.disk.file_content(JPEG), Some(vec![b'j'; 40]));
    assert_eq!(state, Some(JournalState::Failed));
}

#[test]
fn copy_as_cleanup_keeps_a_file_that_replaced_the_copy() {
    let target = r"C:\photos\sel\holiday.jpg";
    let fs = Arc::new(IdentityFs::new(None, Some((target, After::Replaced(10)))));
    let (succeeded, state) = copy_as(&fs, "holiday.jpg");
    assert!(!succeeded);
    assert_eq!(fs.disk.file_content(target), Some(vec![b'f'; 10]));
    assert_eq!(state, Some(JournalState::Failed));
}

// Nothing in this binary installs an owned copy, so the real file system can prove no copy.
#[test]
fn physical_file_system_keeps_a_copy_it_cannot_prove() {
    let root = TempRoot::new("copy-unproven");
    let path = root.join("a.jpg");
    std::fs::write(&path, b"photo").expect("write");
    let stat = PhysicalFileSystem.get_file_stat(&path).expect("stat");
    let identity = FileIdentity { volume: 1, index: 1 };
    for identity in [None, Some(identity)] {
        let removed = PhysicalFileSystem.delete_created_copy(&path, identity, &stat);
        assert!(!removed.expect("answer"));
    }
    assert!(path.exists());
}
