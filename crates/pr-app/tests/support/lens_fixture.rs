//! A small hand-written lens database in a temporary folder, and a fake EXIF reader for the photos that ask it.

use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::lens_lookup::LensBackend;
use pr_core::abstractions::{NullLog, SourceReadPriority};
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::lens::LensStore;
use pr_imaging::exif_summary::{ExifRational, ExifSummary};
use pr_imaging::metadata_reader::{ExifRead, ExifReader};

use super::preview_fakes::lock;

/// One camera and one rectilinear 50 mm lens with barrel distortion.
const DATABASE: &str = r#"<?xml version="1.0"?>
<lensdatabase version="2">
    <mount><name>Acme A</name></mount>
    <camera><maker>Acme</maker><model>Acme One</model><mount>Acme A</mount><cropfactor>1.5</cropfactor></camera>
    <lens>
        <maker>Acme</maker><model>Acme 50mm f/2</model><mount>Acme A</mount><cropfactor>1.5</cropfactor>
        <calibration><distortion model="poly3" focal="50" k1="-0.02"/></calibration>
    </lens>
</lensdatabase>"#;

/// Every photo is one of that camera with that lens; one whose name starts with `x` names another lens.
#[derive(Default)]
pub struct Exif {
    reads: Mutex<Vec<String>>,
    fail: AtomicBool,
}

impl Exif {
    /// The next read fails, as of a file another program holds.
    pub fn fail_next(&self) {
        self.fail.store(true, Ordering::SeqCst);
    }

    /// The names of the files read since the last call.
    pub fn take(&self) -> Vec<String> {
        std::mem::take(&mut *lock(&self.reads))
    }
}

impl ExifReader for Exif {
    fn read_exif(&self, path: &str, _priority: SourceReadPriority) -> ExifRead {
        let name = Path::new(path)
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        let lens = if name.starts_with('x') {
            "Zeta 35mm"
        } else {
            "Acme 50mm f/2"
        };
        lock(&self.reads).push(name);
        if self.fail.swap(false, Ordering::SeqCst) {
            return ExifRead::Failed;
        }
        ExifRead::Found(ExifSummary {
            camera_make: Some("Acme".to_owned()),
            camera_model: Some("Acme One".to_owned()),
            lens_model: Some(lens.to_owned()),
            focal_length: Some(ExifRational::new(50, 1)),
            ..ExifSummary::default()
        })
    }
}

/// A backend over a database written under `root`.
pub fn backend(root: &Path, exif: &Arc<Exif>) -> LensBackend {
    let folder = root.join("lens-data");
    std::fs::create_dir_all(&folder).expect("folder");
    std::fs::write(folder.join("small.xml"), DATABASE).expect("write");
    LensBackend {
        store: Arc::new(LensStore::new(folder)),
        exif: Arc::clone(exif) as Arc<dyn ExifReader>,
        file_system: Arc::new(PhysicalFileSystem),
        log: Arc::new(NullLog),
    }
}
