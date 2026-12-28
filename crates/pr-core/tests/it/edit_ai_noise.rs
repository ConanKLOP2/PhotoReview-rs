//! AI noise reduction as a stored value: the `develop` object of an entry and of a version, what keeps its denoised
//! picture, and what never carries it. Rust-only, no C# counterpart.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use pr_core::abstractions::FileSystem;
use pr_core::edit::blob_store::{BlobKey, BlobShape, BlobStore};
use pr_core::edit::local_store::LocalStore;
use pr_core::edit::preset::{EditClipboard, PresetStore, PresetValues};
use pr_core::edit::recipe::{AiNoise, DevelopTone, EditRecipe, RawRecipe};
use pr_core::edit::store::{EditStore, Fingerprint, Match, PhotoIdentity};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_core::time::DateTimeUtc;
use pr_test_support::TempRoot;
use serde_json::{Value, json};

const PHOTO: &str = r"C:\p\1.jpg";
const PRINT: Fingerprint = Fingerprint {
    hash: [1; 32],
    length: 1,
};

fn files() -> Arc<dyn FileSystem> {
    Arc::new(PhysicalFileSystem)
}

fn edits(root: &TempRoot) -> EditStore {
    EditStore::new(files(), root.join("edits.json"))
}

fn json_of(file: &Path) -> Value {
    serde_json::from_str(&fs::read_to_string(file).expect("read")).expect("json")
}

fn found(store: &EditStore) -> Match {
    let identity = PhotoIdentity {
        fingerprint: PRINT,
        jpeg: true,
    };
    store.load().expect("load").find(PHOTO, &identity, &|_| true)
}

