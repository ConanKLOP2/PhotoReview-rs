//! Presets and copy/paste (`docs/LIGHTROOM-PLAN.md`, E5) on real files under a `TempRoot`. Rust-only, no C#
//! counterpart.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;
use std::thread;
use std::time::Duration;

use pr_core::edit::preset::{
    EditClipboard, MAX_NAME_CHARS, Preset, PresetStore, PresetValues, SaveOutcome, preset_name,
};
use pr_core::edit::recipe::{CropRecipe, EditRecipe};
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
        exposure,
        temperature,
        tint,
        contrast,
    }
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
    let current = edits.load().expect("load").entry(&path).expect("entry").recipe;

    edits
        .save(&path, fingerprint, &values(1, 2, 3, 4).apply_to(&current))
        .expect("apply");

    let stored = edits.load().expect("load").entry(&path).expect("entry").recipe;
    assert_eq!(stored, recipe(1, 2, 3, 4, Some(CROP)));
}
