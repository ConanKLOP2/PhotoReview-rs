//! Rust-only (no C# counterpart): the worker that looks for faces in a list of photos, and what keeps the stored
//! faces with files that are moved or renamed.
//!
//! The job only reads photos; all it writes is the face store, one batch at a time and only in the epoch it started
//! in. No name, embedding or path goes to a log or to its report. Every call blocks: workers only.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pr_core::abstractions::{FileStat, FileSystem};
use pr_core::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension, is_raw_path, is_video_path};
use pr_core::faces::store::{FaceStore, FoundFace, MovesStopped, PhotoFaces, PhotoMove, ScannedPhoto};
use pr_core::faces::{EMBEDDING_LEN, Embedding};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::index::shard_file_name;
use pr_core::library::json_store::StoreError;
use pr_core::sync::CancelToken;
use pr_core::text::{eq_ignore_case, ignore_case_key};
use pr_imaging::pixels::PixelBuffer;

use crate::coordinators::ai::{AiError, AiReservation, AiUnavailable};
use crate::coordinators::metadata_index::{GATE_SLICE, PreloadGate};

/// Photos looked at before their faces are recognised and written: the model changes twice per batch.
pub const FACE_BATCH: usize = 64;
/// Calls to a model that fail one after another before the job stops.
const FAILURE_LIMIT: u32 = 2;

/// The input of the recogniser for one face, as [`FaceEngine::detect`] cut it out of the picture.
#[derive(Clone, PartialEq)]
pub struct FaceCrop(pub Vec<f32>);

impl std::fmt::Debug for FaceCrop {
    /// A picture of a face is not for logs.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FaceCrop(..)")
    }
}

/// One face found, in pixels of the picture given to [`FaceEngine::detect`].
#[derive(Debug, Clone, PartialEq)]
pub struct Face {
    /// x, y, width, height.
    pub rect: [i32; 4],
    pub points: [[i32; 2]; 5],
    pub crop: FaceCrop,
}

/// The two face models. Calls block.
pub trait FaceEngine: Send + Sync {
    /// The id of the recogniser, when both models can be used.
    fn recogniser(&self, cancel: &CancelToken) -> Result<String, AiUnavailable>;

    fn detect(&self, picture: &PixelBuffer, cancel: &CancelToken) -> Result<Vec<Face>, AiError>;

    /// One embedding for each crop, in order.
    fn embed(&self, crops: &[FaceCrop], cancel: &CancelToken) -> Result<Vec<[f32; EMBEDDING_LEN]>, AiError>;
}

/// Why a photo gives no picture.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FacePictureError {
    Canceled,
    /// Looking at it would download it.
    CloudOnly,
    Unreadable,
}

/// The pictures faces are searched in: upright, without edits, the long side at most 1600 pixels.
pub trait FacePictures: Send + Sync {
    fn load(&self, path: &str, cancel: &CancelToken) -> Result<Arc<PixelBuffer>, FacePictureError>;
}

/// What a scan works with.
pub struct FaceScanDeps {
    pub engine: Arc<dyn FaceEngine>,
    pub pictures: Arc<dyn FacePictures>,
    pub store: Arc<FaceStore>,
    pub file_system: Arc<dyn FileSystem>,
    pub gate: Arc<dyn PreloadGate>,
}

impl std::fmt::Debug for FaceScanDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FaceScanDeps").finish_non_exhaustive()
    }
}

/// `done` of `total` photos that need a look have had it; `faces` were found in them.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FaceProgress {
    pub done: usize,
    pub total: usize,
    pub faces: usize,
}

/// Counts of one scan. A RAW+JPEG pair is one photo.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FaceSummary {
    /// Photos whose result was written.
    pub scanned: usize,
    /// Faces in them.
    pub faces: usize,
    /// Skipped: the stored record is that of the file as it is now.
    pub current: usize,
    /// Skipped: unreadable, changed during the scan, or a model failed on it.
    pub failed: usize,
    pub cloud_only: usize,
}

