//! The sidecar writer on the real disk: `ReplaceFileW` keeps the NTFS metadata of the old sidecar (R2). Rust-only.
//! Works inside its own `TempRoot` only; `icacls` adds an entry to a file it created there.
#![cfg(windows)]

use std::fs::{self, File, OpenOptions};
use std::os::windows::fs::{FileTimesExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use pr_core::abstractions::SystemClock;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::metadata::{BackupStore, LabelNames, Rating, SidecarError, SidecarWriter, WriteOutcome, XmpChange, read};
use pr_platform_win::file_replacer::WindowsFileReplacer;
use pr_test_support::TempRoot;

fn writer(root: &TempRoot) -> SidecarWriter {
    let file_system = Arc::new(PhysicalFileSystem);
    let backups = BackupStore::new(file_system.clone(), root.join("backup"), 1 << 20);
    SidecarWriter::new(
        file_system,
        Arc::new(WindowsFileReplacer),
        Arc::new(SystemClock),
        backups,
    )
}

fn write(root: &TempRoot, image: &Path, sidecar: &Path, stars: u8) -> Result<WriteOutcome, SidecarError> {
    let change = XmpChange::Rating(Rating::new(stars).unwrap());
    writer(root).write(image, sidecar, &change, &LabelNames::default())
}

fn rating(path: &Path) -> u8 {
    let bytes = fs::read(path).unwrap();
    read(&bytes, &LabelNames::default()).unwrap().rating.unwrap().stars()
}

fn names(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = fs::read_dir(folder)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

fn stream(path: &Path) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(":note");
    PathBuf::from(name)
}

fn access_list(path: &Path) -> String {
    let output = Command::new("icacls").arg(path).output().unwrap();
    assert!(output.status.success());
    String::from_utf8_lossy(&output.stdout).into_owned()
}

/// `(folder of the photo, photo, sidecar)` with a sidecar made by the writer.
fn photo(root: &TempRoot, folder: PathBuf) -> (PathBuf, PathBuf, PathBuf) {
    fs::create_dir_all(&folder).unwrap();
    let image = folder.join("a.cr3");
    fs::write(&image, b"raw").unwrap();
    let sidecar = folder.join("A.XMP");
    assert_eq!(write(root, &image, &sidecar, 1).unwrap(), WriteOutcome::Created);
    (folder, image, sidecar)
}

#[test]
#[ignore = "native: NTFS streams, ACL and creation time on a real disk"]
fn update_keeps_streams_access_list_creation_time_and_name() {
    let root = TempRoot::new("replace-metadata");
    let (folder, image, sidecar) = photo(&root, root.join("photos"));
    fs::write(stream(&sidecar), b"kept").unwrap();
    let created = SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000);
    let file = OpenOptions::new().write(true).open(&sidecar).unwrap();
    file.set_times(fs::FileTimes::new().set_created(created)).unwrap();
    drop(file);
    let granted = Command::new("icacls")
        .arg(&sidecar)
        .args(["/grant", "*S-1-1-0:(R)"])
        .output()
        .unwrap();
    assert!(granted.status.success());
    let access = access_list(&sidecar);

    // Another letter case in the request: the name on disk stays.
    let updated = write(&root, &image, &folder.join("a.xmp"), 4).unwrap();

    assert_eq!(updated, WriteOutcome::Updated);
    assert_eq!(rating(&sidecar), 4);
    assert_eq!(fs::read(stream(&sidecar)).unwrap(), b"kept");
    assert_eq!(fs::metadata(&sidecar).unwrap().created().unwrap(), created);
    assert_eq!(access_list(&sidecar), access);
    assert_eq!(names(&folder), ["A.XMP", "a.cr3"]);
}

#[test]
#[ignore = "native: a real read-only file and a real sharing violation"]
fn a_read_only_or_held_sidecar_stays_as_it_is() {
    let root = TempRoot::new("replace-refused");
    let (folder, image, sidecar) = photo(&root, root.join("photos"));
    let old = fs::read(&sidecar).unwrap();

    let mut permissions = fs::metadata(&sidecar).unwrap().permissions();
    permissions.set_readonly(true);
    fs::set_permissions(&sidecar, permissions.clone()).unwrap();
    let refused = write(&root, &image, &sidecar, 4);
    assert!(matches!(refused, Err(SidecarError::ReadOnly)), "{refused:?}");
    // Only a file in this test's own temp folder is made writable again.
    #[allow(clippy::permissions_set_readonly_false)]
    permissions.set_readonly(false);
    fs::set_permissions(&sidecar, permissions).unwrap();

    // Shares reading and writing but not renaming, as some editors do.
    let held: File = OpenOptions::new().read(true).share_mode(0x3).open(&sidecar).unwrap();
    let refused = write(&root, &image, &sidecar, 4);
    assert!(matches!(refused, Err(SidecarError::Io(_))), "{refused:?}");
    drop(held);

    assert_eq!(fs::read(&sidecar).unwrap(), old);
    assert_eq!(names(&folder), ["A.XMP", "a.cr3"]);
}

#[test]
#[ignore = "native: a real path longer than 260 characters"]
fn update_works_on_a_long_path() {
    let root = TempRoot::new("replace-long");
    let folder = root.join("p".repeat(120)).join("q".repeat(120));
    let (folder, image, sidecar) = photo(&root, folder);

    assert_eq!(write(&root, &image, &sidecar, 5).unwrap(), WriteOutcome::Updated);
    assert_eq!(rating(&sidecar), 5);
    assert_eq!(names(&folder), ["A.XMP", "a.cr3"]);
}
