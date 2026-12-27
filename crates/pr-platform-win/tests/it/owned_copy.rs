//! Rust-only (P-473): the owned copy and its verified removal on real files in temp folders.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use pr_core::abstractions::{Clock, CopyCreationProof, FileIdentity, FileStat, FileSystem};
use pr_core::app_paths::AppPaths;
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::service::FileActionService;
use pr_core::file_actions::types::FileActionRequest;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::model::FileOperationType;
use pr_core::sync::CancelToken;
use pr_platform_win::owned_copy;
use pr_test_support::{FakeClock, FakeFileSystem, FakeRecycleBin, TempRoot};

/// Copies `source` and returns what a rollback would hold about the copy.
fn copy(source: &Path, destination: &Path) -> (FileIdentity, FileStat) {
    owned_copy::install();
    let proof = CopyCreationProof::new();
    assert!(
        PhysicalFileSystem
            .try_copy_new_with_proof(source, destination, &proof)
            .expect("copy")
    );
    assert!(proof.destination_created());
    let stat = PhysicalFileSystem.get_file_stat(destination).expect("stat");
    (proof.identity().expect("identity from the copy's handle"), stat)
}

fn remove(path: &Path, identity: FileIdentity, created: &FileStat) -> bool {
    PhysicalFileSystem
        .delete_created_copy(path, Some(identity), created)
        .expect("removal")
}

#[test]
fn delete_created_copy_removes_its_own_copy_and_accepts_a_missing_one() {
    let root = TempRoot::new("owned-copy");
    let source = root.join("a.jpg");
    for content in [&b""[..], b"photo"] {
        fs::write(&source, content).expect("write");
        let destination = root.join("copy.jpg");
        let (identity, created) = copy(&source, &destination);
        assert!(remove(&destination, identity, &created));
        assert!(!destination.exists());
        assert!(remove(&destination, identity, &created), "already gone");
    }
}

#[test]
fn delete_created_copy_keeps_a_replacement_with_the_same_size_and_time() {
    let root = TempRoot::new("owned-copy-replaced");
    let source = root.join("a.jpg");
    fs::write(&source, b"photo").expect("write");
    let destination = root.join("copy.jpg");
    let (identity, created) = copy(&source, &destination);
    // Made while the copy still exists, so it cannot have the copy's identity.
    let other = root.join("other.jpg");
    fs::write(&other, b"other").expect("write");
    let written = fs::metadata(&destination).and_then(|m| m.modified()).expect("time");
    fs::File::options()
        .write(true)
        .open(&other)
        .and_then(|file| file.set_modified(written))
        .expect("set time");
    fs::rename(&other, &destination).expect("replace");
    assert_eq!(PhysicalFileSystem.get_file_stat(&destination), Some(created));

    assert!(!remove(&destination, identity, &created));
    assert_eq!(fs::read(&destination).expect("read"), b"other");
}

#[test]
fn delete_created_copy_keeps_a_copy_that_was_changed_in_place() {
    let root = TempRoot::new("owned-copy-changed");
    let source = root.join("a.jpg");
    fs::write(&source, b"photo").expect("write");
    let destination = root.join("copy.jpg");
    let (identity, created) = copy(&source, &destination);
    fs::write(&destination, b"edited photo").expect("rewrite");

    assert!(!remove(&destination, identity, &created));
    assert!(destination.exists());
}

#[test]
fn try_copy_new_with_an_owned_copy_leaves_an_existing_destination_alone() {
    owned_copy::install();
    let root = TempRoot::new("owned-copy-exists");
    let source = root.join("a.jpg");
    let destination = root.join("copy.jpg");
    fs::write(&source, b"photo").expect("write");
    fs::write(&destination, b"theirs").expect("write");
    let proof = CopyCreationProof::new();

    let made = PhysicalFileSystem.try_copy_new_with_proof(&source, &destination, &proof);

    assert!(!made.expect("answer"));
    assert!(!proof.destination_created());
    assert_eq!(proof.identity(), None);
    assert_eq!(fs::read(&destination).expect("read"), b"theirs");
}

#[test]
fn a_failed_copy_of_a_photo_and_its_sidecars_removes_the_copies_it_made() {
    owned_copy::install();
    let root = TempRoot::new("owned-copy-rollback");
    for name in ["IMG_1.cr2", "IMG_1.xmp", "IMG_1.acr"] {
        fs::write(root.join(name), name).expect("write");
    }
    // A folder at the last sidecar's destination: the photo and the first sidecar are copied, then the action fails.
    fs::create_dir_all(root.join(r"Sorted\IMG_1.acr")).expect("blocker");
    let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::new());
    let paths = AppPaths::new(&root.join("appdata"), None, false);
    let journal = Arc::new(OperationJournal::new(&paths, file_system.clone(), clock.clone()));
    let bin = Arc::new(FakeRecycleBin::new(Arc::new(FakeFileSystem::new())));
    let service = FileActionService::new(journal, file_system, clock, bin).with_carry_sidecars(Arc::new(|| true));
    let source = root.join("IMG_1.cr2").to_string_lossy().into_owned();
    let mut request = FileActionRequest::new(source, FileOperationType::Copy);
    request.destination = Some("Sorted".to_owned());

    let result = service.execute(&request, &CancelToken::none());

    assert!(!result.succeeded);
    assert!(!result.rollback_incomplete, "{:?}", result.error);
    assert!(!root.join(r"Sorted\IMG_1.cr2").exists());
    assert!(!root.join(r"Sorted\IMG_1.xmp").exists());
    assert!(root.join("IMG_1.cr2").exists());
}
