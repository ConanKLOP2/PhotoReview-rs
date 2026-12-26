//! Lens correction data (Rust-only): the Lensfun database shipped beside the program, matching a photo to a lens of
//! it, and the correction models. This is an independent reading of the published database format and models; no code
//! of the Lensfun library or its programs is used.
//!
//! [`LensStore`] reads the files on the first question and keeps them, about 1.5 MB for the shipped ones
//! ([`LensDatabase::memory_bytes`]). Ask it from a worker thread: the first answer reads and parses the files.

mod database;
mod matching;
mod names;
mod profile;

use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use crate::abstractions::Log;

pub use database::{Camera, DocumentError, Lens, LensDatabase, MAX_FILE_BYTES};
pub use matching::{CROP_TOLERANCE, LensAnswer, LensMatch, PhotoLens};
pub use profile::{FAR_DISTANCE, FOCAL_TOLERANCE, LensProfile, RADIUS_LIMIT};

/// The database of one folder, read once and only when a photo asks for a profile.
#[derive(Debug)]
pub struct LensStore {
    folder: PathBuf,
    database: OnceLock<Option<LensDatabase>>,
}

impl LensStore {
    /// Reads nothing.
    pub fn new(folder: PathBuf) -> Self {
        Self {
            folder,
            database: OnceLock::new(),
        }
    }

    /// `Lensfun\db` in the folder of the program `exe`.
    pub fn beside(exe: &Path) -> Self {
        Self::new(exe.parent().unwrap_or(Path::new("")).join("Lensfun").join("db"))
    }

    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// True once the files were read, or found missing.
    pub fn is_loaded(&self) -> bool {
        self.database.get().is_some()
    }

    /// The database, read on the first call; `None` when it is not installed.
    pub fn database(&self, log: &dyn Log) -> Option<&LensDatabase> {
        self.database
            .get_or_init(|| LensDatabase::load_folder(&self.folder, log))
            .as_ref()
    }

    /// A photo without a camera model is answered without reading the files.
    pub fn answer(&self, photo: &PhotoLens<'_>, log: &dyn Log) -> LensAnswer {
        if photo.camera_maker.is_none() || photo.camera_model.is_none() {
            return LensAnswer::NoCamera;
        }
        self.database(log)
            .map_or(LensAnswer::NotInstalled, |database| database.answer(photo))
    }
}
