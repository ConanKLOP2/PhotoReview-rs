//! The stored versions of the edits of a photo, in `edits.json` on real files under a `TempRoot`. Rust-only, no C#
//! counterpart.

use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use pr_core::edit::local_store::LocalsKey;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::{EditStore, Fingerprint, LocalsChange, Match, PhotoIdentity, identify};
use pr_core::edit::versions::{MAX_NAME_CHARS, MAX_VERSIONED_BYTES, MAX_VERSIONS, Version, VersionError};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_test_support::TempRoot;
use serde_json::{Value, json};

const A: &str = r"C:\p\a.jpg";
const B: &str = r"C:\p\b.jpg";
const C: &str = r"C:\p\c.jpg";
const PICTURE: &[u8] = b"the bytes of one picture";
const OTHER: &[u8] = b"the bytes of another picture, longer";

struct Fixture {
    root: TempRoot,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("versions");
        let file = root.path().join("data").join("edits.json");
        Self { root, file }
    }

    /// The path of a photo in the root; no file is written.
    fn photo(&self, name: &str) -> String {
        self.root.path().join(name).to_str().expect("utf-8").to_owned()
    }

    fn store(&self) -> EditStore {
        EditStore::new(Arc::new(PhysicalFileSystem), self.file.clone())
    }

    fn put(&self, content: &Value) {
        fs::create_dir_all(self.file.parent().expect("folder")).expect("folder");
        fs::write(&self.file, content.to_string()).expect("write");
    }

    fn json(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(&self.file).expect("edits.json")).expect("json")
    }

    fn records(&self) -> Vec<Value> {
        self.json()["versions"].as_array().expect("versions").clone()
    }

    fn add(&self, path: &str, name: &str, exposure: i32) -> u64 {
        self.store()
            .add_version(path, print(PICTURE), name, &brighter(exposure))
            .expect("add")
    }

    fn list(&self, path: &str) -> Vec<Version> {
        self.store().versions(path, print(PICTURE)).expect("list")
    }

    fn ids(&self, path: &str) -> Vec<u64> {
        self.list(path).iter().map(|version| version.id).collect()
    }
}

fn print(bytes: &[u8]) -> Fingerprint {
    identify(&mut Cursor::new(bytes)).expect("identify").fingerprint
}

fn brighter(exposure: i32) -> EditRecipe {
    EditRecipe {
        exposure,
        ..EditRecipe::default()
    }
}

fn record(path: &str, id: u64, name: &str, exposure: i32) -> Value {
    let print = print(PICTURE);
    let hash: String = print.hash.iter().map(|byte| format!("{byte:02x}")).collect();
    json!({"path": path, "hash": hash, "length": print.length, "exposure": exposure, "temperature": 0,
        "tint": 0, "contrast": 0, "id": id, "name": name})
}

/// Path, id and name of every record, in the order of the file.
fn places(records: &[Value]) -> Vec<(String, u64, String)> {
    records
        .iter()
        .map(|record| {
            (
                record["path"].as_str().expect("path").to_owned(),
                record["id"].as_u64().expect("id"),
                record["name"].as_str().expect("name").to_owned(),
            )
        })
        .collect()
}

fn place(path: &str, id: u64, name: &str) -> (String, u64, String) {
    (path.to_owned(), id, name.to_owned())
}

#[test]
fn a_removed_id_is_not_used_again() {
    let f = Fixture::new();
    assert_eq!(f.add(A, "one", 10), 2);
    assert_eq!(f.add(A, "two", 20), 3);
    f.store()
        .set_version_removed(A, print(PICTURE), 3, true)
        .expect("remove");
    assert_eq!(f.ids(A), [2]);

    assert_eq!(f.add(A, "three", 30), 4);

    assert_eq!(f.ids(A), [2, 4]);
    f.store()
        .set_version_removed(A, print(PICTURE), 3, false)
        .expect("restore");
    let restored = &f.list(A)[1];
    assert_eq!(
        (
            restored.id,
            restored.name.as_str(),
            restored.recipe.exposure,
            restored.readable
        ),
        (3, "two", 20, true)
    );
}

