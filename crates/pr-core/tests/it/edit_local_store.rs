//! The files of local adjustments: on a real folder under a `TempRoot`, and on fakes for the failures. Rust-only.

use std::fs;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Barrier};
use std::thread;

use pr_core::edit::local::{EncodeError, Locals, Mask, MaskTone, Point, Shape};
use pr_core::edit::local_store::{GetError, LocalStore, LocalsKey, MAX_REMOVED_PER_RUN, PutError};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::{EditStore, Fingerprint, LocalsChange};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::time::{DateTimeUtc, TICKS_PER_SECOND};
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
            range: None,
            tone: MaskTone {
                exposure,
                ..MaskTone::default()
            },
        })],
        spots: Vec::new(),
        removals: Vec::new(),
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
    let bytes = br#"{"v":10}"#;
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

// ---- removing unused files ----

/// A time `days` after now, so that the files just written are that old.
fn in_days(days: i64) -> DateTimeUtc {
    DateTimeUtc::now()
        .checked_add_ticks(days * 86_400 * TICKS_PER_SECOND)
        .expect("in range")
}

fn edits(root: &TempRoot) -> EditStore {
    EditStore::new(Arc::new(PhysicalFileSystem), root.path().join("edits.json"))
}

fn write_edits(root: &TempRoot, content: &str) {
    fs::write(root.path().join("edits.json"), content).expect("edits.json");
}

/// A file for each content, stored as a save stores it.
fn put_all<const N: usize>(store: &LocalStore, exposures: [i32; N]) -> [LocalsKey; N] {
    exposures.map(|exposure| store.put(&locals(exposure)).expect("put"))
}

fn present<const N: usize>(store: &LocalStore, keys: [LocalsKey; N]) -> [bool; N] {
    keys.map(|key| store.path(key).exists())
}

