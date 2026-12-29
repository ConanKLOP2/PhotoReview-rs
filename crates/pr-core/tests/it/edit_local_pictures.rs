//! Local adjustments with pictures (locals version 6): mask pictures and removals, their stored form, the order of the
//! writes and the removal of unused files. Rust-only, no C# counterpart.

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, SystemTime};

use pr_core::abstractions::FileSystem;
use pr_core::edit::blob_store::{Blob, BlobKey, BlobKind, BlobShape, BlobStore};
use pr_core::edit::local::{
    EncodeError, Locals, MAX_BRUSH_POINTS, MAX_REMOVALS, Mask, MaskTone, Picture, PictureOrigin, Point, Range,
    RangeKind, Removal, RemovalMade, Shape, Stroke, Unreadable,
};
use pr_core::edit::local_store::{GetError, LocalStore, LocalsKey, PutError};
use pr_core::edit::recipe::{EditRecipe, RawRecipe};
use pr_core::edit::store::{EditStore, Fingerprint, LocalsChange};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::time::DateTimeUtc;
use pr_test_support::{FakeFileSystem, FaultInjectionFileSystem, FaultKind, FaultPlan, TempRoot};

const PHOTO: &str = r"C:\p\1.jpg";
const PRINT: Fingerprint = Fingerprint {
    hash: [1; 32],
    length: 1,
};

fn at(x: i32, y: i32) -> Point {
    Point { x, y }
}

fn blob(kind: BlobKind, value: u8) -> Blob {
    let bytes = match kind {
        BlobKind::Mask => 4,
        BlobKind::Patch => 16,
    };
    Blob {
        kind,
        shape: BlobShape {
            width: 2,
            height: 2,
            source_width: 200,
            source_height: 100,
        },
        pixels: vec![value; bytes],
    }
}

fn key_of(blob: &Blob) -> BlobKey {
    let scratch = BlobStore::new(Arc::new(FakeFileSystem::new()), PathBuf::from(r"C:\scratch"));
    scratch.put(blob).expect("key")
}

fn mask_of(shape: Shape, range: Option<Range>) -> Arc<Mask> {
    Arc::new(Mask {
        on: true,
        invert: false,
        shape,
        range,
        tone: MaskTone {
            exposure: -50,
            ..MaskTone::default()
        },
    })
}

fn picture(key: BlobKey, pixels: Option<Arc<Blob>>) -> Picture {
    Picture {
        key,
        origin: PictureOrigin::Sky,
        model: "m".to_owned(),
        version: "1".to_owned(),
        frame: (200, 100),
        pixels,
    }
}

fn stroke(points: Vec<Point>) -> Arc<Stroke> {
    Arc::new(Stroke {
        radius: 1_000,
        hardness: 50,
        flow: 100,
        erase: false,
        points,
    })
}

fn removal(patch: BlobKey, pixels: Option<Arc<Blob>>) -> Removal {
    Removal {
        on: true,
        strokes: vec![stroke(vec![at(10, 20), at(15, 18)])],
        patch,
        pixels,
        area: (at(0, 0), at(100, 200)),
        opacity: 90,
        feather: 5,
        raw: RawRecipe::default(),
        made: RemovalMade::default(),
    }
}

/// A picture mask and a removal, their pictures loaded; `value` makes the pictures differ.
fn content(value: u8) -> Locals {
    let mask = blob(BlobKind::Mask, value);
    let patch = blob(BlobKind::Patch, value);
    let shape = Shape::Picture(picture(key_of(&mask), Some(Arc::new(mask))));
    Locals {
        masks: vec![mask_of(shape, None)],
        spots: Vec::new(),
        removals: vec![Arc::new(removal(key_of(&patch), Some(Arc::new(patch))))],
    }
}

fn blob_keys(locals: &Locals) -> [BlobKey; 2] {
    let keys: Vec<BlobKey> = locals.blobs().map(|(_, key, _)| key).collect();
    keys.try_into().expect("two pictures")
}

fn only_removals(removals: Vec<Arc<Removal>>) -> Locals {
    Locals {
        removals,
        ..Locals::default()
    }
}

// ---- the stored form ----