#[test]
fn the_same_path_with_another_fingerprint_has_no_version() {
    let f = Fixture::new();
    f.add(A, "one", 10);
    let before = f.json();

    let found = f.store().versions(A, print(OTHER)).expect("list");

    assert_eq!(found, []);
    assert_eq!(f.json(), before);
    assert!(matches!(
        f.store().rename_version(A, print(OTHER), 2, "x"),
        Err(VersionError::Missing)
    ));
}

#[test]
fn without_a_file_nothing_is_created() {
    let f = Fixture::new();

    assert_eq!(f.list(A), []);
    f.store().follow_versions(A, B).expect("follow");
    f.store().copy_versions(A, B).expect("copy");

    assert!(!f.file.exists());
}

#[test]
fn replace_and_rename_change_one_version_and_keep_unknown_keys() {
    let f = Fixture::new();
    let mut first = record(A, 2, "one", 10);
    first["later"] = json!(7);
    f.put(&json!({"version": 1, "versions": [first, record(A, 3, "two", 20)]}));
    let long = format!("  {}  ", "é".repeat(MAX_NAME_CHARS + 5));

    f.store()
        .replace_version(A, print(PICTURE), 2, &brighter(55))
        .expect("replace");
    f.store().rename_version(A, print(PICTURE), 2, &long).expect("rename");

    let versions = f.list(A);
    assert_eq!(versions[0].recipe, brighter(55));
    assert_eq!(versions[0].name, "é".repeat(MAX_NAME_CHARS));
    assert_eq!((versions[1].name.as_str(), &versions[1].recipe), ("two", &brighter(20)));
    // The changed record moved behind the other one.
    assert_eq!(f.records()[1]["later"], json!(7));
}

#[test]
fn a_version_of_a_newer_process_is_listed_but_not_replaced() {
    let f = Fixture::new();
    let mut newer = record(A, 2, "newer", 10);
    newer["develop"] = json!({"process": 10});
    f.put(&json!({"version": 1, "versions": [newer]}));
    let before = f.json();

    assert!(!f.list(A)[0].readable);
    let replaced = f.store().replace_version(A, print(PICTURE), 2, &brighter(55));

    assert!(matches!(replaced, Err(VersionError::Store(StoreError::Newer))));
    assert_eq!(f.json(), before);
}

#[test]
fn a_bad_record_is_skipped_and_kept_and_its_id_stays_taken() {
    let f = Fixture::new();
    let mut bad = record(A, 7, "bad", 10);
    bad["exposure"] = json!("much");
    f.put(&json!({"version": 1, "versions": [bad.clone(), 5, record(A, 2, "good", 20)]}));

    assert_eq!(f.ids(A), [2]);
    assert_eq!(f.add(A, "next", 30), 8);

    assert!(f.store().load().is_ok());
    assert_eq!(f.records()[..2], [bad, json!(5)]);
}

#[test]
fn versions_that_are_no_array_and_damaged_entries_are_left_alone() {
    let f = Fixture::new();
    for (content, newer) in [
        (json!({"version": 1, "versions": {"later": true}}), true),
        (json!({"version": 1, "edits": 3}), false),
    ] {
        f.put(&content);

        let added = f.store().add_version(A, print(PICTURE), "x", &brighter(1));

        match added {
            Err(VersionError::Store(StoreError::Newer)) => assert!(newer),
            Err(VersionError::Store(StoreError::Damaged)) => assert!(!newer),
            other => panic!("{other:?}"),
        }
        assert_eq!(f.json(), content);
    }
}

#[test]
fn the_ids_of_a_photo_can_run_out() {
    let f = Fixture::new();
    f.put(&json!({"version": 1, "versions": [record(A, u64::MAX, "last", 1)]}));

    let added = f.store().add_version(A, print(PICTURE), "x", &brighter(1));

    assert!(matches!(added, Err(VersionError::Full)));
}

