//! Presets and copy/paste (`docs/LIGHTROOM-PLAN.md`, E5) on real files under a `TempRoot`. Rust-only, no C#
//! counterpart.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use pr_core::edit::preset::{
    EditClipboard, MAX_NAME_CHARS, Preset, PresetChange, PresetStore, PresetValues, SaveOutcome, preset_name,
};
use pr_core::edit::recipe::{
    Calibration, ColorMix, CropRecipe, Curves, Detail, DevelopTone, EditRecipe, Geometry, Grading, Grain, Perspective,
    PointCurve, Presence, RawRecipe, Vignette,
};
use pr_core::edit::store::{EditStore, Fingerprint};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_test_support::TempRoot;

struct Fixture {
    root: TempRoot,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("presets");
        let file = root.path().join("data").join("presets.json");
        Self { root, file }
    }

    fn store(&self) -> PresetStore {
        PresetStore::new(Arc::new(PhysicalFileSystem), self.file.clone())
    }

    fn text(&self) -> String {
        fs::read_to_string(&self.file).expect("presets.json")
    }

    fn put(&self, content: &[u8]) {
        fs::create_dir_all(self.file.parent().expect("folder")).expect("folder");
        fs::write(&self.file, content).expect("write");
    }
}

const CROP: CropRecipe = CropRecipe {
    ratio_width: 3,
    ratio_height: 2,
    size: 900,
    offset_x: -100,
    offset_y: 50,
};

fn values(exposure: i32, temperature: i32, tint: i32, contrast: i32) -> PresetValues {
    PresetValues {
        perspective: None,
        exposure,
        temperature,
        tint,
        contrast,
        develop: DevelopTone::default(),
    }
}

const DEVELOP: DevelopTone = DevelopTone {
    highlights: -40,
    shadows: 30,
    whites: 20,
    blacks: -10,
    vibrance: 50,
    saturation: -60,
    curve: [1, -2, 3],
    curves: None,
    mix: ColorMix {
        hue: [0; 8],
        saturation: [0; 8],
        luminance: [0; 8],
    },
    grading: Grading {
        hue: [0; 4],
        saturation: [0; 4],
        luminance: [0; 4],
        blending: 0,
        balance: 0,
    },
    detail: Detail {
        sharpen: 0,
        radius: 0,
        threshold: 0,
        noise_luminance: 0,
        noise_color: 0,
    },
    vignette: Vignette {
        amount: 0,
        midpoint: 0,
        feather: 0,
    },
    presence: Presence {
        clarity: 0,
        dehaze: 0,
        texture: 0,
    },
    grain: Grain {
        amount: 0,
        size: 0,
        roughness: 0,
        seed: 0,
    },
    calibration: Calibration {
        red_hue: 0,
        red_saturation: 0,
        green_hue: 0,
        green_saturation: 0,
        blue_hue: 0,
        blue_saturation: 0,
        shadow_tint: 0,
    },
};

const GEOMETRY: Geometry = Geometry {
    turns: 1,
    straighten: 120,
    perspective: Perspective {
        vertical: 500,
        horizontal: -300,
        focal: 200,
        aspect: 10,
        scale: 5,
        offset_x: 4,
        offset_y: -4,
    },
};

/// `values` with every new value set.
fn developed(exposure: i32) -> PresetValues {
    PresetValues {
        develop: DEVELOP,
        ..values(exposure, 0, 0, 0)
    }
}

fn json(text: &str) -> serde_json::Value {
    serde_json::from_str(text).expect("json")
}

fn recipe(exposure: i32, temperature: i32, tint: i32, contrast: i32, crop: Option<CropRecipe>) -> EditRecipe {
    EditRecipe {
        exposure,
        temperature,
        tint,
        contrast,
        crop,
        ..EditRecipe::default()
    }
}

fn preset(name: &str, values: PresetValues) -> Preset {
    Preset {
        name: name.to_owned(),
        values,
    }
}

fn save(store: &PresetStore, name: &str, values: PresetValues) -> SaveOutcome {
    store.save(name, values, None).expect("save")
}

#[test]
fn values_of_a_recipe_leave_the_crop_out_and_are_clamped() {
    assert_eq!(
        PresetValues::of(&recipe(999, -999, 7, 101, Some(CROP))),
        values(200, -100, 7, 100)
    );
}

#[test]
fn applying_sets_the_four_sliders_and_keeps_the_crop() {
    let preset = values(1, 2, 3, 4);
    for crop in [Some(CROP), None] {
        assert_eq!(preset.apply_to(&recipe(9, 9, 9, 9, crop)), recipe(1, 2, 3, 4, crop));
    }
}

#[test]
fn applying_a_neutral_preset_resets_the_tone_and_keeps_the_crop() {
    let applied = PresetValues::default().apply_to(&recipe(50, 20, -5, 10, Some(CROP)));
    assert_eq!(applied, recipe(0, 0, 0, 0, Some(CROP)));
}

#[test]
fn applying_clamps_values_out_of_range() {
    let applied = values(i32::MAX, i32::MIN, 101, -101).apply_to(&EditRecipe::default());
    assert_eq!(applied, recipe(200, -100, 100, -100, None));
}

#[test]
fn applying_sets_the_new_values_and_keeps_crop_turns_and_straighten() {
    let target = EditRecipe {
        crop: Some(CROP),
        develop: DevelopTone {
            whites: 99,
            ..DevelopTone::default()
        },
        geometry: GEOMETRY,
        ..EditRecipe::default()
    };

    let applied = developed(5).apply_to(&target);

    assert_eq!(
        applied,
        EditRecipe {
            exposure: 5,
            develop: DEVELOP,
            ..target.clone()
        }
    );
    // A preset without new values, an old one included, sets them to 0.
    assert_eq!(values(5, 0, 0, 0).apply_to(&target).develop, DevelopTone::default());
}

#[test]
fn a_copy_carries_the_new_values_and_of_the_geometry_only_the_perspective() {
    let source = EditRecipe {
        crop: Some(CROP),
        develop: DEVELOP,
        geometry: GEOMETRY,
        ..EditRecipe::default()
    };
    let mut clipboard = EditClipboard::default();
    clipboard.copy(&source);

    let pasted = clipboard.paste(&EditRecipe::default()).expect("copied");

    assert_eq!(
        pasted,
        EditRecipe {
            develop: DEVELOP,
            // As the source shows it after its quarter turn, on a photo without one.
            geometry: Geometry {
                perspective: GEOMETRY.perspective.turned(1),
                ..Geometry::default()
            },
            ..EditRecipe::default()
        }
    );
}

