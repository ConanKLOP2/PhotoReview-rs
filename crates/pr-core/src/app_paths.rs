//! Port of `PhotoReview.Core/AppPaths.cs` (C# baseline e441d67a) with the root renamed to
//! [`APP_DIR_NAME`] and Rust-specific environment variables, so a test or a
//! debug run of one app can never redirect the other app's data.

use std::path::{Path, PathBuf};

use crate::identity::APP_DIR_NAME;

/// C#: `PHOTOREVIEW_DATA_ROOT`.
pub const DATA_ROOT_ENV: &str = "PHOTOREVIEW_RS_DATA_ROOT";

/// C#: `PHOTOREVIEW_ISOLATE_CONFIG`. "1"/"true" together with [`DATA_ROOT_ENV`]: `config.json` and the user files
/// also move under the data root, so a test that saves settings never overwrites the user's real config.
pub const ISOLATE_CONFIG_ENV: &str = "PHOTOREVIEW_RS_ISOLATE_CONFIG";

/// Every file and folder the app reads or writes.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AppPaths {
    pub config_file: PathBuf,
    pub journal_file: PathBuf,
    pub sessions_dir: PathBuf,
    pub log_file: PathBuf,
    pub preview_cache_dir: PathBuf,
    pub thumbnail_cache_dir: PathBuf,
    pub window_placement_file: PathBuf,
}

impl AppPaths {
    /// Same layout as the C# app:
    /// `<app>\config.json`, `<data>\operations.jsonl`, `<data>\Sessions`, `<override or app>\logs\app.log`,
    /// `<user>\cache`, `<user>\thumbnails`, `<user>\window-placement.json`,
    /// where `<app>` = `<local_app_data>\PhotoReviewRs` and `<data>` = override or `<app>\Data`.
    pub fn new(local_app_data: &Path, data_root_override: Option<&str>, isolate_config: bool) -> Self {
        // Resolved once: a relative override would otherwise follow the (mutable) current directory at every later
        // use. An unusable value must not crash startup or logger init: it is ignored.
        Self::from_override_root(local_app_data, resolve_override(data_root_override), isolate_config)
    }

    fn from_override_root(local_app_data: &Path, override_root: Option<PathBuf>, isolate_config: bool) -> Self {
        let app_root = local_app_data.join(APP_DIR_NAME);
        let isolated_root = override_root.as_ref().filter(|_| isolate_config);

        let data_root = override_root.clone().unwrap_or_else(|| app_root.join("Data"));
        let config_root = isolated_root.unwrap_or(&app_root);
        let log_root = override_root.as_ref().unwrap_or(&app_root);
        let user_root = isolated_root.unwrap_or(&app_root);

        Self {
            config_file: config_root.join("config.json"),
            journal_file: data_root.join("operations.jsonl"),
            sessions_dir: data_root.join("Sessions"),
            log_file: log_root.join("logs").join("app.log"),
            preview_cache_dir: user_root.join("cache"),
            thumbnail_cache_dir: user_root.join("thumbnails"),
            window_placement_file: user_root.join("window-placement.json"),
        }
    }

    /// Rust-only: settings of the Lightroom-style features (not part of `config.json`).
    pub fn metadata_settings_file(&self) -> PathBuf {
        self.user_root().join("metadata-settings.json")
    }

    /// Rust-only: copies of XMP sidecars taken before they are changed.
    pub fn xmp_backup_dir(&self) -> PathBuf {
        self.user_root().join("xmp-backup")
    }

    /// Rust-only: the lock every writer of photo metadata holds, in the app and in the MCP server.
    pub fn metadata_write_lock_file(&self) -> PathBuf {
        self.user_root().join("metadata-write.lock")
    }

    /// Rust-only: the collections of photos, shared by every window.
    pub fn collections_file(&self) -> PathBuf {
        self.user_root().join("collections.json")
    }

    /// Rust-only: the folders shown last, shared by every window.
    pub fn recent_folders_file(&self) -> PathBuf {
        self.user_root().join("recent-folders.json")
    }

    /// Rust-only: the sort and filter kept for every folder, shared by every window.
    pub fn kept_view_file(&self) -> PathBuf {
        self.user_root().join("kept-view.json")
    }

    /// Rust-only: the saved filters, shared by every window.
    pub fn searches_file(&self) -> PathBuf {
        self.user_root().join("searches.json")
    }

    /// Rust-only: the folders of the library, shared by every window.
    pub fn library_file(&self) -> PathBuf {
        self.user_root().join("library.json")
    }

