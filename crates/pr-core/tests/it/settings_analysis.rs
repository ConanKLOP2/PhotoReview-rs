//! `analysis-settings.json` on real files under a `TempRoot`. Rust-only, no C# counterpart.

use std::fs;
use std::io;
use std::path::PathBuf;

use pr_core::analysis::models::AnalysisModel;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::settings::analysis_settings::{AnalysisSettings, AnalysisSettingsFile, RUN_LIMITS_CENTS};
use pr_test_support::TempRoot;
use serde_json::{Value, json};

struct Fixture {
    _root: TempRoot,
    file: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = TempRoot::new("analysis-settings");
        let file = root.path().join("analysis-settings.json");
        Self { _root: root, file }
    }

    fn load(&self) -> AnalysisSettingsFile {
        AnalysisSettingsFile::load(&PhysicalFileSystem, &self.file)
    }

    fn put(&self, content: &[u8]) {
        fs::write(&self.file, content).expect("write");
    }

    fn saved(&self) -> Value {
        serde_json::from_str(&fs::read_to_string(&self.file).expect("file")).expect("JSON")
    }
}

#[test]
fn a_missing_file_is_off_with_the_defaults_and_writable() {
    let f = Fixture::new();
    let loaded = f.load();
    assert_eq!(
        loaded.settings,
        AnalysisSettings {
            enabled: false,
            model: AnalysisModel::Opus56,
            run_limit_cents: 100,
            month_limit_cents: 2000,
        }
    );
    assert_eq!(loaded.settings.month_limit_nano(), Some(20_000_000_000));
    assert_eq!(loaded.settings.limit_nano(), 1_000_000_000);
    assert!(loaded.is_writable());
    assert!(!f.file.exists());

    loaded.save(&PhysicalFileSystem, &f.file).expect("save");
    assert_eq!(
        f.saved(),
        json!({
            "version": 1, "enabled": false, "model": "claude-opus-5-6",
            "runLimitCents": 100, "monthLimitCents": 2000,
        })
    );
}

#[test]
fn saved_settings_load_again() {
    let f = Fixture::new();
    for model in AnalysisModel::ALL {
        for limit in RUN_LIMITS_CENTS {
            let mut file = f.load();
            file.settings = AnalysisSettings {
                enabled: true,
                model,
                run_limit_cents: limit,
                month_limit_cents: 500,
            };
            file.save(&PhysicalFileSystem, &f.file).expect("save");
            assert_eq!(f.load().settings, file.settings);
        }
    }
}

#[test]
fn a_file_that_is_not_understood_is_off_and_is_not_overwritten() {
    let contents: [&[u8]; 15] = [
        b"not json",
        b"[]",
        br#"{"version":2,"enabled":true}"#,
        br#"{"version":"1","enabled":true}"#,
        br#"{"version":1,"enabled":1}"#,
        br#"{"version":1,"enabled":true,"model":5}"#,
        br#"{"version":1,"enabled":true,"model":"claude-next-9"}"#,
        br#"{"version":1,"enabled":true,"runLimitCents":"100"}"#,
        br#"{"version":1,"enabled":true,"runLimitCents":-1}"#,
        br#"{"version":1,"enabled":true,"runLimitCents":150.5}"#,
        br#"{"version":1,"enabled":true,"model":null}"#,
        br#"{"version":1,"enabled":true,"monthLimitCents":"2000"}"#,
        br#"{"version":1,"enabled":true,"monthLimitCents":-1}"#,
        br#"{"version":1,"enabled":true,"monthLimitCents":null}"#,
        b"{\"version\":1,\"enabled\":true,\"note\":\"\xFF\"}",
    ];
    for content in contents {
        let f = Fixture::new();
        f.put(content);
        let mut loaded = f.load();
        let shown = String::from_utf8_lossy(content);
        assert_eq!(loaded.settings, AnalysisSettings::default(), "{shown}");
        assert!(!loaded.is_writable(), "{shown}");
        loaded.settings.enabled = true;
        let error = loaded.save(&PhysicalFileSystem, &f.file).expect_err("left alone");
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{shown}");
        assert_eq!(fs::read(&f.file).expect("file"), content, "{shown}");
    }
}

#[cfg(windows)]
#[test]
fn a_file_that_cannot_be_read_is_off_and_is_not_overwritten() {
    use std::os::windows::fs::OpenOptionsExt as _;

    let f = Fixture::new();
    let content: &[u8] = br#"{"version":1,"enabled":true,"runLimitCents":500}"#;
    f.put(content);
    let lock = fs::OpenOptions::new()
        .read(true)
        .share_mode(0)
        .open(&f.file)
        .expect("exclusive open");
    let loaded = f.load();
    drop(lock);

    assert_eq!(loaded.settings, AnalysisSettings::default());
    assert!(!loaded.is_writable());
    let error = loaded.save(&PhysicalFileSystem, &f.file).expect_err("left alone");
    assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
    assert_eq!(fs::read(&f.file).expect("file"), content);
}

#[test]
fn a_limit_outside_the_list_falls_to_the_lower_one() {
    let f = Fixture::new();
    for (written, read) in [
        (0_u64, 50),
        (49, 50),
        (50, 50),
        (99, 50),
        (100, 100),
        (199, 100),
        (200, 200),
        (499, 200),
        (500, 500),
        (10_000_000_000, 500),
    ] {
        f.put(json!({"version": 1, "runLimitCents": written}).to_string().as_bytes());
        let loaded = f.load();
        assert_eq!(loaded.settings.run_limit_cents, read, "{written}");
        assert!(loaded.is_writable(), "{written}");
    }
    let mut file = f.load();
    file.settings.run_limit_cents = 499;
    file.save(&PhysicalFileSystem, &f.file).expect("save");
    assert_eq!(f.saved()["runLimitCents"], 200);
}

#[test]
fn a_month_limit_is_used_as_written_and_only_zero_is_no_limit() {
    let f = Fixture::new();
    for (written, nano) in [
        (0_u64, None),
        (1, Some(10_000_000)),
        (300, Some(3_000_000_000)),
        (500, Some(5_000_000_000)),
        (1_000_000, Some(10_000_000_000_000)),
        (u64::MAX, Some(u64::MAX)),
    ] {
        f.put(json!({"version": 1, "monthLimitCents": written}).to_string().as_bytes());
        let mut loaded = f.load();
        assert!(loaded.is_writable(), "{written}");
        assert_eq!(loaded.settings.month_limit_cents, written);
        assert_eq!(loaded.settings.month_limit_nano(), nano, "{written}");

        // Saving another setting keeps it.
        loaded.settings.enabled = true;
        loaded.save(&PhysicalFileSystem, &f.file).expect("save");
        assert_eq!(f.saved()["monthLimitCents"], written);
    }
}

#[test]
fn unknown_fields_are_kept_and_a_secret_among_them_is_not_shown() {
    let f = Fixture::new();
    f.put(br#"{"version":1,"enabled":true,"apiKey":"placeholder-secret","later":{"a":1}}"#);
    let mut loaded = f.load();
    assert!(loaded.settings.enabled);
    assert!(loaded.is_writable());
    assert!(!format!("{loaded:?}").contains("placeholder-secret"));

    loaded.settings.model = AnalysisModel::Haiku55;
    loaded.save(&PhysicalFileSystem, &f.file).expect("save");
    let saved = f.saved();
    assert_eq!(saved["apiKey"], "placeholder-secret");
    assert_eq!(saved["later"], json!({"a": 1}));
    assert_eq!(saved["model"], "claude-haiku-5-5");
}