#[test]
fn new_values_out_of_range_are_clamped() {
    let wild = DevelopTone {
        highlights: 101,
        curve: [-101, 0, i32::MAX],
        ..DevelopTone::default()
    };
    let values = PresetValues {
        develop: wild.clone(),
        ..PresetValues::default()
    };
    assert_eq!(values.clamped().develop, wild.clamped());
    assert_eq!(values.apply_to(&EditRecipe::default()).develop, wild.clamped());
}

#[test]
fn new_values_are_saved_with_a_stamp_of_the_first_four_and_loaded_again() {
    let f = Fixture::new();
    let store = f.store();
    save(&store, "a", developed(7));
    save(&store, "plain", values(1, 0, 0, 0));

    let value = json(&f.text());
    assert_eq!(value["presets"][0]["develop"]["highlights"], -40);
    assert_eq!(
        value["presets"][0]["develop"]["stamp"],
        json(r#"{"exposure":7,"temperature":0,"tint":0,"contrast":0}"#)
    );
    assert!(value["presets"][1].get("develop").is_none());
    assert_eq!(
        f.store().load().expect("load"),
        [preset("a", developed(7)), preset("plain", values(1, 0, 0, 0))]
    );
    assert_eq!(save(&store, "a", developed(7)), SaveOutcome::Unchanged);
}

#[test]
fn the_same_name_with_other_new_values_is_asked_before_replacing() {
    let f = Fixture::new();
    let store = f.store();
    save(&store, "a", developed(7));
    let before = f.text();

    let outcome = save(&store, "a", values(7, 0, 0, 0));

    let old = preset("a", developed(7));
    assert_eq!(outcome, SaveOutcome::NameTaken(old.clone()));
    assert_eq!(f.text(), before);
    store.save("a", values(7, 0, 0, 0), Some(&old)).expect("replace");
    assert_eq!(store.load().expect("load"), [preset("a", values(7, 0, 0, 0))]);
    // Nothing of the old values is left to come back.
    assert!(json(&f.text())["presets"][0].get("develop").is_none());
}

#[test]
fn a_preset_replaced_by_an_older_build_has_no_new_values_and_loses_nothing() {
    let f = Fixture::new();
    let store = f.store();
    save(&store, "a", developed(7));
    // What an older build does: it writes the four values and leaves the rest of the item.
    let mut value = json(&f.text());
    value["presets"][0]["exposure"] = 8.into();
    f.put(value.to_string().as_bytes());
    let before = f.text();

    let old = preset("a", values(8, 0, 0, 0));
    assert_eq!(store.load().expect("load"), std::slice::from_ref(&old));
    assert_eq!(save(&store, "a", values(8, 0, 0, 0)), SaveOutcome::Unchanged);
    assert_eq!(f.text(), before);

    assert_eq!(save(&store, "a", developed(8)), SaveOutcome::NameTaken(old.clone()));
    store.save("a", developed(8), Some(&old)).expect("replace");
    assert_eq!(store.load().expect("load"), [preset("a", developed(8))]);
}

#[test]
fn a_develop_object_without_a_stamp_counts_as_absent() {
    let f = Fixture::new();
    f.put(br#"{"version":1,"presets":[{"name":"a","develop":{"highlights":5}},{"name":"b","develop":7}]}"#);
    assert_eq!(
        f.store().load().expect("load"),
        [
            preset("a", PresetValues::default()),
            preset("b", PresetValues::default())
        ]
    );
}

#[test]
fn unknown_keys_inside_develop_survive_a_replacement() {
    let f = Fixture::new();
    f.put(br#"{"version":1,"presets":[{"name":"a","develop":{"future_value":3,"stamp":{}}}]}"#);
    let store = f.store();
    let loaded = store.load().expect("load");

    store.save("a", developed(2), Some(&loaded[0])).expect("replace");
    assert_eq!(json(&f.text())["presets"][0]["develop"]["future_value"], 3);

    let old = preset("a", developed(2));
    store.save("a", values(2, 0, 0, 0), Some(&old)).expect("reset");
    let develop = json(&f.text())["presets"][0]["develop"].clone();
    assert_eq!(
        develop,
        json(r#"{"future_value":3,"stamp":{"exposure":2,"temperature":0,"tint":0,"contrast":0}}"#)
    );
}

#[test]
fn a_preset_of_a_newer_process_is_not_offered_and_not_replaced() {
    let f = Fixture::new();
    f.put(
        br#"{"version":1,"presets":[{"name":"new","develop":{"process":11,"stamp":{}}},
          {"name":"NEW","exposure":1},{"name":"b"}]}"#,
    );
    let before = f.text();
    let store = f.store();

    assert_eq!(store.load().expect("load"), [preset("b", PresetValues::default())]);
    assert!(matches!(
        store.save("new", values(1, 0, 0, 0), None),
        Err(StoreError::Newer)
    ));
    assert_eq!(f.text(), before);
    // The other presets can still be saved, and it stays.
    save(&store, "c", values(1, 0, 0, 0));
    assert_eq!(json(&f.text())["presets"][0]["develop"]["process"], 11);
}

#[test]
fn pasting_with_nothing_copied_is_none() {
    let clipboard = EditClipboard::default();
    assert!(clipboard.is_empty());
    assert_eq!(clipboard.paste(&recipe(1, 2, 3, 4, Some(CROP))), None);
}

#[test]
fn pasting_never_carries_the_crop_of_the_source() {
    let mut clipboard = EditClipboard::default();
    clipboard.copy(&recipe(1, 2, 3, 4, Some(CROP)));
    assert!(!clipboard.is_empty());

    assert_eq!(clipboard.paste(&EditRecipe::default()), Some(recipe(1, 2, 3, 4, None)));
    let own = CropRecipe { offset_x: 0, ..CROP };
    assert_eq!(
        clipboard.paste(&recipe(0, 0, 0, 0, Some(own))),
        Some(recipe(1, 2, 3, 4, Some(own)))
    );
}

#[test]
fn a_copy_of_an_unedited_photo_pastes_a_tone_reset() {
    let mut clipboard = EditClipboard::default();
    clipboard.copy(&EditRecipe::default());
    assert_eq!(
        clipboard.paste(&recipe(5, 6, 7, 8, Some(CROP))),
        Some(recipe(0, 0, 0, 0, Some(CROP)))
    );
}

#[test]
fn a_second_copy_replaces_the_first_and_pasting_can_repeat() {
    let mut clipboard = EditClipboard::default();
    clipboard.copy(&recipe(1, 1, 1, 1, None));
    clipboard.copy(&recipe(2, 3, 4, 5, None));
    for _ in 0..2 {
        assert_eq!(clipboard.paste(&EditRecipe::default()), Some(recipe(2, 3, 4, 5, None)));
    }
}

#[test]
fn a_name_is_trimmed_and_empty_control_and_long_ones_are_refused() {
    assert_eq!(preset_name("  Warm tone "), Some("Warm tone".to_owned()));
    let longest = "Ả".repeat(MAX_NAME_CHARS);
    assert_eq!(preset_name(&longest), Some(longest.clone()));
    for name in ["", "   ", "a\nb", "a\u{0}b", &"Ả".repeat(MAX_NAME_CHARS + 1)] {
        assert_eq!(preset_name(name), None, "{name:?}");
    }
}

#[test]
fn loading_without_a_file_is_empty_and_creates_nothing() {
    let f = Fixture::new();
    assert!(f.store().load().expect("load").is_empty());
    assert!(!f.file.parent().expect("folder").exists());
}

#[test]
fn saved_presets_load_in_the_order_they_were_added() {
    let f = Fixture::new();
    let store = f.store();
    assert_eq!(save(&store, "Warm", values(20, 15, 0, 5)), SaveOutcome::Saved);
    assert_eq!(save(&store, " Cool ", values(0, -15, 3, 0)), SaveOutcome::Saved);

    assert_eq!(
        f.store().load().expect("load"),
        [
            preset("Warm", values(20, 15, 0, 5)),
            preset("Cool", values(0, -15, 3, 0))
        ]
    );
}

#[test]
fn an_invalid_name_writes_and_creates_nothing() {
    let f = Fixture::new();
    assert_eq!(save(&f.store(), "  ", values(1, 0, 0, 0)), SaveOutcome::InvalidName);
    assert!(!f.file.parent().expect("folder").exists());
}

#[test]
fn a_taken_name_in_another_case_is_asked_and_nothing_is_written() {
    let f = Fixture::new();
    let store = f.store();
    save(&store, "Ảnh cưới", values(1, 0, 0, 0));
    let before = f.text();

    let outcome = save(&store, "ẢNH CƯỚI", values(2, 0, 0, 0));

    assert_eq!(outcome, SaveOutcome::NameTaken(preset("Ảnh cưới", values(1, 0, 0, 0))));
    assert_eq!(f.text(), before);
}

#[test]
fn the_agreed_replacement_takes_the_new_values_and_spelling_in_place() {
    let f = Fixture::new();
    let store = f.store();
    save(&store, "warm", values(1, 0, 0, 0));
    save(&store, "Cool", values(0, -1, 0, 0));

    let old = preset("warm", values(1, 0, 0, 0));
    let outcome = store.save("Warm", values(2, 3, 4, 5), Some(&old)).expect("save");

    assert_eq!(outcome, SaveOutcome::Saved);
    assert_eq!(
        store.load().expect("load"),
        [preset("Warm", values(2, 3, 4, 5)), preset("Cool", values(0, -1, 0, 0))]
    );
}

#[test]
fn an_answer_about_a_preset_changed_since_is_asked_again() {
    let f = Fixture::new();
    let (first, second) = (f.store(), f.store());
    save(&first, "a", values(1, 0, 0, 0));
    let asked = preset("a", values(1, 0, 0, 0));
    second
        .save("a", values(2, 0, 0, 0), Some(&asked))
        .expect("other window");
    let before = f.text();

    let outcome = first.save("a", values(3, 0, 0, 0), Some(&asked)).expect("save");

    assert_eq!(outcome, SaveOutcome::NameTaken(preset("a", values(2, 0, 0, 0))));
    assert_eq!(f.text(), before);
}

#[test]
fn saving_the_same_preset_again_writes_nothing() {
    let f = Fixture::new();
    // Compact, unlike what the store writes: a rewrite would change the bytes.
    f.put(br#"{"version":1,"presets":[{"name":"a","exposure":1}]}"#);
    let before = f.text();

    assert_eq!(save(&f.store(), "a", values(1, 0, 0, 0)), SaveOutcome::Unchanged);
    assert_eq!(f.text(), before);
}

#[test]
fn replacing_a_preset_that_is_gone_adds_it() {
    let f = Fixture::new();
    let store = f.store();
    let gone = preset("a", values(1, 0, 0, 0));

    let outcome = store.save("a", values(2, 0, 0, 0), Some(&gone)).expect("save");

    assert_eq!(outcome, SaveOutcome::Saved);
    assert_eq!(store.load().expect("load"), [preset("a", values(2, 0, 0, 0))]);
}

#[test]
fn unknown_fields_are_kept_and_a_crop_in_the_file_is_ignored() {
    let f = Fixture::new();
    f.put(
        b"\xEF\xBB\xBF{\"version\":1,\"extra\":7,\"presets\":[{\"name\":\"a\",\"colour\":\"red\",\
          \"crop\":{\"left\":0,\"top\":0,\"width\":1,\"height\":1},\"tint\":4}]}",
    );
    let store = f.store();
    let loaded = store.load().expect("load");
    assert_eq!(loaded, [preset("a", values(0, 0, 4, 0))]);
    let target = recipe(0, 0, 0, 0, Some(CROP));
    assert_eq!(loaded[0].values.apply_to(&target).crop, Some(CROP));

    store.save("a", values(9, 0, 0, 0), Some(&loaded[0])).expect("replace");

    let value: serde_json::Value = serde_json::from_str(&f.text()).expect("json");
    assert_eq!(value["extra"], 7);
    assert_eq!(value["presets"][0]["colour"], "red");
    assert_eq!(value["presets"][0]["crop"]["width"], 1);
    assert_eq!(value["presets"][0]["exposure"], 9);
    assert_eq!(value["presets"][0]["tint"], 0);
}

#[test]
fn values_out_of_range_in_the_file_are_clamped() {
    let f = Fixture::new();
    f.put(
        br#"{"version":1,"presets":[{"name":"a","exposure":999,"temperature":-999,"tint":9999999999,"contrast":-9999999999}]}"#,
    );
    assert_eq!(
        f.store().load().expect("load"),
        [preset("a", values(200, -100, 100, -100))]
    );
}

#[test]
fn the_first_of_two_entries_of_one_name_wins() {
    let f = Fixture::new();
    f.put(br#"{"version":1,"presets":[{"name":"a","exposure":1},{"name":"A","exposure":2}]}"#);
    let store = f.store();
    assert_eq!(store.load().expect("load"), [preset("a", values(1, 0, 0, 0))]);

    let old = preset("a", values(1, 0, 0, 0));
    store.save("a", values(3, 0, 0, 0), Some(&old)).expect("replace");

    assert_eq!(store.load().expect("load"), [preset("a", values(3, 0, 0, 0))]);
}

#[test]
fn a_name_in_the_file_is_read_trimmed_and_replaced_in_place() {
    let f = Fixture::new();
    f.put(br#"{"version":1,"presets":[{"name":" Warm ","exposure":1}]}"#);
    let store = f.store();
    let old = preset("Warm", values(1, 0, 0, 0));
    assert_eq!(store.load().expect("load"), std::slice::from_ref(&old));
    assert_eq!(
        save(&store, " Warm ", values(2, 0, 0, 0)),
        SaveOutcome::NameTaken(old.clone())
    );

    store.save(" Warm ", values(2, 0, 0, 0), Some(&old)).expect("replace");

    let value: serde_json::Value = serde_json::from_str(&f.text()).expect("json");
    assert_eq!(value["presets"].as_array().map(Vec::len), Some(1));
    assert_eq!(value["presets"][0]["name"], "Warm");
    assert_eq!(value["presets"][0]["exposure"], 2);
}

#[test]
fn a_damaged_or_newer_file_is_never_overwritten() {
    for (content, newer) in [
        (&b"not json"[..], false),
        (b"{}", false),
        (br#"{"version":1,"presets":{}}"#, false),
        (br#"{"version":1,"presets":[1]}"#, false),
        (br#"{"version":1,"presets":[{"exposure":1}]}"#, false),
        (br#"{"version":1,"presets":[{"name":""}]}"#, false),
        (br#"{"version":1,"presets":[{"name":"  "}]}"#, false),
        (br#"{"version":1,"presets":[{"name":"a\nb"}]}"#, false),
        (br#"{"version":1,"presets":[{"name":"a","exposure":"1"}]}"#, false),
        (br#"{"version":2,"presets":[{"name":"a"}]}"#, true),
    ] {
        let f = Fixture::new();
        f.put(content);
        let store = f.store();
        let expected = |error: &StoreError| match error {
            StoreError::Newer => newer,
            StoreError::Damaged => !newer,
            _ => false,
        };
        assert!(store.load().is_err_and(|e| expected(&e)), "{content:?}");
        let saved = store.save("a", values(1, 0, 0, 0), None);
        assert!(saved.is_err_and(|e| expected(&e)), "{content:?}");
        assert_eq!(fs::read(&f.file).expect("read"), content);
    }
}

#[test]
fn windows_saving_at_once_lose_nothing() {
    let f = Fixture::new();
    thread::scope(|scope| {
        for window in 0..4 {
            let store = f.store().with_lock_wait(Duration::from_secs(60));
            scope.spawn(move || {
                for number in 0..10 {
                    let outcome = save(&store, &format!("{window}-{number}"), values(number, 0, 0, 0));
                    assert_eq!(outcome, SaveOutcome::Saved);
                }
            });
        }
    });
    assert_eq!(f.store().load().expect("load").len(), 40);
}

#[cfg(windows)]
#[test]
fn a_held_lock_is_reported_and_nothing_is_written() {
    use std::os::windows::fs::OpenOptionsExt;

    let f = Fixture::new();
    save(&f.store(), "a", values(1, 0, 0, 0));
    let before = f.text();
    let mut lock = f.file.clone().into_os_string();
    lock.push(".lock");
    let held = fs::OpenOptions::new()
        .write(true)
        .share_mode(0)
        .open(&lock)
        .expect("lock");

    let store = f.store().with_lock_wait(Duration::ZERO);
    assert!(matches!(
        store.save("b", values(2, 0, 0, 0), None),
        Err(StoreError::Busy)
    ));
    assert!(matches!(store.load(), Err(StoreError::Busy)));
    drop(held);

    assert_eq!(f.text(), before);
    assert_eq!(save(&store, "b", values(2, 0, 0, 0)), SaveOutcome::Saved);
}

#[test]
fn an_applied_preset_saved_to_the_recipe_store_keeps_the_crop() {
    let f = Fixture::new();
    let edits = EditStore::new(Arc::new(PhysicalFileSystem), f.root.path().join("edits.json"));
    let path = f.root.path().join("1.jpg").to_string_lossy().into_owned();
    let fingerprint = Fingerprint {
        hash: [1; 32],
        length: 1,
    };
    edits
        .save(&path, fingerprint, &recipe(5, 0, 0, 0, Some(CROP)))
        .expect("crop");
    let current = edits.load().expect("load").entry(&path).expect("entry").recipe.clone();

    edits
        .save(&path, fingerprint, &values(1, 2, 3, 4).apply_to(&current))
        .expect("apply");

    let stored = edits.load().expect("load").entry(&path).expect("entry").recipe.clone();
    assert_eq!(stored, recipe(1, 2, 3, 4, Some(CROP)));
}

/// Every colour mix, sharpening, noise and vignette value set, over the older new values.
fn pixel_values(exposure: i32) -> PresetValues {
    PresetValues {
        develop: DevelopTone {
            mix: ColorMix {
                hue: [1, 2, 3, 4, 5, 6, 7, 8],
                saturation: [-1, -2, -3, -4, -5, -6, -7, -8],
                luminance: [9, 10, 11, 12, 13, 14, 15, 16],
            },
            detail: Detail {
                sharpen: 40,
                radius: 5,
                threshold: 10,
                noise_luminance: 20,
                noise_color: 30,
            },
            vignette: Vignette {
                amount: -30,
                midpoint: 15,
                feather: -5,
            },
            ..DEVELOP
        },
        ..values(exposure, 0, 0, 0)
    }
}

/// What the released build's `fill_develop` does when it replaces a preset: the four values, the old `develop` keys and
/// a stamp of four values; keys it does not know stay.
fn replaced_by_released_build(item: &mut serde_json::Value, first: PresetValues, old_tone: DevelopTone) {
    let four = [
        ("exposure", first.exposure),
        ("temperature", first.temperature),
        ("tint", first.tint),
        ("contrast", first.contrast),
    ];
    let mut stamp = serde_json::Map::new();
    for (key, value) in four {
        item[key] = value.into();
        stamp.insert(key.into(), value.into());
    }
    let develop = item["develop"].as_object_mut().expect("develop");
    develop.remove("stamp");
    for (key, value) in [
        ("highlights", old_tone.highlights),
        ("shadows", old_tone.shadows),
        ("whites", old_tone.whites),
        ("blacks", old_tone.blacks),
        ("vibrance", old_tone.vibrance),
        ("saturation", old_tone.saturation),
        ("turns", 0),
        ("straighten", 0),
        ("process", 0),
    ] {
        if value == 0 {
            develop.remove(key);
        } else {
            develop.insert(key.into(), value.into());
        }
    }
    if old_tone.curve == [0; 3] {
        develop.remove("curve");
    } else {
        develop.insert("curve".into(), old_tone.curve.to_vec().into());
    }
    develop.insert("stamp".into(), stamp.into());
}

#[test]
fn pixel_values_are_saved_with_the_marker_and_loaded_again() {
    let f = Fixture::new();
    let store = f.store();
    save(&store, "a", pixel_values(7));

    assert_eq!(
        json(&f.text())["presets"][0]["develop"]["stamp"],
        json(r#"{"exposure":7,"temperature":0,"tint":0,"contrast":0,"fields":2}"#)
    );
    assert_eq!(f.store().load().expect("load"), [preset("a", pixel_values(7))]);
    assert_eq!(save(&store, "a", pixel_values(7)), SaveOutcome::Unchanged);
}

#[test]
fn each_group_of_pixel_values_alone_writes_the_marker() {
    let tones = [
        DevelopTone {
            mix: pixel_values(0).develop.mix,
            ..DevelopTone::default()
        },
        DevelopTone {
            detail: Detail {
                noise_color: 1,
                ..Detail::default()
            },
            ..DevelopTone::default()
        },
        DevelopTone {
            vignette: Vignette {
                midpoint: 1,
                ..Vignette::default()
            },
            ..DevelopTone::default()
        },
    ];
    for develop in tones {
        let f = Fixture::new();
        let values = PresetValues {
            develop,
            ..PresetValues::default()
        };
        save(&f.store(), "a", values.clone());

        assert_eq!(json(&f.text())["presets"][0]["develop"]["stamp"]["fields"], 2);
        assert_eq!(f.store().load().expect("load"), [preset("a", values)]);
    }
}

#[test]
fn local_contrast_is_saved_under_its_own_marker_and_loaded_again() {
    let f = Fixture::new();
    let values = PresetValues {
        develop: DevelopTone {
            presence: Presence {
                clarity: 35,
                ..Presence::default()
            },
            ..DevelopTone::default()
        },
        ..PresetValues::default()
    };

    save(&f.store(), "a", values.clone());

    let develop = json(&f.text())["presets"][0]["develop"].clone();
    assert_eq!(develop["clarity"], 35);
    assert_eq!(develop["stamp"]["fields"], 3);
    assert_eq!(f.store().load().expect("load"), [preset("a", values)]);
}

#[test]
fn local_contrast_left_under_a_stamp_of_an_earlier_marker_counts_as_zero() {
    for marker in ["", r#","fields":2"#] {
        let f = Fixture::new();
        f.put(
            format!(
                r#"{{"version":1,"presets":[{{"name":"a","exposure":1,"develop":{{"clarity":50,"sharpen":20,
                "stamp":{{"exposure":1,"temperature":0,"tint":0,"contrast":0{marker}}}}}}}]}}"#
            )
            .as_bytes(),
        );

        let loaded = f.store().load().expect("load");

        assert_eq!(loaded[0].values.develop.presence, Presence::default(), "{marker}");
    }
}

#[test]
fn haze_removal_and_surface_detail_are_saved_under_their_own_marker_and_loaded_again() {
    for (dehaze, texture) in [(20, 0), (0, -15)] {
        let f = Fixture::new();
        let values = PresetValues {
            develop: DevelopTone {
                presence: Presence {
                    clarity: 5,
                    dehaze,
                    texture,
                },
                ..DevelopTone::default()
            },
            ..PresetValues::default()
        };

        save(&f.store(), "a", values.clone());

        assert_eq!(json(&f.text())["presets"][0]["develop"]["stamp"]["fields"], 4);
        assert_eq!(f.store().load().expect("load"), [preset("a", values)]);
    }
}

#[test]
fn haze_removal_left_under_a_stamp_of_the_local_contrast_marker_counts_as_zero() {
    let f = Fixture::new();
    f.put(
        br#"{"version":1,"presets":[{"name":"a","exposure":1,"develop":{"clarity":50,"dehaze":40,"texture":30,
            "stamp":{"exposure":1,"temperature":0,"tint":0,"contrast":0,"fields":3}}}]}"#,
    );

    let loaded = f.store().load().expect("load");

    let expected = Presence {
        clarity: 50,
        ..Presence::default()
    };
    assert_eq!(loaded[0].values.develop.presence, expected);
}

/// The exact text the released build wrote for this preset.
#[test]
fn a_preset_without_pixel_values_is_written_without_the_marker() {
    let f = Fixture::new();
    save(&f.store(), "a", developed(7));

    let stamp = json(&f.text())["presets"][0]["develop"]["stamp"].clone();
    assert_eq!(stamp, json(r#"{"exposure":7,"temperature":0,"tint":0,"contrast":0}"#));
    assert!(!f.text().contains("fields"));
}

#[test]
fn a_preset_replaced_by_the_released_build_drops_the_stale_pixel_values() {
    let f = Fixture::new();
    let store = f.store();
    save(&store, "a", pixel_values(7));
    let old_tone = DevelopTone {
        highlights: 12,
        curve: [4, 5, 6],
        ..DevelopTone::default()
    };
    let mut value = json(&f.text());
    replaced_by_released_build(&mut value["presets"][0], values(8, 0, 0, 0), old_tone.clone());
    f.put(value.to_string().as_bytes());

    let loaded = PresetValues {
        develop: old_tone,
        ..values(8, 0, 0, 0)
    };
    let old = preset("a", loaded);
    assert_eq!(store.load().expect("load"), std::slice::from_ref(&old));

    store.save("a", developed(9), Some(&old)).expect("replace");
    let develop = json(&f.text())["presets"][0]["develop"].clone();
    for key in [
        "hsl_hue",
        "hsl_saturation",
        "hsl_luminance",
        "sharpen",
        "noise_color",
        "vignette",
    ] {
        assert!(develop.get(key).is_none(), "{key}: {develop}");
    }
    assert_eq!(store.load().expect("load"), [preset("a", developed(9))]);
}

#[test]
fn an_old_preset_applied_over_a_recipe_sets_the_pixel_values_to_zero() {
    let target = pixel_values(3).apply_to(&EditRecipe::default());
    let applied = developed(5).apply_to(&target);
    assert_eq!(applied.develop, DEVELOP);
}

#[test]
fn a_preset_and_a_copy_leave_the_sensor_development_of_the_photo() {
    let developed = EditRecipe {
        exposure: 10,
        raw: RawRecipe {
            source: 1,
            exposure: 50,
            ..RawRecipe::default()
        },
        ..EditRecipe::default()
    };
    let plain = EditRecipe {
        exposure: 20,
        ..EditRecipe::default()
    };

    assert_eq!(PresetValues::of(&developed).apply_to(&plain).raw, RawRecipe::default());
    assert_eq!(PresetValues::of(&plain).apply_to(&developed).raw, developed.raw);
}

/// A preset with free points for all channels and for red.
fn curved() -> PresetValues {
    PresetValues {
        develop: DevelopTone {
            curves: Some(Arc::new(Curves {
                all: PointCurve(vec![(0, 500), (10_000, 9500)]),
                red: PointCurve(vec![(0, 0), (5000, 6000)]),
                ..Curves::default()
            })),
            ..DevelopTone::default()
        },
        ..values(7, 0, 0, 0)
    }
}

#[test]
fn free_points_are_saved_under_their_own_marker_loaded_again_and_copied() {
    let f = Fixture::new();

    save(&f.store(), "a", curved());

    let develop = json(&f.text())["presets"][0]["develop"].clone();
    assert_eq!(develop["stamp"]["fields"], 5);
    assert_eq!(develop["curve_points"], json("[0, 500, 10000, 9500]"));
    assert_eq!(f.store().load().expect("load"), [preset("a", curved())]);

    let mut clipboard = EditClipboard::default();
    clipboard.copy(&curved().apply_to(&EditRecipe::default()));
    let pasted = clipboard.paste(&EditRecipe::default()).expect("copied");
    assert_eq!(pasted.develop, curved().develop);
}

#[test]
fn free_points_left_under_a_stamp_of_an_earlier_marker_count_as_none() {
    for marker in ["", r#","fields":4"#] {
        let f = Fixture::new();
        f.put(
            format!(
                r#"{{"version":1,"presets":[{{"name":"a","exposure":1,"develop":{{"curve":[4,5,6],
                "curve_points":[0,500,10000,9500],"curve_red":"left over",
                "stamp":{{"exposure":1,"temperature":0,"tint":0,"contrast":0{marker}}}}}}}]}}"#
            )
            .as_bytes(),
        );

        let tone = f.store().load().expect("load")[0].values.develop.clone();

        assert_eq!((tone.curve, tone.curves), ([4, 5, 6], None), "{marker}");
    }
}

