//! Rust-only (no C# counterpart): the worker that reads where photos were taken, and what the "Places" panel shows.
//! Nothing is stored or written; positions never go to a log. Only the map button sends one anywhere.

use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError};

use pr_core::abstractions::{FileSystem, SourceReadPriority};
use pr_core::catalog::types::is_video_path;
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::metadata::gps::GeoPoint;
use pr_core::metadata::{TextField, TextValues, read_photo_sidecar, read_text};
use pr_core::sync::CancelToken;
use pr_core::text::untrusted::clean_text;
use pr_imaging::gps::{LocationRead, LocationReader, read_location};

use crate::coordinators::metadata_index::{GATE_SLICE, PreloadGate};
use crate::coordinators::zoom_detail::BackgroundRunner;

/// Photos whose reads are reported together.
const BATCH: usize = 25;

/// A longer city or country is cut.
const MAX_NAME_CHARS: usize = 64;

/// Opens a web page in the browser. It may block: call it on a worker.
pub trait UrlOpener: Send + Sync {
    /// The error must not name the URL: it holds a position.
    fn open(&self, url: &str) -> Result<(), String>;
}

/// What the places need. The files are read on `runner` only.
pub struct PlaceDeps {
    pub reader: Arc<dyn LocationReader>,
    pub file_system: Arc<dyn FileSystem>,
    pub runner: Arc<dyn BackgroundRunner>,
    pub opener: Arc<dyn UrlOpener>,
}

impl std::fmt::Debug for PlaceDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PlaceDeps").finish_non_exhaustive()
    }
}

/// One listed photo to read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceTarget {
    pub path: String,
    /// Its image files, the listed one first: a pair may have the position in one of them only.
    pub files: Vec<String>,
}

/// What was read of one photo.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct PlaceRead {
    pub point: Option<GeoPoint>,
    pub city: Option<String>,
    pub country: Option<String>,
    /// No file gave a position, and one of them could not be read.
    pub unreadable: bool,
    /// The listed file was not there any more, so this says nothing of the photo.
    pub gone: bool,
}

/// The position of the photo on screen.
#[derive(Debug, Clone, PartialEq)]
pub enum CurrentPlace {
    NoPhoto,
    /// Not read yet.
    Reading,
    Absent,
    Unreadable,
    Found {
        point: GeoPoint,
        city: Option<String>,
        country: Option<String>,
    },
}

/// One group of near photos.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PlaceRow {
    pub name: String,
    /// The listed paths of its photos.
    pub members: Arc<[String]>,
}

/// The photos of the folder that were read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PlacesSummary {
    pub rows: Vec<PlaceRow>,
    /// Groups past the rows.
    pub more: usize,
    pub with: usize,
    pub without: usize,
    pub unreadable: usize,
}

/// What the panel shows.
#[derive(Debug, Clone, PartialEq)]
pub struct PlacesView {
    pub folder_epoch: i64,
    pub current: CurrentPlace,
    /// Photos read and to read, while the folder is read.
    pub running: Option<(usize, usize)>,
    pub can_read: bool,
    pub summary: Arc<PlacesSummary>,
    /// The switch "Only photos with a place".
    pub only_with_place: bool,
}

/// What `path` is called after `renames`, oldest first.
pub fn renamed_path(path: &str, renames: &Mutex<Vec<PathKeyMap>>) -> String {
    let maps = renames.lock().unwrap_or_else(PoisonError::into_inner);
    let mut now = path;
    for map in maps.iter() {
        if let Some(renamed) = map.get(now) {
            now = renamed;
        }
    }
    now.to_owned()
}

/// A video has no position of its own to read; its sidecar may name one.
struct NoPosition;

impl LocationReader for NoPosition {
    fn read_location(&self, _path: &str, _priority: SourceReadPriority) -> LocationRead {
        LocationRead::Absent
    }
}

fn first_name(texts: &TextValues, field: TextField) -> Option<String> {
    texts
        .get(field)
        .first()
        .map(|value| clean_text(value, MAX_NAME_CHARS))
        .filter(|value| !value.is_empty())
}

/// The position, city and country of one file, the sidecar's first.
fn read_file(reader: &dyn LocationReader, files: &dyn FileSystem, path: &str) -> PlaceRead {
    let unreadable = PlaceRead {
        unreadable: true,
        ..PlaceRead::default()
    };
    let Ok(sidecar) = read_photo_sidecar(files, path) else {
        return unreadable;
    };
    let Ok(text) = sidecar.as_deref().map(std::str::from_utf8).transpose() else {
        return unreadable;
    };
    let names = sidecar.as_deref().and_then(|bytes| read_text(bytes).ok());
    let reader: &dyn LocationReader = if is_video_path(path) { &NoPosition } else { reader };
    let (point, failed) = match read_location(reader, path, text, SourceReadPriority::Preload) {
        LocationRead::Found(point) => (Some(point), false),
        LocationRead::Absent => (None, false),
        LocationRead::Failed(_) => (None, true),
    };
    PlaceRead {
        point,
        city: names.as_ref().and_then(|texts| first_name(texts, TextField::City)),
        country: names.as_ref().and_then(|texts| first_name(texts, TextField::Country)),
        unreadable: failed,
        gone: false,
    }
}

/// The first file of the photo that has a position wins; a city and country come from the first file that names one.
fn read_photo(
    reader: &dyn LocationReader,
    files: &dyn FileSystem,
    target: &PlaceTarget,
    renames: &Mutex<Vec<PathKeyMap>>,
) -> PlaceRead {
    let mut found = PlaceRead::default();
    for file in &target.files {
        let read = read_file(reader, files, &renamed_path(file, renames));
        found.city = found.city.or(read.city);
        found.country = found.country.or(read.country);
        found.unreadable |= read.unreadable;
        if read.point.is_some() {
            found.point = read.point;
            found.unreadable = false;
            break;
        }
    }
    if found.point.is_none() && !files.file_exists(Path::new(&renamed_path(&target.path, renames))) {
        found.gone = true;
        found.unreadable = true;
    }
    found
}

/// Reads `targets` one after another, behind the preload of `gate`. `renames` grows while this runs: a file is read by
/// the name it has then. `report` gets the reads in batches, by the path each photo was listed with. `None`: cancelled.
pub fn read_places(
    reader: &dyn LocationReader,
    files: &dyn FileSystem,
    gate: Option<&dyn PreloadGate>,
    targets: &[PlaceTarget],
    renames: &Mutex<Vec<PathKeyMap>>,
    cancel: &CancelToken,
    report: &mut dyn FnMut(Vec<(String, PlaceRead)>),
) -> Option<()> {
    let mut batch = Vec::new();
    for target in targets {
        while gate.is_some_and(|gate| !gate.wait_idle(GATE_SLICE)) {
            if cancel.is_canceled() {
                return None;
            }
        }
        if cancel.is_canceled() {
            return None;
        }
        batch.push((target.path.clone(), read_photo(reader, files, target, renames)));
        if batch.len() == BATCH {
            report(std::mem::take(&mut batch));
        }
    }
    if !batch.is_empty() {
        report(batch);
    }
    Some(())
}