    /// Rust-only: one index file per library folder; every one of them can be built again.
    pub fn library_index_dir(&self) -> PathBuf {
        self.user_root().join("library-index")
    }

    /// Rust-only: the quick-edit recipes, shared by every window.
    pub fn edits_file(&self) -> PathBuf {
        self.user_root().join("edits.json")
    }

    /// Rust-only: the local adjustments of edited photos, one file per content.
    pub fn edit_locals_dir(&self) -> PathBuf {
        self.user_root().join("edit-locals")
    }

    /// Rust-only: the pictures that belong to edits, one file per content.
    pub fn edit_blobs_dir(&self) -> PathBuf {
        self.user_root().join("edit-blobs")
    }

    /// Rust-only: the named edit presets, shared by every window.
    pub fn presets_file(&self) -> PathBuf {
        self.user_root().join("presets.json")
    }

    /// Rust-only: the last export options and the named export presets, shared by every window.
    pub fn export_file(&self) -> PathBuf {
        self.user_root().join("export.json")
    }

    /// Rust-only: what the assistant-access (MCP) server may do; written by the app.
    pub fn mcp_settings_file(&self) -> PathBuf {
        self.user_root().join("mcp-settings.json")
    }

    /// Rust-only: what the assistant server changed, one file per call.
    pub fn assistant_changes_dir(&self) -> PathBuf {
        self.user_root().join("assistant-changes")
    }

    /// Rust-only: settings of the photo analysis.
    pub fn analysis_settings_file(&self) -> PathBuf {
        self.user_root().join("analysis-settings.json")
    }

    /// Rust-only: the results of the photo analysis.
    pub fn analysis_results_file(&self) -> PathBuf {
        self.user_root().join("analysis-results.json")
    }

    /// Rust-only: what the photo analysis spent, month by month.
    pub fn analysis_spending_file(&self) -> PathBuf {
        self.user_root().join("analysis-spending.json")
    }

    /// Rust-only: settings of the second screen.
    pub fn second_screen_file(&self) -> PathBuf {
        self.user_root().join("second-screen.json")
    }

    /// Rust-only: the stacks of photos, shared by every window.
    pub fn stacks_file(&self) -> PathBuf {
        self.user_root().join("stacks.json")
    }

    /// Rust-only: settings of colour management.
    pub fn colour_settings_file(&self) -> PathBuf {
        self.user_root().join("colour-settings.json")
    }

    /// Rust-only: settings of printing, photo books and web galleries.
    pub fn output_settings_file(&self) -> PathBuf {
        self.user_root().join("output-settings.json")
    }

    /// Rust-only: settings of the slideshow.
    pub fn slideshow_file(&self) -> PathBuf {
        self.user_root().join("slideshow.json")
    }

    /// Rust-only: settings of the import.
    pub fn import_settings_file(&self) -> PathBuf {
        self.user_root().join("import-settings.json")
    }

    /// Rust-only: settings of video playback.
    pub fn video_settings_file(&self) -> PathBuf {
        self.user_root().join("video-settings.json")
    }

    /// Rust-only: the stored faces and names.
    pub fn faces_dir(&self) -> PathBuf {
        self.user_root().join("faces")
    }

    /// Rust-only: layout choice and panel flags, next to `config.json`.
    pub fn workspace_file(&self) -> PathBuf {
        self.config_file
            .with_file_name(crate::settings::workspace_settings::WORKSPACE_FILE_NAME)
    }

    /// The folder of the per-user files (`<app>`, or the data root when isolated).
    fn user_root(&self) -> &Path {
        self.window_placement_file.parent().unwrap_or(Path::new(""))
    }

    /// The paths of this process (`LOCALAPPDATA`, [`DATA_ROOT_ENV`], [`ISOLATE_CONFIG_ENV`]).
    pub fn from_environment() -> Self {
        let (local, data_root, isolate) = environment();
        let data_root = data_root.and_then(|value| resolve_override_os(&value));
        Self::from_override_root(&resolve_local_app_data(local), data_root, isolate)
    }
}

/// Rust-only (R0002): the C# `config.json` a first run may import read-only, or `None` when it must not be looked at:
/// no usable `LOCALAPPDATA` (never the temp fallback), or a configuration redirected away from
/// `<local_app_data>\PhotoReviewRs\config.json` ([`DATA_ROOT_ENV`] with [`ISOLATE_CONFIG_ENV`]), so a test or a debug run never
/// reads the user's real C# settings.
pub fn csharp_import_source(
    local_app_data: Option<PathBuf>,
    data_root: Option<&std::ffi::OsStr>,
    isolate_config: bool,
) -> Option<PathBuf> {
    let local = local_app_data.filter(|p| !p.to_string_lossy().trim().is_empty())?;
    let paths = AppPaths::from_override_root(&local, data_root.and_then(resolve_override_os), isolate_config);
    (paths.config_file == local.join(APP_DIR_NAME).join("config.json"))
        .then(|| crate::settings::store::csharp_config_path(&local))
}