#[test]
fn a_preset_with_points_replaced_by_the_released_build_reads_back_with_its_curve() {
    let f = Fixture::new();
    let store = f.store();
    save(&store, "a", curved());
    let old_tone = DevelopTone {
        curve: [4, 5, 6],
        ..DevelopTone::default()
    };
    let mut value = json(&f.text());
    replaced_by_released_build(&mut value["presets"][0], values(8, 0, 0, 0), old_tone.clone());
    f.put(value.to_string().as_bytes());

    let loaded = PresetValues {
        develop: old_tone,
        ..values(8, 0, 0, 0)
    };
    let old = preset("a", loaded);
    assert_eq!(store.load().expect("load"), std::slice::from_ref(&old));

    // Saving over it takes the left-over points out of the file.
    store.save("a", developed(9), Some(&old)).expect("replace");
    assert!(!f.text().contains("curve_points"), "{}", f.text());
}

fn graded() -> PresetValues {
    PresetValues {
        develop: DevelopTone {
            grading: Grading {
                hue: [30, 0, 210, 0],
                saturation: [80, 0, 40, 0],
                luminance: [0, -30, 0, 10],
                blending: 20,
                balance: -35,
            },
            curves: curved().develop.curves,
            ..DevelopTone::default()
        },
        ..values(7, 0, 0, 0)
    }
}