#[test]
fn a_photo_has_at_most_sixteen_versions() {
    let f = Fixture::new();
    for index in 0..MAX_VERSIONS {
        f.add(A, "n", i32::try_from(index).expect("small"));
    }
    let added = f.store().add_version(A, print(PICTURE), "over", &brighter(1));
    assert!(matches!(added, Err(VersionError::TooMany)));
    assert_eq!(f.records().len(), MAX_VERSIONS);

    f.store()
        .set_version_removed(A, print(PICTURE), 2, true)
        .expect("remove");
    assert_eq!(f.add(A, "after", 1), 18);

    let restored = f.store().set_version_removed(A, print(PICTURE), 2, false);
    assert!(matches!(restored, Err(VersionError::TooMany)));
    assert_eq!(f.list(A).len(), MAX_VERSIONS);
}

#[test]
fn a_large_file_takes_no_new_version_but_still_saves_edits() {
    let f = Fixture::new();
    f.put(&json!({"version": 1, "filler": "x".repeat(MAX_VERSIONED_BYTES)}));

    let added = f.store().add_version(A, print(PICTURE), "x", &brighter(1));

    assert!(matches!(added, Err(VersionError::Full)));
    assert!(f.json().get("versions").is_none());
    f.store().save(A, print(PICTURE), &brighter(1)).expect("save");
}

#[test]
fn a_photo_found_elsewhere_gets_its_own_copy_of_the_versions() {
    let f = Fixture::new();
    f.add(A, "one", 10);
    f.add(A, "two", 20);
    f.add(A, "removed", 30);
    f.store()
        .set_version_removed(A, print(PICTURE), 4, true)
        .expect("remove");

    assert_eq!(f.ids(B), [2, 3]);

    assert_eq!(places(&f.records())[3..], [place(B, 2, "one"), place(B, 3, "two")]);
    f.store()
        .rename_version(B, print(PICTURE), 2, "renamed")
        .expect("rename");
    assert_eq!(f.list(A)[0].name, "one");
}

#[test]
fn a_path_whose_versions_were_all_removed_gets_no_other_copy() {
    let f = Fixture::new();
    f.add(A, "one", 10);
    assert_eq!(f.ids(B), [2]);
    f.store()
        .set_version_removed(B, print(PICTURE), 2, true)
        .expect("remove");

    assert_eq!(f.ids(B), Vec::<u64>::new());
    assert_eq!(f.records().len(), 2);
}

#[test]
fn versions_follow_a_move_and_its_undo() {
    let f = Fixture::new();
    f.add(A, "one", 10);
    f.add(A, "two", 20);
    let before = f.json();

    f.store().follow_versions(A, B).expect("follow");
    assert_eq!(places(&f.records()), [place(B, 2, "one"), place(B, 3, "two")]);

    f.store().follow_versions(B, A).expect("undo");
    assert_eq!(f.json(), before);

    let upper = A.to_uppercase();
    f.store().follow_versions(A, &upper).expect("case");
    assert_eq!(places(&f.records()), [place(&upper, 2, "one"), place(&upper, 3, "two")]);
}

#[test]
fn a_record_left_at_the_target_of_a_move_is_neither_doubled_nor_overwritten() {
    let f = Fixture::new();
    f.put(&json!({"version": 1, "versions": [
        record(B, 2, "same", 10),
        record(B, 3, "old", 20),
        record(A, 2, "same", 10),
        record(A, 3, "new", 30),
    ]}));

    f.store().follow_versions(A, B).expect("follow");

    assert_eq!(
        places(&f.records()),
        [place(B, 2, "same"), place(B, 4, "old"), place(B, 3, "new")]
    );
    assert_eq!(f.records()[1]["removed"], json!(true));
    assert_eq!(f.ids(B), [2, 3]);

    f.store().follow_versions(B, A).expect("undo");
    let undone = f.list(A);
    assert_eq!(
        undone.iter().map(|v| (v.id, v.name.as_str())).collect::<Vec<_>>(),
        [(2, "same"), (3, "new")]
    );
}

#[test]
fn a_version_removed_before_a_move_stays_removed_at_a_used_target() {
    let f = Fixture::new();
    let mut removed = record(A, 2, "gone", 10);
    removed["removed"] = json!(true);
    f.put(&json!({"version": 1, "versions": [removed, record(B, 2, "gone", 10), record(B, 5, "extra", 20)]}));

    f.store().follow_versions(A, B).expect("follow");

    assert_eq!(f.ids(B), Vec::<u64>::new());
    assert_eq!(
        places(&f.records()),
        [place(B, 2, "gone"), place(B, 6, "gone"), place(B, 5, "extra")]
    );
}

