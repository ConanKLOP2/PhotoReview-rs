//! W8-17d settings/language sequencing, using only fake disk data under a TempRoot.
use pr_app::localization::service::{CultureLookup, LocalizationPaths, LocalizationService};
use pr_app::startup::settings_load::*;
use pr_core::abstractions::{BatchReviewItem, DialogService, FileSystem, NullLog, SkippedEntry};
use pr_core::app_paths::AppPaths;
use pr_core::diagnostics::diag_options::DiagOptions;
use pr_core::settings::app_settings::{AppSettings, EnglishSettingsTexts};
use pr_core::settings::store::SettingsStore;
use pr_l10n::loader::UiCulture;
use pr_test_support::{FakeClock, FakeFileSystem, FaultInjectionFileSystem, FaultKind, FaultPlan, TempRoot};
use std::sync::{Arc, Mutex};

struct Cultures;
impl CultureLookup for Cultures {
    fn lookup(&self, name: &str) -> Option<UiCulture> {
        Some(UiCulture::from_name(name))
    }
}

#[test]
fn startup_core_settings_file_hook_and_language_marks_are_ordered() {
    // C#: ShellStartupTests.Startup_EarlyDecode_StartsOnlyAfterTheInstanceLockIsHeld (preparation half).
    let root = TempRoot::new("startup-settings");
    let disk = Arc::new(FakeFileSystem::new());
    let paths = AppPaths::new(root.path(), Some(&root.path().to_string_lossy()), true);
    let mut settings = AppSettings::new(&EnglishSettingsTexts);
    settings.ui_language = "en".into();
    settings.logging_enabled = true;
    disk.add_file(&paths.config_file, settings.to_json().unwrap().as_bytes());
    let store = SettingsStore::new(
        paths,
        disk.clone(),
        Arc::new(NullLog),
        Arc::new(FakeClock::new()),
        Arc::new(EnglishSettingsTexts),
    );
    let localization = Arc::new(Mutex::new(LocalizationService::new(
        disk,
        LocalizationPaths {
            shipped_dir: root.join("shipped"),
            user_languages_dir: root.join("languages"),
        },
        UiCulture::from_name("en"),
        Arc::new(Cultures),
        Arc::new(NullLog),
    )));
    let events = Mutex::new(Vec::new());
    let loaded = load_settings_and_language(
        &store,
        None,
        &localization,
        &|name| {
            assert!(localization.try_lock().is_ok());
            events.lock().unwrap().push(name.to_owned());
        },
        &|s| {
            assert!(s.logging_enabled);
            events.lock().unwrap().push("hook".into());
        },
    )
    .unwrap();
    assert_eq!(loaded.settings.ui_language, "en");
    assert!(Arc::ptr_eq(&loaded.settings, &store.current()));
    assert_eq!(
        *events.lock().unwrap(),
        ["settingsFileLoaded", "hook", "languageLoaded"]
    );
    assert_eq!(
        repair_notice(&store, &LocalizerSettingsTexts::new(loaded.localizer)),
        None
    );
}

#[test]
fn startup_core_settings_changed_toggles_logging() {
    // C#: AppStartupBranchTests.StartupCore_SettingsChanged_TogglesLogging.
    let mut s = AppSettings::new(&EnglishSettingsTexts);
    for enabled in [false, true] {
        s.logging_enabled = enabled;
        assert_eq!(logging_enabled(&s, &DiagOptions::default()), enabled);
        assert!(logging_enabled(
            &s,
            &DiagOptions {
                force_log: true,
                ..DiagOptions::default()
            }
        ));
    }
}

#[test]
fn startup_core_logging_enabled_in_settings_logs_the_raw_arguments() {
    // C#: AppStartupBranchTests.StartupCore_LoggingEnabledInSettings_LogsTheArguments.
    let args = vec!["--i18n-keys".into(), "raw path.jpg".into()];
    assert_eq!(
        startup_log_lines(&args, &DiagOptions::default()),
        ("Startup (shell) args=--i18n-keys | raw path.jpg".into(), None)
    );
    let diag = DiagOptions {
        force_log: true,
        instance_label: Some(" B ".into()),
        ..DiagOptions::default()
    };
    assert_eq!(
        startup_log_lines(&[], &diag),
        (
            "Startup (shell) args=".into(),
            Some(format!("DIAG MODE: {}", diag.describe()))
        )
    );
}