/// [`csharp_import_source`] over the process environment.
pub fn csharp_import_source_from_environment() -> Option<PathBuf> {
    let (local, data_root, isolate) = environment();
    csharp_import_source(local, data_root.as_deref(), isolate)
}

/// The only place that reads [`DATA_ROOT_ENV`] / [`ISOLATE_CONFIG_ENV`]: `(LOCALAPPDATA, data root, isolate)`.
fn environment() -> (Option<PathBuf>, Option<std::ffi::OsString>, bool) {
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    // `var_os`: a value that is not valid Unicode (a lone surrogate, which .NET strings keep) must still redirect
    // the data, never silently fall back to the real `%LOCALAPPDATA%` data (test isolation).
    let data_root = std::env::var_os(DATA_ROOT_ENV);
    let isolate = std::env::var(ISOLATE_CONFIG_ENV).ok();
    (local, data_root, is_truthy(isolate.as_deref()))
}

/// A profile without `LOCALAPPDATA` (service accounts, stripped profiles) falls back to the temp folder instead of
/// failing startup.
fn resolve_local_app_data(local_app_data: Option<PathBuf>) -> PathBuf {
    match local_app_data {
        Some(p) if !p.to_string_lossy().trim().is_empty() => p,
        _ => std::env::temp_dir(),
    }
}

fn resolve_override(value: Option<&str>) -> Option<PathBuf> {
    let trimmed = value?.trim();
    if trimmed.is_empty() || trimmed.contains('\0') {
        return None;
    }
    std::path::absolute(trimmed).ok()
}

/// [`resolve_override`] for an OS string: valid Unicode takes the text rules (trim, empty and NUL ignored); anything else is used as it is.
fn resolve_override_os(value: &std::ffi::OsStr) -> Option<PathBuf> {
    match value.to_str() {
        Some(text) => resolve_override(Some(text)),
        None => std::path::absolute(value).ok(),
    }
}