#[test]
fn only_files_named_nowhere_in_edits_are_removed() {
    let root = TempRoot::new("locals-unused");
    let store = real(&root);
    let keys = put_all(&store, [1, 2, 3, 4, 5]);
    let [edited, backed_up, versioned, unknown, unused] = keys.map(LocalsKey::to_hex);
    let print = "a".repeat(64);
    let entry = |name: &str, rest: &str| format!(r#"{{"path":"{name}","hash":"{print}","length":1,{rest}}}"#);
    write_edits(
        &root,
        &format!(
            r#"{{"version":1,"edits":[{}],"develop_backup":[{}],"versions":[{}],"later":{{"keys":["{unknown}"]}}}}"#,
            entry("1.jpg", &format!(r#""develop":{{"locals":"{edited}","process":2}}"#)),
            entry("2.jpg", &format!(r#""develop":{{"locals":"{backed_up}","process":2}}"#)),
            // Of a newer process, and removed: it can still be brought back.
            entry(
                "3.jpg",
                &format!(r#""id":2,"removed":true,"develop":{{"locals":"{versioned}","process":11}}"#)
            ),
        ),
    );
    let folder = root.path().join("edit-locals");
    let others = [
        "notes.txt".to_owned(),
        format!("{}.json", "F".repeat(64)),
        format!("{unused}.json.tmp"),
        "0f.json".to_owned(),
    ];
    for name in &others {
        fs::write(folder.join(name), b"kept").expect("other");
    }

    assert_eq!(store.remove_unused(&edits(&root), in_days(31)).expect("remove"), 1);

    assert_eq!(present(&store, keys), [true, true, true, true, false]);
    for name in &others {
        assert!(folder.join(name).exists(), "{name}");
    }
}

#[test]
fn an_unused_file_stays_for_thirty_days() {
    let root = TempRoot::new("locals-age");
    let store = real(&root);
    let keys = put_all(&store, [1]);
    write_edits(&root, r#"{"version":1,"edits":[]}"#);

    for now in [in_days(0), in_days(29)] {
        assert_eq!(store.remove_unused(&edits(&root), now).expect("remove"), 0);
        assert_eq!(present(&store, keys), [true]);
    }
    assert_eq!(store.remove_unused(&edits(&root), in_days(31)).expect("remove"), 1);
    assert_eq!(present(&store, keys), [false]);
}

#[test]
fn nothing_is_removed_without_an_edits_file_that_is_read_completely() {
    let root = TempRoot::new("locals-unread");
    let store = real(&root);
    let keys = put_all(&store, [1]);

    assert_eq!(store.remove_unused(&edits(&root), in_days(31)).expect("no file"), 0);
    for content in [
        "",
        r#"{"version":1,"edits":["#,
        r#"{"version":2,"edits":[]}"#,
        r#"{"version":1,"edits":{}}"#,
        r#"{"version":1,"edits":[{"path":"1.jpg"}]}"#,
    ] {
        write_edits(&root, content);
        assert!(store.remove_unused(&edits(&root), in_days(31)).is_err(), "{content}");
    }

    assert_eq!(present(&store, keys), [true]);
}

#[test]
fn one_run_removes_at_most_two_hundred_files() {
    let root = TempRoot::new("locals-many");
    let store = real(&root);
    fs::create_dir_all(root.path().join("edit-locals")).expect("folder");
    for index in 0..=MAX_REMOVED_PER_RUN {
        let key = LocalsKey::of(&index.to_le_bytes());
        fs::write(store.path(key), b"unused").expect("file");
    }
    write_edits(&root, r#"{"version":1,"edits":[]}"#);

    assert_eq!(store.remove_unused(&edits(&root), in_days(31)).expect("first"), 200);
    assert_eq!(store.remove_unused(&edits(&root), in_days(31)).expect("second"), 1);
}

#[test]
fn a_save_that_the_removal_comes_between_loses_nothing() {
    let root = TempRoot::new("locals-window");
    let store = real(&root);
    let content = locals(7);
    write_edits(&root, r#"{"version":1,"edits":[]}"#);
    // One window has stored the content and not yet named it; another one finds it unused.
    let key = store.put(&content).expect("put");
    assert_eq!(store.remove_unused(&edits(&root), in_days(31)).expect("remove"), 1);

    let print = Fingerprint {
        hash: [1; 32],
        length: 1,
    };
    edits(&root)
        .save_with_check(
            "D:\\p\\1.jpg",
            print,
            &EditRecipe::default(),
            LocalsChange::Set(key),
            &|| store.restore(key, &content),
        )
        .expect("save");

    assert_eq!(store.get(key).expect("get"), content);
    assert_eq!(store.remove_unused(&edits(&root), in_days(31)).expect("again"), 0);
    assert_eq!(store.get(key).expect("get"), content);
}

#[test]
fn a_failed_check_writes_nothing() {
    let root = TempRoot::new("locals-check");
    let print = Fingerprint {
        hash: [1; 32],
        length: 1,
    };

    let saved = edits(&root).save_with_check(
        "D:\\p\\1.jpg",
        print,
        &EditRecipe::default(),
        LocalsChange::Set(LocalsKey::of(b"content")),
        &|| Err(io::Error::from(io::ErrorKind::StorageFull)),
    );

    assert!(saved.is_err());
    assert!(!root.path().join("edits.json").exists());
}

#[test]
fn a_link_is_neither_removed_nor_followed() {
    let root = TempRoot::new("locals-links");
    let disk = Arc::new(FakeFileSystem::new());
    let folder = root.path().join("edit-locals");
    let store = LocalStore::new(Arc::clone(&disk) as _, folder.clone());
    // The lock file of the store is a real one, under `root`.
    let edits = EditStore::new(Arc::clone(&disk) as _, root.path().join("edits.json"));
    disk.add_file(root.path().join("edits.json"), br#"{"version":1,"edits":[]}"#);
    let keys = put_all(&store, [1, 2]);
    let [linked, plain] = keys;
    disk.set_real_path(store.path(linked), root.path().join("elsewhere.json"));
    let later = disk
        .peek_stat(store.path(plain))
        .expect("stat")
        .last_write_utc
        .checked_add_ticks(31 * 86_400 * TICKS_PER_SECOND)
        .expect("in range");

    // Below a linked folder a file is no link itself.
    let plain_path = store.path(plain);
    let elsewhere = root.path().join("elsewhere");
    disk.set_real_path(&plain_path, elsewhere.join(plain_path.file_name().expect("name")));
    disk.set_real_path(&folder, &elsewhere);
    assert_eq!(store.remove_unused(&edits, later).expect("linked folder"), 0);
    disk.set_real_path(&plain_path, &plain_path);
    disk.set_real_path(&folder, &folder);

    assert_eq!(store.remove_unused(&edits, later).expect("remove"), 1);
    assert!(disk.peek_stat(store.path(linked)).is_some());
    assert!(disk.peek_stat(store.path(plain)).is_none());
}

#[test]
fn the_file_a_saved_version_names_is_not_removed() {
    let root = TempRoot::new("locals-version");
    let store = real(&root);
    let [kept, unused] = put_all(&store, [1, 2]);
    let print = Fingerprint {
        hash: [1; 32],
        length: 1,
    };
    edits(&root)
        .add_version_with(
            r"C:\p\1.jpg",
            print,
            "kept",
            &EditRecipe::default(),
            LocalsChange::Set(kept),
            &|| Ok(()),
        )
        .expect("add");

    assert_eq!(store.remove_unused(&edits(&root), in_days(31)).expect("remove"), 1);

    assert_eq!(present(&store, [kept, unused]), [true, false]);
}

#[test]
fn a_file_that_cannot_be_opened_is_not_taken_for_a_missing_one() {
    let disk = Arc::new(FakeFileSystem::new());
    let store = LocalStore::new(Arc::clone(&disk) as _, folder());
    let key = store.put(&locals(1)).expect("put");

    disk.fail(FsOp::OpenRead, store.path(key), io::ErrorKind::PermissionDenied);
    let result = store.get(key);
    assert!(matches!(result, Err(GetError::Io(_))), "{result:?}");
    disk.clear_faults();
    assert_eq!(store.get(key).expect("get"), locals(1));

    let result = store.get(key_of(&locals(2)));
    assert!(matches!(result, Err(GetError::Missing)), "{result:?}");
}

#[test]
fn without_the_folder_there_is_nothing_to_remove_and_a_folder_that_cannot_be_listed_is_an_error() {
    let root = TempRoot::new("locals-unlisted");
    write_edits(&root, r#"{"version":1,"edits":[]}"#);
    let disk = Arc::new(FakeFileSystem::new());
    let store = LocalStore::new(Arc::clone(&disk) as _, folder());

    disk.fail(FsOp::EnumerateFiles, folder(), io::ErrorKind::NotFound);
    assert_eq!(store.remove_unused(&edits(&root), in_days(31)).expect("no folder"), 0);
    disk.clear_faults();
    disk.fail(FsOp::EnumerateFiles, folder(), io::ErrorKind::PermissionDenied);
    assert!(store.remove_unused(&edits(&root), in_days(31)).is_err());
}
