//! Camera calibration as a stored value: `edits.json`, versions, presets and copy/paste. Rust-only, no C# counterpart.

use std::fs;
use std::path::Path;
use std::sync::Arc;

use pr_core::edit::preset::{EditClipboard, PresetStore, PresetValues};
use pr_core::edit::recipe::{Calibration, DevelopTone, EditRecipe};
use pr_core::edit::store::{EditStore, Fingerprint, Match, PhotoIdentity};
use pr_core::io::physical::PhysicalFileSystem;
use pr_test_support::TempRoot;
use serde_json::{Value, json};

const PHOTO: &str = r"C:\p\1.jpg";
const PRINT: Fingerprint = Fingerprint {
    hash: [1; 32],
    length: 1,
};

const EVERY_VALUE: Calibration = Calibration {
    red_hue: 1,
    red_saturation: -2,
    green_hue: 3,
    green_saturation: -4,
    blue_hue: 100,
    blue_saturation: -100,
    shadow_tint: 7,
};

fn edits(root: &TempRoot) -> EditStore {
    EditStore::new(Arc::new(PhysicalFileSystem), root.join("edits.json"))
}

fn presets(root: &TempRoot) -> PresetStore {
    PresetStore::new(Arc::new(PhysicalFileSystem), root.join("presets.json"))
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

fn calibrated(calibration: Calibration) -> EditRecipe {
    EditRecipe {
        develop: DevelopTone {
            highlights: -40,
            calibration,
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    }
}

fn every_value_stored() -> Value {
    json!({"highlights": -40, "process": 8, "calibration": {"red_hue": 1, "red_saturation": -2, "green_hue": 3,
        "green_saturation": -4, "blue_hue": 100, "blue_saturation": -100, "shadow_tint": 7}})
}

#[test]
fn an_entry_and_a_version_store_it_with_process_8_and_read_it_back() {
    let root = TempRoot::new("calibration-entry");
    let store = edits(&root);
    let recipe = calibrated(EVERY_VALUE);

    store.save(PHOTO, PRINT, &recipe).expect("save");
    store.add_version(PHOTO, PRINT, "Look", &recipe).expect("version");

    let file = json_of(&root.join("edits.json"));
    assert_eq!(file["edits"][0]["develop"], every_value_stored());
    assert_eq!(file["versions"][0]["develop"], every_value_stored());
    assert_eq!(found(&store), Match::Exact(recipe));
}

#[test]
fn only_the_values_that_are_set_are_written_and_a_neutral_one_writes_nothing() {
    let root = TempRoot::new("calibration-neutral");
    let store = edits(&root);
    let one = Calibration {
        shadow_tint: -5,
        ..Calibration::default()
    };

    store.save(PHOTO, PRINT, &calibrated(one)).expect("save");
    assert_eq!(
        json_of(&root.join("edits.json"))["edits"][0]["develop"],
        json!({"highlights": -40, "process": 8, "calibration": {"shadow_tint": -5}})
    );

    store
        .save(PHOTO, PRINT, &calibrated(Calibration::default()))
        .expect("save");
    assert_eq!(
        json_of(&root.join("edits.json"))["edits"][0]["develop"],
        json!({"highlights": -40})
    );
}

#[test]
fn a_value_outside_the_range_is_clamped_and_unknown_develop_keys_stay() {
    let root = TempRoot::new("calibration-clamp");
    let store = edits(&root);
    store.save(PHOTO, PRINT, &calibrated(EVERY_VALUE)).expect("save");
    let file = root.join("edits.json");
    let mut value = json_of(&file);
    value["edits"][0]["develop"]["future_value"] = json!(3);
    value["edits"][0]["develop"]["calibration"] = json!({"red_hue": 500, "shadow_tint": -500});
    fs::write(&file, value.to_string()).expect("write");

    let clamped = Calibration {
        red_hue: 100,
        shadow_tint: -100,
        ..Calibration::default()
    };
    assert_eq!(found(&store), Match::Exact(calibrated(clamped)));

    store.save(PHOTO, PRINT, &calibrated(EVERY_VALUE)).expect("save");
    assert_eq!(json_of(&file)["edits"][0]["develop"]["future_value"], 3);
}

#[test]
fn a_damaged_value_makes_the_edit_unreadable_and_it_is_not_overwritten() {
    let root = TempRoot::new("calibration-bad");
    let store = edits(&root);
    store.save(PHOTO, PRINT, &calibrated(EVERY_VALUE)).expect("save");
    let file = root.join("edits.json");
    let good = json_of(&file);

    for damaged in [
        json!(null),
        json!(3),
        json!([1, 2]),
        json!({"red_hue": "5"}),
        json!({"red_hue": 1.5}),
        json!({"later": 1}),
    ] {
        let mut changed = good.clone();
        changed["edits"][0]["develop"]["calibration"] = damaged.clone();
        fs::write(&file, changed.to_string()).expect("write");

        assert_eq!(found(&store), Match::Unreadable, "{damaged}");
        let saved = store.save(PHOTO, PRINT, &EditRecipe::default());
        assert!(saved.is_err(), "{damaged}: {saved:?}");
        assert_eq!(json_of(&file), changed, "{damaged}");
    }
}

#[test]
fn a_preset_and_a_paste_carry_it_under_the_marker_8() {
    let root = TempRoot::new("calibration-preset");
    let store = presets(&root);
    let recipe = calibrated(EVERY_VALUE);
    let values = PresetValues::of(&recipe);

    store.save("a", values.clone(), None).expect("save");

    let develop = json_of(&root.join("presets.json"))["presets"][0]["develop"].clone();
    assert_eq!(develop["stamp"]["fields"], 8);
    assert_eq!(develop["process"], 8);
    assert_eq!(store.load().expect("load")[0].values, values);

    let mut clipboard = EditClipboard::default();
    clipboard.copy(&recipe);
    assert_eq!(clipboard.paste(&EditRecipe::default()), Some(recipe));
}

#[test]
fn a_stamp_without_the_marker_8_counts_as_no_calibration() {
    let root = TempRoot::new("calibration-old-preset");
    // The second holds a shape no build writes: it is left over, so it must not hide the preset.
    let stamp = r#""stamp":{"exposure":0,"temperature":0,"tint":0,"contrast":0,"fields":7}"#;
    let preset = |name: &str, calibration: &str| {
        format!(r#"{{"name":"{name}","develop":{{"highlights":-5,"calibration":{calibration},{stamp}}}}}"#)
    };
    fs::write(
        root.join("presets.json"),
        format!(
            r#"{{"version":1,"presets":[{},{}]}}"#,
            preset("a", r#"{"red_hue":9}"#),
            preset("b", "3")
        ),
    )
    .expect("write");

    let loaded = presets(&root).load().expect("load");

    let expected = DevelopTone {
        highlights: -5,
        ..DevelopTone::default()
    };
    assert_eq!(loaded.len(), 2);
    assert!(
        loaded.iter().all(|preset| preset.values.develop == expected),
        "{loaded:?}"
    );
}
