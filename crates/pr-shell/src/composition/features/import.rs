//! Connects import from a card or a device to what it needs from the services.

use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{SystemTime, UNIX_EPOCH};

use pr_app::coordinators::import::ImportHost;
use pr_app::coordinators::metadata_index::ExifReaders;
use pr_app::viewmodels::main::MainViewModel;
use pr_core::abstractions::{FileSystem, SourceReadPriority};
use pr_core::ai::models::DiskSpace;
use pr_core::file_actions::service::FileActionService;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::library::json_store::JsonStore;
use pr_core::output::import_plan::ImportSettings;
use pr_core::time::DateTimeUtc;
use pr_imaging::metadata_reader::ExifReader;
use pr_platform_win::culture::utc_to_local;
use pr_platform_win::http::download::WindowsDiskSpace;

use crate::composition::registry::{SharedServices, exif_readers};

/// The `version` of `import-settings.json`.
const VERSION: u64 = 1;

struct SettingsFile {
    store: JsonStore,
}

impl SettingsFile {
    fn new(path: PathBuf) -> Self {
        Self {
            store: JsonStore::new(Arc::new(PhysicalFileSystem), path, VERSION),
        }
    }

    /// A missing, damaged or newer file gives the defaults and is left as it is.
    fn load(&self) -> ImportSettings {
        if !self.store.exists() {
            return ImportSettings::default();
        }
        self.store
            .read()
            .map(|fields| ImportSettings::from_fields(&fields))
            .unwrap_or_default()
    }

    fn save(&self, value: &ImportSettings) -> io::Result<()> {
        self.store
            .update(|fields| {
                value.write_fields(fields);
                Ok(true)
            })
            .map_err(io::Error::other)
    }
}

/// A new file in `folder` for each report, so that no import hides the failures of an earlier one.
fn write_report(folder: &Path, text: &str) -> io::Result<String> {
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis());
    let path = folder.join(format!("import-report-{stamp}.txt"));
    PhysicalFileSystem.write_all_text_atomic(&path, text, true)?;
    Ok(path.display().to_string())
}

/// Everything is resolved on the worker that first asks: nothing is built at start-up.
struct Host {
    services: SharedServices,
    settings: SettingsFile,
    exif: OnceLock<ExifReaders>,
}

impl ImportHost for Host {
    fn file_system(&self) -> Arc<dyn FileSystem> {
        Arc::new(PhysicalFileSystem)
    }

    fn file_actions(&self) -> Arc<FileActionService> {
        self.services.file_action_service()
    }

    fn capture_date(&self, path: &str) -> Option<DateTimeUtc> {
        self.exif
            .get_or_init(|| exif_readers(&self.services.decoder_deps()))
            .read_exif(path, SourceReadPriority::Preload)
            .summary()
            .and_then(|summary| summary.date_taken)
    }

    fn to_local(&self, utc: DateTimeUtc) -> DateTimeUtc {
        utc_to_local(utc)
    }

    fn free_bytes(&self, folder: &str) -> io::Result<u64> {
        WindowsDiskSpace.available_bytes(Path::new(folder))
    }

    fn load_settings(&self) -> ImportSettings {
        self.settings.load()
    }

    fn save_settings(&self, settings: &ImportSettings) {
        if let Err(error) = self.settings.save(settings) {
            self.services
                .log()
                .error("Could not save the import settings", Some(&error));
        }
    }

    fn save_report(&self, text: &str) -> io::Result<String> {
        let settings = self.services.paths().import_settings_file();
        write_report(settings.parent().unwrap_or(Path::new("")), text)
    }
}

pub fn connect(view_model: &mut MainViewModel, services: &SharedServices) {
    view_model.set_import_host(Arc::new(Host {
        services: services.clone(),
        settings: SettingsFile::new(services.paths().import_settings_file()),
        exif: OnceLock::new(),
    }));
}

#[cfg(test)]
mod tests {
    use pr_core::output::import_plan::DateScheme;
    use pr_test_support::TempRoot;

    use super::*;

    #[test]
    fn the_settings_file_reads_the_defaults_without_a_file_and_reads_back_what_it_saved() {
        let root = TempRoot::new("import-settings");
        let file = SettingsFile::new(root.path().join("import-settings.json"));
        assert_eq!(file.load(), ImportSettings::default());
        let chosen = ImportSettings {
            destination: r"D:\Photos".to_owned(),
            date_scheme: DateScheme::YearDay,
            subfolders: false,
            verify: false,
        };
        file.save(&chosen).unwrap();
        assert_eq!(file.load(), chosen);
    }

    #[test]
    fn a_report_is_written_whole_to_a_file_of_its_own() {
        let root = TempRoot::new("import-report");
        let path = write_report(root.path(), "Failed: 1\nC:\\card\\a.jpg").unwrap();
        assert_eq!(std::fs::read_to_string(path).unwrap(), "Failed: 1\nC:\\card\\a.jpg");
    }
}
