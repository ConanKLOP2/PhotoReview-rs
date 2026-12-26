//! `export.json` (`docs/LIGHTROOM-PLAN.md`, E4) on real files under a `TempRoot`. Rust-only, no C# counterpart.

use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::{
    ExportChanges, ExportOptions, ExportPreset, ExportSaveOutcome, ExportSettings, ExportStore, MAX_PRESETS,
};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::StoreError;
use pr_test_support::TempRoot;
use serde_json::{Value, json};

struct Fixture {
    /// Removes the folder at the end of the test.
    _root: TempRoot,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("export-settings");
        let file = root.path().join("data").join("export.json");
        Self { _root: root, file }
    }

    fn with(text: &str) -> Self {
        let fixture = Self::new();
        fs::create_dir_all(fixture.file.parent().expect("folder")).expect("folder");
        fs::write(&fixture.file, text).expect("export.json");
        fixture
    }

    fn store(&self) -> ExportStore {
        ExportStore::new(Arc::new(PhysicalFileSystem), self.file.clone())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&fs::read(&self.file).expect("export.json")).expect("JSON")
    }
}

fn web() -> ExportOptions {
    ExportOptions {
        format: ExportFormat::Jpeg,
        quality: 85,
        longest_side: Some(2048),
    }
}

fn print() -> ExportOptions {
    ExportOptions {
        format: ExportFormat::Tiff16,
        quality: 100,
        longest_side: None,
    }
}

fn preset(name: &str, options: ExportOptions) -> ExportPreset {
    ExportPreset {
        name: name.to_owned(),
        options,
    }
}

#[test]
fn a_read_without_a_file_gives_the_defaults_and_makes_nothing() {
    let fixture = Fixture::new();

    assert_eq!(fixture.store().load().expect("load"), ExportSettings::default());
    assert!(!fixture.store().delete_preset("Web").expect("delete"));
    fixture.store().remember(ExportChanges::default()).expect("nothing");

    assert!(!fixture.file.parent().expect("folder").exists());
}

#[test]
fn the_last_options_and_the_presets_round_trip() {
    let fixture = Fixture::new();
    let store = fixture.store();

    store.remember(ExportChanges::all(print())).expect("remember");
    assert_eq!(
        store.save_preset("  Web ", web(), None).expect("save"),
        ExportSaveOutcome::Saved
    );

    let loaded = fixture.store().load().expect("load");
    assert_eq!(loaded.last, print());
    assert_eq!(loaded.presets, [preset("Web", web())]);
    assert_eq!(
        fixture.json(),
        json!({
            "version": 1,
            "last": {"format": "tiff16", "quality": 100, "longest_side": 0},
            "presets": [{"name": "Web", "format": "jpeg", "quality": 85, "longest_side": 2048}],
        })
    );
}

#[test]
fn a_change_of_one_value_keeps_the_others() {
    let fixture = Fixture::with(r#"{"version":1,"last":{"format":"tiff8","longest_side":1600}}"#);
    let quality = ExportChanges {
        quality: Some(75),
        ..ExportChanges::default()
    };

    fixture.store().remember(quality).expect("remember");

    assert_eq!(
        fixture.json()["last"],
        json!({"format": "tiff8", "quality": 75, "longest_side": 1600})
    );
}

#[test]
fn numbers_are_clamped_and_missing_values_are_the_defaults() {
    let fixture = Fixture::with(
        r#"{"version":1,"presets":[
            {"name":"low","quality":-5,"longest_side":3},
            {"name":"high","quality":18446744073709551615,"longest_side":18446744073709551615},
            {"name":"negative","longest_side":-1},
            {"name":"bare"}]}"#,
    );

    let loaded = fixture.store().load().expect("load");

    let options = |quality, longest_side| ExportOptions {
        format: ExportFormat::Jpeg,
        quality,
        longest_side,
    };
    assert_eq!(loaded.last, ExportOptions::default());
    assert_eq!(
        loaded.presets,
        [
            preset("low", options(1, Some(16))),
            preset("high", options(100, Some(65_535))),
            preset("negative", options(92, None)),
            preset("bare", options(92, None)),
        ]
    );
}

#[test]
fn unknown_keys_survive_a_rewrite() {
    let fixture = Fixture::with(
        r#"{"version":1,"other":7,"last":{"format":"jpeg","watermark":"a"},
            "presets":[{"name":"Web","format":"jpeg","quality":85,"longest_side":2048,"watermark":{"text":"b"}}]}"#,
    );
    let store = fixture.store();

    store.remember(ExportChanges::all(print())).expect("remember");
    let old = preset("Web", web());
    store.save_preset("web", print(), Some(&old)).expect("save");

    let written = fixture.json();
    assert_eq!(written["other"], json!(7));
    assert_eq!(written["last"]["watermark"], json!("a"));
    assert_eq!(written["presets"][0]["watermark"], json!({"text": "b"}));
    assert_eq!(written["presets"][0]["name"], json!("web"));
    assert_eq!(written["presets"][0]["format"], json!("tiff16"));
}