fn is_truthy(value: Option<&str>) -> bool {
    value.is_some_and(|v| {
        let v = v.trim();
        v == "1" || v.eq_ignore_ascii_case("true")
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn resolve_override_os_keeps_a_non_unicode_root() {
        use std::os::windows::ffi::OsStringExt;
        let value = std::ffi::OsString::from_wide(&[0x43, 0x3A, 0x5C, 0xD800, 0x61]);
        let resolved = resolve_override_os(&value).expect("non-Unicode root is kept");
        assert_eq!(resolved.as_os_str(), value.as_os_str());
        let paths = AppPaths::from_override_root(&local(), Some(resolved.clone()), false);
        assert_eq!(paths.journal_file, resolved.join("operations.jsonl"));
    }

    #[test]
    fn resolve_override_os_applies_text_rules_to_unicode() {
        assert_eq!(resolve_override_os(std::ffi::OsStr::new("  ")), None);
        assert_eq!(resolve_override_os(std::ffi::OsStr::new("")), None);
    }

    fn local() -> PathBuf {
        PathBuf::from(r"C:\Users\u\AppData\Local")
    }

    #[test]
    fn new_without_override_uses_rust_app_root() {
        let p = AppPaths::new(&local(), None, false);
        let app = local().join("PhotoReviewRs");
        assert_eq!(p.config_file, app.join("config.json"));
        assert_eq!(p.journal_file, app.join("Data").join("operations.jsonl"));
        assert_eq!(p.sessions_dir, app.join("Data").join("Sessions"));
        assert_eq!(p.log_file, app.join("logs").join("app.log"));
        assert_eq!(p.preview_cache_dir, app.join("cache"));
        assert_eq!(p.thumbnail_cache_dir, app.join("thumbnails"));
        assert_eq!(p.window_placement_file, app.join("window-placement.json"));
    }

    #[test]
    fn assistant_and_analysis_files_follow_the_isolated_root() {
        let files = |p: &AppPaths| {
            [
                p.mcp_settings_file(),
                p.analysis_settings_file(),
                p.analysis_results_file(),
                p.analysis_spending_file(),
            ]
        };
        let names = [
            "mcp-settings.json",
            "analysis-settings.json",
            "analysis-results.json",
            "analysis-spending.json",
        ];
        let app = local().join("PhotoReviewRs");
        let normal = AppPaths::new(&local(), None, false);
        assert_eq!(files(&normal), names.map(|name| app.join(name)));
        let isolated = AppPaths::new(&local(), Some(r"D:\iso"), true);
        assert_eq!(files(&isolated), names.map(|name| PathBuf::from(r"D:\iso").join(name)));
    }

    #[test]
    fn new_never_points_into_csharp_app_root() {
        let p = AppPaths::new(&local(), None, false);
        let csharp = local().join(crate::identity::CSHARP_APP_DIR_NAME);
        let all = [
            &p.config_file,
            &p.journal_file,
            &p.sessions_dir,
            &p.log_file,
            &p.preview_cache_dir,
            &p.thumbnail_cache_dir,
            &p.window_placement_file,
        ];
        for path in all {
            assert!(
                !path.starts_with(&csharp),
                "{} is under the C# app root",
                path.display()
            );
        }
    }

    #[test]
    fn new_with_override_moves_data_and_log_but_keeps_config_and_caches() {
        let p = AppPaths::new(&local(), Some(r"D:\data"), false);
        let app = local().join("PhotoReviewRs");
        assert_eq!(p.journal_file, PathBuf::from(r"D:\data\operations.jsonl"));
        assert_eq!(p.sessions_dir, PathBuf::from(r"D:\data\Sessions"));
        assert_eq!(p.log_file, PathBuf::from(r"D:\data\logs\app.log"));
        assert_eq!(p.config_file, app.join("config.json"));
        assert_eq!(p.preview_cache_dir, app.join("cache"));
    }

    #[test]
    fn new_with_override_and_isolate_moves_config_and_user_files() {
        let p = AppPaths::new(&local(), Some(r"D:\data"), true);
        assert_eq!(p.config_file, PathBuf::from(r"D:\data\config.json"));
        assert_eq!(p.preview_cache_dir, PathBuf::from(r"D:\data\cache"));
        assert_eq!(p.thumbnail_cache_dir, PathBuf::from(r"D:\data\thumbnails"));
        assert_eq!(p.window_placement_file, PathBuf::from(r"D:\data\window-placement.json"));
    }

    #[test]
    fn metadata_files_follow_the_user_root() {
        let p = AppPaths::new(&local(), None, false);
        let app = local().join("PhotoReviewRs");
        assert_eq!(p.metadata_settings_file(), app.join("metadata-settings.json"));
        assert_eq!(p.xmp_backup_dir(), app.join("xmp-backup"));
        assert_eq!(p.metadata_write_lock_file(), app.join("metadata-write.lock"));
        assert_eq!(p.collections_file(), app.join("collections.json"));
        assert_eq!(p.searches_file(), app.join("searches.json"));
        assert_eq!(p.library_file(), app.join("library.json"));
        assert_eq!(p.library_index_dir(), app.join("library-index"));
        assert_eq!(p.edits_file(), app.join("edits.json"));
        assert_eq!(p.edit_locals_dir(), app.join("edit-locals"));
        assert_eq!(p.edit_blobs_dir(), app.join("edit-blobs"));
        assert_eq!(p.presets_file(), app.join("presets.json"));
        assert_eq!(p.export_file(), app.join("export.json"));
        assert_eq!(p.assistant_changes_dir(), app.join("assistant-changes"));
        assert_eq!(p.workspace_file(), app.join("workspace.json"));
        let isolated = AppPaths::new(&local(), Some(r"D:\data"), true);
        assert_eq!(isolated.xmp_backup_dir(), PathBuf::from(r"D:\data\xmp-backup"));
        assert_eq!(
            isolated.metadata_write_lock_file(),
            PathBuf::from(r"D:\data\metadata-write.lock")
        );
        assert_eq!(isolated.searches_file(), PathBuf::from(r"D:\data\searches.json"));
        assert_eq!(isolated.library_file(), PathBuf::from(r"D:\data\library.json"));
        assert_eq!(isolated.library_index_dir(), PathBuf::from(r"D:\data\library-index"));
        assert_eq!(isolated.edits_file(), PathBuf::from(r"D:\data\edits.json"));
        assert_eq!(isolated.edit_locals_dir(), PathBuf::from(r"D:\data\edit-locals"));
        assert_eq!(isolated.edit_blobs_dir(), PathBuf::from(r"D:\data\edit-blobs"));
        assert_eq!(isolated.presets_file(), PathBuf::from(r"D:\data\presets.json"));
        assert_eq!(isolated.export_file(), PathBuf::from(r"D:\data\export.json"));
        assert_eq!(
            isolated.assistant_changes_dir(),
            PathBuf::from(r"D:\data\assistant-changes")
        );
        assert_eq!(isolated.workspace_file(), PathBuf::from(r"D:\data\workspace.json"));
    }

    #[test]
    fn feature_files_follow_the_user_root() {
        let files = |p: &AppPaths| {
            [
                p.second_screen_file(),
                p.stacks_file(),
                p.colour_settings_file(),
                p.output_settings_file(),
                p.slideshow_file(),
                p.import_settings_file(),
                p.video_settings_file(),
                p.faces_dir(),
            ]
        };
        let names = [
            "second-screen.json",
            "stacks.json",
            "colour-settings.json",
            "output-settings.json",
            "slideshow.json",
            "import-settings.json",
            "video-settings.json",
            "faces",
        ];
        let app = local().join("PhotoReviewRs");
        let normal = AppPaths::new(&local(), None, false);
        assert_eq!(files(&normal), names.map(|name| app.join(name)));
        // A data root without isolation leaves the user's own files where they are.
        let data_only = AppPaths::new(&local(), Some(r"D:\iso"), false);
        assert_eq!(files(&data_only), names.map(|name| app.join(name)));
        let isolated = AppPaths::new(&local(), Some(r"D:\iso"), true);
        assert_eq!(files(&isolated), names.map(|name| PathBuf::from(r"D:\iso").join(name)));
    }

    #[test]
    fn new_with_isolate_but_no_override_keeps_config_in_app_root() {
        let p = AppPaths::new(&local(), None, true);
        assert_eq!(p.config_file, local().join("PhotoReviewRs").join("config.json"));
    }

    #[test]
    fn new_with_blank_or_nul_override_ignores_it() {
        let default = AppPaths::new(&local(), None, false);
        assert_eq!(AppPaths::new(&local(), Some("   "), false), default);
        assert_eq!(AppPaths::new(&local(), Some("a\0b"), false), default);
    }

    #[test]
    fn new_with_relative_override_resolves_to_absolute_once() {
        let p = AppPaths::new(&local(), Some("rel-data"), false);
        assert!(p.journal_file.is_absolute());
        assert!(p.journal_file.ends_with(Path::new("rel-data").join("operations.jsonl")));
    }

    #[test]
    fn resolve_local_app_data_empty_falls_back_to_temp() {
        assert_eq!(resolve_local_app_data(None), std::env::temp_dir());
        assert_eq!(resolve_local_app_data(Some(PathBuf::from("  "))), std::env::temp_dir());
        assert_eq!(resolve_local_app_data(Some(local())), local());
    }

    #[test]
    fn csharp_import_source_default_is_the_csharp_config() {
        let expected = local().join("PhotoReview").join("config.json");
        assert_eq!(csharp_import_source(Some(local()), None, false), Some(expected.clone()));
        // A data root without isolation keeps the real config, so a first run may still import.
        let root = std::ffi::OsStr::new(r"D:\data");
        assert_eq!(
            csharp_import_source(Some(local()), Some(root), false),
            Some(expected.clone())
        );
        // Isolation without a (usable) data root redirects nothing.
        assert_eq!(csharp_import_source(Some(local()), None, true), Some(expected.clone()));
        let blank = std::ffi::OsStr::new("  ");
        assert_eq!(csharp_import_source(Some(local()), Some(blank), true), Some(expected));
    }

    #[test]
    fn csharp_import_source_is_none_for_an_isolated_config() {
        let root = std::ffi::OsStr::new(r"D:\data");
        assert_eq!(csharp_import_source(Some(local()), Some(root), true), None);
    }

    #[test]
    fn csharp_import_source_never_uses_the_temp_fallback() {
        assert_eq!(csharp_import_source(None, None, false), None);
        assert_eq!(csharp_import_source(Some(PathBuf::from("  ")), None, false), None);
        assert_eq!(csharp_import_source(Some(PathBuf::new()), None, false), None);
    }

    #[cfg(windows)]
    #[test]
    fn csharp_import_source_is_none_for_a_non_unicode_isolated_root() {
        use std::os::windows::ffi::OsStringExt;
        let root = std::ffi::OsString::from_wide(&[0x43, 0x3A, 0x5C, 0xD800, 0x61]);
        assert_eq!(csharp_import_source(Some(local()), Some(&root), true), None);
    }

    #[test]
    fn is_truthy_accepts_only_one_and_true() {
        assert!(is_truthy(Some(" 1 ")));
        assert!(is_truthy(Some("TRUE")));
        assert!(!is_truthy(Some("yes")));
        assert!(!is_truthy(Some("0")));
        assert!(!is_truthy(None));
    }
}