fn fixture() -> (
    TempRoot,
    Arc<FakeFileSystem>,
    SettingsStore,
    pr_app::presenters::settings::load::SharedLocalization,
) {
    let root = TempRoot::new("startup-settings-more");
    let fs = Arc::new(FakeFileSystem::new());
    let store = SettingsStore::new(
        AppPaths::new(root.path(), Some(&root.path().to_string_lossy()), true),
        fs.clone(),
        Arc::new(NullLog),
        Arc::new(FakeClock::new()),
        Arc::new(EnglishSettingsTexts),
    );
    let localization = Arc::new(Mutex::new(LocalizationService::new(
        fs.clone(),
        LocalizationPaths {
            shipped_dir: root.join("shipped"),
            user_languages_dir: root.join("languages"),
        },
        UiCulture::from_name("en"),
        Arc::new(Cultures),
        Arc::new(NullLog),
    )));
    (root, fs, store, localization)
}

#[test]
fn startup_core_repaired_settings_are_reported_once_through_the_notice_text() {
    // C#: AppStartupBranchTests.StartupCore_RepairedSettings_AreReportedOnceThroughTheDialogService (notice half; dialog is 17e).
    let (root, fs, store, localization) = fixture();
    let mut json: serde_json::Value =
        serde_json::from_str(&AppSettings::new(&EnglishSettingsTexts).to_json().unwrap()).unwrap();
    json["ImageCacheRamPercent"] = serde_json::json!(999);
    fs.add_file(
        root.join("config.json"),
        serde_json::to_string(&json).unwrap().as_bytes(),
    );
    let loaded = load_settings_and_language(&store, None, &localization, &|_| {}, &|_| {}).unwrap();
    assert!(!store.last_load_repairs().is_empty());
    let texts = LocalizerSettingsTexts::new(loaded.localizer);
    assert_eq!(
        repair_notice(&store, &texts),
        Some(pr_core::settings::normalizer::build_repair_text(
            &store.last_load_repairs(),
            false,
            &texts
        ))
    );
}

#[test]
fn load_error_stops_before_marks_and_early_decode_hook() {
    // New: SettingsStore Changed handler errors map to StartupLoadError::Settings.
    let (_, _, store, localization) = fixture();
    store.subscribe_changed(Box::new(|_| Err(std::io::Error::other("changed failed"))));
    let result = load_settings_and_language(
        &store,
        None,
        &localization,
        &|_| panic!("load failed before any mark"),
        &|_| panic!("load failed before early decode"),
    );
    assert!(matches!(result, Err(StartupLoadError::Settings(e)) if e.to_string() == "changed failed"));
}

#[test]
fn startup_core_ui_language_is_published_before_the_loaded_mark() {
    // C#: AppStartupBranchTests.StartupCore_UiLanguageSetting_IsPublishedToTheLocalizationService.
    struct Restore(Arc<pr_l10n::localizer::Localizer>, UiCulture);
    impl Drop for Restore {
        fn drop(&mut self) {
            pr_l10n::localizer::Localizer::set_current(self.0.clone());
            pr_l10n::loader::set_current_ui_culture(self.1.clone());
        }
    }
    let _restore = Restore(
        pr_l10n::localizer::Localizer::current(),
        pr_l10n::loader::current_ui_culture(),
    );
    let (_root, _, store, localization) = fixture();
    let loaded = load_settings_and_language(&store, None, &localization, &|_| {}, &|_| {}).unwrap();
    let mut marks = Vec::new();
    let mark = Mutex::new(&mut marks);
    apply_loaded_settings(&localization, &loaded, &|name| {
        assert!(Arc::ptr_eq(
            &pr_l10n::localizer::Localizer::current(),
            &loaded.localizer
        ));
        assert!(
            localization.try_lock().is_ok(),
            "mark after releasing localization lock"
        );
        mark.lock().unwrap().push(name.to_owned());
    });
    assert_eq!(marks, vec!["settingsLoaded"]);
}

