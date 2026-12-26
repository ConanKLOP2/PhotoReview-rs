//! The key of the local adjustments in `edits.json`: kept by every write that did not load them. Rust-only, no C#
//! counterpart.

use std::fs;
use std::io::Cursor;
use std::path::PathBuf;
use std::sync::Arc;

use pr_core::edit::local::{Locals, Mask, MaskTone, Point, Shape};
use pr_core::edit::local_store::LocalsKey;
use pr_core::edit::preset::PresetValues;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::{EditStore, EditTarget, LocalsChange, Match, PhotoIdentity, identify};
use pr_core::io::physical::PhysicalFileSystem;
use pr_test_support::TempRoot;
use serde_json::{Value, json};

struct Fixture {
    root: TempRoot,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("edit-locals-key");
        let file = root.path().join("edits.json");
        Self { root, file }
    }

    fn store(&self) -> EditStore {
        EditStore::new(Arc::new(PhysicalFileSystem), self.file.clone())
    }

    fn photo(&self, name: &str, bytes: &[u8]) -> String {
        let path = self.root.path().join(name);
        fs::write(&path, bytes).expect("photo");
        path.to_string_lossy().into_owned()
    }

    fn set(&self, path: &str, bytes: &[u8], recipe: &EditRecipe, change: LocalsChange) {
        self.store()
            .save_with(path, identity(bytes).fingerprint, recipe, change)
            .expect("save");
    }

    fn found(&self, path: &str, bytes: &[u8]) -> (Match, Option<LocalsKey>) {
        let book = self.store().load().expect("load");
        book.find_with_locals(path, &identity(bytes), &|other| std::path::Path::new(other).exists())
    }

    fn develop(&self) -> Value {
        let text = fs::read_to_string(&self.file).expect("edits.json");
        let json: Value = serde_json::from_str(&text).expect("json");
        json["edits"][0]["develop"].clone()
    }
}

fn identity(bytes: &[u8]) -> PhotoIdentity {
    identify(&mut Cursor::new(bytes)).expect("identity")
}

fn exposure(value: i32) -> EditRecipe {
    EditRecipe {
        exposure: value,
        ..EditRecipe::default()
    }
}

fn masked() -> EditRecipe {
    let mask = Mask {
        on: true,
        invert: false,
        shape: Shape::Linear {
            from: Point { x: 0, y: 0 },
            to: Point { x: 0, y: 50_000 },
        },
        range: None,
        tone: MaskTone {
            exposure: -50,
            ..MaskTone::default()
        },
    };
    EditRecipe {
        locals: Some(Arc::new(Locals {
            masks: vec![Arc::new(mask)],
            spots: Vec::new(),
            removals: Vec::new(),
        })),
        ..EditRecipe::default()
    }
}

#[test]
fn a_set_key_is_stored_with_process_two_kept_by_a_plain_save_and_removed_by_clear() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");
    let key = LocalsKey::of(b"masks");

    f.set(&a, b"x", &EditRecipe::default(), LocalsChange::Set(key));
    assert_eq!(f.develop(), json!({"locals": key.to_hex(), "process": 2}));
    assert_eq!(f.found(&a, b"x"), (Match::Exact(EditRecipe::default()), Some(key)));

    // The recipe given to a plain save says nothing about them, also when it has some.
    f.store()
        .save(&a, identity(b"x").fingerprint, &exposure(5))
        .expect("save");
    f.store()
        .save(&a, identity(b"x").fingerprint, &EditRecipe::default())
        .expect("reset");
    assert_eq!(f.found(&a, b"x"), (Match::Exact(EditRecipe::default()), Some(key)));

    f.set(&a, b"x", &exposure(5), LocalsChange::Clear);
    assert_eq!(f.develop(), json!({}));
    assert_eq!(f.found(&a, b"x"), (Match::Exact(exposure(5)), None));
}

#[test]
fn masks_removed_under_another_name_stay_removed_after_the_photo_is_renamed_back() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");
    f.set(&a, b"x", &exposure(1), LocalsChange::Set(LocalsKey::of(b"masks")));
    fs::remove_file(&a).expect("rename away");
    let b = f.photo("b.jpg", b"x");
    f.set(&b, b"x", &EditRecipe::default(), LocalsChange::Clear);
    fs::remove_file(&b).expect("rename back");
    f.photo("a.jpg", b"x");
    // The entry of `a.jpg` is marked gone and still has the key; the lookup answers with the newer reset.
    let (found, locals) = f.found(&a, b"x");
    assert!(
        matches!(&found, Match::Cloned { recipe, from } if recipe.is_neutral() && *from == b),
        "{found:?}"
    );
    assert_eq!(locals, None);

    f.set(&a, b"x", &exposure(5), LocalsChange::Keep);

    assert_eq!(f.found(&a, b"x"), (Match::Exact(exposure(5)), None));
    assert_eq!(f.develop(), json!({}));
}

