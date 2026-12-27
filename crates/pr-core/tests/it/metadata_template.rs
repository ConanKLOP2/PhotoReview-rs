//! The metadata template in `metadata-settings.json`, over the in-memory disk. Rust-only, no C# counterpart.

use std::path::Path;

use pr_core::metadata::{TextEdit, TextField};
use pr_core::settings::metadata_settings::{MetadataSettingsFile, MetadataTemplate};
use pr_test_support::FakeFileSystem;
use serde_json::{Value, json};

const PATH: &str = r"C:\data\metadata-settings.json";

fn disk() -> FakeFileSystem {
    let disk = FakeFileSystem::new();
    disk.add_dir(r"C:\data");
    disk
}

fn load(disk: &FakeFileSystem) -> MetadataSettingsFile {
    MetadataSettingsFile::load(disk, Path::new(PATH))
}

fn save(disk: &FakeFileSystem, file: &MetadataSettingsFile) {
    file.save(disk, Path::new(PATH)).expect("save");
}

fn stored(disk: &FakeFileSystem) -> Value {
    serde_json::from_slice(&disk.file_content(Path::new(PATH)).expect("file")).expect("json")
}

fn template() -> MetadataTemplate {
    MetadataTemplate {
        creator: vec!["Ann".to_owned(), "Bo".to_owned()],
        copyright: "(c) Ann".to_owned(),
        usage_terms: "Ask first".to_owned(),
    }
}

#[test]
fn a_template_comes_back_as_it_was_saved() {
    let disk = disk();
    let mut file = load(&disk);
    assert!(file.settings.template.is_empty());

    file.settings.template = template();
    save(&disk, &file);

    assert_eq!(load(&disk).settings.template, template());
    assert_eq!(stored(&disk)["version"], json!(1));
    assert_eq!(
        stored(&disk)["metadataTemplate"],
        json!({"creator": ["Ann", "Bo"], "copyright": "(c) Ann", "usageTerms": "Ask first"})
    );
}

#[test]
fn a_file_without_a_template_gets_none() {
    let disk = disk();
    save(&disk, &load(&disk));
    let before = disk.file_content(Path::new(PATH)).expect("file");

    save(&disk, &load(&disk));

    assert_eq!(disk.file_content(Path::new(PATH)).expect("file"), before);
    assert_eq!(stored(&disk).get("metadataTemplate"), None);
}

#[test]
fn unknown_inner_keys_survive_and_a_removed_template_stays_as_empty_values() {
    let disk = disk();
    disk.add_file(
        Path::new(PATH),
        br#"{"version":1,"metadataTemplate":{"copyright":"old","later":7}}"#,
    );
    let mut file = load(&disk);
    assert_eq!(file.settings.template.copyright, "old");

    file.settings.template = MetadataTemplate::default();
    save(&disk, &file);

    assert_eq!(
        stored(&disk)["metadataTemplate"],
        json!({"creator": [], "copyright": "", "usageTerms": "", "later": 7})
    );
}

#[test]
fn a_value_that_cannot_be_typed_is_ignored_and_left_in_the_file() {
    let disk = disk();
    disk.add_file(
        Path::new(PATH),
        br#"{"version":1,"metadataTemplate":{"creator":["a;b"],"copyright":" x ","usageTerms":"ok"}}"#,
    );
    let mut file = load(&disk);
    assert!(file.is_writable());
    assert!(file.settings.template.creator.is_empty());
    assert_eq!(file.settings.template.copyright, "");
    assert_eq!(file.settings.template.usage_terms, "ok");

    save(&disk, &file);
    assert_eq!(
        stored(&disk)["metadataTemplate"],
        json!({"creator": ["a;b"], "copyright": " x ", "usageTerms": "ok"})
    );

    file.settings.template.copyright = "new".to_owned();
    save(&disk, &file);
    assert_eq!(stored(&disk)["metadataTemplate"]["copyright"], json!("new"));
    assert_eq!(stored(&disk)["metadataTemplate"]["creator"], json!(["a;b"]));
}

#[test]
fn a_template_of_the_wrong_type_is_not_overwritten() {
    let disk = disk();
    for damaged in [
        r#"{"version":1,"metadataTemplate":[]}"#,
        r#"{"version":1,"metadataTemplate":{"creator":"Ann"}}"#,
        r#"{"version":1,"metadataTemplate":{"creator":[7]}}"#,
        r#"{"version":1,"metadataTemplate":{"copyright":7}}"#,
        r#"{"version":1,"metadataTemplate":{"usageTerms":null}}"#,
    ] {
        disk.add_file(Path::new(PATH), damaged.as_bytes());

        let file = load(&disk);

        assert!(!file.is_writable(), "{damaged}");
        assert!(file.save(&disk, Path::new(PATH)).is_err(), "{damaged}");
        assert_eq!(disk.file_content(Path::new(PATH)).expect("file"), damaged.as_bytes());
    }
}

#[test]
fn the_write_of_a_template_names_only_the_fields_it_holds() {
    let template = MetadataTemplate {
        copyright: "(c)".to_owned(),
        ..MetadataTemplate::default()
    };

    assert_eq!(
        template.edit(),
        TextEdit {
            set: vec![(TextField::Copyright, vec!["(c)".to_owned()])],
            only_if: Vec::new(),
        }
    );
    assert!(MetadataTemplate::default().edit().set.is_empty());
}