#[test]
fn colour_grading_is_saved_under_its_own_marker_loaded_again_and_copied() {
    let f = Fixture::new();

    save(&f.store(), "a", graded());

    let develop = json(&f.text())["presets"][0]["develop"].clone();
    assert_eq!(develop["stamp"]["fields"], 6);
    assert_eq!(develop["grade_saturation"], json("[80, 0, 40, 0]"));
    assert_eq!(f.store().load().expect("load"), [preset("a", graded())]);

    let mut clipboard = EditClipboard::default();
    clipboard.copy(&graded().apply_to(&EditRecipe::default()));
    let pasted = clipboard.paste(&EditRecipe::default()).expect("copied");
    assert_eq!(pasted.develop, graded().develop);
}

#[test]
fn grading_left_under_a_stamp_of_an_earlier_marker_counts_as_none() {
    for marker in ["", r#","fields":5"#] {
        let f = Fixture::new();
        f.put(
            format!(
                r#"{{"version":1,"presets":[{{"name":"a","exposure":1,"develop":{{"highlights":4,
                "grade_saturation":[9,9,9,9],"grade_hue":"left over",
                "stamp":{{"exposure":1,"temperature":0,"tint":0,"contrast":0{marker}}}}}}}]}}"#
            )
            .as_bytes(),
        );

        let tone = f.store().load().expect("load")[0].values.develop.clone();

        assert_eq!((tone.highlights, tone.grading), (4, Grading::default()), "{marker}");
    }
}