#[test]
fn a_renamed_photo_takes_the_versions_of_the_path_without_a_file() {
    let f = Fixture::new();
    let folder = f.file.parent().expect("folder").to_path_buf();
    let path = |name: &str| folder.join(name).to_str().expect("utf-8").to_owned();
    let (old, copy, renamed) = (path("a.jpg"), path("b.jpg"), path("c.jpg"));
    // The copy's records come last in the file, and only its file is there.
    f.put(&json!({"version": 1, "versions": [record(&old, 2, "newer", 30), record(&copy, 2, "older", 10)]}));
    fs::write(&copy, PICTURE).expect("write");

    assert_eq!(f.list(&renamed)[0].name, "newer");
}

#[test]
fn of_two_paths_without_a_file_the_one_changed_last_is_taken() {
    for remove in [false, true] {
        let f = Fixture::new();
        let (a, b, c) = (f.photo("a.jpg"), f.photo("b.jpg"), f.photo("c.jpg"));
        fs::write(&a, PICTURE).expect("write");
        fs::write(&b, PICTURE).expect("write");
        assert_eq!(f.add(&a, "one", 10), 2);
        // The copy's record now comes last in the file.
        assert_eq!(f.ids(&b), [2]);
        fs::remove_file(&b).expect("delete");

        if remove {
            f.store()
                .set_version_removed(&a, print(PICTURE), 2, true)
                .expect("remove");
        } else {
            f.store()
                .replace_version(&a, print(PICTURE), 2, &brighter(55))
                .expect("replace");
        }
        fs::rename(&a, &c).expect("rename");

        let exposures: Vec<i32> = f.list(&c).iter().map(|version| version.recipe.exposure).collect();
        assert_eq!(exposures, if remove { vec![] } else { vec![55] });
    }
}

#[test]
fn a_copy_made_outside_the_app_gets_the_versions_of_a_photo_that_is_still_there() {
    let f = Fixture::new();
    let (a, b) = (f.photo("a.jpg"), f.photo("b.jpg"));
    fs::write(&a, PICTURE).expect("write");
    f.add(&a, "one", 10);
    fs::write(&b, PICTURE).expect("write");

    assert_eq!(f.ids(&b), [2]);

    assert_eq!(places(&f.records()), [place(&a, 2, "one"), place(&b, 2, "one")]);
}

#[test]
fn versions_are_listed_when_the_file_has_no_room_for_their_copy() {
    let f = Fixture::new();
    f.put(&json!({"version": 1, "filler": "x".repeat(MAX_VERSIONED_BYTES), "versions": [record(A, 2, "one", 10)]}));
    let before = f.json();

    assert_eq!(f.ids(B), [2]);
    let renamed = f.store().rename_version(B, print(PICTURE), 2, "x");
    let removed = f.store().set_version_removed(B, print(PICTURE), 2, true);

    assert!(matches!(renamed, Err(VersionError::Full)));
    assert!(matches!(removed, Err(VersionError::Full)));
    assert_eq!(f.json(), before);
}

#[test]
fn a_copy_of_a_photo_has_its_versions_once() {
    let f = Fixture::new();
    f.add(A, "one", 10);

    f.store().copy_versions(A, C).expect("copy");
    f.store().copy_versions(A, C).expect("copy again");

    assert_eq!(places(&f.records()), [place(A, 2, "one"), place(C, 2, "one")]);
}

#[test]
fn a_book_with_versions_only_still_identifies_their_photo() {
    let f = Fixture::new();
    f.add(A, "one", 10);
    let book = f.store().load().expect("load");
    assert!(!book.is_empty());

    let lookup = |path: &str, bytes: &[u8]| {
        book.match_photo(path, &mut Cursor::new(bytes), &|_| true)
            .expect("match")
    };

    let same_length = lookup(B, PICTURE);
    assert_eq!(
        same_length.identity.map(|identity| identity.fingerprint),
        Some(print(PICTURE))
    );
    assert_eq!(same_length.found, Match::None);
    assert!(lookup(A, OTHER).identity.is_some());
    assert!(lookup(B, OTHER).identity.is_none());

    f.store()
        .set_version_removed(A, print(PICTURE), 2, true)
        .expect("remove");
    assert!(f.store().load().expect("load").is_empty());
}

