//! `mcp-settings.json` on real files under a `TempRoot`. Rust-only, no C# counterpart.

use std::fs;
use std::io;
use std::path::PathBuf;

use pr_core::io::physical::PhysicalFileSystem;
use pr_core::settings::mcp_settings::{FolderRefusal, MAX_FOLDERS, McpSettings, McpSettingsFile, check_folder};
use pr_test_support::TempRoot;

struct Fixture {
    _root: TempRoot,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("mcp-settings");
        let file = root.path().join("mcp-settings.json");
        Self { _root: root, file }
    }

    fn load(&self) -> McpSettingsFile {
        McpSettingsFile::load(&PhysicalFileSystem, &self.file)
    }

    fn put(&self, content: &str) {
        fs::write(&self.file, content).expect("write");
    }
}

fn folders(count: usize) -> Vec<String> {
    (0..count).map(|index| format!(r"D:\Photos\{index}")).collect()
}

#[test]
fn a_missing_file_is_everything_off_and_writable() {
    let f = Fixture::new();
    let loaded = f.load();
    assert_eq!(loaded.settings, McpSettings::default());
    assert!(!loaded.settings.enabled && !loaded.settings.allow_pictures && !loaded.settings.allow_writes);
    assert!(!loaded.settings.allow_texts);
    assert!(loaded.is_writable());
    assert!(!f.file.exists());
}

#[test]
fn a_file_that_is_not_understood_is_everything_off_and_is_not_overwritten() {
    let too_many = serde_json::json!({"version": 1, "enabled": true, "folders": folders(MAX_FOLDERS + 1)}).to_string();
    let contents = [
        "not json",
        "[]",
        r#"{"version":2,"enabled":true}"#,
        r#"{"version":"1","enabled":true}"#,
        r#"{"version":1,"enabled":1}"#,
        r#"{"version":1,"enabled":true,"allowPictures":"yes"}"#,
        r#"{"version":1,"enabled":true,"allowWrites":null}"#,
        r#"{"version":1,"enabled":true,"allowTexts":1}"#,
        r#"{"version":1,"enabled":true,"folders":"D:\\Photos"}"#,
        r#"{"version":1,"enabled":true,"folders":[1]}"#,
        r#"{"version":1,"enabled":true,"folders":["D:\\"]}"#,
        r#"{"version":1,"enabled":true,"folders":["Photos"]}"#,
        too_many.as_str(),
    ];
    for content in contents {
        let f = Fixture::new();
        f.put(content);
        let mut loaded = f.load();
        assert_eq!(loaded.settings, McpSettings::default(), "{content}");
        assert!(!loaded.is_writable(), "{content}");
        loaded.settings.enabled = true;
        let error = loaded.save(&PhysicalFileSystem, &f.file).expect_err("kept");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read_to_string(&f.file).expect("read"), content);
    }
}

#[test]
fn a_file_with_bytes_that_are_not_text_is_everything_off_and_is_not_overwritten() {
    let content = b"{\"version\":1,\"enabled\":true,\"folders\":[\"D:\\\\\xC1nh\"]}";
    let f = Fixture::new();
    fs::write(&f.file, content).expect("write");
    let loaded = f.load();
    assert_eq!(loaded.settings, McpSettings::default());
    assert!(!loaded.is_writable());
    let error = loaded.save(&PhysicalFileSystem, &f.file).expect_err("kept");
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(fs::read(&f.file).expect("read"), content);
}