fn grained(seed: i32) -> DevelopTone {
    DevelopTone {
        grain: Grain {
            amount: 40,
            size: 10,
            roughness: -10,
            seed,
        },
        ..DevelopTone::default()
    }
}

#[test]
fn grain_is_saved_under_its_own_marker_without_the_seed_of_the_photo() {
    let f = Fixture::new();
    let values = PresetValues {
        develop: grained(1234),
        ..values(7, 0, 0, 0)
    };

    save(&f.store(), "a", values.clone());

    let develop = json(&f.text())["presets"][0]["develop"].clone();
    assert_eq!(develop["stamp"]["fields"], 7);
    assert_eq!(develop["grain"], 40);
    assert!(!f.text().contains("grain_seed"), "{}", f.text());
    assert_eq!(f.store().load().expect("load")[0].values.develop, grained(0));
    assert_eq!(
        PresetValues::of(&values.apply_to(&EditRecipe::default())).develop,
        grained(0)
    );
}

#[test]
fn grain_keeps_the_seed_of_the_photo_it_is_given_to() {
    let source = EditRecipe {
        develop: grained(1234),
        ..EditRecipe::default()
    };
    let target = EditRecipe {
        develop: grained(99),
        ..EditRecipe::default()
    };
    let mut clipboard = EditClipboard::default();
    clipboard.copy(&source);

    assert_eq!(clipboard.paste(&target).expect("copied").develop, grained(99));
    assert_eq!(
        clipboard.paste(&EditRecipe::default()).expect("copied").develop,
        grained(0)
    );
    // Values without grain take it away, the seed with it.
    assert_eq!(
        PresetValues::default().apply_to(&target).develop,
        DevelopTone::default()
    );
}