/// Why a scan is over.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FaceScanEnd {
    Done,
    Canceled,
    /// The store is off, or all faces were deleted since the scan started: nothing more is written.
    Disabled,
    Unavailable(AiUnavailable),
    /// The models failed twice in a row.
    Failed(AiError),
    /// The face store cannot be read or written.
    Storage(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FaceReport {
    pub end: FaceScanEnd,
    pub summary: FaceSummary,
}

/// A store error without what could name a file.
fn kind_of(error: &StoreError) -> String {
    match error {
        StoreError::Io(error) => format!("{:?}", error.kind()),
        other => other.to_string(),
    }
}

/// Folder and file name.
fn split(path: &str) -> Option<(String, String)> {
    let path = Path::new(path);
    let folder = path.parent()?.to_string_lossy().into_owned();
    let name = path.file_name()?.to_string_lossy().into_owned();
    Some((folder, name))
}

/// The photos to look at: no video, no path twice, and of a RAW+JPEG pair the JPEG.
fn scanned_once(photos: &[String]) -> Vec<&str> {
    let stem = |path: &str| ignore_case_key(&path[..path.len() - get_extension(path).len()]);
    let jpegs: HashSet<String> = photos
        .iter()
        .filter(|path| extension_in(JPEG_EXTENSIONS, get_extension(path)))
        .map(|path| stem(path))
        .collect();
    let mut seen = HashSet::new();
    photos
        .iter()
        .map(String::as_str)
        .filter(|path| !is_video_path(path))
        .filter(|path| !(is_raw_path(path) && jpegs.contains(&stem(path))))
        .filter(|path| seen.insert(ignore_case_key(path)))
        .collect()
}

/// A photo that needs a look, with its file as it was then.
struct Wanted<'a> {
    path: &'a str,
    folder: String,
    name: String,
    stat: FileStat,
}

/// The faces of one photo, between the two models.
struct Found<'a> {
    photo: &'a Wanted<'a>,
    faces: Vec<Face>,
}

struct Scan<'a> {
    deps: &'a FaceScanDeps,
    cancel: &'a CancelToken,
    progress: &'a dyn Fn(FaceProgress),
    epoch: u64,
    model: String,
    seen: FaceProgress,
    summary: FaceSummary,
}

