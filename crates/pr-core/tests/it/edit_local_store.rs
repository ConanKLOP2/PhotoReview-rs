//! The files of local adjustments: on a real folder under a `TempRoot`, and on fakes for the failures. Rust-only.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;

use pr_core::edit::local::{EncodeError, Locals, Mask, MaskTone, Point, Shape};
use pr_core::edit::local_store::{GetError, LocalStore, LocalsKey, PutError};
use pr_core::io::physical::PhysicalFileSystem;
use pr_test_support::{FakeFileSystem, FaultInjectionFileSystem, FaultKind, FaultPlan, FsOp, TempRoot};

fn locals(exposure: i32) -> Locals {
    Locals {
        masks: vec![Arc::new(Mask {
            on: true,
            invert: false,
            shape: Shape::Linear {
                from: Point { x: 0, y: 0 },
                to: Point { x: 0, y: 50_000 },
            },
            tone: MaskTone {
                exposure,
                ..MaskTone::default()
            },
        })],
        spots: Vec::new(),
    }
}

fn key_of(locals: &Locals) -> LocalsKey {
    LocalsKey::of(locals.encode().expect("encode").as_bytes())
}

fn folder() -> PathBuf {
    PathBuf::from(r"C:\data\edit-locals")
}

fn real(root: &TempRoot) -> LocalStore {
    LocalStore::new(Arc::new(PhysicalFileSystem), root.path().join("edit-locals"))
}

fn files(store: &LocalStore) -> usize {
    let folder = store.path(key_of(&locals(0)));
    fs::read_dir(folder.parent().expect("folder")).expect("list").count()
}

#[test]
fn content_is_stored_under_the_hash_of_its_bytes() {
    let root = TempRoot::new("locals");
    let store = real(&root);
    let content = locals(-50);
    let key = store.put(&content).expect("put");
    assert_eq!(key, key_of(&content));
    let path = store.path(key);
    assert!(path.ends_with(format!("edit-locals/{}.json", key.to_hex())));
    assert_eq!(
        fs::read(&path).expect("file"),
        content.encode().expect("encode").into_bytes()
    );
    assert_eq!(store.get(key).expect("get"), content);
    assert_eq!(LocalsKey::parse(&key.to_hex()), Some(key));
}

#[test]
fn a_key_is_only_64_lower_case_hex_digits() {
    let hex = "0f".repeat(32);
    assert_eq!(LocalsKey::parse(&hex).expect("key").to_hex(), hex);
    for text in [
        "",
        "0f",
        &"0F".repeat(32),
        &"0g".repeat(32),
        &"+f".repeat(32),
        &"0f".repeat(33),
    ] {
        assert_eq!(LocalsKey::parse(text), None, "{text}");
    }
}

#[test]
fn a_damaged_file_is_told_and_put_replaces_it() {
    let root = TempRoot::new("locals-damaged");
    let store = real(&root);
    let content = locals(10);
    let key = key_of(&content);
    assert!(matches!(store.get(key), Err(GetError::Missing)));
    store.put(&content).expect("put");
    let whole = fs::read(store.path(key)).expect("file");
    for damaged in [whole[..whole.len() / 2].to_vec(), Vec::new(), vec![b' '; 300 * 1024]] {
        fs::write(store.path(key), &damaged).expect("damage");
        assert!(matches!(store.get(key), Err(GetError::Damaged)));
        assert_eq!(store.put(&content).expect("put again"), key);
        assert_eq!(store.get(key).expect("get"), content);
    }
    assert_eq!(files(&store), 1);
}

#[test]
fn intact_bytes_of_a_later_version_are_unreadable() {
    let fake = Arc::new(FakeFileSystem::new());
    let store = LocalStore::new(Arc::clone(&fake) as _, folder());
    let bytes = br#"{"v":2}"#;
    let key = LocalsKey::of(bytes);
    fake.add_file(store.path(key), bytes);
    assert!(matches!(store.get(key), Err(GetError::Unreadable)));
}

#[test]
fn the_same_content_is_written_once() {
    let fake = Arc::new(FakeFileSystem::new());
    let store = LocalStore::new(Arc::clone(&fake) as _, folder());
    let key = store.put(&locals(1)).expect("put");
    assert_eq!(store.put(&locals(1)).expect("put"), key);
    assert_eq!(fake.count(FsOp::WriteAtomic), 1);
}

#[test]
fn content_without_a_stored_form_touches_nothing() {
    let fake = Arc::new(FakeFileSystem::new());
    let store = LocalStore::new(Arc::clone(&fake) as _, folder());
    let mut content = locals(1);
    content.masks = vec![content.masks[0].clone(); 9];
    assert!(matches!(
        store.put(&content),
        Err(PutError::Encode(EncodeError::TooManyMasks))
    ));
    assert_eq!(fake.count(FsOp::CreateDirectory), 0);
    assert_eq!(fake.count(FsOp::WriteAtomic), 0);
}

#[test]
fn a_full_disk_is_an_error_and_leaves_no_file() {
    let fake = Arc::new(FakeFileSystem::new());
    let store = LocalStore::new(Arc::clone(&fake) as _, folder());
    let content = locals(2);
    let path = store.path(key_of(&content));
    fake.fail(FsOp::WriteAtomic, &path, io::ErrorKind::StorageFull);
    let Err(PutError::Io(error)) = store.put(&content) else {
        panic!("the write failed");
    };
    assert_eq!(error.kind(), io::ErrorKind::StorageFull);
    assert_eq!(fake.file_content(&path), None);
    assert!(matches!(store.get(key_of(&content)), Err(GetError::Missing)));
}

#[test]
fn a_write_that_fails_after_the_bytes_are_there_counts_as_stored() {
    let fake = Arc::new(FakeFileSystem::new());
    let faults = Arc::new(FaultInjectionFileSystem::new(Arc::clone(&fake)));
    let store = LocalStore::new(Arc::clone(&faults) as _, folder());
    // Call 1 creates the folder, call 2 writes: the file appears and the call still fails, as when another window wins.
    faults.arm(Some(FaultPlan {
        at: 2,
        kind: FaultKind::FailPartial,
    }));
    let key = store.put(&locals(3)).expect("put");
    assert_eq!(faults.kinds(), ["mkdir", "write"]);
    assert_eq!(store.get(key).expect("get"), locals(3));
}

#[test]
fn two_writers_of_the_same_content_both_succeed() {
    let root = TempRoot::new("locals-race");
    let content = locals(4);
    let key = key_of(&content);
    let start = Barrier::new(2);
    thread::scope(|scope| {
        let writers: Vec<_> = (0..2)
            .map(|_| {
                scope.spawn(|| {
                    let store = real(&root);
                    start.wait();
                    store.put(&content).expect("put")
                })
            })
            .collect();
        for writer in writers {
            assert_eq!(writer.join().expect("writer"), key);
        }
    });
    let store = real(&root);
    assert_eq!(store.get(key).expect("get"), content);
    assert_eq!(files(&store), 1);
}