fn mask_key() -> LocalsKey {
    LocalsKey::of(b"masks")
}

/// A version of `A` saved with `locals`.
fn add_with(f: &Fixture, locals: LocalsChange) -> u64 {
    f.store()
        .add_version_with(A, print(PICTURE), "kept", &brighter(10), locals, &|| Ok(()))
        .expect("add")
}

fn said(f: &Fixture, path: &str) -> Vec<LocalsChange> {
    f.list(path).iter().map(|version| version.locals).collect()
}

#[test]
fn a_version_says_which_masks_it_has_or_nothing_about_them() {
    let f = Fixture::new();
    add_with(&f, LocalsChange::Set(mask_key()));
    add_with(&f, LocalsChange::Clear);
    f.add(A, "old", 10);

    assert_eq!(
        said(&f, A),
        [LocalsChange::Set(mask_key()), LocalsChange::Clear, LocalsChange::Keep]
    );
    let records = f.records();
    assert_eq!(
        records[0]["develop"],
        json!({"locals": mask_key().to_hex(), "process": 3})
    );
    assert!(records[0].get("no_masks").is_none());
    assert_eq!(
        records[1]["no_masks"],
        json!({"exposure": 10, "temperature": 0, "tint": 0, "contrast": 0})
    );
    assert!(records[2].get("no_masks").is_none());
    assert!(
        f.list(A)
            .iter()
            .all(|version| version.readable && version.recipe == brighter(10))
    );
}

#[test]
fn replacing_a_version_sets_its_masks_and_without_word_of_them_leaves_them() {
    let f = Fixture::new();
    let id = add_with(&f, LocalsChange::Set(mask_key()));
    let replace = |locals| {
        f.store()
            .replace_version_with(A, print(PICTURE), id, &brighter(20), locals, &|| Ok(()))
            .expect("replace");
    };

    f.store()
        .replace_version(A, print(PICTURE), id, &brighter(15))
        .expect("replace");
    assert_eq!(said(&f, A), [LocalsChange::Set(mask_key())]);
    assert_eq!(f.records()[0]["develop"]["process"], 3);

    replace(LocalsChange::Clear);
    assert_eq!(said(&f, A), [LocalsChange::Clear]);
    assert_eq!(f.records()[0]["develop"], json!({}));

    replace(LocalsChange::Set(mask_key()));
    assert_eq!(said(&f, A), [LocalsChange::Set(mask_key())]);
    assert!(f.records()[0].get("no_masks").is_none());
}

#[test]
fn a_version_without_masks_that_an_older_build_wrote_over_says_nothing_about_them() {
    let f = Fixture::new();
    add_with(&f, LocalsChange::Clear);
    let mut content = f.json();
    content["versions"][0]["exposure"] = json!(55);
    f.put(&content);

    assert_eq!(said(&f, A), [LocalsChange::Keep]);
    assert_eq!(f.list(A)[0].recipe, brighter(55));
}

#[test]
fn a_failed_check_adds_and_replaces_nothing() {
    let f = Fixture::new();
    let id = add_with(&f, LocalsChange::Clear);
    let before = f.json();
    let fail = || -> std::io::Result<()> { Err(std::io::Error::other("gone")) };

    let added = f.store().add_version_with(
        A,
        print(PICTURE),
        "x",
        &brighter(1),
        LocalsChange::Set(mask_key()),
        &fail,
    );
    let replaced = f.store().replace_version_with(
        A,
        print(PICTURE),
        id,
        &brighter(1),
        LocalsChange::Set(mask_key()),
        &fail,
    );

    assert!(matches!(added, Err(VersionError::Store(StoreError::Io(_)))));
    assert!(matches!(replaced, Err(VersionError::Store(StoreError::Io(_)))));
    assert_eq!(f.json(), before);
}