#[test]
fn a_file_that_cannot_be_read_is_everything_off_and_is_not_overwritten() {
    let f = Fixture::new();
    // A folder in the file's place: the read fails with another error than "not found".
    fs::create_dir(&f.file).expect("folder");
    let loaded = f.load();
    assert_eq!(loaded.settings, McpSettings::default());
    assert!(!loaded.is_writable());
    let error = loaded.save(&PhysicalFileSystem, &f.file).expect_err("kept");
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn as_many_folders_as_the_limit_are_read() {
    let f = Fixture::new();
    f.put(&serde_json::json!({"version": 1, "folders": folders(MAX_FOLDERS)}).to_string());
    assert_eq!(f.load().settings.folders, folders(MAX_FOLDERS));
}

#[test]
fn save_then_load_round_trips_and_keeps_an_unknown_field() {
    let f = Fixture::new();
    f.put(r#"{"version":1,"later":{"a":[1]},"enabled":false}"#);
    let mut file = f.load();
    file.settings = McpSettings {
        enabled: true,
        allow_pictures: true,
        allow_writes: true,
        allow_texts: true,
        folders: vec![r"D:\Ảnh cưới\Đà Lạt".to_owned()],
    };
    file.save(&PhysicalFileSystem, &f.file).expect("save");

    let again = f.load();
    assert_eq!(again.settings, file.settings);
    assert!(again.is_writable());
    let value: serde_json::Value = serde_json::from_str(&fs::read_to_string(&f.file).expect("read")).expect("json");
    assert_eq!(value["later"], serde_json::json!({"a": [1]}));
    assert_eq!(value["version"], 1);
    assert_eq!(value["allowPictures"], true);
    assert_eq!(value["allowWrites"], true);
    assert_eq!(value["allowTexts"], true);
}

#[test]
fn a_file_from_before_titles_and_captions_leaves_them_off() {
    let f = Fixture::new();
    f.put(r#"{"version":1,"enabled":true,"allowPictures":true,"allowWrites":true,"folders":["D:\\Photos"]}"#);
    let loaded = f.load();
    assert!(loaded.settings.enabled && loaded.settings.allow_writes);
    assert!(!loaded.settings.allow_texts);
    assert!(loaded.is_writable());
}

#[test]
fn save_refuses_a_folder_list_that_would_not_load_again() {
    for list in [
        folders(MAX_FOLDERS + 1),
        vec![r"D:\".to_owned()],
        vec!["D:\\\u{FFFD}".to_owned()],
    ] {
        let f = Fixture::new();
        let mut file = f.load();
        file.settings.folders = list;
        let error = file.save(&PhysicalFileSystem, &f.file).expect_err("refused");
        assert_eq!(error.kind(), io::ErrorKind::InvalidInput);
        assert!(!f.file.exists());
    }
}

#[test]
fn check_folder_takes_only_a_folder_of_a_drive() {
    use FolderRefusal::{NotAbsoluteDrivePath, WholeDrive};

    for (input, expected) in [
        (r"D:\Photos", Ok(r"D:\Photos")),
        (r"d:\Photos\2024\", Ok(r"d:\Photos\2024")),
        (r"D:\Photos\\/", Ok(r"D:\Photos")),
        (r"D:\Ảnh cưới", Ok(r"D:\Ảnh cưới")),
        (r"D:\.hidden", Ok(r"D:\.hidden")),
        (r"D:\", Err(WholeDrive)),
        (r"D:\\", Err(WholeDrive)),
        ("", Err(NotAbsoluteDrivePath)),
        ("D:", Err(NotAbsoluteDrivePath)),
        ("D:Photos", Err(NotAbsoluteDrivePath)),
        (r"1:\Photos", Err(NotAbsoluteDrivePath)),
        (r"\Photos", Err(NotAbsoluteDrivePath)),
        ("Photos", Err(NotAbsoluteDrivePath)),
        ("D:/Photos", Err(NotAbsoluteDrivePath)),
        (r"D:\Photos/2024", Err(NotAbsoluteDrivePath)),
        (r"\\server\share", Err(NotAbsoluteDrivePath)),
        (r"\\?\D:\Photos", Err(NotAbsoluteDrivePath)),
        (r"\\.\PhysicalDrive0", Err(NotAbsoluteDrivePath)),
        (r"D:\Photos:stream", Err(NotAbsoluteDrivePath)),
        (r"D:\Photos\.", Err(NotAbsoluteDrivePath)),
        (r"D:\Photos\..", Err(NotAbsoluteDrivePath)),
        (r"D:\Photos\..\Other", Err(NotAbsoluteDrivePath)),
        (r"D:\Photos\.. ", Err(NotAbsoluteDrivePath)),
        (r"D:\Photos\\2024", Err(NotAbsoluteDrivePath)),
        ("D:\\Pho\0tos", Err(NotAbsoluteDrivePath)),
    ] {
        assert_eq!(check_folder(&[], input), expected.map(str::to_owned), "{input:?}");
    }
}

#[test]
fn check_folder_refuses_a_listed_folder_and_a_full_list() {
    let listed = vec![r"D:\Ảnh".to_owned()];
    assert_eq!(check_folder(&listed, r"d:\ẢNH\"), Err(FolderRefusal::AlreadyThere));
    assert_eq!(check_folder(&listed, r"D:\Ảnh\2024"), Ok(r"D:\Ảnh\2024".to_owned()));

    let full = folders(MAX_FOLDERS);
    assert_eq!(check_folder(&full, r"E:\New"), Err(FolderRefusal::TooMany));
    assert_eq!(check_folder(&full, r"D:\Photos\0"), Err(FolderRefusal::AlreadyThere));
    assert_eq!(
        check_folder(&folders(MAX_FOLDERS - 1), r"E:\New"),
        Ok(r"E:\New".to_owned())
    );
}