#[test]
fn an_unknown_format_hides_the_preset_and_it_is_never_replaced_or_deleted() {
    let fixture = Fixture::with(
        r#"{"version":1,"last":{"format":"avif","quality":50},
            "presets":[{"name":"New","format":"avif"},{"name":"Web","format":"jpeg","quality":85,"longest_side":2048}]}"#,
    );
    let store = fixture.store();

    let loaded = store.load().expect("load");
    assert_eq!(loaded.last, ExportOptions::default());
    assert_eq!(loaded.presets, [preset("Web", web())]);

    assert!(matches!(store.save_preset("new", web(), None), Err(StoreError::Newer)));
    assert!(matches!(store.delete_preset("NEW"), Err(StoreError::Newer)));
    assert!(store.delete_preset("web").expect("delete"));
    assert_eq!(fixture.json()["presets"], json!([{"name": "New", "format": "avif"}]));
    assert_eq!(fixture.json()["last"], json!({"format": "avif", "quality": 50}));

    // A choice over an unknown format writes a whole entry, or it would be hidden too.
    let quality = ExportChanges {
        quality: Some(75),
        ..ExportChanges::default()
    };
    store.remember(quality).expect("remember");
    assert_eq!(
        fixture.json()["last"],
        json!({"format": "jpeg", "quality": 75, "longest_side": 0})
    );
}

#[test]
fn a_damaged_or_newer_file_is_never_written() {
    for (text, newer) in [
        ("not json", false),
        (r#"{"version":1,"last":5}"#, false),
        (r#"{"version":1,"last":{"quality":"high"}}"#, false),
        (r#"{"version":1,"presets":[{"format":"jpeg"}]}"#, false),
        (r#"{"version":2,"last":{}}"#, true),
    ] {
        let fixture = Fixture::with(text);
        let store = fixture.store();
        let expected = |error: StoreError| match error {
            StoreError::Newer => newer,
            StoreError::Damaged => !newer,
            _ => false,
        };

        assert!(expected(store.load().expect_err(text)), "{text}");
        assert!(
            expected(store.remember(ExportChanges::all(web())).expect_err(text)),
            "{text}"
        );
        assert!(expected(store.save_preset("a", web(), None).expect_err(text)), "{text}");
        assert!(expected(store.delete_preset("a").expect_err(text)), "{text}");

        assert_eq!(fs::read_to_string(&fixture.file).expect("file"), text);
    }
}

#[test]
fn a_name_is_compared_without_case_and_replaced_only_when_asked() {
    let fixture = Fixture::new();
    let store = fixture.store();
    store.save_preset("Web", web(), None).expect("save");
    let stored = preset("Web", web());

    assert_eq!(
        store.save_preset("Web", web(), None).expect("same"),
        ExportSaveOutcome::Unchanged
    );
    assert_eq!(
        store.save_preset("WEB", print(), None).expect("taken"),
        ExportSaveOutcome::NameTaken(stored.clone())
    );
    let stale = preset("Web", print());
    assert_eq!(
        store.save_preset("WEB", print(), Some(&stale)).expect("stale"),
        ExportSaveOutcome::NameTaken(stored.clone())
    );
    for name in ["", "   ", "a\nb"] {
        assert_eq!(
            store.save_preset(name, web(), None).expect("name"),
            ExportSaveOutcome::InvalidName
        );
    }
    assert_eq!(
        store.save_preset("WEB", print(), Some(&stored)).expect("replace"),
        ExportSaveOutcome::Saved
    );
    assert_eq!(store.load().expect("load").presets, [preset("WEB", print())]);
    assert!(store.delete_preset("web").expect("delete"));
    assert!(!store.delete_preset("web").expect("gone"));
    assert!(store.load().expect("load").presets.is_empty());
}

#[test]
fn the_fifty_first_preset_is_refused_and_a_replace_still_works() {
    let fixture = Fixture::new();
    let store = fixture.store();
    for index in 0..MAX_PRESETS {
        store.save_preset(&format!("p{index}"), web(), None).expect("save");
    }

    assert_eq!(
        store.save_preset("one more", web(), None).expect("full"),
        ExportSaveOutcome::Full
    );
    assert_eq!(
        store
            .save_preset("p0", print(), Some(&preset("p0", web())))
            .expect("replace"),
        ExportSaveOutcome::Saved
    );
    assert_eq!(store.load().expect("load").presets.len(), 50);
}