#[test]
fn startup_context_preserves_launch_and_settings_with_an_empty_placement_handle() {
    // C#: ShellStartupContext (C-16); Rust single-use task conversion.
    let root = TempRoot::new("startup-context");
    let fs = FakeFileSystem::new();
    let path = root.join("photo.jpg");
    fs.add_file(&path, b"fake");
    let launch = pr_app::startup::launch::ShellLaunch::parse(&[path.to_string_lossy()], &fs, &NullLog);
    let start = std::time::Instant::now();
    let settings = Arc::new(AppSettings::new(&EnglishSettingsTexts));
    let context = build_startup_context(&launch, &settings, None, start);
    assert_eq!(context.arguments, launch.arguments);
    assert_eq!(context.initial_path.as_deref(), launch.initial_path());
    assert_eq!(context.launch_folder, launch.launch_folder);
    assert_eq!(context.process_start, start);
    assert!(context.placement.join().is_none());
    assert_eq!(
        context.settings.join().unwrap().to_json().unwrap(),
        settings.to_json().unwrap()
    );
}

// P-490 (Rust-only, R0002): the first-run import of the C# config.json at start-up.
const CSHARP: &str = r#"{"ConfigVersion":3,"UiLanguage":"vi","ClickZoomPercent":250,
"ExternalEditors":[{"Id":"a","Name":"Tool","Path":"C:\\Tools\\editor.exe","Arguments":"\"{file}\""}],
"DefaultExternalEditorId":"a","LastMoveToFolder":"\\\\server.invalid\\share"}"#;

fn csharp_fixture() -> (
    TempRoot,
    Arc<FakeFileSystem>,
    SettingsStore,
    pr_app::presenters::settings::load::SharedLocalization,
    std::path::PathBuf,
) {
    let (root, fs, store, localization) = fixture();
    let csharp = root.join("PhotoReview").join("config.json");
    fs.add_file(&csharp, CSHARP.as_bytes());
    // The shipped catalogs (read-only), so the imported UiLanguage can really be loaded.
    for name in ["en.json", "vi.json"] {
        let catalog = std::fs::read(pr_test_support::golden::repo_root().join("assets/languages").join(name)).unwrap();
        fs.add_file(root.join("shipped").join(name), &catalog);
    }
    (root, fs, store, localization, csharp)
}

#[test]
fn startup_first_run_imports_the_csharp_config_read_only_and_holds_risky_entries_back() {
    let (root, fs, store, localization, csharp) = csharp_fixture();
    let loaded = load_settings_and_language(&store, Some(&csharp), &localization, &|_| {}, &|_| {}).unwrap();
    assert_eq!(loaded.settings.click_zoom_percent, 250);
    assert_eq!(loaded.settings.ui_language, "vi");
    assert_eq!(loaded.localizer.code(), "vi");
    assert!(loaded.settings.external_editors.is_empty());
    assert_eq!(loaded.settings.last_move_to_folder, None);
    assert_eq!(loaded.held_back.as_ref().expect("held back").risks().len(), 2);
    let own = fs.read_all_text(&root.join("config.json")).unwrap();
    assert!(own.contains("\"ClickZoomPercent\": 250"), "{own}");
    assert!(!own.contains("editor.exe") && !own.contains("server.invalid"), "{own}");
    assert_eq!(fs.read_all_text(&csharp).unwrap(), CSHARP);
    let in_csharp: Vec<_> = fs
        .all_files()
        .into_iter()
        .filter(|f| f.starts_with(root.join("PhotoReview")))
        .collect();
    assert_eq!(in_csharp, vec![csharp]);
}

#[test]
fn startup_without_an_import_source_never_reads_the_csharp_config() {
    let (_root, _fs, store, localization, _csharp) = csharp_fixture();
    let loaded = load_settings_and_language(&store, None, &localization, &|_| {}, &|_| {}).unwrap();
    assert_ne!(loaded.settings.click_zoom_percent, 250);
    assert!(loaded.held_back.is_none());
}

#[test]
fn startup_with_an_own_config_ignores_the_import_source() {
    let (root, fs, store, localization, csharp) = csharp_fixture();
    fs.add_file(
        root.join("config.json"),
        br#"{"ConfigVersion":3,"ClickZoomPercent":175}"#,
    );
    let loaded = load_settings_and_language(&store, Some(&csharp), &localization, &|_| {}, &|_| {}).unwrap();
    assert_eq!(loaded.settings.click_zoom_percent, 175);
    assert!(loaded.held_back.is_none());
}

