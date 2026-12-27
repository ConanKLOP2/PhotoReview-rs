//! Rust-only, no C# counterpart: the services of the assistant server on Windows. It takes the file system, the sidecar
//! writer, the decoders and the reduced pictures of the app, and none of its stores, caches or network.

use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use pr_app::coordinators::develop::EditLook;
use pr_app::coordinators::metadata::SettingsMetadataWriter;
use pr_app::coordinators::reduced_picture::{ReducedPicture, ReducedPictureError, ReducedPictureSource};
use pr_core::abstractions::{FileSystem, SystemClock};
use pr_core::app_paths::AppPaths;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::settings::app_settings::AppSettings;
use pr_core::settings::store::SettingsStore;
use pr_core::sync::CancelToken;
use pr_platform_win::file_replacer::WindowsFileReplacer;
use pr_shell::composition::reduced_picture::{ReducedPictures, standalone, standalone_exif_readers};
use pr_shell::composition::texts::LocalizedTexts;

use crate::server::Services;

/// `FILE_ATTRIBUTE_OFFLINE`, `FILE_ATTRIBUTE_RECALL_ON_OPEN` and `FILE_ATTRIBUTE_RECALL_ON_DATA_ACCESS`.
const CLOUD_ONLY: u32 = 0x1000 | 0x0004_0000 | 0x0040_0000;

/// Reads the attributes only, which does not download the file.
fn cloud_only(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|metadata| is_cloud_only(metadata.file_attributes()))
}

fn is_cloud_only(attributes: u32) -> bool {
    attributes & CLOUD_ONLY != 0
}

/// The renderer is built at the first preview, and again when `config.json` changes what it may decode.
struct LazyPictures {
    file_system: Arc<dyn FileSystem>,
    paths: AppPaths,
    program_folder: PathBuf,
    built: Mutex<Option<Built>>,
}

struct Built {
    raw: bool,
    webp_heic: bool,
    pictures: Arc<ReducedPictures>,
}

impl LazyPictures {
    fn current(&self) -> Result<Arc<ReducedPictures>, ReducedPictureError> {
        let settings = self
            .file_system
            .read_all_text(&self.paths.config_file)
            .ok()
            .and_then(|text| SettingsStore::parse_text(&text, &LocalizedTexts).ok())
            .map_or_else(|| AppSettings::new(&LocalizedTexts), |parsed| parsed.settings);
        let (raw, webp_heic) = (settings.raw_support_enabled, settings.webp_heic_support_enabled);
        let mut built = self.built.lock().unwrap_or_else(PoisonError::into_inner);
        let same = built
            .as_ref()
            .filter(|built| built.raw == raw && built.webp_heic == webp_heic);
        if let Some(built) = same {
            return Ok(Arc::clone(&built.pictures));
        }
        let pictures = standalone(
            Arc::clone(&self.file_system),
            &self.paths,
            &self.program_folder,
            raw,
            webp_heic,
        )
        .map_err(ReducedPictureError::Unreadable)?;
        let pictures = Arc::new(pictures);
        *built = Some(Built {
            raw,
            webp_heic,
            pictures: Arc::clone(&pictures),
        });
        Ok(pictures)
    }
}

impl ReducedPictureSource for LazyPictures {
    fn render(
        &self,
        photo: &str,
        held: Option<EditLook>,
        longest_side: i32,
        cancel: &CancelToken,
    ) -> Result<ReducedPicture, ReducedPictureError> {
        self.current()?.render(photo, held, longest_side, cancel)
    }
}

/// The services over the files under `paths`; `program_folder` holds the lens database. Reads no file.
///
/// # Errors
/// What keeps a service from being made, as fixed text.
pub fn services(paths: AppPaths, program_folder: PathBuf) -> Result<Services, String> {
    let file_system: Arc<dyn FileSystem> = Arc::new(PhysicalFileSystem);
    let writer = SettingsMetadataWriter::new(
        Arc::clone(&file_system),
        Arc::new(WindowsFileReplacer),
        Arc::new(SystemClock),
        paths.metadata_settings_file(),
        paths.xmp_backup_dir(),
    )
    // The one the app holds too: both write the same sidecars.
    .with_lock(paths.metadata_write_lock_file());
    let pictures = LazyPictures {
        file_system: Arc::clone(&file_system),
        paths: paths.clone(),
        program_folder,
        built: Mutex::new(None),
    };
    let started = Instant::now();
    Ok(Services {
        file_system,
        paths,
        clock: Arc::new(move || started.elapsed()),
        writer: Arc::new(writer),
        exif: Arc::new(standalone_exif_readers()),
        pictures: Arc::new(pictures),
        texts: Arc::new(LocalizedTexts),
        offline: Arc::new(cloud_only),
    })
}

#[cfg(test)]
mod tests {
    use std::os::windows::fs::OpenOptionsExt;

    use pr_test_support::TempRoot;

    use super::*;

    #[test]
    fn each_cloud_attribute_marks_a_file_and_ordinary_ones_do_not() {
        for attribute in [0x1000, 0x0004_0000, 0x0040_0000] {
            assert!(is_cloud_only(attribute | 0x20), "{attribute:#x}");
        }
        // Read-only, hidden, system, archive, normal, reparse point.
        assert!(!is_cloud_only(0x1 | 0x2 | 0x4 | 0x20 | 0x80 | 0x400));
    }

    #[test]
    fn the_services_report_an_offline_file() {
        let root = TempRoot::new("mcp-compose-offline");
        let (offline, local) = (root.join("offline.jpg"), root.join("local.jpg"));
        std::fs::write(&local, b"x").expect("write");
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .attributes(0x1000)
            .open(&offline)
            .expect("create");
        let paths = AppPaths::new(root.path(), None, true);
        let services = services(paths, root.path().to_path_buf()).expect("services");
        assert!((services.offline)(&offline));
        assert!(!(services.offline)(&local));
    }

    /// Without it a change of the app or of the assistant that was reported as saved can be lost.
    #[test]
    fn a_write_takes_the_lock_that_the_app_takes() {
        use pr_core::metadata::{Rating, XmpChange};

        let root = TempRoot::new("mcp-compose-lock");
        let paths = AppPaths::new(root.path(), None, true);
        let settings = paths.metadata_settings_file();
        std::fs::create_dir_all(settings.parent().expect("a folder")).expect("folder");
        std::fs::write(&settings, br#"{"version":1,"ratingEnabled":true}"#).expect("settings");
        let photo = root.join("a.cr3");
        std::fs::write(&photo, b"x").expect("photo");
        let lock = paths.metadata_write_lock_file();
        let services = services(paths, root.path().to_path_buf()).expect("services");
        assert!(!lock.exists());

        services
            .writer
            .write_sidecar_only(
                &photo.to_string_lossy(),
                &XmpChange::Rating(Rating::new(3).expect("stars")),
                None,
            )
            .expect("write");

        assert!(root.join("a.xmp").exists());
        assert!(lock.exists());
    }
}