impl Scan<'_> {
    fn canceled(&self) -> Result<(), FaceScanEnd> {
        if self.cancel.is_canceled() {
            Err(FaceScanEnd::Canceled)
        } else {
            Ok(())
        }
    }

    /// Lets the preload go first.
    fn wait_for_preload(&self) -> Result<(), FaceScanEnd> {
        loop {
            self.canceled()?;
            if self.deps.gate.wait_idle(GATE_SLICE) {
                return Ok(());
            }
        }
    }

    /// The photos without a current record.
    fn wanted<'p>(&mut self, photos: &[&'p str]) -> Result<Vec<Wanted<'p>>, FaceScanEnd> {
        let mut folders: HashMap<String, Vec<PhotoFaces>> = HashMap::new();
        let mut wanted = Vec::new();
        for &path in photos {
            self.canceled()?;
            let stat = self.deps.file_system.get_file_stat(Path::new(path));
            let (Some((folder, name)), Some(stat)) = (split(path), stat) else {
                self.summary.failed += 1;
                continue;
            };
            let records = match folders.entry(shard_file_name(&folder)) {
                std::collections::hash_map::Entry::Occupied(held) => held.into_mut(),
                std::collections::hash_map::Entry::Vacant(empty) => empty.insert(
                    self.deps
                        .store
                        .folder(&folder)
                        .map_err(|error| FaceScanEnd::Storage(kind_of(&error)))?,
                ),
            };
            let current = records
                .iter()
                .any(|record| eq_ignore_case(&record.name, &name) && record.is_current(stat, &self.model));
            if current {
                self.summary.current += 1;
            } else {
                wanted.push(Wanted {
                    path,
                    folder,
                    name,
                    stat,
                });
            }
        }
        Ok(wanted)
    }

    /// Counts a failed call; the second in a row ends the scan.
    fn model_failed(&mut self, failures: &mut u32, error: AiError) -> Result<(), FaceScanEnd> {
        self.canceled()?;
        if error == AiError::Canceled {
            return Err(FaceScanEnd::Canceled);
        }
        self.summary.failed += 1;
        *failures += 1;
        if *failures >= FAILURE_LIMIT {
            return Err(FaceScanEnd::Failed(error));
        }
        Ok(())
    }

    /// The first model over every photo of the batch.
    fn detect<'w>(&mut self, batch: &'w [Wanted<'w>], failures: &mut u32) -> Result<Vec<Found<'w>>, FaceScanEnd> {
        let mut found = Vec::with_capacity(batch.len());
        for photo in batch {
            self.wait_for_preload()?;
            match self.deps.pictures.load(photo.path, self.cancel) {
                Ok(picture) => {
                    self.canceled()?;
                    match self.deps.engine.detect(&picture, self.cancel) {
                        Ok(faces) => {
                            *failures = 0;
                            self.seen.faces += faces.len();
                            found.push(Found { photo, faces });
                        }
                        Err(error) => self.model_failed(failures, error)?,
                    }
                }
                Err(FacePictureError::Canceled) => return Err(FaceScanEnd::Canceled),
                Err(FacePictureError::CloudOnly) => self.summary.cloud_only += 1,
                Err(FacePictureError::Unreadable) => self.summary.failed += 1,
            }
            self.seen.done += 1;
            (self.progress)(self.seen);
        }
        Ok(found)
    }

    /// The second model over every face of the batch.
    fn embed<'w>(
        &mut self,
        found: Vec<Found<'w>>,
        failures: &mut u32,
    ) -> Result<Vec<(&'w Wanted<'w>, Vec<FoundFace>)>, FaceScanEnd> {
        let mut scans = Vec::with_capacity(found.len());
        for Found { photo, faces } in found {
            if faces.is_empty() {
                scans.push((photo, Vec::new()));
                continue;
            }
            let (places, crops): (Vec<_>, Vec<_>) = faces
                .into_iter()
                .map(|face| ((face.rect, face.points), face.crop))
                .unzip();
            self.wait_for_preload()?;
            let answer = self.deps.engine.embed(&crops, self.cancel).and_then(|embeddings| {
                if embeddings.len() == places.len() {
                    Ok(embeddings)
                } else {
                    Err(AiError::Failed(
                        "the face recogniser did not answer for every face".to_owned(),
                    ))
                }
            });
            match answer {
                Ok(embeddings) => {
                    *failures = 0;
                    // An embedding that says nothing drops its face.
                    let faces = places
                        .into_iter()
                        .zip(embeddings)
                        .filter_map(|((rect, points), values)| {
                            let embedding = Embedding::from_values(&values)?;
                            Some(FoundFace {
                                rect,
                                points,
                                embedding,
                            })
                        })
                        .collect();
                    scans.push((photo, faces));
                }
                Err(error) => self.model_failed(failures, error)?,
            }
        }
        Ok(scans)
    }

    /// One write for each folder of the batch.
    fn write(&mut self, scans: Vec<(&Wanted<'_>, Vec<FoundFace>)>) -> Result<(), FaceScanEnd> {
        let mut folders: Vec<(&str, Vec<ScannedPhoto>)> = Vec::new();
        for (photo, faces) in scans {
            // A file moved or changed meanwhile would be recorded as it no longer is.
            if self.deps.file_system.get_file_stat(Path::new(photo.path)) != Some(photo.stat) {
                self.summary.failed += 1;
                continue;
            }
            let scan = ScannedPhoto {
                name: photo.name.clone(),
                stat: photo.stat,
                model: self.model.clone(),
                faces,
            };
            match folders.iter_mut().find(|(folder, _)| *folder == photo.folder) {
                Some((_, held)) => held.push(scan),
                None => folders.push((&photo.folder, vec![scan])),
            }
        }
        for (folder, scans) in folders {
            let photos = scans.len();
            let faces: usize = scans.iter().map(|scan| scan.faces.len()).sum();
            match self.deps.store.record_scans(self.epoch, folder, scans) {
                Ok(true) => {
                    self.summary.scanned += photos;
                    self.summary.faces += faces;
                }
                Ok(false) => return Err(FaceScanEnd::Disabled),
                Err(error) => return Err(FaceScanEnd::Storage(kind_of(&error))),
            }
        }
        Ok(())
    }

    fn run(&mut self, photos: &[String]) -> Result<(), FaceScanEnd> {
        let state = self
            .deps
            .store
            .state()
            .map_err(|error| FaceScanEnd::Storage(kind_of(&error)))?;
        if !state.enabled {
            return Err(FaceScanEnd::Disabled);
        }
        self.epoch = state.epoch;
        self.canceled()?;
        let model = self.deps.engine.recogniser(self.cancel);
        self.canceled()?;
        self.model = model.map_err(FaceScanEnd::Unavailable)?;
        let wanted = self.wanted(&scanned_once(photos))?;
        self.seen.total = wanted.len();
        (self.progress)(self.seen);
        let (mut detect_failures, mut embed_failures) = (0, 0);
        for batch in wanted.chunks(FACE_BATCH) {
            let found = self.detect(batch, &mut detect_failures)?;
            let scans = self.embed(found, &mut embed_failures)?;
            self.write(scans)?;
        }
        Ok(())
    }
}