#[test]
fn pictures_and_removals_are_version_6_and_round_trip_without_their_pixels() {
    let key = BlobKey::parse(&"ab".repeat(32)).expect("key");
    let locals = Locals {
        masks: vec![mask_of(Shape::Picture(picture(key, None)), None)],
        spots: Vec::new(),
        removals: vec![Arc::new(Removal {
            raw: RawRecipe {
                source: 1,
                exposure: 50,
                ..RawRecipe::default()
            },
            ..removal(key, None)
        })],
    };
    let hex = "ab".repeat(32);
    let expected = format!(
        r#"{{"masks":[{{"invert":false,"on":true,"shape":{{"blob":"{hex}","frame":[200,100],"model":"m","origin":"sky","type":"picture","version":"1"}},"tone":{{"exposure":-50}}}}],"removals":[{{"area":[[0,0],[100,200]],"feather":5,"on":true,"opacity":90,"patch":"{hex}","raw":{{"exposure":50,"profile":0,"recovery":0,"source":1,"temperature":0,"tint":0}},"strokes":[{{"erase":false,"flow":100,"hardness":50,"points":"10,20,5,-2","radius":1000}}]}}],"v":6}}"#
    );

    assert_eq!(locals.needed_version(), 6);
    assert_eq!(locals.encode().expect("encode"), expected);
    assert_eq!(Locals::decode(expected.as_bytes()), Ok(locals.clone()));
    assert_eq!(Locals::decode_for(expected.as_bytes(), 5), Err(Unreadable));
    assert_eq!(locals.encode_for(5), Err(EncodeError::Unsupported(6)));
    let early = expected.replace(r#""v":6"#, r#""v":5"#);
    assert_eq!(Locals::decode(early.as_bytes()), Err(Unreadable));
}

#[test]
fn a_removal_made_at_rendering_1_needs_version_10() {
    let key = BlobKey::parse(&"ab".repeat(32)).expect("key");
    let locals = only_removals(vec![Arc::new(Removal {
        raw: RawRecipe {
            base_exposure: Some(120),
            ..RawRecipe::switched_on()
        },
        ..removal(key, None)
    })]);

    assert_eq!(locals.needed_version(), 10);
    let text = locals.encode().expect("encode");
    assert_eq!(Locals::decode(text.as_bytes()), Ok(locals.clone()));
    assert_eq!(Locals::decode_for(text.as_bytes(), 9), Err(Unreadable));
}

#[test]
fn a_removal_made_for_a_camera_profile_needs_version_9() {
    let key = BlobKey::parse(&"ab".repeat(32)).expect("key");
    let locals = only_removals(vec![Arc::new(Removal {
        raw: RawRecipe {
            source: 1,
            camera_profile: Some(key),
            ..RawRecipe::default()
        },
        ..removal(key, None)
    })]);

    assert_eq!(locals.needed_version(), 9);
    let text = locals.encode().expect("encode");
    assert_eq!(Locals::decode(text.as_bytes()), Ok(locals.clone()));
    assert_eq!(Locals::decode_for(text.as_bytes(), 8), Err(Unreadable));
    assert_eq!(locals.encode_for(8), Err(EncodeError::Unsupported(9)));
}

#[test]
fn either_of_the_two_needs_version_6_and_empty_content_has_neither() {
    let [mask, patch] = blob_keys(&content(1));
    let pictured = Locals {
        masks: vec![mask_of(Shape::Picture(picture(mask, None)), None)],
        ..Locals::default()
    };
    let removed = only_removals(vec![Arc::new(removal(patch, None))]);
    for locals in [pictured, removed] {
        assert!(!locals.is_empty());
        assert_eq!(locals.needed_version(), 6);
    }
}

#[test]
fn content_of_version_5_keeps_its_bytes() {
    let range = Range {
        invert: false,
        kind: RangeKind::default_luma(),
    };
    let locals = Locals {
        masks: vec![mask_of(Shape::All, Some(range))],
        ..Locals::default()
    };
    let expected = r#"{"masks":[{"invert":false,"on":true,"range":{"from":0,"invert":false,"soft_from":10,"soft_to":10,"to":100,"type":"luma"},"shape":{"type":"all"},"tone":{"exposure":-50}}],"v":5}"#;
    assert_eq!(locals.encode().expect("encode"), expected);
}

#[test]
fn pixels_do_not_count_for_equality() {
    let loaded = content(1);
    let text = loaded.encode().expect("encode");
    let decoded = Locals::decode(text.as_bytes()).expect("decode");
    assert!(decoded.blobs().all(|(_, _, pixels)| pixels.is_none()));
    assert_eq!(decoded, loaded);
    assert_ne!(content(2), loaded);
}

/// An edit that counts as equal is never saved, so each value has to count.
#[test]
fn every_value_of_a_picture_and_of_a_removal_counts_for_equality() {
    let key = key_of(&blob(BlobKind::Mask, 1));
    let other = key_of(&blob(BlobKind::Mask, 2));
    let same = picture(key, None);
    let changed: [fn(&mut Picture); 4] = [
        |picture| picture.origin = PictureOrigin::Subject,
        |picture| picture.model = "n".to_owned(),
        |picture| picture.version = "2".to_owned(),
        |picture| picture.frame = (200, 101),
    ];
    for (at, change) in changed.iter().enumerate() {
        let mut picture = same.clone();
        change(&mut picture);
        assert_ne!(picture, same, "{at}");
        assert_ne!(format!("{picture:?}"), format!("{same:?}"), "{at}");
    }
    assert_ne!(picture(other, None), same);

    let same = removal(key, None);
    let changed: [fn(&mut Removal); 7] = [
        |removal| removal.on = !removal.on,
        |removal| removal.strokes.clear(),
        |removal| removal.area.1.x += 1,
        |removal| removal.opacity -= 1,
        |removal| removal.feather += 1,
        |removal| removal.raw.exposure += 1,
        |removal| removal.made.of = Some(PRINT),
    ];
    for (at, change) in changed.iter().enumerate() {
        let mut removal = same.clone();
        change(&mut removal);
        assert_ne!(removal, same, "{at}");
        assert_ne!(format!("{removal:?}"), format!("{same:?}"), "{at}");
    }
    assert_ne!(removal(other, None), same);
}

#[test]
fn removals_their_points_and_model_names_have_limits() {
    let [mask, patch] = blob_keys(&content(1));
    let one = Arc::new(removal(patch, None));
    let full = only_removals(vec![Arc::clone(&one); MAX_REMOVALS]);
    let text = full.encode().expect("sixteen");
    assert_eq!(Locals::decode(text.as_bytes()), Ok(full));
    let more = only_removals(vec![Arc::clone(&one); MAX_REMOVALS + 1]);
    assert_eq!(more.encode(), Err(EncodeError::TooManyRemovals));
    let mut document: serde_json::Value = serde_json::from_str(&text).expect("JSON");
    let list = document["removals"].as_array_mut().expect("removals");
    let again = list[0].clone();
    list.push(again);
    assert_eq!(Locals::decode(document.to_string().as_bytes()), Err(Unreadable));

    // The points of a removal and of a brush mask share one budget.
    let brush = Shape::Brush {
        strokes: vec![stroke(vec![at(1, 1); MAX_BRUSH_POINTS - 1])],
    };
    let shared = Locals {
        masks: vec![mask_of(brush, None)],
        spots: Vec::new(),
        removals: vec![one],
    };
    assert_eq!(shared.encode(), Err(EncodeError::TooManyPoints));

    let named = Picture {
        model: "m".repeat(65),
        ..picture(mask, None)
    };
    let locals = Locals {
        masks: vec![mask_of(Shape::Picture(named), None)],
        ..Locals::default()
    };
    assert_eq!(locals.encode(), Err(EncodeError::BadModelName));
}

#[test]
fn the_numbers_of_a_removal_are_clamped() {
    let [_, patch] = blob_keys(&content(1));
    let wild = only_removals(vec![Arc::new(Removal {
        area: (at(50, 60), at(40, 70)),
        opacity: 0,
        feather: 101,
        ..removal(patch, None)
    })]);
    let expected = only_removals(vec![Arc::new(Removal {
        area: (at(50, 60), at(50, 70)),
        opacity: 1,
        feather: 100,
        ..removal(patch, None)
    })]);
    let text = wild.encode().expect("encode");
    assert_eq!(Locals::decode(text.as_bytes()), Ok(expected));
}

// ---- the files ----

fn stores(files: &Arc<dyn FileSystem>, root: &TempRoot) -> (LocalStore, BlobStore, EditStore) {
    (
        LocalStore::new(Arc::clone(files), root.join("edit-locals")),
        BlobStore::new(Arc::clone(files), root.join("edit-blobs")),
        EditStore::new(Arc::clone(files), root.join("edits.json")),
    )
}

fn real(root: &TempRoot) -> (LocalStore, BlobStore, EditStore) {
    let files: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
    stores(&files, root)
}

/// What a save does: the files first, then the reference under the lock of `edits.json`.
fn save((locals, blobs, edits): &(LocalStore, BlobStore, EditStore), content: &Locals) -> Option<LocalsKey> {
    let key = locals.put_with(blobs, content).ok()?;
    let check = || locals.restore_with(blobs, key, content);
    edits
        .save_with_check(PHOTO, PRINT, &EditRecipe::default(), LocalsChange::Set(key), &check)
        .ok()?;
    Some(key)
}

#[test]
fn a_loaded_content_has_the_pictures_it_was_stored_with() {
    let root = TempRoot::new("pictures-load");
    let stores = real(&root);
    let key = save(&stores, &content(1)).expect("save");
    let (locals, blobs, _) = &stores;

    let loaded = locals.get_with(blobs, key).expect("get");

    assert_eq!(loaded, content(1));
    let pixels: Vec<Option<Blob>> = loaded.blobs().map(|(_, _, pixels)| pixels.cloned()).collect();
    assert_eq!(pixels, [Some(blob(BlobKind::Mask, 1)), Some(blob(BlobKind::Patch, 1))]);
}

#[test]
fn a_missing_or_damaged_picture_is_told_and_never_made_up() {
    let root = TempRoot::new("pictures-lost");
    let stores = real(&root);
    let key = save(&stores, &content(1)).expect("save");
    let (locals, blobs, _) = &stores;
    for blob_key in blob_keys(&content(1)) {
        let path = blobs.path(blob_key);
        let whole = fs::read(&path).expect("read");
        fs::write(&path, &whole[..whole.len() - 1]).expect("damage");
        assert!(matches!(locals.get_with(blobs, key), Err(GetError::Damaged)));
        fs::remove_file(&path).expect("remove");
        assert!(matches!(locals.get_with(blobs, key), Err(GetError::Missing)));
        fs::write(&path, whole).expect("put back");
    }
    assert_eq!(locals.get_with(blobs, key).expect("get"), content(1));
}

#[test]
fn a_picture_of_the_other_kind_is_unreadable_and_is_not_stored() {
    let root = TempRoot::new("pictures-kind");
    let (locals, blobs, _) = real(&root);
    let patch = blobs.put(&blob(BlobKind::Patch, 1)).expect("patch");
    let wrong = Locals {
        masks: vec![mask_of(Shape::Picture(picture(patch, None)), None)],
        ..Locals::default()
    };
    let key = locals.put(&wrong).expect("put");
    assert!(matches!(locals.get_with(&blobs, key), Err(GetError::Unreadable)));

    let loaded = Shape::Picture(picture(patch, Some(Arc::new(blob(BlobKind::Patch, 1)))));
    let wrong = Locals {
        masks: vec![mask_of(loaded, None)],
        ..Locals::default()
    };
    assert!(matches!(locals.put_with(&blobs, &wrong), Err(PutError::Io(_))));
}

#[test]
fn content_whose_picture_is_neither_loaded_nor_there_is_not_stored() {
    let root = TempRoot::new("pictures-absent");
    let (locals, blobs, _) = real(&root);
    let text = content(1).encode().expect("encode");
    let unloaded = Locals::decode(text.as_bytes()).expect("decode");

    assert!(matches!(locals.put_with(&blobs, &unloaded), Err(PutError::Io(_))));
    assert!(!root.join("edit-locals").exists());

    locals.put_with(&blobs, &content(1)).expect("loaded");
    let key = locals.put_with(&blobs, &unloaded).expect("there already");
    let [mask, _] = blob_keys(&unloaded);
    fs::remove_file(blobs.path(mask)).expect("remove");
    assert!(locals.restore_with(&blobs, key, &unloaded).is_err());
}

#[test]
fn a_crash_between_two_writes_never_leaves_a_reference_to_a_missing_file() {
    let content = content(1);
    let setup = || {
        let root = TempRoot::new("pictures-crash");
        let disk = Arc::new(FakeFileSystem::new());
        let faults = Arc::new(FaultInjectionFileSystem::new(Arc::clone(&disk)));
        let files: Arc<dyn FileSystem> = Arc::clone(&faults) as _;
        let stores = stores(&files, &root);
        faults.arm(None);
        (root, disk, faults, stores)
    };
    let (_root, _, faults, clean) = setup();
    save(&clean, &content).expect("save");
    let steps = faults.kinds();

    for (index, step) in steps.iter().enumerate() {
        for kind in FaultKind::ALL.into_iter().filter(|kind| kind.applies(step)) {
            let what = format!("{kind:?} at {index} {step}");
            let (root, disk, faults, faulty) = setup();
            faults.arm(Some(FaultPlan { at: index + 1, kind }));
            let saved = save(&faulty, &content);
            faults.arm(None);

            let key = LocalsKey::of(content.encode().expect("encode").as_bytes());
            let edits = disk.file_content(root.join("edits.json")).unwrap_or_default();
            let named = String::from_utf8_lossy(&edits).contains(&key.to_hex());
            assert!(named || saved.is_none(), "{what}");
            let (locals, blobs, _) = &faulty;
            // A locals file written before its pictures would show here: `edits.json` names no key yet then.
            if named || disk.file_content(locals.path(key)).is_some() {
                assert_eq!(locals.get_with(blobs, key).expect(&what), content, "{what}");
            }
            assert_eq!(save(&faulty, &content), Some(key), "{what}");
        }
    }
}

// ---- removing unused files ----

/// Sets the write time of `file` to 31 days ago.
fn age(file: &Path) {
    let then = SystemTime::now()
        .checked_sub(Duration::from_secs(31 * 86_400))
        .expect("a time");
    let file = File::options().write(true).open(file).expect("open");
    file.set_modified(then).expect("set the write time");
}

fn age_folder(folder: &Path) {
    for entry in fs::read_dir(folder).expect("folder") {
        age(&entry.expect("entry").path());
    }
}

fn pictures_there(blobs: &BlobStore, locals: &Locals) -> [bool; 2] {
    blob_keys(locals).map(|key| blobs.exists(key))
}

fn sweep((locals, blobs, edits): &(LocalStore, BlobStore, EditStore)) -> usize {
    locals
        .remove_unused_with_blobs(edits, blobs, DateTimeUtc::now())
        .expect("remove")
}

#[test]
fn pictures_go_with_the_last_file_that_names_them() {
    let root = TempRoot::new("pictures-unused");
    let stores = real(&root);
    let (locals, blobs, edits) = &stores;
    let [named, versioned, young, unused] = [1, 2, 3, 4].map(content);
    save(&stores, &named).expect("save");
    let version = locals.put_with(blobs, &versioned).expect("put");
    edits
        .add_version_with(
            PHOTO,
            PRINT,
            "kept",
            &EditRecipe::default(),
            LocalsChange::Set(version),
            &|| Ok(()),
        )
        .expect("version");
    let young_key = locals.put_with(blobs, &young).expect("put");
    let unused_key = locals.put_with(blobs, &unused).expect("put");
    age_folder(&root.join("edit-locals"));
    age_folder(&root.join("edit-blobs"));
    // A file that is not old yet keeps its pictures, however old they are.
    File::options()
        .write(true)
        .open(locals.path(young_key))
        .expect("open")
        .set_modified(SystemTime::now())
        .expect("set the write time");

    assert_eq!(sweep(&stores), 3);

    assert!(!locals.path(unused_key).exists());
    assert_eq!(pictures_there(blobs, &unused), [false, false]);
    for kept in [&named, &versioned, &young] {
        assert_eq!(pictures_there(blobs, kept), [true, true]);
    }
}

#[test]
fn a_young_picture_stays() {
    let root = TempRoot::new("pictures-young");
    let stores = real(&root);
    save(&stores, &content(1)).expect("save");
    let other = content(2);
    for (_, _, pixels) in other.blobs() {
        stores.1.put(pixels.expect("loaded")).expect("put");
    }

    assert_eq!(sweep(&stores), 0);
    assert_eq!(pictures_there(&stores.1, &other), [true, true]);
}

#[test]
fn one_unreadable_file_of_local_adjustments_keeps_every_picture() {
    let root = TempRoot::new("pictures-unreadable");
    let stores = real(&root);
    let (locals, blobs, _) = &stores;
    save(&stores, &content(1)).expect("save");
    let other = content(2);
    for (_, _, pixels) in other.blobs() {
        blobs.put(pixels.expect("loaded")).expect("put");
    }
    age_folder(&root.join("edit-blobs"));
    // Of a later version, and young: it stays, and what it names cannot be told.
    let newer = br#"{"v":11}"#;
    fs::write(locals.path(LocalsKey::of(newer)), newer).expect("write");

    assert_eq!(sweep(&stores), 0);
    assert_eq!(pictures_there(blobs, &other), [true, true]);

    fs::remove_file(locals.path(LocalsKey::of(newer))).expect("remove");
    assert_eq!(sweep(&stores), 2);
    assert_eq!(pictures_there(blobs, &other), [false, false]);
    assert_eq!(pictures_there(blobs, &content(1)), [true, true]);
}

#[test]
fn a_picture_removed_by_another_window_is_written_again_before_it_is_named() {
    let root = TempRoot::new("pictures-windows");
    let first = real(&root);
    let second = real(&root);
    save(&first, &content(1)).expect("an edits file to read");
    // Old pictures of an earlier edit that the second window applies again.
    let again = content(2);
    let (locals, blobs, edits) = &second;
    for (_, _, pixels) in again.blobs() {
        blobs.put(pixels.expect("loaded")).expect("put");
    }
    age_folder(&root.join("edit-blobs"));
    let key = LocalsKey::of(again.encode().expect("encode").as_bytes());

    // The second window has not written its file when the first one removes.
    assert_eq!(sweep(&first), 2);
    assert_eq!(pictures_there(blobs, &again), [false, false]);
    let check = || locals.restore_with(blobs, key, &again);
    edits
        .save_with_check(PHOTO, PRINT, &EditRecipe::default(), LocalsChange::Set(key), &check)
        .expect("save");

    assert_eq!(locals.get_with(blobs, key).expect("get"), again);
}

#[test]
fn an_old_temporary_file_among_the_pictures_is_removed_without_edits_json() {
    let root = TempRoot::new("pictures-temps");
    let stores = real(&root);
    let folder = root.join("edit-blobs");
    fs::create_dir_all(&folder).expect("folder");
    let [old, young, other] = ["old.tmp", "young.tmp", "old.other"].map(|name| folder.join(name));
    for path in [&old, &young, &other] {
        fs::write(path, b"part").expect("write");
    }
    age(&old);
    age(&other);

    assert_eq!(sweep(&stores), 1);

    assert_eq!([old.exists(), young.exists(), other.exists()], [false, true, true]);
}

#[test]
fn what_a_patch_was_made_from_round_trips_and_another_picture_loses_the_pixels() {
    let patch = blob(BlobKind::Patch, 3);
    let key = key_of(&patch);
    let other = Fingerprint {
        hash: [2; 32],
        length: 1,
    };
    let locals = only_removals(vec![Arc::new(Removal {
        made: RemovalMade {
            of: Some(PRINT),
            noise: Some((key, 60)),
        },
        ..removal(key, Some(Arc::new(patch)))
    })]);

    let text = locals.encode().expect("encode");
    assert_eq!(Locals::decode(text.as_bytes()), Ok(locals.clone()));

    let locals = Arc::new(locals);
    assert!(Arc::ptr_eq(&Arc::clone(&locals).for_picture(PRINT), &locals));
    let elsewhere = Arc::clone(&locals).for_picture(other);
    assert!(elsewhere.removals[0].pixels.is_none());
    assert_eq!(*elsewhere, *locals, "only the pixels differ");
}

#[test]
fn an_intact_picture_file_is_kept_without_looking_at_the_loaded_pixels() {
    let root = TempRoot::new("pictures-intact");
    let (locals, blobs, _) = real(&root);
    let patch = blob(BlobKind::Patch, 1);
    let key = blobs.put(&patch).expect("patch");
    age(&blobs.path(key));
    let written = |path: PathBuf| fs::metadata(path).and_then(|file| file.modified()).expect("write time");
    let aged = written(blobs.path(key));
    // Other pixels under the key: hashing them would refuse the save.
    let other = blob(BlobKind::Patch, 2);
    let content = only_removals(vec![Arc::new(removal(key, Some(Arc::new(other.clone()))))]);

    locals.put_with(&blobs, &content).expect("kept");

    assert!(!blobs.exists(key_of(&other)));
    assert!(written(blobs.path(key)) > aged, "kept from the removal of unused files");

    fs::write(blobs.path(key), b"damaged").expect("damage");
    let content = only_removals(vec![Arc::new(removal(key, Some(Arc::new(patch.clone()))))]);
    locals.put_with(&blobs, &content).expect("written again");
    assert_eq!(blobs.get(key).expect("get"), patch);
}
