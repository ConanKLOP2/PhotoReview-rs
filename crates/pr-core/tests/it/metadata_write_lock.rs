//! The lock that the writers of the app and of the MCP server take around one write. Rust-only, no C# counterpart.
//! Windows only: nothing excludes a second holder elsewhere.
#![cfg(windows)]

use std::collections::BTreeSet;
use std::fs::{File, OpenOptions};
use std::os::windows::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use pr_core::abstractions::{FileSystem, SystemClock};
use pr_core::app_paths::AppPaths;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::metadata::{
    BackupStore, KeywordEdit, LabelNames, SettingsExpected, SidecarError, SidecarWriter, WriteOutcome, XmpChange,
    XmpMetadata, read,
};
use pr_core::settings::metadata_settings::MIN_BACKUP_CAP_BYTES;
use pr_test_support::{FakeFileSystem, TempRoot};

use crate::metadata_writer::FakeReplacer;

const IMAGE: &str = r"C:\photos\a.cr3";
const SIDECAR: &str = r"C:\photos\a.xmp";
const BACKUPS: &str = r"C:\data\xmp-backup";

fn disk() -> Arc<FakeFileSystem> {
    let disk = Arc::new(FakeFileSystem::new());
    disk.add_file(IMAGE, b"raw");
    disk.add_dir(r"C:\data");
    disk
}

fn replacer(disk: &Arc<FakeFileSystem>) -> Arc<FakeReplacer> {
    Arc::new(FakeReplacer {
        disk: Arc::clone(disk),
        ..Default::default()
    })
}

/// A writer value of its own, as another process has: only the disk and the lock file are shared.
fn writer(disk: &Arc<FakeFileSystem>, replacer: Arc<FakeReplacer>, lock: &Path) -> SidecarWriter {
    let backups = BackupStore::new(disk.clone(), PathBuf::from(BACKUPS), MIN_BACKUP_CAP_BYTES);
    SidecarWriter::new(disk.clone(), replacer, Arc::new(SystemClock), backups).with_lock(lock.to_path_buf())
}

fn add(writer: &SidecarWriter, word: &str) -> Result<WriteOutcome, SidecarError> {
    let change = XmpChange::Keywords(KeywordEdit::adding(vec![word.to_owned()]));
    writer.write(Path::new(IMAGE), Path::new(SIDECAR), &change, &LabelNames::default())
}

fn words(disk: &FakeFileSystem) -> BTreeSet<String> {
    let bytes = disk.file_content(SIDECAR).expect("sidecar");
    let values = read(&bytes, &LabelNames::default()).expect("a whole document");
    values.keywords.iter().cloned().collect()
}

/// What another process holding the lock looks like.
fn hold(lock: &Path) -> File {
    OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .open(lock)
        .expect("the lock")
}

/// B's swap meets a write of A, and so does B's put-back: without the lock, the put-back takes A's second save for a
/// newer file of another program and A's first one is gone, though both were reported as saved.
#[test]
fn a_writer_that_meets_another_one_in_the_swap_loses_no_saved_change() {
    let root = TempRoot::new("meta-lock-race");
    let lock = root.join("metadata-write.lock");
    let disk = disk();
    add(&writer(&disk, replacer(&disk), &lock), "start").expect("a sidecar");

    let reports: Arc<Mutex<Vec<(&str, bool)>>> = Arc::default();
    let b_replacer = replacer(&disk);
    let mut pending = ["a1", "a2"].into_iter();
    let (a_disk, a_lock, a_reports) = (Arc::clone(&disk), lock.clone(), Arc::clone(&reports));
    *b_replacer.before.lock().expect("hook") = Some(Box::new(move |_: &FakeFileSystem| {
        let Some(word) = pending.next() else {
            return;
        };
        let a = writer(&a_disk, replacer(&a_disk), &a_lock).with_lock_wait(Duration::ZERO);
        let saved = match add(&a, word) {
            Ok(_) => true,
            Err(SidecarError::Changed) => false,
            Err(error) => panic!("{error}"),
        };
        a_reports.lock().expect("reports").push((word, saved));
    }));

    add(&writer(&disk, b_replacer, &lock), "b").expect("saved");

    let held = words(&disk);
    let reports = reports.lock().expect("reports").clone();
    for (word, saved) in &reports {
        assert!(!saved || held.contains(*word), "{word} {held:?}");
    }
    assert_eq!(reports, [("a1", false)]);
    assert_eq!(held, ["b", "start"].map(str::to_owned).into());
    // The lock is free again.
    add(&writer(&disk, replacer(&disk), &lock), "a1").expect("saved");
    assert_eq!(words(&disk), ["a1", "b", "start"].map(str::to_owned).into());
}