/// Looks for faces in `photos` and stores what it finds, holding `reservation` to the end. A cancel of it keeps the
/// batches already written. `progress` is called on the calling thread.
pub fn run_face_scan(
    deps: &FaceScanDeps,
    reservation: AiReservation,
    photos: &[String],
    progress: &dyn Fn(FaceProgress),
) -> FaceReport {
    let mut scan = Scan {
        deps,
        cancel: reservation.cancel_token(),
        progress,
        epoch: 0,
        model: String::new(),
        seen: FaceProgress::default(),
        summary: FaceSummary::default(),
    };
    let end = scan.run(photos).err().unwrap_or(FaceScanEnd::Done);
    FaceReport {
        end,
        summary: scan.summary,
    }
}

#[derive(Default)]
struct Pending {
    moves: Vec<PhotoMove>,
    /// A job applies what is noted, or is about to.
    claimed: bool,
}

/// The stored faces follow moved and renamed photos. A file action only notes its moves; a job applies them, one job
/// at a time so that their order is kept.
pub struct FaceFollow {
    store: Arc<FaceStore>,
    pending: Mutex<Pending>,
    /// Held by [`Self::apply`]: a second caller waits for the first and takes what that one left.
    applying: Mutex<()>,
}

impl std::fmt::Debug for FaceFollow {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FaceFollow").finish_non_exhaustive()
    }
}

impl FaceFollow {
    #[must_use]
    pub fn new(store: Arc<FaceStore>) -> Self {
        Self {
            store,
            pending: Mutex::default(),
            applying: Mutex::default(),
        }
    }

    fn pending(&self) -> MutexGuard<'_, Pending> {
        self.pending.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes `old path -> new path` without touching the disk. True: the caller starts a job that runs
    /// [`Self::apply`].
    #[must_use]
    pub fn note(&self, moves: &PathKeyMap) -> bool {
        let mut pending = self.pending();
        for (from, to) in moves.iter() {
            if let (Some((from_folder, from_name)), Some((to_folder, to_name))) = (split(from), split(to)) {
                pending.moves.push(PhotoMove {
                    from_folder,
                    from_name,
                    to_folder,
                    to_name,
                });
            }
        }
        let claim = !pending.claimed && !pending.moves.is_empty();
        pending.claimed |= claim;
        claim
    }

    /// Whether a move noted is not applied yet. Memory only.
    #[must_use]
    pub fn is_outstanding(&self) -> bool {
        let pending = self.pending();
        pending.claimed || !pending.moves.is_empty()
    }

    /// Applies what is noted, unless the store is off. A step on a damaged or newer file is given up; any other
    /// failure keeps the rest for the next job. The error says what failed, without a path.
    pub fn apply(&self) -> Result<(), String> {
        let _one = self.applying.lock().unwrap_or_else(PoisonError::into_inner);
        let mut failed = None;
        loop {
            let moves = {
                let mut pending = self.pending();
                if pending.moves.is_empty() {
                    pending.claimed = false;
                    break;
                }
                // Also for a caller that was not asked to: the moves stay outstanding while they are applied.
                pending.claimed = true;
                std::mem::take(&mut pending.moves)
            };
            let Err(stopped) = self.apply_list(&moves) else {
                continue;
            };
            let given_up = matches!(stopped.error, StoreError::Damaged | StoreError::Newer);
            failed = Some(kind_of(&stopped.error));
            let mut rest = moves;
            rest.drain(..(stopped.done + usize::from(given_up)).min(rest.len()));
            let mut pending = self.pending();
            rest.append(&mut pending.moves);
            pending.moves = rest;
            if !given_up {
                pending.claimed = false;
                break;
            }
        }
        failed.map_or(Ok(()), Err)
    }

    fn apply_list(&self, moves: &[PhotoMove]) -> Result<(), MovesStopped> {
        let state = self.store.state().map_err(|error| MovesStopped { done: 0, error })?;
        if !state.enabled {
            return Ok(());
        }
        self.store.apply_moves(state.epoch, moves).map(drop)
    }
}