#[test]
fn grain_left_under_a_stamp_of_an_earlier_marker_counts_as_none() {
    for marker in ["", r#","fields":6"#] {
        let f = Fixture::new();
        f.put(
            format!(
                r#"{{"version":1,"presets":[{{"name":"a","exposure":1,"develop":{{"highlights":4,
                "grain":30,"grain_size":"left over",
                "stamp":{{"exposure":1,"temperature":0,"tint":0,"contrast":0{marker}}}}}}}]}}"#
            )
            .as_bytes(),
        );

        let tone = f.store().load().expect("load")[0].values.develop.clone();

        assert_eq!((tone.highlights, tone.grain), (4, Grain::default()), "{marker}");
    }
}

#[test]
fn grain_that_goes_back_to_nothing_leaves_a_neutral_recipe() {
    let recipe = EditRecipe {
        develop: DevelopTone {
            grain: Grain {
                amount: 0,
                size: 30,
                roughness: 30,
                seed: 5,
            },
            ..DevelopTone::default()
        },
        ..EditRecipe::default()
    };

    assert!(recipe.is_neutral());
    assert_eq!(recipe.clamped(), EditRecipe::default());
}

#[test]
fn the_grain_seed_comes_from_the_start_of_the_hash_and_is_never_zero() {
    let seed = |hash| Fingerprint { hash, length: 1 }.grain_seed();
    let mut hash = [0_u8; 32];
    assert_eq!(seed(hash), 1);
    hash[..5].copy_from_slice(&[1, 2, 3, 4, 9]);
    assert_eq!(seed(hash), 0x0403_0201);
    assert_eq!(seed([0xFF; 32]), i32::MAX);

    let grain = grained(0).grain.seeded(77);
    assert_eq!(grain.seed, 77);
    assert_eq!(grain.seeded(5).seed, 77);
    assert_eq!(Grain::default().seeded(5), Grain::default());
}