#[test]
fn three_writers_at_once_keep_every_saved_change() {
    let root = TempRoot::new("meta-lock-three");
    let lock = root.join("metadata-write.lock");
    let disk = disk();
    thread::scope(|scope| {
        for name in ["x", "y", "z"] {
            let (disk, lock) = (&disk, &lock);
            scope.spawn(move || {
                // Long enough for a slow machine: no write may give up here.
                let writer = writer(disk, replacer(disk), lock).with_lock_wait(Duration::from_secs(60));
                for n in 0..10 {
                    add(&writer, &format!("{name}{n}")).expect("saved");
                }
            });
        }
    });
    let expected: BTreeSet<String> = ["x", "y", "z"]
        .into_iter()
        .flat_map(|name| (0..10).map(move |n| format!("{name}{n}")))
        .collect();
    assert_eq!(words(&disk), expected);
}

#[test]
fn a_held_lock_is_a_retryable_error_and_nothing_is_written() {
    let root = TempRoot::new("meta-lock-held");
    let lock = root.join("metadata-write.lock");
    let disk = disk();
    disk.add_file(r"C:\photos\b.jpg", b"not a JPEG");
    let writer = writer(&disk, replacer(&disk), &lock).with_lock_wait(Duration::ZERO);
    add(&writer, "start").expect("a sidecar");
    let before = disk.file_content(SIDECAR);
    let files = disk.all_files();
    let change = XmpChange::Keywords(KeywordEdit::adding(vec!["more".to_owned()]));
    let names = LabelNames::default();

    let held = hold(&lock);
    assert!(matches!(add(&writer, "more"), Err(SidecarError::Changed)));
    let settings = writer.write_settings(
        Path::new(IMAGE),
        Path::new(SIDECAR),
        None,
        SettingsExpected::Anything,
        &names,
        &XmpMetadata::default(),
    );
    assert!(matches!(settings, Err(SidecarError::Changed)), "{settings:?}");
    let jpeg = writer.write_jpeg_replacing(Path::new(r"C:\photos\b.jpg"), &change, &names, None);
    assert!(matches!(jpeg, Err(SidecarError::Changed)), "{jpeg:?}");
    assert_eq!(disk.file_content(SIDECAR), before);
    assert_eq!(disk.all_files(), files);

    drop(held);
    assert_eq!(add(&writer, "more").expect("saved"), WriteOutcome::Updated);
}

#[test]
fn a_lock_file_that_cannot_be_opened_stops_the_write() {
    let root = TempRoot::new("meta-lock-folder");
    let lock = root.join("metadata-write.lock");
    std::fs::create_dir(&lock).expect("a folder in its place");
    let disk = disk();
    let writer = writer(&disk, replacer(&disk), &lock);
    assert!(matches!(add(&writer, "word"), Err(SidecarError::Io(_))));
    assert_eq!(disk.file_content(SIDECAR), None);
}

#[test]
fn the_lock_file_is_in_the_data_root_and_nothing_else_is_beside_the_photo() {
    let root = TempRoot::new("meta-lock-place");
    let paths = AppPaths::new(&root.join("local"), None, false);
    let photos = root.join("Photos");
    std::fs::create_dir_all(&photos).expect("folder");
    std::fs::write(photos.join("a.cr3"), b"raw").expect("photo");
    let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
    let backups = BackupStore::new(file_system.clone(), paths.xmp_backup_dir(), MIN_BACKUP_CAP_BYTES);
    // A new sidecar is moved into place, never swapped.
    let writer = SidecarWriter::new(
        file_system,
        Arc::new(FakeReplacer::default()),
        Arc::new(SystemClock),
        backups,
    )
    .with_lock(paths.metadata_write_lock_file());

    let change = XmpChange::Keywords(KeywordEdit::adding(vec!["word".to_owned()]));
    let outcome = writer.write(
        &photos.join("a.cr3"),
        &photos.join("a.xmp"),
        &change,
        &LabelNames::default(),
    );

    assert_eq!(outcome.expect("saved"), WriteOutcome::Created);
    assert!(paths.metadata_write_lock_file().is_file());
    let beside: BTreeSet<String> = std::fs::read_dir(&photos)
        .expect("folder")
        .map(|entry| entry.expect("entry").file_name().to_string_lossy().into_owned())
        .collect();
    assert_eq!(beside, ["a.cr3", "a.xmp"].map(str::to_owned).into());
}