fn developed() -> EditRecipe {
    EditRecipe {
        develop: DevelopTone {
            highlights: -40,
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    }
}

fn denoised(base: BlobKey, strength: u8) -> EditRecipe {
    EditRecipe {
        ai_noise: Some(Arc::new(AiNoise {
            base,
            model: "rawnind".to_owned(),
            version: "1".to_owned(),
            strength,
        })),
        ..developed()
    }
}

fn some_key() -> BlobKey {
    BlobKey::parse(&"ab".repeat(32)).expect("key")
}

fn stored_develop(base: BlobKey, strength: u8) -> Value {
    json!({"highlights": -40, "process": 7,
        "ai_noise": {"base": base.to_hex(), "model": "rawnind", "version": "1", "strength": strength}})
}

#[test]
fn an_entry_stores_it_with_process_7_and_keeps_the_picture_at_strength_0() {
    let root = TempRoot::new("ai-noise-entry");
    let store = edits(&root);

    for strength in [60, 0] {
        let recipe = denoised(some_key(), strength);
        store.save(PHOTO, PRINT, &recipe).expect("save");

        let entry = &json_of(&root.join("edits.json"))["edits"][0];
        assert_eq!(entry["develop"], stored_develop(some_key(), strength));
        assert_eq!(found(&store), Match::Exact(recipe));
    }
}

#[test]
fn a_photo_without_it_has_the_entry_it_had_before() {
    let root = TempRoot::new("ai-noise-without");

    edits(&root).save(PHOTO, PRINT, &developed()).expect("save");

    assert_eq!(
        json_of(&root.join("edits.json"))["edits"][0],
        json!({"path": PHOTO, "hash": "01".repeat(32), "length": 1, "exposure": 0, "temperature": 0, "tint": 0,
            "contrast": 0, "develop": {"highlights": -40}})
    );
}

#[test]
fn a_bad_value_makes_the_edit_unreadable_and_it_is_not_overwritten() {
    let root = TempRoot::new("ai-noise-bad");
    let store = edits(&root);
    store.save(PHOTO, PRINT, &denoised(some_key(), 60)).expect("save");
    let file = root.join("edits.json");
    let good = json_of(&file);

    for (field, value) in [("strength", json!(101)), ("base", json!("abc")), ("later", json!(1))] {
        let mut changed = good.clone();
        changed["edits"][0]["develop"]["ai_noise"][field] = value;
        fs::write(&file, changed.to_string()).expect("write");

        assert_eq!(found(&store), Match::Unreadable, "{field}");
        let saved = store.save(PHOTO, PRINT, &developed());
        assert!(matches!(saved, Err(StoreError::Newer)), "{field}: {saved:?}");
        assert_eq!(json_of(&file), changed, "{field}");
    }
}

#[test]
fn a_stored_version_carries_it_with_the_same_process() {
    let root = TempRoot::new("ai-noise-version");
    let store = edits(&root);
    let recipe = denoised(some_key(), 60);

    store.add_version(PHOTO, PRINT, "denoised", &recipe).expect("add");

    let record = &json_of(&root.join("edits.json"))["versions"][0];
    assert_eq!(record["develop"], stored_develop(some_key(), 60));
    let versions = store.versions(PHOTO, PRINT).expect("list");
    assert!(versions[0].readable);
    assert_eq!(versions[0].recipe, recipe);
}

#[test]
fn a_paste_and_a_preset_leave_it_out_and_keep_that_of_the_target() {
    let root = TempRoot::new("ai-noise-preset");
    let source = denoised(some_key(), 60);
    let other = BlobKey::parse(&"cd".repeat(32)).expect("key");
    let target = EditRecipe {
        develop: DevelopTone::default(),
        ..denoised(other, 30)
    };

    let mut clipboard = EditClipboard::default();
    clipboard.copy(&source);
    assert_eq!(clipboard.paste(&EditRecipe::default()), Some(developed()));
    assert_eq!(clipboard.paste(&target), Some(denoised(other, 30)));

    let file: PathBuf = root.join("presets.json");
    let presets = PresetStore::new(files(), file.clone());
    presets.save("denoised", PresetValues::of(&source), None).expect("save");
    assert!(!fs::read_to_string(&file).expect("read").contains("ai_noise"));
    let values = presets.load().expect("load").remove(0).values;
    assert_eq!(values.apply_to(&target), denoised(other, 30));
}

/// Sets the write time of `file` to 31 days ago.
fn age(file: &Path) {
    let then = SystemTime::now()
        .checked_sub(Duration::from_secs(31 * 86_400))
        .expect("a time");
    let file = File::options().write(true).open(file).expect("open");
    file.set_modified(then).expect("set the write time");
}

fn base(blobs: &BlobStore, content: &[u8]) -> BlobKey {
    let shape = BlobShape {
        width: 2,
        height: 2,
        source_width: 2,
        source_height: 2,
    };
    let mut source = content;
    let key = blobs.put_base(shape, content.len() as u64, &mut source).expect("put");
    age(&blobs.path(key));
    key
}

#[test]
fn a_picture_named_only_by_a_version_or_a_backup_is_not_removed() {
    for place in ["version", "backup"] {
        let root = TempRoot::new("ai-noise-unused");
        let edits = edits(&root);
        let locals = LocalStore::new(files(), root.join("edit-locals"));
        let blobs = BlobStore::new(files(), root.join("edit-blobs"));
        fs::create_dir_all(root.join("edit-locals")).expect("folder");
        let named = base(&blobs, b"named");
        let unused = base(&blobs, b"unused");
        if place == "version" {
            edits
                .add_version(PHOTO, PRINT, "denoised", &denoised(named, 0))
                .expect("add");
        } else {
            let content = json!({"version": 1, "develop_backup": [{"path": PHOTO, "hash": "01".repeat(32),
                "length": 1, "develop": stored_develop(named, 60)}]});
            fs::write(root.join("edits.json"), content.to_string()).expect("write");
        }

        let removed = locals
            .remove_unused_with_blobs(&edits, &blobs, DateTimeUtc::now())
            .expect("remove");

        assert_eq!(removed, 1, "{place}");
        assert!(blobs.exists(named), "{place}");
        assert!(!blobs.exists(unused), "{place}");
    }
}

#[test]
fn a_camera_profile_an_edit_names_is_not_removed() {
    let root = TempRoot::new("camera-profile-unused");
    let edits = edits(&root);
    let locals = LocalStore::new(files(), root.join("edit-locals"));
    let blobs = BlobStore::new(files(), root.join("edit-blobs"));
    fs::create_dir_all(root.join("edit-locals")).expect("folder");
    let named = blobs.put_profile(b"named").expect("put");
    let unused = blobs.put_profile(b"unused").expect("put");
    age(&blobs.path(named));
    age(&blobs.path(unused));
    let recipe = EditRecipe {
        raw: RawRecipe {
            source: 1,
            camera_profile: Some(named),
            ..RawRecipe::default()
        },
        ..EditRecipe::default()
    };
    edits.save(PHOTO, PRINT, &recipe).expect("save");

    let removed = locals
        .remove_unused_with_blobs(&edits, &blobs, DateTimeUtc::now())
        .expect("remove");

    assert_eq!(removed, 1);
    assert_eq!(blobs.get_profile(named).expect("kept"), b"named");
    assert!(!blobs.exists(unused));
}

#[test]
fn a_paste_keeps_the_camera_profile_of_the_target() {
    let profiled = |key: &str| EditRecipe {
        raw: RawRecipe {
            source: 1,
            camera_profile: BlobKey::parse(&key.repeat(32)),
            ..RawRecipe::default()
        },
        ..EditRecipe::default()
    };
    let mut clipboard = EditClipboard::default();
    clipboard.copy(&profiled("ab"));

    for target in [profiled("cd"), EditRecipe::default()] {
        let pasted = clipboard.paste(&target).expect("pasted");
        assert_eq!(pasted.raw, target.raw);
    }
}
