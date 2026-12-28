//! Rust-only, no C# counterpart: the photos of one folder as the app lists them, for a process without a window.

use std::sync::Arc;

use pr_core::abstractions::FileSystem;
use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::CatalogEntry;
use pr_core::model::{RawPairMode, uses_explorer_order};
use pr_core::settings::app_settings::AppSettings;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::{get_full_path, trim_ending_directory_separator};

use super::load::{ScanJobInput, run_scan};
use super::state::{FolderLoadError, ScanFailure};

/// What [`list_folder_photos`] found.
#[derive(Debug)]
pub struct FolderListing {
    /// In the app's order; a RAW+JPEG pair that the settings join is one entry with its `capture_group`.
    pub entries: Vec<CatalogEntry>,
    /// Entries the listing could not read.
    pub skipped: usize,
    /// The sort mode is one for which the app shows the order of an open Explorer window instead, which is not known
    /// here.
    pub explorer_order: bool,
}

/// Lists `folder` with the scan and the pairing of a folder load. Runs on the calling thread and writes nothing.
pub fn list_folder_photos(
    fs: Arc<dyn FileSystem>,
    folder: &str,
    settings: &AppSettings,
) -> Result<FolderListing, FolderLoadError> {
    if folder.trim().is_empty() {
        return Err(FolderLoadError::BlankFolder);
    }
    let full = get_full_path(folder).map_err(FolderLoadError::InvalidPath)?;
    let sort_mode = settings.image_sort_mode_or_default();
    let raw_enabled = settings.raw_support_enabled;
    let scan = run_scan(ScanJobInput {
        file_system: fs,
        folder: trim_ending_directory_separator(&full).to_owned(),
        token: CancelToken::new(),
        raw_enabled,
        webp_heic_enabled: settings.webp_heic_support_enabled,
        // Videos are a switch of the window, not of `AppSettings`.
        video_enabled: false,
        raw_pair_mode: if raw_enabled {
            settings.raw_pair_mode
        } else {
            RawPairMode::Separate
        },
        sort_mode,
        perf: None,
        load_generation: 0,
    })
    .map_err(|failure| match failure {
        ScanFailure::Failed(error) => error,
        // Nothing holds the token, so this cannot happen.
        ScanFailure::Canceled => FolderLoadError::Io(std::io::Error::other("the scan was cancelled")),
    })?;
    let mut catalog = ReviewCatalog::new();
    catalog.reset(scan.entries, scan.raw_pair_mode, Some(&scan.sidecar_paths));
    Ok(FolderListing {
        entries: catalog.entries_snapshot(),
        skipped: scan.skipped.len(),
        explorer_order: uses_explorer_order(sort_mode),
    })
}