/// Answers the one confirmation with `answer` and records it.
struct Asked {
    answer: bool,
    questions: Mutex<Vec<(String, String)>>,
    errors: Mutex<Vec<(String, String)>>,
}
impl DialogService for Asked {
    fn show_confirmation(&self, title: &str, message: &str) -> bool {
        self.questions.lock().unwrap().push((title.into(), message.into()));
        self.answer
    }
    fn show_message(&self, _: &str, _: &str) {
        panic!("only the question")
    }
    fn show_error(&self, title: &str, message: &str) {
        self.errors.lock().unwrap().push((title.into(), message.into()));
    }
    fn pick_folder(&self, _: Option<&std::path::Path>) -> Option<std::path::PathBuf> {
        None
    }
    fn show_batch_review(&self, _: &[BatchReviewItem]) -> bool {
        false
    }
    fn show_recovery(&self) {}
    fn show_diagnostics(&self) {}
    fn show_settings(&self) -> bool {
        false
    }
    fn show_benchmark(&self, _: Option<&std::path::Path>) {}
    fn show_skipped_files(&self, _: &[SkippedEntry]) {}
}

#[test]
fn startup_held_back_entries_are_added_only_when_the_user_says_yes() {
    for answer in [false, true] {
        let (root, fs, store, localization, csharp) = csharp_fixture();
        let loaded = load_settings_and_language(&store, Some(&csharp), &localization, &|_| {}, &|_| {}).unwrap();
        let dialogs = Asked {
            answer,
            questions: Mutex::new(Vec::new()),
            errors: Mutex::new(Vec::new()),
        };
        let added = offer_held_back_import(&store, &dialogs, "en", loaded.held_back.as_ref().unwrap(), &NullLog);
        assert_eq!(added, answer);
        assert!(dialogs.errors.lock().unwrap().is_empty());
        let questions = dialogs.questions.lock().unwrap();
        assert_eq!(questions.len(), 1);
        assert_eq!(questions[0].0, "Confirm import");
        assert!(questions[0].1.contains(r"C:\Tools\editor.exe"), "{}", questions[0].1);
        let own = fs.read_all_text(&root.join("config.json")).unwrap();
        assert_eq!(own.contains("editor.exe"), answer, "{own}");
        assert_eq!(own.contains("server.invalid"), answer, "{own}");
        assert_eq!(store.current().external_editors.len(), usize::from(answer));
        assert_eq!(fs.read_all_text(&csharp).unwrap(), CSHARP);
    }
}

#[test]
fn startup_held_back_entries_that_cannot_be_saved_are_reported_in_an_error_box() {
    for (language, title) in [("en", "Settings not saved"), ("vi", "Chưa lưu được cài đặt")] {
        let (root, fs, _store, localization, csharp) = csharp_fixture();
        let faults = Arc::new(FaultInjectionFileSystem::new(fs.clone()));
        let store = SettingsStore::new(
            AppPaths::new(root.path(), Some(&root.path().to_string_lossy()), true),
            faults.clone(),
            Arc::new(NullLog),
            Arc::new(FakeClock::new()),
            Arc::new(EnglishSettingsTexts),
        );
        let loaded = load_settings_and_language(&store, Some(&csharp), &localization, &|_| {}, &|_| {}).unwrap();
        let own = fs.read_all_text(&root.join("config.json")).unwrap();
        faults.arm(Some(FaultPlan {
            at: 1,
            kind: FaultKind::FailOnce,
        }));
        let dialogs = Asked {
            answer: true,
            questions: Mutex::new(Vec::new()),
            errors: Mutex::new(Vec::new()),
        };
        let added = offer_held_back_import(&store, &dialogs, language, loaded.held_back.as_ref().unwrap(), &NullLog);
        assert!(!added);
        let errors = dialogs.errors.lock().unwrap();
        assert_eq!(errors.len(), 1);
        assert_eq!(errors[0].0, title);
        assert!(errors[0].1.contains("config.json"), "{}", errors[0].1);
        assert!(store.current().external_editors.is_empty());
        assert_eq!(fs.read_all_text(&root.join("config.json")).unwrap(), own);
        assert_eq!(fs.read_all_text(&csharp).unwrap(), CSHARP);
    }
}