/// The camera match belongs to one photo: each target keeps its own, or measures its own.
#[test]
fn a_preset_and_a_paste_never_carry_the_camera_match_of_another_photo() {
    let of = |base_exposure| EditRecipe {
        exposure: 30,
        raw: RawRecipe {
            base_exposure,
            ..RawRecipe::switched_on()
        },
        ..EditRecipe::default()
    };
    let source = of(Some(200));
    let mut clipboard = EditClipboard::default();
    clipboard.copy(&source);

    for target in [of(Some(80)), of(None), EditRecipe::default()] {
        assert_eq!(PresetValues::of(&source).apply_to(&target).raw, target.raw);
        assert_eq!(clipboard.paste(&target).expect("copied").raw, target.raw);
    }
}

/// A recipe with `perspective`, stored behind `turns` quarter turns.
fn bent(turns: i32, perspective: Perspective) -> EditRecipe {
    EditRecipe {
        geometry: Geometry {
            turns,
            straighten: 0,
            perspective,
        },
        ..EditRecipe::default()
    }
}

const KEYSTONE: Perspective = Perspective {
    vertical: 500,
    horizontal: 0,
    focal: 0,
    aspect: 0,
    scale: 0,
    offset_x: 0,
    offset_y: 0,
};

#[test]
fn the_perspective_is_carried_as_seen_whatever_the_turns_of_both_photos() {
    for source_turns in 0..4 {
        let source = bent(source_turns, GEOMETRY.perspective.turned(4 - source_turns));
        let values = PresetValues::of(&source);
        assert_eq!(values.perspective, Some(GEOMETRY.perspective), "{source_turns}");
        for target_turns in 0..4 {
            let target = EditRecipe {
                geometry: Geometry {
                    turns: target_turns,
                    straighten: 120,
                    ..Geometry::default()
                },
                crop: Some(CROP),
                ..EditRecipe::default()
            };
            let applied = values.apply_to(&target);
            assert_eq!(applied.geometry.turns, target_turns);
            assert_eq!(applied.geometry.straighten, 120);
            assert_eq!(applied.crop, Some(CROP));
            assert_eq!(
                applied.geometry.perspective.turned(target_turns),
                GEOMETRY.perspective,
                "{source_turns} to {target_turns}"
            );
        }
    }
}