#[test]
fn a_move_a_copy_and_a_removal_keep_what_a_version_says_about_masks() {
    let f = Fixture::new();
    let id = add_with(&f, LocalsChange::Set(mask_key()));
    add_with(&f, LocalsChange::Clear);
    let expected = [LocalsChange::Set(mask_key()), LocalsChange::Clear];

    f.store().follow_versions(A, B).expect("move");
    assert_eq!(said(&f, B), expected);
    f.store().copy_versions(B, C).expect("copy");
    assert_eq!(said(&f, C), expected);
    f.store().follow_versions(B, A).expect("undo");
    assert_eq!(said(&f, A), expected);

    f.store()
        .set_version_removed(A, print(PICTURE), id, true)
        .expect("remove");
    f.store()
        .set_version_removed(A, print(PICTURE), id, false)
        .expect("restore");
    f.store()
        .rename_version(A, print(PICTURE), id, "other")
        .expect("rename");
    assert_eq!(said(&f, A), expected);
}

#[test]
fn the_versions_of_a_rewritten_file_are_copied_to_its_new_fingerprint() {
    let f = Fixture::new();
    f.add(A, "one", 10);
    f.add(A, "two", 20);
    let identity = |jpeg| PhotoIdentity {
        fingerprint: print(OTHER),
        jpeg,
    };
    let before = f.json();

    f.store().carry_versions(A, &identity(true)).expect("a JPEG");
    assert_eq!(f.json(), before, "other image data in a JPEG is another picture");
    f.store().carry_versions(B, &identity(false)).expect("another path");
    assert_eq!(f.json(), before);

    f.store().carry_versions(A, &identity(false)).expect("carry");
    f.store().carry_versions(A, &identity(false)).expect("again");

    assert_eq!(f.records().len(), 4);
    let carried: Vec<(u64, String, i32)> = f
        .store()
        .versions(A, print(OTHER))
        .expect("list")
        .into_iter()
        .map(|version| (version.id, version.name, version.recipe.exposure))
        .collect();
    assert_eq!(carried, [(2, "one".to_owned(), 10), (3, "two".to_owned(), 20)]);
    assert_eq!(
        f.store()
            .add_version(A, print(OTHER), "three", &brighter(30))
            .expect("add"),
        4
    );
    assert_eq!(f.ids(A), [2, 3], "the file that is put back still has its own");
}

#[test]
fn a_rewritten_file_gets_neither_removed_versions_nor_those_of_another_photo() {
    let f = Fixture::new();
    let kept = f.add(A, "kept", 10);
    let removed = f.add(A, "removed", 20);
    f.store()
        .add_version(B, print(PICTURE), "of b", &brighter(30))
        .expect("add");
    f.store()
        .set_version_removed(A, print(PICTURE), removed, true)
        .expect("remove");
    let before = f.records().len();

    f.store()
        .carry_versions(
            A,
            &PhotoIdentity {
                fingerprint: print(OTHER),
                jpeg: false,
            },
        )
        .expect("carry");

    assert_eq!(f.records().len(), before + 1);
    let carried = f.store().versions(A, print(OTHER)).expect("list");
    assert_eq!(carried.iter().map(|version| version.id).collect::<Vec<_>>(), [kept]);
}

#[test]
fn a_picture_with_versions_at_another_path_is_not_given_those_of_the_file_it_replaced() {
    let f = Fixture::new();
    f.add(A, "one", 10);
    f.store()
        .add_version(B, print(OTHER), "of b", &brighter(40))
        .expect("add");
    let before = f.json();

    f.store()
        .carry_versions(
            A,
            &PhotoIdentity {
                fingerprint: print(OTHER),
                jpeg: false,
            },
        )
        .expect("a known picture");

    assert_eq!(f.json(), before);
}

#[test]
fn whether_a_path_has_versions_is_told_for_that_path_only() {
    let f = Fixture::new();
    assert!(!f.store().has_version_records(A).expect("no file"));

    f.add(B, "of b", 10);
    assert!(!f.store().has_version_records(A).expect("another path"));

    f.add(A, "one", 10);
    assert!(f.store().has_version_records(A).expect("its own"));
}