#[test]
fn an_entry_with_only_masks_counts_as_an_edit_and_a_copy_takes_the_key() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");
    let key = LocalsKey::of(b"masks");
    f.set(&a, b"x", &EditRecipe::default(), LocalsChange::Set(key));

    let book = f.store().load().expect("load");
    assert!(book.entry(&a).expect("entry").changes_picture());

    let copy = f.photo("copy.jpg", b"x");
    let (found, locals) = f.found(&copy, b"x");
    assert!(matches!(found, Match::Cloned { .. }), "{found:?}");
    assert_eq!(locals, Some(key));
}

#[test]
fn copies_with_other_masks_are_ambiguous() {
    let f = Fixture::new();
    let (a, b) = (f.photo("a.jpg", b"x"), f.photo("b.jpg", b"x"));
    f.set(&a, b"x", &exposure(1), LocalsChange::Set(LocalsKey::of(b"one")));
    f.set(&b, b"x", &exposure(1), LocalsChange::Set(LocalsKey::of(b"two")));

    let copy = f.photo("copy.jpg", b"x");

    assert_eq!(f.found(&copy, b"x"), (Match::Ambiguous, None));
}

#[test]
fn many_photos_and_a_preset_keep_the_masks_of_each() {
    let f = Fixture::new();
    let (a, b) = (f.photo("a.jpg", b"x"), f.photo("b.jpg", b"yy"));
    let key = LocalsKey::of(b"masks");
    f.set(&a, b"x", &EditRecipe::default(), LocalsChange::Set(key));
    let values = PresetValues {
        exposure: 30,
        ..PresetValues::default()
    };
    let targets = [
        EditTarget {
            path: a.clone(),
            identity: identity(b"x"),
        },
        EditTarget {
            path: b.clone(),
            identity: identity(b"yy"),
        },
    ];

    let (batch, keys) = f
        .store()
        .update_many_with_keys(&targets, &|_, before| Some(values.apply_to(before)))
        .expect("update");

    assert_eq!(batch.updates.len(), 2);
    assert_eq!(keys, [Some(key), None]);
    assert_eq!(f.found(&a, b"x"), (Match::Exact(exposure(30)), Some(key)));
    assert_eq!(f.found(&b, b"yy"), (Match::Exact(exposure(30)), None));
}

#[test]
fn many_photos_keep_the_masks_of_a_rewritten_file_that_is_no_jpeg() {
    // A changed recipe, and one that becomes neutral.
    for after in [exposure(30), EditRecipe::default()] {
        let f = Fixture::new();
        let a = f.photo("a.tif", b"before");
        let key = LocalsKey::of(b"masks");
        f.set(&a, b"before", &exposure(5), LocalsChange::Set(key));
        f.photo("a.tif", b"rewritten");
        assert!(!identity(b"rewritten").jpeg);
        let targets = [EditTarget {
            path: a.clone(),
            identity: identity(b"rewritten"),
        }];

        let (batch, keys) = f
            .store()
            .update_many_with_keys(&targets, &|_, _| Some(after.clone()))
            .expect("update");

        assert_eq!(batch.updates.len(), 1);
        assert_eq!(keys, [Some(key)]);
        assert_eq!(f.found(&a, b"rewritten"), (Match::Exact(after), Some(key)));
    }
}

#[test]
fn a_preset_applied_to_a_recipe_keeps_its_masks() {
    let applied = PresetValues {
        contrast: 10,
        ..PresetValues::default()
    }
    .apply_to(&masked());

    assert_eq!(applied.locals, masked().locals);
    assert!(!masked().is_neutral());
    assert!(masked().without_locals().is_neutral());
}

#[test]
fn a_key_that_is_none_makes_the_entry_unreadable() {
    let f = Fixture::new();
    let a = f.photo("a.jpg", b"x");
    f.set(&a, b"x", &exposure(1), LocalsChange::Set(LocalsKey::of(b"masks")));
    let text = fs::read_to_string(&f.file).expect("read");
    fs::write(&f.file, text.replace(&LocalsKey::of(b"masks").to_hex(), "abc")).expect("write");

    assert_eq!(f.found(&a, b"x"), (Match::Unreadable, None));
}