#[test]
fn values_of_a_photo_without_a_perspective_never_take_one_away() {
    let target = bent(1, KEYSTONE);
    let values = PresetValues::of(&recipe(10, 0, 0, 0, None));

    assert_eq!(values.perspective, None);
    assert_eq!(values.apply_to(&target).geometry, target.geometry);
    let mut clipboard = EditClipboard::default();
    clipboard.copy(&EditRecipe::default());
    assert_eq!(clipboard.paste(&target).expect("copied").geometry, target.geometry);
    // Values that mean nothing are no perspective either.
    let nothing = Perspective {
        offset_x: 50,
        focal: 300,
        ..Perspective::default()
    };
    assert_eq!(PresetValues::of(&bent(0, nothing)).perspective, None);
}

#[test]
fn a_perspective_is_saved_under_its_own_marker_and_loaded_again() {
    // With and without a tone value, and one that does not tilt.
    let stretched = Perspective {
        aspect: 10,
        ..Perspective::default()
    };
    for (exposure, perspective) in [(0, KEYSTONE), (7, KEYSTONE), (0, stretched), (0, GEOMETRY.perspective)] {
        let f = Fixture::new();
        let values = PresetValues {
            exposure,
            perspective: Some(perspective),
            ..PresetValues::default()
        };

        save(&f.store(), "a", values.clone());

        let develop = json(&f.text())["presets"][0]["develop"].clone();
        assert_eq!(develop["stamp"]["fields"], 9, "{develop}");
        assert_eq!(develop["process"], 6, "{develop}");
        assert_eq!(f.store().load().expect("load"), [preset("a", values)]);
    }
}

#[test]
fn a_stored_preset_without_a_perspective_leaves_that_of_the_photo() {
    // As stored before the perspective was carried, and with keys left over under a stamp of an earlier marker.
    for stored in [
        r#"{"name":"a","exposure":1}"#,
        r#"{"name":"a","exposure":1,"develop":{"highlights":-4,
            "stamp":{"exposure":1,"temperature":0,"tint":0,"contrast":0}}}"#,
        r#"{"name":"a","exposure":1,"develop":{"persp_vertical":900,"process":6,
            "stamp":{"exposure":1,"temperature":0,"tint":0,"contrast":0,"fields":8}}}"#,
    ] {
        let f = Fixture::new();
        f.put(format!(r#"{{"version":1,"presets":[{stored}]}}"#).as_bytes());

        let loaded = f.store().load().expect("load");

        assert_eq!(loaded[0].values.perspective, None, "{stored}");
        let target = bent(2, KEYSTONE);
        assert_eq!(loaded[0].values.apply_to(&target).geometry, target.geometry, "{stored}");
    }
}

#[test]
fn a_replacement_without_a_perspective_removes_the_stored_one() {
    let f = Fixture::new();
    let store = f.store();
    let tilted = PresetValues {
        perspective: Some(KEYSTONE),
        ..developed(7)
    };
    save(&store, "a", tilted.clone());

    store
        .save("a", developed(9), Some(&preset("a", tilted)))
        .expect("replace");

    assert!(!f.text().contains("persp_"), "{}", f.text());
    assert!(!f.text().contains("process"), "{}", f.text());
    assert_eq!(store.load().expect("load"), [preset("a", developed(9))]);
}

#[test]
fn delete_removes_only_that_preset_and_keeps_unknown_keys() {
    let fixture = Fixture::new();
    fixture.put(
        br#"{"version": 1, "extra": 7, "presets": [
            {"name": "Warm", "exposure": 20, "temperature": 15, "tint": 0, "contrast": 5},
            {"name": "Dark", "exposure": -30, "temperature": 0, "tint": 0, "contrast": 0, "note": "keep"}]}"#,
    );
    let store = fixture.store();

    let outcome = store.delete(&preset("Warm", values(20, 15, 0, 5))).expect("delete");

    assert_eq!(outcome, PresetChange::Done);
    assert_eq!(store.load().expect("load"), [preset("Dark", values(-30, 0, 0, 0))]);
    let written = json(&fixture.text());
    assert_eq!(written["extra"], 7);
    assert_eq!(written["presets"][0]["note"], "keep");
}

#[test]
fn delete_and_rename_refuse_a_preset_that_changed_meanwhile() {
    let fixture = Fixture::new();
    let store = fixture.store();
    save(&store, "Warm", values(20, 15, 0, 5));
    let before = fixture.text();
    let stale = preset("Warm", values(1, 0, 0, 0));

    assert_eq!(store.delete(&stale).expect("delete"), PresetChange::Changed);
    assert_eq!(store.rename(&stale, "Hot").expect("rename"), PresetChange::Changed);
    assert_eq!(fixture.text(), before);
}

#[test]
fn rename_keeps_the_values_and_refuses_a_taken_or_invalid_name() {
    let fixture = Fixture::new();
    let store = fixture.store();
    save(&store, "Warm", developed(20));
    save(&store, "Dark", values(-30, 0, 0, 0));
    let warm = preset("Warm", developed(20));

    assert_eq!(store.rename(&warm, "dark").expect("rename"), PresetChange::NameTaken);
    assert_eq!(store.rename(&warm, "   ").expect("rename"), PresetChange::InvalidName);
    assert_eq!(store.rename(&warm, "warm").expect("rename"), PresetChange::Done);
    assert_eq!(
        store.load().expect("load"),
        [preset("warm", developed(20)), preset("Dark", values(-30, 0, 0, 0))]
    );
}

#[test]
fn pasting_crop_and_straighten_keeps_everything_else_and_follows_the_screen() {
    let mut source = recipe(20, 0, 0, 0, Some(CROP));
    source.geometry.straighten = 150;
    let mut clipboard = EditClipboard::default();
    clipboard.copy(&source);
    let geometry = clipboard.geometry().expect("copied");
    let mut target = recipe(-10, 0, 0, 0, None);
    target.geometry.turns = 1;

    let pasted = geometry.apply_to(&target);

    assert_eq!(pasted.exposure, -10);
    assert_eq!(pasted.geometry.turns, 1);
    assert_eq!(pasted.geometry.straighten, 150);
    // As seen on the target's screen it is the crop seen on the source's.
    assert_eq!(pasted.crop.map(|crop| crop.turned(1)), Some(CROP));
    // A source without a crop takes the crop away.
    clipboard.copy(&recipe(0, 0, 0, 0, None));
    assert_eq!(clipboard.geometry().expect("copied").apply_to(&pasted).crop, None);
}
