//! Rust-only, no C# counterpart: what the lens database says about one photo.
//!
//! The camera, lens, focal length and aperture come from the EXIF of the photo file (of a RAW: of its own header), and
//! [`LensStore`] answers for them; it reads its files on the first question. The answers are kept per photo, for the size
//! and write time the file had, so that a photo is read once. Everything but [`LensAnswers::known`],
//! [`LensAnswers::forget`] and [`LensAnswers::rename`] reads files: call it on a worker only.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pr_core::abstractions::{FileStat, FileSystem, Log, SourceReadPriority};
use pr_core::lens::{LensAnswer, LensStore};
use pr_imaging::develop::DatabaseProfile;
use pr_imaging::metadata_reader::{ExifRead, ExifReader, exif_from_jpeg_bytes};

/// What a window or an exporter needs to ask the lens database.
#[derive(Clone)]
pub struct LensBackend {
    pub store: Arc<LensStore>,
    /// Reads the EXIF of a photo file without decoding it.
    pub exif: Arc<dyn ExifReader>,
    pub file_system: Arc<dyn FileSystem>,
    pub log: Arc<dyn Log>,
}

impl std::fmt::Debug for LensBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LensBackend")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

/// Why the database gives no profile for a photo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LensRefusal {
    /// The photo could not be read.
    Unreadable,
    /// The lens data is not beside the program.
    NotInstalled,
    /// No camera in the photo, or one the data does not know.
    NoCamera,
    /// The photo names no lens.
    NoLensName,
    /// The data does not know the lens.
    UnknownLens,
    /// Several lenses fit equally well.
    Ambiguous,
    /// The data has nothing at the focal length of the photo.
    OutsideFocal,
    NotRectilinear,
    /// The lens was only calibrated on a sensor smaller than the camera's.
    SmallerSensor,
}

/// The answer for one photo.
#[derive(Debug, Clone, PartialEq)]
pub enum LensFound {
    Found {
        /// The lens name to show.
        name: String,
        profile: DatabaseProfile,
    },
    Refused(LensRefusal),
}

impl LensFound {
    pub fn profile(&self) -> Option<DatabaseProfile> {
        match self {
            Self::Found { profile, .. } => Some(*profile),
            Self::Refused(_) => None,
        }
    }

    /// The photo could not be read: not yet an answer about its lens.
    pub fn is_unreadable(&self) -> bool {
        *self == Self::Refused(LensRefusal::Unreadable)
    }
}

struct Known {
    /// Of the file the answer was made from.
    stat: Option<FileStat>,
    found: LensFound,
}

/// See the module documentation. Shared by the UI thread and the workers.
pub struct LensAnswers {
    backend: LensBackend,
    /// By photo (path key). Nothing is dropped for space: the screen maps clicks by the answer for the photo on it,
    /// which reads of other photos must not take away, and an entry is small.
    known: Mutex<HashMap<String, Known>>,
    /// Held while a photo is read, so that two jobs of one photo read it once.
    reading: Mutex<()>,
}

impl std::fmt::Debug for LensAnswers {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LensAnswers")
            .field("backend", &self.backend)
            .finish_non_exhaustive()
    }
}

impl LensAnswers {
    pub fn new(backend: LensBackend) -> Self {
        Self {
            backend,
            known: Mutex::default(),
            reading: Mutex::default(),
        }
    }

    fn entries(&self) -> MutexGuard<'_, HashMap<String, Known>> {
        self.known.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The answer kept for the photo `key`; reads nothing.
    pub fn known(&self, key: &str) -> Option<LensFound> {
        self.entries().get(key).map(|known| known.found.clone())
    }

    /// The photo `key` was read: what is kept for it says something about its lens.
    pub fn has_answer(&self, key: &str) -> bool {
        self.known(key).is_some_and(|found| !found.is_unreadable())
    }

    /// The answer for the photo at `path`, kept under `key`: the file is read when nothing is kept for its size and
    /// write time. A file that could not be read is read again the next time, since that may pass without the file
    /// changing; its refusal is kept only for [`Self::known`].
    pub fn find(&self, path: &str, key: &str) -> LensFound {
        let _turn = self.reading.lock().unwrap_or_else(PoisonError::into_inner);
        let stat = self.backend.file_system.get_file_stat(Path::new(path));
        let kept = self
            .entries()
            .get(key)
            .filter(|known| known.stat == stat && !known.found.is_unreadable())
            .map(|known| known.found.clone());
        if let Some(found) = kept {
            return found;
        }
        let found = self.read(path, None);
        self.entries().insert(
            key.to_owned(),
            Known {
                stat,
                found: found.clone(),
            },
        );
        found
    }

    /// The answer for the photo at `path`, asked anew and not kept (an export). `jpeg`: the bytes of the file when it
    /// is a JPEG and they are in hand, so that it is not read again.
    pub fn read(&self, path: &str, jpeg: Option<&[u8]>) -> LensFound {
        let read = match jpeg {
            Some(bytes) => exif_from_jpeg_bytes(bytes),
            None => self.backend.exif.read_exif(path, SourceReadPriority::Viewer),
        };
        let summary = match read {
            ExifRead::Found(summary) => summary,
            // A photo without EXIF names no camera.
            ExifRead::Absent => return LensFound::Refused(LensRefusal::NoCamera),
            ExifRead::Failed => return LensFound::Refused(LensRefusal::Unreadable),
        };
        let photo = summary.photo_lens();
        let refused = match self.backend.store.answer(&photo, self.backend.log.as_ref()) {
            LensAnswer::Found(found) => {
                return LensFound::Found {
                    name: found.name,
                    profile: DatabaseProfile(found.profile),
                };
            }
            LensAnswer::NotInstalled => LensRefusal::NotInstalled,
            LensAnswer::NoCamera => LensRefusal::NoCamera,
            LensAnswer::NoLens if photo.lens.is_none() => LensRefusal::NoLensName,
            LensAnswer::NoLens => LensRefusal::UnknownLens,
            LensAnswer::Ambiguous(_) => LensRefusal::Ambiguous,
            LensAnswer::NotRectilinear { .. } => LensRefusal::NotRectilinear,
            LensAnswer::SmallerSensor { .. } => LensRefusal::SmallerSensor,
            LensAnswer::NoCalibrationAtFocal { .. } => LensRefusal::OutsideFocal,
        };
        LensFound::Refused(refused)
    }

    /// The file of `key` changed.
    pub fn forget(&self, key: &str) {
        self.entries().remove(key);
    }

    /// Files were renamed (old key to new key): the photos are the same.
    pub fn rename(&self, moved: &HashMap<String, (String, &str)>) {
        let mut entries = self.entries();
        // What was known under a new name belonged to another file.
        let taken: HashSet<&str> = moved.values().map(|(new, _)| new.as_str()).collect();
        let mut renamed = Vec::new();
        for (key, known) in std::mem::take(&mut *entries) {
            if let Some((new, _)) = moved.get(&key) {
                renamed.push((new.clone(), known));
            } else if !taken.contains(key.as_str()) {
                entries.insert(key, known);
            }
        }
        entries.extend(renamed);
    }
}
