//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E3; ADR-D-2026-12-22): shows a photo that has a quick edit
//! with that edit applied.
//!
//! [`EditSource`] says which tone and crop ([`EditLook`]) a photo has ([`StoreEditSource`] reads `edits.json`, E1); the renderer (E2) builds a new
//! image from the shown one. Both run on a worker. `DevelopLoader` belongs to the presenter: it answers at once from
//! what it has, and hands the edited image over in `pump` when it is ready. The unedited image and the caches are never
//! changed. An edited image comes with its own original size: the cropped one (E7), so everything behind
//! `update_current_image` sees the crop as the photo. Without any edit the only work is one job per folder that finds no `edits.json`.
//!
//! Edit mode (E4): [`EditSource::open`] and [`EditSource::save`] read and write one photo's recipe for the view model,
//! and the loader keeps the look this window set ("override") so that it wins over what was read. While it is being
//! adjusted the photo is rendered from the preview (a RAW shown from its full decode: from that), one render at a
//! time, the latest one winning.
//!
//! While a slider is held a large image is rendered from a reduced copy, and nothing made from it is remembered; the end
//! of the drag renders in full. The sizes reported with an image are those of the photo, so it takes the same place.
//!
//! A display look (Before/After, later the crop frame) replaces what is on screen only. It never enters the overrides, the
//! entries or the set of unedited photos, so an export and a save cannot see it; the lookups and renders of the real
//! look go on behind it and their images are not put on screen while it is set.
//!
//! A look with sensor values (`RawRecipe`) is rendered on a base made from the
//! sensor data of the RAW (`RawSensor`) instead of the shown picture, which stays on screen until it is ready. A
//! prefetch never decodes sensor data. When the base cannot be made the shown picture stays, with the reason
//! ([`RawState::Failed`]).
//!
//! That base is reduced to about what the preview needs. While the photo is shown larger than the preview has pixels
//! for (a zoom, or a Refresh at Fit), it is made without a limit; until that render is there, the notice says that the
//! data is reduced ([`RawState::Reduced`]).
//!
//! `edits.json` holds only the key of the local adjustments of a photo; [`StoreEditSource`] loads their file, and the
//! pictures it names, with the recipe. A recipe whose file or pictures cannot be loaded is unreadable: it is neither
//! shown, exported nor edited. What [`StoreEditSource`] loaded is kept within a budget of picture pixels, the least
//! recently used dropped first and read again when it is asked for. The budget does not cover the looks the window holds:
//! after a write of many photos, and for each photo opened in edit mode, their pictures stay until the folder is loaded
//! again.
//!
//! The analysis planes of local contrast, the picture with its spots applied and the mask tables are kept ([`PlaneCache`])
//! for the renders of the image on screen only, and freed when the photo is left or changed. The reduced copy of a drag
//! is made from that healed picture, so a slider does not heal again.

use std::collections::{HashMap, HashSet, hash_map};
use std::io::{self, Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};
use std::time::Duration;

use pr_core::abstractions::{FileStat, FileSystem};
use pr_core::camera_profile::CameraProfile;
use pr_core::catalog::generation::GenerationClock;
use pr_core::edit::blob_store::{BlobKey, BlobStore, MAX_PROFILE_BYTES};
use pr_core::edit::local::Locals;
use pr_core::edit::local_store::{GetError, LocalStore, LocalsKey};
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::{
    EditBatch, EditBook, EditCopy, EditFailure, EditStore, EditTarget, Fingerprint, LocalsChange, Lookup, Match,
    PhotoIdentity, Seen, identify_with,
};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::json_store::StoreError;
use pr_core::metadata::RawFrame;
use pr_core::session::sha256_stream::{PortableSha256Provider, Sha256Provider};
use pr_core::sync::CancelToken;
use pr_core::text::ignore_case_key;
use pr_core::time::DateTimeUtc;
use pr_imaging::decode_types::{PlatformImage, SourceBytes};
use pr_imaging::develop::camera_profile::read_profile;
use pr_imaging::develop::plane_cache::{PlaneCache, PlaneLease};
use pr_imaging::develop::proxy::{LIVE_PIXELS, shrink};
use pr_imaging::develop::render::{LookError, healed_base, render_look_shared};
use pr_imaging::develop::{Healing, ProfileState, RenderScale};
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::raw_linear::{Denoise, LinearImage};
use pr_imaging::service::PreviewImageService;

use super::lens_lookup::{LensAnswers, LensBackend, LensFound};
use super::raw_sensor::{BaseUse, BaseValues, RawSensor, RawSensorBackend, RawState, SensorError};
use super::zoom_detail::{BackgroundRunner, CompletionInbox, WakeFn, catch_job, same_platform_image};
use crate::misc::app_log::AppLog;

/// The most edited previews kept (the photo on screen, its neighbours and one more); of full-resolution images only one.
pub const MAX_PREVIEW_EDITS: usize = 4;

/// The most pixel bytes (unedited and edited) those previews keep alive. In Original loading mode a "preview" is the
/// full image (45 MP: 360 MB an entry), so the count alone does not bound RAM. The photo on screen and the newest entry
/// stay even above it.
const MAX_PREVIEW_EDIT_BYTES: i64 = 512 * 1024 * 1024;

/// The part of a recipe that changes the picture.
pub use pr_imaging::develop::Look as EditLook;

/// Thread name of the lookup and render job.
const DEVELOP_THREAD: &str = "PhotoReviewRs.Develop";

/// The error of [`EditSource::open`] for a photo whose local adjustments are missing or damaged:
/// [`EditSource::drop_locals`] ends that.
pub const LOCALS_LOST: &str = "the local edits of this photo are missing or damaged";

/// The error of a save that would newly name a denoised picture that is gone.
pub const NOISE_PICTURE_GONE: &str = "the noise reduction picture of this edit is gone: run noise reduction again";

/// The folder of the local adjustments, beside `edits.json`
/// ([`AppPaths::edit_locals_dir`](pr_core::app_paths::AppPaths::edit_locals_dir)).
const LOCALS_FOLDER: &str = "edit-locals";

/// The folder of the pictures of an edit, beside `edits.json`
/// ([`AppPaths::edit_blobs_dir`](pr_core::app_paths::AppPaths::edit_blobs_dir)).
const BLOBS_FOLDER: &str = "edit-blobs";

/// The most bytes of picture pixels the loaded local adjustments keep; a quarter of it in low-resource mode.
const MAX_LOCALS_PIXEL_BYTES: usize = 128 * 1024 * 1024;

/// The most loaded local adjustments kept, those without pictures too.
const MAX_KEPT_LOCALS: usize = 256;

/// Why the file of local adjustments gave none.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum LocalsFault {
    /// Missing or damaged.
    Lost,
    /// Intact, but not something this build reads.
    Newer,
    /// Not readable now: not remembered.
    Io,
}

impl LocalsFault {
    fn message(self) -> &'static str {
        match self {
            Self::Lost => LOCALS_LOST,
            Self::Newer => "the local edits of this photo are from a newer version",
            Self::Io => "the local edits of this photo could not be read",
        }
    }
}

/// The content of one file of local adjustments, or why it gave none.
type LoadedLocals = Result<Arc<Locals>, LocalsFault>;

/// The bytes of the loaded pictures `locals` holds.
fn pixel_bytes(locals: &Locals) -> usize {
    locals
        .blobs()
        .filter_map(|(_, _, blob)| blob)
        .fold(0, |sum, blob| sum.saturating_add(blob.pixels.len()))
}

struct Kept {
    locals: LoadedLocals,
    bytes: usize,
    /// [`KeptLocals::clock`] when it was last asked for.
    used: u64,
}

/// The loaded local adjustments, within a budget of picture pixels and a count.
struct KeptLocals {
    entries: HashMap<LocalsKey, Kept>,
    bytes: usize,
    max_bytes: usize,
    max_entries: usize,
    low_resource: bool,
    clock: u64,
}

impl KeptLocals {
    fn new(max_bytes: usize, max_entries: usize) -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
            max_bytes,
            max_entries,
            low_resource: false,
            clock: 0,
        }
    }

    fn get(&mut self, key: LocalsKey) -> Option<LoadedLocals> {
        let kept = self.entries.get_mut(&key)?;
        self.clock = self.clock.wrapping_add(1);
        kept.used = self.clock;
        Some(kept.locals.clone())
    }

    fn insert(&mut self, key: LocalsKey, locals: LoadedLocals) {
        self.remove(key);
        self.clock = self.clock.wrapping_add(1);
        let bytes = locals.as_ref().map_or(0, |locals| pixel_bytes(locals));
        self.bytes = self.bytes.saturating_add(bytes);
        let kept = Kept {
            locals,
            bytes,
            used: self.clock,
        };
        self.entries.insert(key, kept);
        self.trim();
    }

    fn remove(&mut self, key: LocalsKey) {
        if let Some(kept) = self.entries.remove(&key) {
            self.bytes = self.bytes.saturating_sub(kept.bytes);
        }
    }

    /// Drops the least recently used entries until both limits hold; never the one asked for last, however large.
    fn trim(&mut self) {
        let max_bytes = if self.low_resource {
            self.max_bytes / 4
        } else {
            self.max_bytes
        };
        loop {
            let too_many = self.entries.len() > self.max_entries;
            if !too_many && self.bytes <= max_bytes {
                return;
            }
            let oldest = self
                .entries
                .iter()
                // Dropping an entry without pictures frees no bytes.
                .filter(|(_, kept)| kept.used != self.clock && (too_many || kept.bytes > 0))
                .min_by_key(|(_, kept)| kept.used)
                .map(|(key, _)| *key);
            let Some(key) = oldest else {
                return;
            };
            self.remove(key);
        }
    }
}

/// What [`EditSource::lookup`] knows about one photo.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::large_enum_variant)] // One answer per lookup, moved once; a box would touch every edit source.
pub enum EditAnswer {
    /// No photo has an edit: nothing needs to be asked again in this folder.
    NoEditsAtAll,
    /// This photo is shown as it is.
    Unchanged,
    /// This photo is shown with this look.
    Edit(EditLook),
    /// The edits or the photo could not be read: shown as it is, nothing is remembered, and it is not exported.
    Unreadable,
    /// As [`Unreadable`](Self::Unreadable), but the photo is known to have an edit: it cannot be used as stored.
    Unloadable,
}

/// What edit mode needs of one photo to change and save its recipe.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EditHandle {
    pub recipe: EditRecipe,
    /// Of the picture the recipe belongs to.
    pub fingerprint: Fingerprint,
}

/// Where the edits come from.
pub trait EditSource: Send + Sync {
    /// The edit of the photo at `photo`. Reads files: call it on a worker only.
    fn lookup(&self, photo: &str) -> EditAnswer;
    /// [`Self::lookup`] for a thumbnail cell, asked far more often than a photo is opened: a file is read once while its
    /// size and write time stay, and no loaded local adjustment is kept beyond the answer. A copied photo it finds may
    /// get its own entry only at [`Self::store_copies`]. Call it on a worker only.
    fn lookup_cell(&self, photo: &str) -> EditAnswer {
        self.lookup(photo)
    }
    /// Writes what [`Self::lookup_cell`] found to be copies. Call it on a worker only, after the lookups of a job.
    fn store_copies(&self) {}
    /// Forgets what was read, so that the next lookup reads again. Called on the UI thread: it must not block.
    fn reset(&self);
    /// Low-resource mode: less of what was read is kept. Called on the UI thread: it must not block.
    fn set_low_resource(&self, _on: bool) {}
    /// The frame of the RAW at `photo`, for settings that have a place in the picture; `None` when it cannot be told.
    /// Reads the file: call it on a worker only.
    fn raw_frame(&self, _photo: &str) -> Option<RawFrame> {
        None
    }
    /// Removes files of local adjustments, and pictures of an edit, that nothing names any more
    /// ([`LocalStore::remove_unused_with_blobs`]), the first time it is called. Call it on a worker only, after its job.
    fn remove_unused_locals(&self) {}
    /// Writes the pictures and the file of `locals`, if they are not there, and returns its key, which `edits.json` may
    /// then name. Call it on a worker only.
    fn store_locals(&self, _locals: &Arc<Locals>) -> Result<LocalsKey, StoreError> {
        Err(StoreError::Io(io::Error::from(io::ErrorKind::Unsupported)))
    }
    /// [`LocalStore::restore_with`]: call it under the lock of `edits.json` before `key` is written there.
    fn restore_locals(&self, _key: LocalsKey, _locals: &Locals) -> io::Result<()> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    /// Refuses ([`NOISE_PICTURE_GONE`]) when there is no denoised picture `base`: call it under the lock of
    /// `edits.json` before a new reference to it is written.
    fn check_noise_picture(&self, _base: BlobKey) -> io::Result<()> {
        Ok(())
    }
    /// Reads the camera profile file at `file`, checks it and stores a copy beside the pictures of the edits; `Err`
    /// says why it cannot be used. Call it on a worker only.
    fn store_camera_profile(&self, _file: &Path) -> Result<BlobKey, String> {
        Err("camera profiles cannot be stored here".to_owned())
    }
    /// The local adjustments of `key` as their file holds them now. Call it on a worker only.
    fn load_locals(&self, _key: LocalsKey) -> Result<Arc<Locals>, String> {
        Err("the local edits of this photo could not be read".to_owned())
    }
    /// The recipe of the photo at `photo` as the edits hold it now, for edit mode. `Err` says why it cannot be edited
    /// (nothing may then be saved over it). Reads files: call it on a worker only.
    fn open(&self, photo: &str) -> Result<EditHandle, String>;
    /// Stores the recipe with its local adjustments. Refused ([`photo_changed`]) when another picture is at `photo` now.
    /// Call it on a worker only.
    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError>;
    /// Photos were renamed while their handles stay in use. Called on the UI thread: it must not block.
    fn retarget(&self, _renames: &PathKeyMap) {}
    /// Removes the local adjustments of the photo at `photo` when their file is missing or damaged; its other values
    /// stay. Call it on a worker only.
    fn drop_locals(&self, _photo: &str) -> Result<(), StoreError> {
        Err(StoreError::Io(io::Error::from(io::ErrorKind::Unsupported)))
    }
    /// The identity of the picture at `photo`, under which [`Self::update_many`] writes it. Reads the file: call it on
    /// a worker only.
    fn identity(&self, _photo: &str) -> io::Result<PhotoIdentity> {
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    /// [`EditStore::update_many`]: the recipes of many photos in one write. Call it on a worker only.
    fn update_many(
        &self,
        _targets: &[EditTarget],
        _change: &dyn Fn(&EditTarget, &EditRecipe) -> Option<EditRecipe>,
    ) -> Result<EditBatch, StoreError> {
        Err(StoreError::Io(io::Error::from(io::ErrorKind::Unsupported)))
    }
}

/// The reason inside a [`photo_changed`] error.
#[derive(Debug)]
struct PhotoChanged;

impl std::fmt::Display for PhotoChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("the photo changed since it was opened")
    }
}

impl std::error::Error for PhotoChanged {}

/// The error of a save whose recipe belongs to a picture that is not at the path any more: not to be tried again.
pub fn photo_changed() -> StoreError {
    StoreError::Io(io::Error::other(PhotoChanged))
}

/// `error` is a [`photo_changed`] one.
pub fn is_photo_changed(error: &StoreError) -> bool {
    matches!(error, StoreError::Io(error) if error.get_ref().is_some_and(|inner| inner.is::<PhotoChanged>()))
}

/// `error` is the refusal to newly name a denoised picture that is gone ([`NOISE_PICTURE_GONE`]).
pub fn is_noise_picture_gone(error: &StoreError) -> bool {
    matches!(error, StoreError::Io(error) if error.to_string() == NOISE_PICTURE_GONE)
}

/// Builds the edited image (tone and crop); `Ok(None)` when there is nothing to build it from or no edit. The scale is
/// that of the image given, compared with the photo. Runs on a worker; [`LookError::Canceled`] when it stopped because
/// the token was canceled.
pub type ToneRenderer = Arc<
    dyn Fn(&PlatformImage, &EditLook, RenderScale, &CancelToken) -> Result<Option<PlatformImage>, LookError>
        + Send
        + Sync,
>;

/// The production [`ToneRenderer`]: the CPU renderer over the pixels. An image without pixels stays as it is.
pub fn render_platform_image(
    base: &PlatformImage,
    look: &EditLook,
    scale: RenderScale,
    cancel: &CancelToken,
) -> Result<Option<PlatformImage>, LookError> {
    let Some(pixels) = base.as_pixels() else {
        return Ok(None);
    };
    Ok(match render_look_shared(pixels, look, scale, cancel)? {
        Some(buffer) => Some(PlatformImage::Pixels(buffer)),
        // A look that changes no pixel (a crop that keeps them all, a curve point that rounds away) still is an
        // answer: it replaces the render of an earlier look on screen.
        None => (!look.is_neutral()).then(|| base.clone()),
    })
}

/// The answer for a recipe: its look, or `Unchanged` when that changes nothing.
fn answer_of(recipe: &EditRecipe) -> EditAnswer {
    let look = EditLook::of(recipe);
    if look.is_neutral() {
        EditAnswer::Unchanged
    } else {
        EditAnswer::Edit(look)
    }
}

/// The recipe of the picture `reader` holds (neutral when it has none) and the fingerprint to save it under, with the
/// key of its local adjustments, which are not loaded yet, and the identity of a file that may have been rewritten since
/// its versions were saved.
fn handle_of<R: Read + Seek + ?Sized>(
    book: &EditBook,
    photo: &str,
    reader: &mut R,
    exists: &dyn Fn(&str) -> bool,
    sha256: &dyn Sha256Provider,
) -> io::Result<(EditHandle, Option<LocalsKey>, Option<PhotoIdentity>)> {
    let lookup = book.match_photo_with(photo, reader, exists, sha256)?;
    let identity = match lookup.identity {
        Some(identity) => identity,
        None => identify_with(reader, sha256)?,
    };
    // `None` too: a reset edit leaves no entry, and its versions still have to follow.
    let rewritten = matches!(lookup.found, Match::Changed(_) | Match::None).then_some(identity);
    let recipe = match lookup.found {
        Match::Exact(recipe) | Match::Changed(recipe) | Match::Cloned { recipe, .. } => recipe,
        Match::None | Match::Ambiguous => EditRecipe::default(),
        // Neither shown nor edited: a save would have to guess what is there.
        Match::Unreadable => {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the edit of this photo is damaged or from a newer version",
            ));
        }
    };
    let handle = EditHandle {
        recipe,
        fingerprint: identity.fingerprint,
    };
    Ok((handle, lookup.locals, rewritten))
}

/// The bytes of a photo that are already in RAM; never reads the file.
pub type CachedBytes = Box<dyn Fn(&str) -> Option<SourceBytes> + Send + Sync>;

/// Reads the [`RawFrame`] of the file at a path.
pub type RawFrames = Box<dyn Fn(&str) -> Option<RawFrame> + Send + Sync>;

/// [`EditSource`] over `edits.json`. The file is read once per folder (until [`EditSource::reset`]); a damaged or newer
/// file is remembered as that, so no photo of it passes for unedited.
pub struct StoreEditSource {
    file_system: Arc<dyn FileSystem>,
    store: EditStore,
    cached: CachedBytes,
    /// Computes the fingerprints (see [`StoreEditSource::with_sha256`]).
    sha256: Arc<dyn Sha256Provider>,
    /// Replaced by `reset`, so a lookup that still reads the old file cannot fill the new one. `None` inside: the file is
    /// damaged or from a newer version.
    book: Mutex<Arc<OnceLock<Option<EditBook>>>>,
    locals: LocalStore,
    blobs: BlobStore,
    /// The files of local adjustments read last, the failed ones too: none is read at each showing. A file is named by
    /// its content, so what was loaded stays right.
    loaded: Mutex<KeptLocals>,
    /// What [`EditSource::lookup_cell`] read of each photo (path key); it outlives [`EditSource::reset`].
    seen: Mutex<HashMap<String, (FileStat, Seen)>>,
    /// The local adjustments the cells loaded, for as long as one of them holds them.
    lent: Mutex<HashMap<LocalsKey, Weak<Locals>>>,
    /// The copied photos the cells found, for [`EditSource::store_copies`]; it outlives [`EditSource::reset`].
    copies: Mutex<Vec<EditCopy>>,
    /// The photos (path key, fingerprint) whose local adjustments this source gave to edit mode or stored for it.
    /// Only their removal is written: a recipe without them otherwise says nothing, another window may have stored some.
    held: Mutex<HashSet<(String, Fingerprint)>>,
    /// The denoised picture this source last read or wrote for a photo, by its fingerprint: a save that drops it
    /// renews its file, so that an undo finds it.
    noise_held: Mutex<HashMap<Fingerprint, BlobKey>>,
    /// The same for the camera profile.
    profile_held: Mutex<HashMap<Fingerprint, BlobKey>>,
    /// [`EditSource::remove_unused_locals`] ran.
    swept: AtomicBool,
    /// See [`StoreEditSource::read_only`].
    read_only: bool,
    /// See [`StoreEditSource::with_raw_frames`].
    frames: Option<RawFrames>,
}

impl std::fmt::Debug for StoreEditSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreEditSource")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl StoreEditSource {
    /// Reads nothing yet. The local adjustments are in the folder `edit-locals` beside `edits_file`, their pictures in
    /// `edit-blobs` beside it.
    pub fn new(file_system: Arc<dyn FileSystem>, edits_file: PathBuf, cached: CachedBytes) -> Self {
        let folder = edits_file.with_file_name(LOCALS_FOLDER);
        let blobs = edits_file.with_file_name(BLOBS_FOLDER);
        Self {
            locals: LocalStore::new(Arc::clone(&file_system), folder),
            blobs: BlobStore::new(Arc::clone(&file_system), blobs),
            loaded: Mutex::new(KeptLocals::new(MAX_LOCALS_PIXEL_BYTES, MAX_KEPT_LOCALS)),
            seen: Mutex::default(),
            lent: Mutex::default(),
            copies: Mutex::default(),
            held: Mutex::default(),
            noise_held: Mutex::default(),
            profile_held: Mutex::default(),
            swept: AtomicBool::new(false),
            read_only: false,
            frames: None,
            store: EditStore::new(Arc::clone(&file_system), edits_file),
            file_system,
            cached,
            sha256: Arc::new(PortableSha256Provider),
            book: Mutex::new(Arc::default()),
        }
    }

    /// For a reader that must leave the edits as they are (a process beside the app, a picture made in memory): a
    /// copied photo is answered without giving it an entry of its own, a photo whose copies disagree is
    /// [`EditAnswer::Unloadable`] rather than shown unedited, nothing is written, and no path is logged. Reading
    /// `edits.json` still takes its lock file.
    #[must_use]
    pub fn read_only(mut self) -> Self {
        self.read_only = true;
        self
    }

    /// Reads the frame of a RAW for [`EditSource::raw_frame`].
    #[must_use]
    pub fn with_raw_frames(mut self, frames: RawFrames) -> Self {
        self.frames = Some(frames);
        self
    }

    /// The refusal of a write in [`Self::read_only`].
    fn writable(&self) -> Result<(), StoreError> {
        if self.read_only {
            Err(StoreError::Io(io::Error::from(io::ErrorKind::PermissionDenied)))
        } else {
            Ok(())
        }
    }

    /// Replaces the SHA-256 implementation of the fingerprints (default: [`PortableSha256Provider`]). A provider error
    /// is a failed lookup, open, save or identity.
    #[must_use]
    pub fn with_sha256(mut self, provider: Arc<dyn Sha256Provider>) -> Self {
        self.sha256 = provider;
        self
    }

    /// Replaces the limits of the loaded local adjustments: bytes of picture pixels (default: 128 MiB) and entries
    /// (default: 256).
    #[must_use]
    pub fn with_locals_limits(mut self, pixel_bytes: usize, entries: usize) -> Self {
        self.loaded = Mutex::new(KeptLocals::new(pixel_bytes, entries));
        self
    }

    /// How many loaded local adjustments are kept, and the bytes of their picture pixels.
    pub fn kept_locals(&self) -> (usize, usize) {
        let kept = self.kept();
        (kept.entries.len(), kept.bytes)
    }

    fn kept(&self) -> MutexGuard<'_, KeptLocals> {
        self.loaded.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The versions of a file that was rewritten in place follow it. A failure is only logged: it must not keep the
    /// photo from being edited.
    fn carry_versions(&self, book: &EditBook, photo: &str, identity: &PhotoIdentity) {
        if !self.read_only
            && book.has_versions(photo)
            && let Err(error) = self.store.carry_versions(photo, identity)
        {
            AppLog::global().error(
                &format!("Versions did not follow the changed photo={photo}"),
                Some(&error),
            );
        }
    }

    /// Notes whether the recipe of `photo` that edit mode holds has local adjustments.
    fn hold(&self, photo: (String, Fingerprint), locals: bool) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        if locals {
            held.insert(photo);
        } else {
            held.remove(&photo);
        }
    }

    /// Notes the denoised picture and the camera profile of `of` and renews the files of those they replace.
    fn hold_blobs(&self, of: Fingerprint, recipe: &EditRecipe) {
        let base = recipe.ai_noise.as_ref().map(|noise| noise.base);
        self.hold_blob(&self.noise_held, of, base);
        self.hold_blob(&self.profile_held, of, recipe.raw.camera_profile);
    }

    fn hold_blob(&self, held: &Mutex<HashMap<Fingerprint, BlobKey>>, of: Fingerprint, key: Option<BlobKey>) {
        let mut held = held.lock().unwrap_or_else(PoisonError::into_inner);
        let before = match key {
            Some(key) => held.insert(of, key),
            None => held.remove(&of),
        };
        drop(held);
        if let Some(before) = before.filter(|&before| Some(before) != key) {
            self.blobs.touch(before);
        }
    }

    /// The local adjustments of `key`, from memory when they are still kept.
    fn locals_of(&self, key: LocalsKey) -> LoadedLocals {
        let known = self.kept().get(key);
        known.unwrap_or_else(|| self.read_locals(key))
    }

    /// The local adjustments of `key` for a cell: shared with whoever holds them, and not kept here.
    fn lent_locals(&self, key: LocalsKey) -> LoadedLocals {
        let known = self.kept().get(key);
        if let Some(known) = known {
            return known;
        }
        let lent = self
            .lent
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .and_then(Weak::upgrade);
        if let Some(lent) = lent {
            return Ok(lent);
        }
        let read = self.read_file_of_locals(key);
        match &read {
            Ok(locals) => {
                self.lent
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner)
                    .insert(key, Arc::downgrade(locals));
            }
            // A failure holds no memory: remembered as for a shown photo.
            Err(LocalsFault::Lost | LocalsFault::Newer) => {
                self.kept().insert(key, read.clone());
            }
            Err(LocalsFault::Io) => {}
        }
        read
    }

    /// [`Self::locals_of`] for a write of many photos: pictures read for it are not kept.
    fn locals_for_batch(&self, key: LocalsKey) -> LoadedLocals {
        let known = self.kept().get(key);
        known.unwrap_or_else(|| {
            let read = self.read_file_of_locals(key);
            if !read.as_ref().is_ok_and(|locals| pixel_bytes(locals) > 0) {
                self.keep(key, &read);
            }
            read
        })
    }

    /// The local adjustments of `key` as their file holds them now.
    fn read_locals(&self, key: LocalsKey) -> LoadedLocals {
        let read = self.read_file_of_locals(key);
        self.keep(key, &read);
        read
    }

    fn read_file_of_locals(&self, key: LocalsKey) -> LoadedLocals {
        self.locals.get_with(&self.blobs, key).map(Arc::new).map_err(|error| {
            if !self.read_only {
                let file = self.locals.path(key);
                AppLog::global().error(
                    &format!("Local edits are not usable file={}", file.display()),
                    Some(&error),
                );
            }
            match error {
                GetError::Missing | GetError::Damaged => LocalsFault::Lost,
                GetError::Unreadable => LocalsFault::Newer,
                GetError::Io(_) => LocalsFault::Io,
            }
        })
    }

    /// Remembers what was read; a failure to read is forgotten, to be tried again.
    fn keep(&self, key: LocalsKey, read: &LoadedLocals) {
        let mut kept = self.kept();
        if matches!(read, Err(LocalsFault::Io)) {
            kept.remove(key);
        } else {
            kept.insert(key, read.clone());
        }
    }

    /// The entries in `cell`, read on first use. `None` when the file cannot be used: damaged or newer (remembered), or
    /// not readable now (the next call tries again).
    fn entries<'a>(&self, cell: &'a OnceLock<Option<EditBook>>) -> Option<&'a EditBook> {
        if let Some(book) = cell.get() {
            return book.as_ref();
        }
        let loaded = match self.store.load() {
            Ok(book) => Some(book),
            Err(error @ (StoreError::Damaged | StoreError::Newer)) => {
                AppLog::global().error("Edits are not shown", Some(&error));
                None
            }
            Err(error) => {
                AppLog::global().error("Edits could not be read", Some(&error));
                return None;
            }
        };
        cell.get_or_init(|| loaded).as_ref()
    }

    /// Gives a copied photo its own entry now. A failure is only logged: the next lookup finds the copy again.
    fn copy_now(&self, copy: EditCopy) {
        if let Err(error) = self.store.adopt(&copy.path, copy.fingerprint, &copy.from) {
            AppLog::global().error(&format!("Edit could not be copied path={}", copy.path), Some(&error));
        }
    }

    /// Keeps a copied photo for [`EditSource::store_copies`].
    fn copy_later(&self, copy: EditCopy) {
        let mut copies = self.copies.lock().unwrap_or_else(PoisonError::into_inner);
        if !copies
            .iter()
            .any(|kept| kept.path == copy.path && kept.fingerprint == copy.fingerprint)
        {
            copies.push(copy);
        }
    }

    /// Writes the kept copies. Every change of an entry calls it first: a copy takes the entry of its original as the
    /// lookup found it, not as the change leaves it. The list stays locked meanwhile, so that no change overtakes a
    /// write that has begun.
    fn write_copies(&self) {
        let mut kept = self.copies.lock().unwrap_or_else(PoisonError::into_inner);
        let copies = std::mem::take(&mut *kept);
        if let Err(error) = self.store.adopt_many(&copies) {
            AppLog::global().error(
                &format!("Edits could not be copied count={}", copies.len()),
                Some(&error),
            );
        }
    }

    /// What a lookup found, as its answer. `copied` is given a copied photo that is to get its own entry.
    fn answer(
        &self,
        photo: &str,
        looked: io::Result<Lookup>,
        locals_of: fn(&Self, LocalsKey) -> Result<Arc<Locals>, LocalsFault>,
        copied: fn(&Self, EditCopy),
    ) -> EditAnswer {
        let lookup = match looked {
            Ok(lookup) => lookup,
            Err(error) => {
                if !self.read_only {
                    AppLog::global().error(&format!("Edit lookup failed path={photo}"), Some(&error));
                }
                return EditAnswer::Unreadable;
            }
        };
        let mut recipe = match lookup.found {
            Match::Ambiguous if self.read_only => return EditAnswer::Unloadable,
            Match::None | Match::Ambiguous => return EditAnswer::Unchanged,
            Match::Unreadable => return EditAnswer::Unloadable,
            Match::Exact(recipe) => recipe,
            Match::Changed(recipe) => {
                if !self.read_only {
                    AppLog::global().info(&format!("Photo changed since it was edited path={photo}"));
                }
                recipe
            }
            Match::Cloned { recipe, from } => {
                if !self.read_only
                    && let Some(identity) = lookup.identity
                {
                    let copy = EditCopy {
                        path: photo.to_owned(),
                        fingerprint: identity.fingerprint,
                        from,
                    };
                    copied(self, copy);
                }
                recipe
            }
        };
        if let Some(key) = lookup.locals {
            let Ok(locals) = locals_of(self, key) else {
                return EditAnswer::Unloadable;
            };
            // A key is only answered together with the identity of the file.
            recipe.locals = Some(match lookup.identity {
                Some(identity) => locals.for_picture(identity.fingerprint),
                None => locals,
            });
        }
        answer_of(&recipe)
    }
}

impl EditSource for StoreEditSource {
    fn raw_frame(&self, photo: &str) -> Option<RawFrame> {
        self.frames.as_ref().and_then(|frames| frames(photo))
    }

    fn lookup(&self, photo: &str) -> EditAnswer {
        let cell = Arc::clone(&self.book.lock().unwrap_or_else(PoisonError::into_inner));
        let Some(book) = self.entries(&cell) else {
            return EditAnswer::Unreadable;
        };
        if book.is_empty() {
            return EditAnswer::NoEditsAtAll;
        }
        let exists = |path: &str| self.file_system.file_exists(Path::new(path));
        let looked = match (self.cached)(photo) {
            Some(bytes) => book.match_photo_with(photo, &mut Cursor::new(&bytes[..]), &exists, self.sha256.as_ref()),
            None => self
                .file_system
                .open_read_shared(Path::new(photo), 64 * 1024)
                .and_then(|mut stream| book.match_photo_with(photo, &mut *stream, &exists, self.sha256.as_ref())),
        };
        self.answer(photo, looked, Self::locals_of, Self::copy_now)
    }

    fn lookup_cell(&self, photo: &str) -> EditAnswer {
        let cell = Arc::clone(&self.book.lock().unwrap_or_else(PoisonError::into_inner));
        let Some(book) = self.entries(&cell) else {
            return EditAnswer::Unreadable;
        };
        if book.is_empty() {
            return EditAnswer::NoEditsAtAll;
        }
        let exists = |path: &str| self.file_system.file_exists(Path::new(path));
        // Only from the file: bytes in RAM may be of the picture that was there before, and `seen` would keep them.
        let open = || self.file_system.open_read_shared(Path::new(photo), 64 * 1024);
        let key = ignore_case_key(photo);
        let stat = self.file_system.get_file_stat(Path::new(photo));
        let mut seen = self
            .seen
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .get(&key)
            .filter(|(read, _)| Some(*read) == stat)
            .map(|(_, seen)| *seen)
            .unwrap_or_default();
        let looked = book.match_seen(photo, &mut seen, &open, &exists, self.sha256.as_ref());
        if let Some(stat) = stat {
            self.seen
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .insert(key, (stat, seen));
        }
        self.answer(photo, looked, Self::lent_locals, Self::copy_later)
    }

    fn store_copies(&self) {
        self.write_copies();
    }

    fn reset(&self) {
        *self.book.lock().unwrap_or_else(PoisonError::into_inner) = Arc::default();
    }

    fn set_low_resource(&self, on: bool) {
        let mut kept = self.kept();
        kept.low_resource = on;
        kept.trim();
    }

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        // Read afresh, and refused when it cannot be: a save must not be built on a guess.
        let book = self.store.load().map_err(|error| error.to_string())?;
        let exists = |path: &str| self.file_system.file_exists(Path::new(path));
        // From the file, not from bytes in RAM: those may still be the picture that was there before.
        let (mut handle, key, rewritten) = self
            .file_system
            .open_read_shared(Path::new(photo), 64 * 1024)
            .and_then(|mut stream| handle_of(&book, photo, &mut *stream, &exists, self.sha256.as_ref()))
            .map_err(|error| error.to_string())?;
        if let Some(identity) = rewritten {
            self.carry_versions(&book, photo, &identity);
        }
        if let Some(key) = key {
            // Read again, not from memory: the user asked, and the file may be back.
            let locals = self.read_locals(key).map_err(|fault| fault.message().to_owned())?;
            handle.recipe.locals = Some(locals.for_picture(handle.fingerprint));
        }
        self.hold((ignore_case_key(photo), handle.fingerprint), key.is_some());
        // It renews the files of a replaced picture and profile.
        if !self.read_only {
            self.hold_blobs(handle.fingerprint, &handle.recipe);
        }
        Ok(handle)
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        self.writable()?;
        self.write_copies();
        match self.file_system.open_read_shared(Path::new(photo), 64 * 1024) {
            Ok(mut stream) => {
                if identify_with(&mut *stream, self.sha256.as_ref())?.fingerprint != handle.fingerprint {
                    return Err(photo_changed());
                }
            }
            // Recycled or moved since: the recipe stays with the picture it was made for.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        let mark = (ignore_case_key(photo), handle.fingerprint);
        // The file first: `edits.json` never names one that was not written.
        let mut stored = None;
        let change = match handle.recipe.locals.as_ref().filter(|locals| !locals.is_empty()) {
            Some(locals) => {
                let key = self.store_locals(locals)?;
                stored = Some((key, locals));
                LocalsChange::Set(key)
            }
            None if self.held.lock().unwrap_or_else(PoisonError::into_inner).contains(&mark) => LocalsChange::Clear,
            None => LocalsChange::Keep,
        };
        // A reference the entry holds already is written again even without its file: the other values must still be
        // saved.
        let noise = handle.recipe.ai_noise.as_ref().map(|noise| noise.base);
        let noise = match noise.filter(|&base| !self.blobs.exists(base)) {
            Some(base) => {
                let book = self.store.load()?;
                let held = book.entry(photo).and_then(|entry| entry.recipe.ai_noise.as_ref());
                held.is_none_or(|held| held.base != base).then_some(base)
            }
            None => noise,
        };
        // Another window may have removed the files as unused before this reference is written.
        let check = || {
            if let Some(base) = noise {
                self.check_noise_picture(base)?;
            }
            match stored {
                Some((key, locals)) => self.locals.restore_with(&self.blobs, key, locals),
                None => Ok(()),
            }
        };
        self.store
            .save_with_check(photo, handle.fingerprint, &handle.recipe, change, &check)?;
        if change != LocalsChange::Keep {
            self.hold(mark, matches!(change, LocalsChange::Set(_)));
        }
        self.hold_blobs(handle.fingerprint, &handle.recipe);
        Ok(())
    }

    fn remove_unused_locals(&self) {
        if self.read_only || self.swept.swap(true, Ordering::Relaxed) {
            return;
        }
        match self
            .locals
            .remove_unused_with_blobs(&self.store, &self.blobs, DateTimeUtc::now())
        {
            Ok(0) => {}
            Ok(count) => AppLog::global().info(&format!("Unused local edit files removed count={count}")),
            Err(error) => AppLog::global().error("Unused local edit files were not removed", Some(&error)),
        }
    }

    fn store_locals(&self, locals: &Arc<Locals>) -> Result<LocalsKey, StoreError> {
        self.writable()?;
        let key = self
            .locals
            .put_with(&self.blobs, locals)
            .map_err(|error| StoreError::Io(io::Error::other(error)))?;
        // Content that lacks the pixels of another picture's patch is not what the file loads as.
        if locals.removals.iter().all(|removal| removal.pixels.is_some()) {
            self.kept().insert(key, Ok(Arc::clone(locals)));
        }
        Ok(key)
    }

    fn restore_locals(&self, key: LocalsKey, locals: &Locals) -> io::Result<()> {
        if self.read_only {
            return Err(io::Error::from(io::ErrorKind::PermissionDenied));
        }
        self.locals.restore_with(&self.blobs, key, locals)
    }

    fn check_noise_picture(&self, base: BlobKey) -> io::Result<()> {
        if self.blobs.exists(base) {
            Ok(())
        } else {
            Err(io::Error::new(io::ErrorKind::NotFound, NOISE_PICTURE_GONE))
        }
    }

    fn store_camera_profile(&self, file: &Path) -> Result<BlobKey, String> {
        self.writable().map_err(|error| error.to_string())?;
        let stream = self
            .file_system
            .open_read_shared(file, 64 * 1024)
            .map_err(|error| error.to_string())?;
        let mut bytes = Vec::new();
        // One byte more than the largest, so that a larger file is refused and not cut.
        stream
            .take(MAX_PROFILE_BYTES + 1)
            .read_to_end(&mut bytes)
            .map_err(|error| error.to_string())?;
        read_profile(&bytes).map_err(|error| error.to_string())?;
        self.blobs.put_profile(&bytes).map_err(|error| error.to_string())
    }

    fn load_locals(&self, key: LocalsKey) -> Result<Arc<Locals>, String> {
        self.read_locals(key).map_err(|fault| fault.message().to_owned())
    }

    fn retarget(&self, renames: &PathKeyMap) {
        let mut held = self.held.lock().unwrap_or_else(PoisonError::into_inner);
        // The old path stays marked: a save that already runs still names it.
        let moved: Vec<(String, Fingerprint)> = held
            .iter()
            .filter_map(|(path, print)| renames.get(path).map(|new| (ignore_case_key(new), *print)))
            .collect();
        held.extend(moved);
    }

    fn drop_locals(&self, photo: &str) -> Result<(), StoreError> {
        self.writable()?;
        self.write_copies();
        let book = self.store.load()?;
        let exists = |path: &str| self.file_system.file_exists(Path::new(path));
        let lookup = self
            .file_system
            .open_read_shared(Path::new(photo), 64 * 1024)
            .and_then(|mut stream| book.match_photo_with(photo, &mut *stream, &exists, self.sha256.as_ref()))?;
        let (Some(identity), Some(key)) = (lookup.identity, lookup.locals) else {
            return Ok(());
        };
        // Only what is really lost.
        if self.read_locals(key) != Err(LocalsFault::Lost) {
            return Ok(());
        }
        if matches!(lookup.found, Match::Changed(_)) {
            self.carry_versions(&book, photo, &identity);
        }
        let (Match::Exact(recipe) | Match::Changed(recipe) | Match::Cloned { recipe, .. }) = lookup.found else {
            return Ok(());
        };
        self.store
            .save_with(photo, identity.fingerprint, &recipe, LocalsChange::Clear)?;
        self.reset();
        Ok(())
    }

    fn identity(&self, photo: &str) -> io::Result<PhotoIdentity> {
        // From the file, as in `open`.
        self.file_system
            .open_read_shared(Path::new(photo), 64 * 1024)
            .and_then(|mut stream| identify_with(&mut *stream, self.sha256.as_ref()))
    }

    fn update_many(
        &self,
        targets: &[EditTarget],
        change: &dyn Fn(&EditTarget, &EditRecipe) -> Option<EditRecipe>,
    ) -> Result<EditBatch, StoreError> {
        self.writable()?;
        self.write_copies();
        let book = self.store.load()?;
        let exists = |path: &str| self.file_system.file_exists(Path::new(path));
        // A photo whose local adjustments cannot be loaded could not be shown with its new values.
        let (mut sound, mut lost) = (Vec::new(), Vec::new());
        // Read once for this write, and freed with it unless its answer holds them.
        let mut read = HashMap::new();
        for target in targets {
            let (found, key) = book.find_with_locals(&target.path, &target.identity, &exists);
            let loads = key.is_none_or(|key| match read.entry(key) {
                hash_map::Entry::Occupied(_) => true,
                hash_map::Entry::Vacant(slot) => self.locals_for_batch(key).map(|locals| slot.insert(locals)).is_ok(),
            });
            if !loads {
                lost.push((target.path.clone(), EditFailure::Unreadable));
            } else {
                // Before the write: the versions must be there under the fingerprint it stores.
                if matches!(found, Match::Changed(_) | Match::None) {
                    self.carry_versions(&book, &target.path, &target.identity);
                }
                sound.push(target.clone());
            }
        }
        let (mut batch, keys) = self.store.update_many_with_keys(&sound, change)?;
        for (update, key) in batch.updates.iter_mut().zip(keys) {
            let loaded = key.and_then(|key| read.get(&key).cloned().or_else(|| self.locals_for_batch(key).ok()));
            if let Some(locals) = loaded {
                let locals = locals.for_picture(update.target.identity.fingerprint);
                update.before.locals = Some(Arc::clone(&locals));
                update.after.locals = Some(locals);
            }
        }
        batch.failed.extend(lost);
        Ok(batch)
    }
}

// ---- the loader ------------------------------------------------------------------------------------------------------

/// How one job ended.
enum Outcome {
    NoEditsAtAll,
    Unchanged,
    /// The lookup found the look of a stale entry again: that image stands, nothing was rendered.
    Confirmed {
        look: EditLook,
    },
    Edited {
        look: EditLook,
        image: PlatformImage,
    },
    RenderFailed {
        look: EditLook,
    },
    /// Not the end of the job: it starts to decode sensor data.
    Developing,
    /// There is no base from the sensor data.
    RawFailed {
        look: EditLook,
        reason: String,
    },
    /// The edit or the preview could not be read, or the job panicked: nothing is remembered.
    Failed,
}

/// The reduced copy of `base` that is rendered in its place while a slider is held.
#[derive(Clone)]
struct ReducedCopy {
    base: PlatformImage,
    /// Applied to the copy already.
    healing: Healing,
    copy: PlatformImage,
}

struct Done {
    id: u64,
    /// The image the job edited (a prefetch finds it on the worker).
    base: Option<PlatformImage>,
    outcome: Outcome,
    /// The outcome was rendered from this copy, not from `base`.
    reduced: Option<ReducedCopy>,
    /// The outcome was rendered from a sensor base limited for a drag.
    low: bool,
    /// Only with an [`Outcome::Edited`] made from sensor data.
    sensor: Option<SensorPicture>,
    /// [`Entry::lens_missed`].
    lens_missed: bool,
}

/// The sensor picture a render was made from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct SensorPicture {
    /// Of the whole picture; it can have other proportions than the preview.
    size: (i32, i32),
    /// Of the base that was rendered.
    width: i32,
    /// A larger base can be made from the sensor data at hand.
    limited: bool,
}

/// What a job is for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// A lookup, a prefetch or a render that is remembered.
    Once,
    /// A render of the look being adjusted: it is left to finish when the look changes again.
    Live,
    /// A render of the display look: put on screen, never remembered.
    Display,
}

struct Job {
    id: u64,
    /// To start a prefetch again after a save.
    path: String,
    key: String,
    /// `None` for a prefetch.
    base: Option<PlatformImage>,
    /// `base` is the full-resolution image.
    full: bool,
    /// The photo's size behind `base`, for the render scale of a restarted job; `None` without a base.
    original: Option<(i32, i32)>,
    cancel: CancelToken,
    kind: Kind,
    /// The look it was started with; `None` for a lookup.
    look: Option<EditLook>,
    /// It renders, or rendered, a reduced copy: it does not cover its base.
    reduced: bool,
    /// It said that it decodes sensor data.
    developing: bool,
    /// [`Done::sensor`], once it ended.
    sensor: Option<SensorPicture>,
    /// Its sensor base has no pixel limit.
    whole: bool,
    /// [`Done::lens_missed`], once it ended.
    lens_missed: bool,
}

impl Job {
    /// It renders from sensor data, and `look`, which is wanted now, does not.
    fn outlives_raw(&self, look: &EditLook) -> bool {
        !look.raw.is_on() && self.look.as_ref().is_some_and(|started| started.raw.is_on())
    }
}

/// The look this window set for a photo. Its pictures stay in memory with it, outside the budget of [`KeptLocals`]:
/// thumbnails and an export draw from `look` without asking the source.
#[derive(Debug, Clone)]
struct Override {
    look: EditLook,
    /// It is in the store; kept until the next folder so that nothing read earlier can win over it.
    saved: bool,
    /// The user set this look in this window: it wins until the folder is loaded again. A look only read is looked up
    /// again after a save.
    set_here: bool,
}

/// One edited (or uneditable) image.
struct Entry {
    key: String,
    base: PlatformImage,
    /// `base` is the full-resolution image.
    full: bool,
    look: EditLook,
    /// `None` when the render failed: the base is shown and it is not tried again.
    image: Option<PlatformImage>,
    /// What `image` was made from, when that was sensor data.
    sensor: Option<SensorPicture>,
    /// Why the sensor data gave no base; kept while the photo is on screen.
    raw_error: Option<String>,
    /// `look` asks the lens database and the photo could not be read for it: `image` is not corrected, and is
    /// rendered again.
    lens_missed: bool,
    /// Made before a save that may have changed the recipe of this photo: still shown, and looked up again.
    stale: bool,
}

/// The image the presenter was last asked to show.
struct Current {
    path: String,
    key: String,
    base: PlatformImage,
    full: bool,
    /// The navigation token at that time.
    token: i64,
    /// The original size of `base`, not cropped.
    width: i32,
    height: i32,
    /// The previous edited image is still on screen instead of `base`.
    held: bool,
    /// The image on screen was rendered from a reduced copy: it must not be the last one.
    reduced: bool,
    /// [`Entry::sensor`] of the image on screen.
    sensor: Option<SensorPicture>,
    /// The noise reduction the image on screen shows.
    noise: Option<Denoise>,
    /// A render of the whole sensor picture broke off: it is not asked for again.
    whole_failed: bool,
}

impl Current {
    /// `edited`, the render of `look`, goes on screen; `sensor` as in [`Entry::sensor`]. The size it stands for is that
    /// of the picture it was made from.
    fn show(&mut self, look: EditLook, edited: Option<PlatformImage>, sensor: Option<SensorPicture>) -> Developed {
        self.sensor = sensor.filter(|_| edited.is_some());
        self.noise = edited.as_ref().and_then(|_| Denoise::visible(look.noise));
        let (width, height) = self.size();
        Developed::of(look, edited, self.base.clone(), width, height)
    }

    /// The size of the upright photo on screen, before its look.
    fn size(&self) -> (i32, i32) {
        self.sensor.map_or((self.width, self.height), |sensor| sensor.size)
    }

    /// The photo as it is goes on screen.
    fn show_unedited(&mut self) -> Developed {
        self.sensor = None;
        self.noise = None;
        Developed::unedited(self.base.clone(), self.width, self.height)
    }
}

/// What to put on screen for an image right now.
pub(crate) enum Shown {
    /// The image itself.
    Base,
    Edited(Box<Developed>),
    /// Nothing yet: keep the edited image that is on screen until `pump` hands over the new one.
    Hold,
}

/// An image to put on screen in place of the unedited one.
pub(crate) struct Developed {
    pub(crate) image: PlatformImage,
    /// The original size it stands for: the one `look` gives when it is set.
    pub(crate) width: i32,
    pub(crate) height: i32,
    /// The look of an image that is cropped, turned or straightened.
    pub(crate) look: Option<EditLook>,
}

impl Developed {
    /// The unedited image at its own size.
    fn unedited(base: PlatformImage, width: i32, height: i32) -> Self {
        Self {
            image: base,
            width,
            height,
            look: None,
        }
    }

    /// `edited` (the render of `look`) of a `width` x `height` photo; `base` as it is when the render failed.
    fn of(look: EditLook, edited: Option<PlatformImage>, base: PlatformImage, width: i32, height: i32) -> Self {
        let Some(image) = edited else {
            return Self::unedited(base, width, height);
        };
        let (width, height) = look.size(width, height);
        Self {
            image,
            width,
            height,
            look: Some(look).filter(EditLook::reshapes),
        }
    }
}

/// See the module documentation. UI thread only.
pub(crate) struct DevelopLoader {
    service: Arc<PreviewImageService>,
    runner: Arc<dyn BackgroundRunner>,
    inbox: CompletionInbox<Done>,
    backend: Option<(Arc<dyn EditSource>, ToneRenderer)>,
    /// Basic mode: the loader answers as without a backend.
    suppressed: bool,
    /// The sensor data of the RAW on screen; `None` without a linear decoder.
    sensor: Option<Arc<RawSensor>>,
    /// Low-resource mode: the sensor data is kept reduced.
    low_resource: bool,
    /// What the lens database says about the photos; `None` without it.
    lens: Option<Arc<LensAnswers>>,
    /// Oldest first.
    edits: Vec<Entry>,
    /// Photos known to have no edit.
    unchanged: HashSet<String>,
    jobs: Vec<Job>,
    current: Option<Current>,
    /// No photo has an edit (until the next folder).
    no_edits: bool,
    /// By photo key. They win over the store and over what was rendered before.
    overrides: HashMap<String, Override>,
    /// The display look of one photo (by key): on screen only, never stored and never exported.
    display: Option<(String, EditLook)>,
    /// A look was set in this folder: "no photo has an edit" from a book read earlier is not to be believed.
    edited_here: bool,
    /// A slider or the crop frame is held.
    dragging: bool,
    /// A reduced render was started since the drag began: its end renders in full.
    reduced_asked: bool,
    /// Of the large image of the photo on screen.
    reduced_copy: Option<ReducedCopy>,
    /// Of the image on screen: its planes, healed picture and mask tables.
    planes: Arc<PlaneCache>,
    /// The zoom of the viewer, relative to the photo; `None` = Fit.
    zoom: Option<f64>,
    /// The zoom at Fit when a Refresh asked for every pixel; until the zoom changes or the photo is left.
    refreshed: Option<f64>,
    next_id: u64,
}

impl std::fmt::Debug for DevelopLoader {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DevelopLoader")
            .field("edits", &self.edits.len())
            .field("jobs", &self.jobs.len())
            .field("no_edits", &self.no_edits)
            .finish_non_exhaustive()
    }
}

impl DevelopLoader {
    /// Does nothing until [`Self::set_backend`]. `wake` is called after every completion.
    pub(crate) fn new(service: Arc<PreviewImageService>, runner: Arc<dyn BackgroundRunner>, wake: WakeFn) -> Self {
        Self {
            service,
            runner,
            inbox: CompletionInbox::new(wake),
            backend: None,
            suppressed: false,
            sensor: None,
            low_resource: false,
            lens: None,
            edits: Vec::new(),
            unchanged: HashSet::new(),
            jobs: Vec::new(),
            current: None,
            no_edits: false,
            overrides: HashMap::new(),
            display: None,
            edited_here: false,
            dragging: false,
            reduced_asked: false,
            reduced_copy: None,
            planes: Arc::default(),
            zoom: None,
            refreshed: None,
            next_id: 0,
        }
    }

    pub(crate) fn set_backend(&mut self, source: Arc<dyn EditSource>, renderer: ToneRenderer) {
        source.set_low_resource(self.low_resource);
        self.backend = Some((source, renderer));
    }

    pub(crate) fn set_raw_sensor(&mut self, backend: RawSensorBackend) {
        let sensor = RawSensor::new(backend);
        sensor.set_low_resource(self.low_resource);
        self.sensor = Some(Arc::new(sensor));
    }

    pub(crate) fn set_lens_database(&mut self, backend: LensBackend) {
        self.lens = Some(Arc::new(LensAnswers::new(backend)));
    }

    pub(crate) fn lens_answers(&self) -> Option<&Arc<LensAnswers>> {
        self.lens.as_ref()
    }

    /// Frees the sensor data (an export decodes its own) and what was kept of the bases made from it: the next base is
    /// another buffer, so the healed copies and planes of these would only hold memory.
    pub(crate) fn release_sensor(&self) {
        let Some(sensor) = &self.sensor else {
            return;
        };
        let held = self
            .current
            .as_ref()
            .is_some_and(|current| sensor.is_held(&current.key));
        sensor.release();
        if held {
            self.planes.clear();
        }
    }

    pub(crate) fn set_low_resource(&mut self, on: bool) {
        self.low_resource = on;
        if on {
            self.release_sensor();
        }
        if let Some(sensor) = &self.sensor {
            sensor.set_low_resource(on);
        }
        if let Some((source, _)) = &self.backend {
            source.set_low_resource(on);
        }
    }

    pub(crate) fn raw_sensor(&self) -> Option<&Arc<RawSensor>> {
        self.sensor.as_ref()
    }

    /// The sensor data may be decoded for the photo `key` only.
    fn focus_sensor(&self, key: &str) {
        if let Some(sensor) = &self.sensor {
            sensor.focus(key);
        }
    }

    /// The camera profile `key` when a render has read it; reads nothing.
    pub(crate) fn camera_profile(&self, key: BlobKey) -> Option<Arc<CameraProfile>> {
        self.sensor.as_ref()?.kept_camera_profile(key)
    }

    /// What the file of the photo on screen says about its lens profile; none before its sensor data was decoded.
    pub(crate) fn raw_profile(&self, clock: &GenerationClock) -> ProfileState {
        let current = self
            .current
            .as_ref()
            .filter(|current| clock.is_navigation_current(current.token));
        match (self.sensor.as_ref(), current) {
            (Some(sensor), Some(current)) => sensor.profile(&current.key),
            _ => ProfileState::None,
        }
    }

    /// The camera match measured for `photo`; `None` before a render of it measured one.
    pub(crate) fn camera_match(&self, photo: &str) -> Option<i32> {
        self.sensor.as_ref()?.camera_match(&ignore_case_key(photo))
    }

    /// What is to be said about the sensor development of the photo on screen.
    pub(crate) fn raw_state(&self, clock: &GenerationClock) -> Option<RawState> {
        let sensor = self.sensor.as_ref()?;
        let current = self
            .current
            .as_ref()
            .filter(|current| clock.is_navigation_current(current.token))?;
        // Switched off: a decode that still runs is for nothing on screen.
        let wanted = self
            .display_of(&current.key)
            .or_else(|| self.overrides.get(&current.key).map(|set| set.look.clone()));
        if wanted.is_some_and(|look| !look.raw.is_on()) {
            return None;
        }
        if let Some(entry) = self.entry(&current.key, &current.base) {
            if let Some(reason) = &entry.raw_error {
                return Some(RawState::Failed(reason.clone()));
            }
            let reduced = entry.look.raw.is_on() && current.full && sensor.is_reduced(&current.key);
            // A drag shows less by itself, and its end renders again.
            let short = !current.reduced
                && current.sensor.is_some_and(|shown| {
                    shown.width < shown.size.0
                        && self
                            .shown_zoom()
                            .is_some_and(|zoom| zoom * f64::from(shown.size.0) > f64::from(shown.width))
                });
            return (reduced || short).then_some(RawState::Reduced);
        }
        let waiting = self.jobs.iter().any(|job| {
            job.key == current.key && (job.developing || job.look.as_ref().is_some_and(|look| look.raw.is_on()))
        });
        (waiting && !sensor.is_held(&current.key)).then_some(RawState::Developing)
    }

    /// The image on screen does not show `noise` yet, and a job that may put it there runs. [`Self::raw_state`] does
    /// not say this while sensor data of another strength or picture is held, nor once the data is decoded.
    pub(crate) fn noise_waits(&self, noise: Option<Denoise>, clock: &GenerationClock) -> bool {
        let Some(current) = self
            .current
            .as_ref()
            .filter(|current| clock.is_navigation_current(current.token))
        else {
            return false;
        };
        let wanted = Denoise::visible(noise);
        let display = self.display_of(&current.key);
        wanted.is_some()
            && current.noise != wanted
            // A display look without this noise never puts it on screen.
            && display.as_ref().is_none_or(|look| Denoise::visible(look.noise) == wanted)
            && self
                .jobs
                .iter()
                .any(|job| job.key == current.key && (job.kind == Kind::Display) == display.is_some())
    }

    /// The zoom the pixels on screen must be enough for; `None` when the preview's are (Fit).
    fn shown_zoom(&self) -> Option<f64> {
        self.zoom.or(self.refreshed)
    }

    /// The photo on screen is shown larger than its picture has pixels for, so a sensor base in its place must not be
    /// limited to the size of that picture.
    fn needs_whole_sensor(&self) -> bool {
        let (Some(current), Some(zoom)) = (self.current.as_ref(), self.shown_zoom()) else {
            return false;
        };
        current
            .base
            .as_pixels()
            .is_some_and(|pixels| zoom * f64::from(current.size().0) > f64::from(pixels.width()))
    }

    /// The viewer shows the photo at `zoom` (`None`: Fit).
    pub(crate) fn set_zoom(&mut self, zoom: Option<f64>, clock: &GenerationClock) {
        if zoom != self.zoom {
            self.refreshed = None;
        }
        self.zoom = zoom;
        self.sync_sensor(clock);
    }

    /// A Refresh of the photo shown at `effective_zoom` (that of Fit included). True when a render of the whole sensor
    /// picture was started.
    pub(crate) fn refresh(&mut self, effective_zoom: f64, clock: &GenerationClock) -> bool {
        self.refreshed = Some(effective_zoom);
        if !self.needs_whole_sensor() {
            self.refreshed = None;
        }
        self.sync_sensor(clock)
    }

    /// Renders the photo on screen again from the whole sensor picture when it was made from a limited base and the
    /// zoom needs more. What is on screen stays meanwhile. True when a render was started.
    pub(crate) fn sync_sensor(&mut self, clock: &GenerationClock) -> bool {
        // The end of a drag, and that of a render already running, come here again.
        if self.dragging || !self.needs_whole_sensor() {
            return false;
        }
        let Some(current) = self
            .current
            .as_ref()
            .filter(|current| !current.whole_failed && clock.is_navigation_current(current.token))
        else {
            return false;
        };
        let display = self.display_of(&current.key);
        let running = self
            .jobs
            .iter()
            .any(|job| job.key == current.key && (job.kind == Kind::Display) == display.is_some());
        if running {
            return false;
        }
        let is_limited = |sensor: Option<SensorPicture>| sensor.is_some_and(|sensor| sensor.limited);
        let (path, key) = (current.path.clone(), current.key.clone());
        let (base, full) = (current.base.clone(), current.full);
        if let Some(look) = display {
            if !is_limited(current.sensor) || !look.raw.is_on() {
                return false;
            }
            self.spawn_display(&path, key, base, full, look);
            return true;
        }
        let Some(look) = self
            .entry(&key, &base)
            .filter(|entry| is_limited(entry.sensor))
            .map(|entry| entry.look.clone())
        else {
            return false;
        };
        self.spawn(&path, key, Some(base), full, Some(look));
        true
    }

    pub(crate) fn planes(&self) -> Arc<PlaneCache> {
        Arc::clone(&self.planes)
    }

    /// See the field. Turning it on frees the sensor data and forgets what was on screen.
    pub(crate) fn set_suppressed(&mut self, suppressed: bool) {
        self.suppressed = suppressed;
        if suppressed {
            self.clear_current();
            self.release_sensor();
        }
    }

    /// Edits are connected at all.
    pub(crate) fn is_connected(&self) -> bool {
        self.backend.is_some() && !self.suppressed
    }

    /// Whether any photo may have an edit.
    pub(crate) fn is_active(&self) -> bool {
        self.is_connected() && !self.no_edits
    }

    /// The presenter is about to show `base`, the picture at `path`. `full` = it is the full-resolution image; `swap` =
    /// it replaces another image of the same photo. Starts the job when the answer is not known yet.
    #[allow(clippy::too_many_arguments)] // The facts of one `set_current_image`, used once.
    pub(crate) fn present(
        &mut self,
        path: &str,
        base: &PlatformImage,
        full: bool,
        swap: bool,
        token: i64,
        width: i32,
        height: i32,
    ) -> Shown {
        if !self.is_connected() {
            self.current = None;
            return Shown::Base;
        }
        // Kept also without any edit: edit mode starts from it.
        let key = ignore_case_key(path);
        // What the image on screen shows, should it stay there (`Shown::Hold`).
        let held_noise = self
            .current
            .as_ref()
            .filter(|current| swap && current.key == key)
            .and_then(|current| current.noise);
        self.current = Some(Current {
            path: path.to_owned(),
            key: key.clone(),
            base: base.clone(),
            full,
            token,
            width,
            height,
            held: false,
            reduced: false,
            sensor: None,
            noise: None,
            whole_failed: false,
        });
        self.focus_sensor(&key);
        if let Some(look) = self.display_of(&key) {
            if look.is_neutral() {
                return Shown::Base;
            }
            self.spawn_display(path, key, base.clone(), full, look);
            if let Some(current) = self.current.as_mut() {
                current.noise = held_noise;
            }
            // The display image on screen stays until the one of this base is rendered.
            return if swap { Shown::Hold } else { Shown::Base };
        }
        if !self.is_active() || self.unchanged.contains(&key) || self.is_reset(&key) {
            return Shown::Base;
        }
        // A pending prefetch may turn out to be for this very image: `pump` starts another job when it is not.
        let pending = self.jobs.iter().any(|job| {
            job.key == key
                && job
                    .base
                    .as_ref()
                    .map_or(job.kind != Kind::Live, |other| same_platform_image(other, base))
        });
        if let Some(entry) = self.entry(&key, base) {
            let (look, image, sensor) = (entry.look.clone(), entry.image.clone(), entry.sensor);
            let lens_missed = entry.lens_missed;
            if self.is_stale(entry) {
                // Held: the lookup may end without an edit, and then `base` belongs on screen.
                if let Some(current) = self.current.as_mut() {
                    current.held = image.is_some();
                }
                if !pending {
                    self.spawn(path, key, Some(base.clone()), full, None);
                }
            } else if lens_missed && !pending {
                // Shown as it is meanwhile; the render reads the photo again.
                self.spawn(path, key, Some(base.clone()), full, Some(look.clone()));
            }
            return match (image, self.current.as_mut()) {
                (Some(image), Some(current)) => Shown::Edited(Box::new(current.show(look, Some(image), sensor))),
                _ => Shown::Base,
            };
        }
        let look = self.look_of_key(&key);
        // A full render now would only slow the live ones and be canceled by the next move; the end of the drag
        // renders in full.
        let held_back = self.dragging && full && self.overrides.get(&key).is_some_and(|set| set.set_here);
        if !pending && !held_back {
            let known = self.known_look(&key);
            self.spawn(path, key, Some(base.clone()), full, known);
        }
        // Edited before, at another size: the unedited pixels must not flash in between.
        if swap && look.is_some() {
            if let Some(current) = self.current.as_mut() {
                current.held = true;
                current.noise = held_noise;
            }
            Shown::Hold
        } else {
            Shown::Base
        }
    }

    /// Prepares the edit of a photo that will probably be shown next.
    pub(crate) fn prefetch(&mut self, path: &str) {
        if !self.is_active() {
            return;
        }
        let key = ignore_case_key(path);
        if self.unchanged.contains(&key)
            || self.is_reset(&key)
            || self
                .edits
                .iter()
                .any(|entry| entry.key == key && !entry.lens_missed && !self.is_stale(entry))
            || self.jobs.iter().any(|job| job.key == key)
        {
            return;
        }
        self.spawn(path, key, None, false, None);
    }

    /// Takes the finished jobs; the image to put on screen, if the current one has one now.
    pub(crate) fn pump(&mut self, clock: &GenerationClock) -> Option<Developed> {
        let mut developed = None;
        let mut displayed = None;
        for done in self.inbox.drain() {
            // A job that was dropped is ignored.
            let Some(at) = self.jobs.iter().position(|job| job.id == done.id) else {
                continue;
            };
            if matches!(done.outcome, Outcome::Developing) {
                self.jobs[at].developing = true;
                continue;
            }
            let mut job = self.jobs.remove(at);
            let base = done.base.or_else(|| job.base.take());
            job.reduced = done.reduced.is_some() || done.low;
            job.sensor = done.sensor;
            job.lens_missed = done.lens_missed;
            if job.whole
                && matches!(done.outcome, Outcome::Failed)
                && let Some(current) = self.current.as_mut().filter(|current| current.key == job.key)
            {
                current.whole_failed = true;
            }
            if done.reduced.is_some() && self.current.as_ref().is_some_and(|current| current.key == job.key) {
                self.reduced_copy = done.reduced;
            }
            match job.kind {
                Kind::Display => {
                    displayed = self.finish_display(&job, base, done.outcome, clock).or(displayed);
                    continue;
                }
                Kind::Live => {
                    developed = self.finish_live(&job, base, done.outcome, clock).or(developed);
                    continue;
                }
                Kind::Once => {}
            }
            let is_current_base = self.current.as_ref().is_some_and(|current| {
                current.key == job.key
                    && base
                        .as_ref()
                        .is_some_and(|base| same_platform_image(base, &current.base))
            });
            let mut respawn = true;
            match done.outcome {
                Outcome::NoEditsAtAll if !self.edited_here => {
                    developed = self.release_held(clock).or(developed);
                    // The photo on screen stays known: edit mode starts from it.
                    let current = self.current.take();
                    self.drop_everything();
                    self.current = current;
                    self.no_edits = true;
                    continue;
                }
                // Read before a look of this window was saved: like a failed job, nothing is remembered.
                Outcome::NoEditsAtAll => self.drop_stale(&job.key),
                Outcome::Unchanged => {
                    self.drop_stale(&job.key);
                    if !self.overrides.contains_key(&job.key) {
                        self.unchanged.insert(job.key.clone());
                    }
                    respawn = false;
                }
                Outcome::Confirmed { look } => self.confirm(&job.key, &look),
                Outcome::Edited { look, image } => {
                    self.remember_job(&job, base, look, Some(image), job.sensor, None);
                }
                Outcome::RenderFailed { look } => self.remember_job(&job, base, look, None, None, None),
                Outcome::RawFailed { look, reason } => {
                    self.remember_job(&job, base, look, None, None, Some(reason));
                    // The picture itself, not the development of earlier values.
                    if is_current_base && let Some(current) = self.current.as_mut() {
                        current.held = true;
                    }
                }
                // Handled before the job was taken out.
                Outcome::Developing => {}
                Outcome::Failed => self.drop_stale(&job.key),
            }
            developed = self.settle(&job.key, is_current_base, respawn, clock).or(developed);
        }
        // Another job may have read the photo while this one could not.
        self.redo_missed_lens(clock);
        // Behind a display look the real one is kept up to date but not put on screen.
        let covered = self
            .current
            .as_ref()
            .is_some_and(|current| self.display_of(&current.key).is_some());
        if covered { displayed } else { developed }
    }

    /// Renders the photo on screen again when its image lacks the lens profile and the photo has been read since.
    pub(crate) fn redo_missed_lens(&mut self, clock: &GenerationClock) {
        let Some(lens) = &self.lens else {
            return;
        };
        let Some(current) = self
            .current
            .as_ref()
            .filter(|current| clock.is_navigation_current(current.token) && lens.has_answer(&current.key))
        else {
            return;
        };
        if self
            .jobs
            .iter()
            .any(|job| job.key == current.key && job.kind != Kind::Display)
        {
            return;
        }
        let Some(look) = self
            .entry(&current.key, &current.base)
            .filter(|entry| entry.lens_missed && !self.is_stale(entry))
            .map(|entry| entry.look.clone())
        else {
            return;
        };
        let (path, key) = (current.path.clone(), current.key.clone());
        let (base, full) = (current.base.clone(), current.full);
        self.spawn(&path, key, Some(base), full, Some(look));
    }

    /// The end of a render of the display look: its image, when the photo and the base are still wanted. A render left to
    /// finish while the look changed is of an earlier one: it is shown too, and then the latest one is rendered.
    fn finish_display(
        &mut self,
        job: &Job,
        base: Option<PlatformImage>,
        outcome: Outcome,
        clock: &GenerationClock,
    ) -> Option<Developed> {
        let wanted = self.display_of(&job.key)?;
        let current = self
            .current
            .as_ref()
            .filter(|current| current.key == job.key && clock.is_navigation_current(current.token))?;
        if !base.is_some_and(|base| same_platform_image(&base, &current.base)) {
            return None;
        }
        let behind = job.look.as_ref() != Some(&wanted);
        let (path, on_screen, full) = (current.path.clone(), current.base.clone(), current.full);
        let was_reduced = current.reduced;
        let reduced = job.reduced && matches!(outcome, Outcome::Edited { .. });
        let current = self.current.as_mut()?;
        let developed = match outcome {
            Outcome::Edited { look, image } => current.show(look, Some(image), job.sensor),
            // Nothing to change, or it cannot be rendered: the photo as it is.
            Outcome::Unchanged | Outcome::RenderFailed { .. } | Outcome::RawFailed { .. } => current.show_unedited(),
            Outcome::Failed if was_reduced && !job.reduced => current.show_unedited(),
            _ => return None,
        };
        current.reduced = reduced;
        if behind {
            self.spawn_display(&path, job.key.clone(), on_screen, full, wanted);
        }
        Some(developed)
    }

    /// The display look of the photo `key`.
    fn display_of(&self, key: &str) -> Option<EditLook> {
        self.display
            .as_ref()
            .filter(|(shown, _)| shown == key)
            .map(|(_, look)| look.clone())
    }

    /// The display look that is set.
    pub(crate) fn display_look(&self) -> Option<EditLook> {
        self.display.as_ref().map(|(_, look)| look.clone())
    }

    /// The size of the upright photo on screen, before its look: that of the sensor picture when it was made from one.
    pub(crate) fn uncropped_size(&self, clock: &GenerationClock) -> Option<(i32, i32)> {
        self.current
            .as_ref()
            .filter(|current| clock.is_navigation_current(current.token))
            .map(Current::size)
            .filter(|&(width, height)| width > 0 && height > 0)
    }

    /// The photo on screen before its look.
    pub(crate) fn unedited_image(&self, clock: &GenerationClock) -> Option<PlatformImage> {
        self.current
            .as_ref()
            .filter(|current| clock.is_navigation_current(current.token))
            .map(|current| current.base.clone())
    }

    /// The sensor data of the photo on screen, for a base like the one on screen; `None` without a linear decoder.
    pub(crate) fn sensor_source(&self, clock: &GenerationClock) -> Option<SensorSource> {
        let sensor = self.sensor.as_ref()?;
        let current = self
            .current
            .as_ref()
            .filter(|current| clock.is_navigation_current(current.token))?;
        // The limit of the render on screen, so that its kept base answers.
        let shown = current.base.as_pixels().map_or(i64::MAX, |pixels| {
            i64::from(pixels.width()) * i64::from(pixels.height())
        });
        let max_pixels = if current.sensor.is_some_and(|sensor| !sensor.limited) {
            i64::MAX
        } else {
            sensor_pixels(shown, false)
        };
        Some(SensorSource {
            sensor: Arc::clone(sensor),
            path: current.path.clone(),
            key: current.key.clone(),
            max_pixels,
        })
    }

    /// Shows the photo on screen with `look` instead of its own, or (`None`) with its own again. The image to put on
    /// screen at once, if there is one. Without a photo on screen nothing is set.
    pub(crate) fn set_display_look(&mut self, look: Option<EditLook>, clock: &GenerationClock) -> Option<Developed> {
        self.backend.as_ref()?;
        let wanted = look.as_ref().and_then(|look| {
            self.current
                .as_ref()
                .filter(|current| clock.is_navigation_current(current.token))
                .map(|current| (current.key.clone(), look.clone()))
        });
        // Without a change nothing is canceled: a live render must go on while a slider is dragged.
        if wanted == self.display {
            return None;
        }
        // One render of the display look runs at a time, for a drag and for a held key alike; its end starts the latest
        // one. A canceled render would show nothing, so the running one is left to finish; not one from sensor data
        // once that is switched off: it can wait seconds for the decode.
        let follows = wanted.as_ref().is_some_and(|(key, look)| {
            !look.is_neutral()
                && self
                    .jobs
                    .iter()
                    .any(|job| job.kind == Kind::Display && &job.key == key && !job.outlives_raw(look))
        });
        self.display = wanted;
        if follows {
            return None;
        }
        self.cancel_jobs_where(|job| job.kind == Kind::Display);
        let current = self
            .current
            .as_mut()
            .filter(|current| clock.is_navigation_current(current.token))?;
        current.held = false;
        // A neutral look puts the photo itself on screen at once.
        current.reduced &= !look.as_ref().is_some_and(EditLook::is_neutral);
        let (path, key) = (current.path.clone(), current.key.clone());
        let (base, full, token) = (current.base.clone(), current.full, current.token);
        let (width, height) = (current.width, current.height);
        match look {
            Some(look) if look.is_neutral() => Some(current.show_unedited()),
            Some(look) => {
                self.spawn_display(&path, key, base, full, look);
                None
            }
            // As a swap: while the photo's own look is not rendered, the image on screen stays, so that the upright,
            // unedited photo does not flash in between.
            None => match self.present(&path, &base, full, true, token, width, height) {
                Shown::Base => Some(Developed::unedited(base, width, height)),
                Shown::Edited(developed) => Some(*developed),
                Shown::Hold => None,
            },
        }
    }

    /// One render of the display look over `base`; an earlier one is dropped.
    fn spawn_display(&mut self, path: &str, key: String, base: PlatformImage, full: bool, look: EditLook) {
        self.cancel_jobs_where(|job| job.kind == Kind::Display);
        self.spawn_job(path, key, Some(base), full, Some(look), Kind::Display, None);
    }

    /// A slider or the crop frame is held (`true`) or was let go. Renders started while it is held use a reduced copy of
    /// a large image; letting go renders the latest look in full.
    pub(crate) fn set_dragging(&mut self, dragging: bool, clock: &GenerationClock) {
        if self.dragging == dragging {
            return;
        }
        self.dragging = dragging;
        if dragging {
            return;
        }
        if !std::mem::take(&mut self.reduced_asked) {
            // The zoom may have changed meanwhile.
            self.sync_sensor(clock);
            return;
        }
        // Whatever a reduced render brings from now on is dropped.
        self.cancel_jobs_where(|job| job.reduced);
        let Some(current) = self
            .current
            .as_ref()
            .filter(|current| clock.is_navigation_current(current.token))
        else {
            return;
        };
        let (path, key) = (current.path.clone(), current.key.clone());
        let (base, full) = (current.base.clone(), current.full);
        if let Some(look) = self.display_of(&key) {
            if !look.is_neutral() {
                self.spawn_display(&path, key, base, full, look);
            }
        } else if self.entry(&key, &base).is_none() {
            self.spawn_live();
        } else {
            self.sync_sensor(clock);
        }
    }

    /// Edit mode set the look of the photo at `path`: it wins from now on. The image to show at once, if there is one;
    /// else a render of the preview is started (or, when one is running, follows it).
    pub(crate) fn adjust(&mut self, path: &str, look: EditLook, clock: &GenerationClock) -> Option<Developed> {
        self.backend.as_ref()?;
        let set = Override {
            look,
            saved: false,
            set_here: true,
        };
        self.apply_override(ignore_case_key(path), set, clock)
    }

    /// Edit mode read the stored look of the photo at `path`: the screen shows it. The image to show at once, if there
    /// is one.
    pub(crate) fn show_stored(&mut self, path: &str, look: EditLook, clock: &GenerationClock) -> Option<Developed> {
        self.backend.as_ref()?;
        // A stored look is shown in full.
        self.set_dragging(false, clock);
        let key = ignore_case_key(path);
        let existing = self.overrides.get(&key);
        // A look of this window that is not stored yet wins.
        if existing.is_some_and(|set| !set.saved) {
            return None;
        }
        let set_here = existing.is_some_and(|set| set.set_here && set.look == look);
        let set = Override {
            look,
            saved: true,
            set_here,
        };
        // Nothing edited is shown or known: an unedited photo does not turn the lookups on. The read is still remembered:
        // an export takes what is on screen, and the book it would look up in may be older.
        if set.look.is_neutral() && self.look_of_key(&key).is_none() {
            if self.is_active() {
                self.cancel_jobs_where(|job| job.key == key);
                self.overrides.insert(key, set);
            }
            return None;
        }
        self.apply_override(key, set, clock)
    }

    /// The look the photo at `path` is known to have; `None` for an unedited photo and for an edit not read yet.
    pub(crate) fn edit_of(&self, path: &str) -> Option<EditLook> {
        if self.suppressed {
            return None;
        }
        self.look_of_key(&ignore_case_key(path))
            .filter(|look| !look.is_neutral())
    }

    pub(crate) fn renderer(&self) -> Option<ToneRenderer> {
        self.backend.as_ref().map(|(_, renderer)| Arc::clone(renderer))
    }

    /// The look this window read or set for the photo at `path`.
    pub(crate) fn window_look(&self, path: &str) -> Option<EditLook> {
        if self.suppressed {
            return None;
        }
        self.overrides.get(&ignore_case_key(path)).map(|set| set.look.clone())
    }

    fn apply_override(&mut self, key: String, set: Override, clock: &GenerationClock) -> Option<Developed> {
        let (look, saved) = (set.look.clone(), set.saved);
        self.overrides.insert(key.clone(), set);
        self.unchanged.remove(&key);
        self.no_edits = false;
        self.edited_here = true;
        // Lookups and full-resolution renders of the earlier look; and a live one from sensor data that is switched off
        // now: the new look must not wait for its decode, which has a token of its own.
        self.cancel_jobs_where(|job| {
            job.key == key && (job.kind == Kind::Once || (job.kind == Kind::Live && job.outlives_raw(&look)))
        });
        // Behind a display look: kept, shown when that look is taken away.
        if self.display_of(&key).is_some() {
            return None;
        }
        let current = self
            .current
            .as_mut()
            .filter(|current| current.key == key && clock.is_navigation_current(current.token))?;
        current.held = false;
        let (base, full) = (current.base.clone(), current.full);
        if let Some(sensor) = &self.sensor {
            sensor.focus(&key);
        }
        if look.is_neutral() {
            current.reduced = false;
            return Some(current.show_unedited());
        }
        if let Some(entry) = self.entry(&key, &base) {
            let (image, sensor) = (entry.image.clone(), entry.sensor);
            // A live render of an earlier look must not come back over this one (nor evict it).
            self.cancel_jobs_where(|job| job.key == key && job.kind == Kind::Live);
            let current = self.current.as_mut()?;
            current.reduced = false;
            return Some(current.show(look, image, sensor));
        }
        // A look that is not being adjusted needs no preview first: the image on screen is edited.
        if saved && full {
            self.settle_full(clock);
        } else {
            self.spawn_live();
        }
        None
    }

    /// The look stopped changing: when the full-resolution image is on screen, it is edited too.
    pub(crate) fn settle_full(&mut self, clock: &GenerationClock) {
        let Some(current) = self
            .current
            .as_ref()
            .filter(|current| clock.is_navigation_current(current.token))
        else {
            return;
        };
        let (path, key) = (current.path.clone(), current.key.clone());
        let (base, full) = (current.base.clone(), current.full);
        let Some(look) = self.overrides.get(&key).map(|set| set.look.clone()) else {
            return;
        };
        let covered = look.is_neutral()
            || self.entry(&key, &base).is_some()
            || self.jobs.iter().any(|job| {
                job.key == key
                    && job.kind != Kind::Display
                    && !job.reduced
                    && job.base.as_ref().is_some_and(|other| same_platform_image(other, &base))
            });
        if covered {
            return;
        }
        self.cancel_jobs_where(|job| job.key == key && job.kind == Kind::Live);
        self.spawn(&path, key, Some(base), full, Some(look));
    }

    /// The looks of many photos were stored by one write: they count as set in this window. The image to show at once
    /// for the photo on screen, if there is one.
    pub(crate) fn stored_many(&mut self, looks: &[(String, EditLook)], clock: &GenerationClock) -> Option<Developed> {
        let (source, _) = self.backend.as_ref()?;
        source.reset();
        self.set_dragging(false, clock);
        let mut shown = None;
        for (path, look) in looks {
            let set = Override {
                look: look.clone(),
                saved: true,
                set_here: true,
            };
            shown = self.apply_override(ignore_case_key(path), set, clock).or(shown);
        }
        // Other photos of the same pictures have these recipes too.
        if let Some((path, _)) = looks.first() {
            self.ask_again(&ignore_case_key(path));
        }
        shown
    }

    /// Edits were added to the store by something that names no photo (a merged backup): what was read is asked again.
    pub(crate) fn stored_edits_added(&mut self) {
        if let Some((source, _)) = &self.backend {
            source.reset();
        }
        self.no_edits = false;
        self.ask_again("");
    }

    /// The save of the look of the photo at `path` ended. When it failed, the stored edit counts again.
    pub(crate) fn saved(&mut self, path: &str, stored: bool) {
        let key = ignore_case_key(path);
        if stored {
            if let Some(set) = self.overrides.get_mut(&key) {
                set.saved = true;
            }
            if let Some((source, _)) = &self.backend {
                source.reset();
            }
            self.ask_again(&key);
        } else if self.overrides.remove(&key).is_some() {
            self.cancel_jobs_where(|job| job.key == key);
            self.edits.retain(|entry| entry.key != key);
        }
    }

    /// A recipe was stored: other photos of the same picture have it too. What was looked up (or only read by edit mode)
    /// for photos without a look set in this window is asked for again: the one on screen and the running prefetches
    /// now, a prepared one when it is next shown or prefetched. Until then its edit stays, so that the unedited picture does not flash.
    fn ask_again(&mut self, saved: &str) {
        // A look only read is as old as the edits it was read from.
        let read: HashMap<String, EditLook> = self
            .overrides
            .iter()
            .filter(|(key, set)| set.saved && !set.set_here && key.as_str() != saved)
            .map(|(key, set)| (key.clone(), set.look.clone()))
            .collect();
        self.overrides.retain(|key, _| !read.contains_key(key));
        // Images of older looks must not come back once the override no longer hides them.
        self.edits
            .retain(|entry| read.get(&entry.key).is_none_or(|look| *look == entry.look));
        let mut keep: HashSet<String> = self.overrides.keys().cloned().collect();
        keep.insert(saved.to_owned());
        let shown_edit = self.current.as_ref().is_some_and(|current| {
            self.entry(&current.key, &current.base)
                .is_some_and(|entry| entry.image.is_some())
        });
        let on_screen = self
            .current
            .as_ref()
            .map(|current| current.key.clone())
            .filter(|key| !keep.contains(key));
        let restart: Vec<_> = self
            .jobs
            .iter()
            .filter(|job| job.kind != Kind::Display && !keep.contains(&job.key) && on_screen.as_ref() != Some(&job.key))
            .map(|job| {
                (
                    job.path.clone(),
                    job.key.clone(),
                    job.base.clone(),
                    job.full,
                    job.original,
                )
            })
            .collect();
        // These may have read the edits as they were before the save.
        self.cancel_jobs_where(|job| job.kind != Kind::Display && !keep.contains(&job.key));
        for entry in &mut self.edits {
            if !keep.contains(&entry.key) {
                entry.stale = true;
            }
        }
        self.unchanged.clear();
        if !self.is_active() {
            return;
        }
        if let Some(current) = self.current.as_mut().filter(|current| !keep.contains(&current.key)) {
            // The edited image on screen is replaced by whatever the lookup ends with.
            current.held |= shown_edit || read.get(&current.key).is_some_and(|look| !look.is_neutral());
            let (path, key) = (current.path.clone(), current.key.clone());
            let (base, full) = (current.base.clone(), current.full);
            self.spawn(&path, key, Some(base), full, None);
        }
        for (path, key, base, full, original) in restart {
            // Its photo need not be on screen any more: the size known at its start goes with it.
            self.spawn_job(&path, key, base, full, None, Kind::Once, original);
        }
    }

    /// `entry` has to be looked up again before it is relied on; a look of this window needs no lookup.
    fn is_stale(&self, entry: &Entry) -> bool {
        entry.stale && !self.overrides.contains_key(&entry.key)
    }

    /// A lookup (or a render) says the photo `key` has `look` now: stale entries of another look go.
    fn confirm(&mut self, key: &str, look: &EditLook) {
        self.edits
            .retain(|entry| entry.key != key || !entry.stale || entry.look == *look);
        for entry in self.edits.iter_mut().filter(|entry| entry.key == key) {
            entry.stale = false;
        }
    }

    /// A render job ended with `look`: it is confirmed and, when there is a base to keep it with, remembered.
    fn remember_job(
        &mut self,
        job: &Job,
        base: Option<PlatformImage>,
        look: EditLook,
        image: Option<PlatformImage>,
        sensor: Option<SensorPicture>,
        raw_error: Option<String>,
    ) {
        self.confirm(&job.key, &look);
        if let Some(base) = base {
            self.remember(Entry {
                key: job.key.clone(),
                base,
                full: job.full,
                look,
                image,
                sensor,
                raw_error,
                lens_missed: job.lens_missed,
                stale: false,
            });
        }
    }

    /// Nothing confirmed the stale entries of `key`: they are not shown again.
    fn drop_stale(&mut self, key: &str) {
        self.edits.retain(|entry| entry.key != key || !entry.stale);
    }

    /// The look of this photo was set back to nothing in this window.
    fn is_reset(&self, key: &str) -> bool {
        self.overrides.get(key).is_some_and(|set| set.look.is_neutral())
    }

    /// One render at preview size of the adjusted photo on screen, unless one of it is running: its end starts the next.
    fn spawn_live(&mut self) {
        let Some(current) = self.current.as_ref() else {
            return;
        };
        let Some(look) = self.overrides.get(&current.key).map(|set| set.look.clone()) else {
            return;
        };
        if look.is_neutral()
            || self
                .jobs
                .iter()
                .any(|job| job.key == current.key && job.kind != Kind::Display)
        {
            return;
        }
        // With the full-resolution image on screen the worker fetches the preview; else the shown image is the preview.
        // The preview of a RAW is another picture than its full decode: that one is rendered itself.
        let full = current.full && self.service.is_raw_full_decode_request(&current.path);
        let base = (full || !current.full).then(|| current.base.clone());
        let (path, key) = (current.path.clone(), current.key.clone());
        self.spawn_job(&path, key, base, full, Some(look), Kind::Live, None);
    }

    /// The end of a live render: shown even when the look has moved on, and then the latest one is rendered.
    fn finish_live(
        &mut self,
        job: &Job,
        base: Option<PlatformImage>,
        outcome: Outcome,
        clock: &GenerationClock,
    ) -> Option<Developed> {
        let (look, image, raw_error) = match outcome {
            Outcome::Edited { look, image } => (look, Some(image), None),
            Outcome::RenderFailed { look } => (look, None, None),
            Outcome::RawFailed { look, reason } => (look, None, Some(reason)),
            _ => return self.release_held(clock),
        };
        let raw_failed = raw_error.is_some();
        // An image of the reduced copy is not the edit of `base`.
        if let Some(base) = base.filter(|_| !job.reduced) {
            self.remember(Entry {
                key: job.key.clone(),
                base,
                full: job.full,
                look: look.clone(),
                image: image.clone(),
                sensor: job.sensor,
                raw_error,
                lens_missed: job.lens_missed,
                stale: false,
            });
        }
        let wanted = self.overrides.get(&job.key).map(|set| set.look.clone());
        if wanted.as_ref().is_some_and(EditLook::is_neutral) {
            return None;
        }
        let current = self
            .current
            .as_ref()
            .filter(|current| current.key == job.key && clock.is_navigation_current(current.token))?;
        // A preview must not replace an up-to-date full-resolution edit.
        if !job.full && current.full && self.entry(&job.key, &current.base).is_some() {
            return None;
        }
        let shows_reduced = current.reduced;
        let behind = wanted.is_some_and(|wanted| wanted != look);
        let developed = match image {
            // The crop of the render, not the latest one: it belongs to these pixels.
            Some(image) => self.current.as_mut().map(|current| {
                current.held = false;
                current.reduced = job.reduced;
                current.show(look, Some(image), job.sensor)
            }),
            // The picture itself, not the development of earlier values.
            None if raw_failed => self.current.as_mut().map(|current| {
                current.held = false;
                current.reduced = false;
                current.show_unedited()
            }),
            // The last reduced image stays while the drag goes on: its end renders in full.
            None if job.reduced && shows_reduced => None,
            None => self.release_held(clock),
        };
        if behind {
            self.spawn_live();
        }
        developed
    }

    /// What the end of a job of `key` means for the image on screen.
    fn settle(
        &mut self,
        key: &str,
        is_current_base: bool,
        respawn: bool,
        clock: &GenerationClock,
    ) -> Option<Developed> {
        let current = self
            .current
            .as_ref()
            .filter(|current| current.key == key && clock.is_navigation_current(current.token))?;
        let entry = self.entry(key, &current.base);
        if is_current_base || !respawn {
            if let Some((look, image, sensor)) =
                entry.and_then(|entry| Some((entry.look.clone(), entry.image.clone()?, entry.sensor)))
            {
                let current = self.current.as_mut()?;
                current.held = false;
                return Some(current.show(look, Some(image), sensor));
            }
            return self.release_held(clock);
        }
        // The job was a prefetch of another decode of this photo (or could not decode it): edit what is on screen.
        if entry.is_none() && !self.jobs.iter().any(|job| job.key == key && job.kind != Kind::Display) {
            let (path, base, full) = (current.path.clone(), current.base.clone(), current.full);
            let look = self.known_look(key);
            self.spawn(&path, key.to_owned(), Some(base), full, look);
        }
        None
    }

    /// When an older edited image, or one of a reduced copy, is still on screen and nothing will replace it: the image
    /// that belongs there.
    fn release_held(&mut self, clock: &GenerationClock) -> Option<Developed> {
        let current = self
            .current
            .as_mut()
            .filter(|current| (current.held || current.reduced) && clock.is_navigation_current(current.token))?;
        current.held = false;
        current.reduced = false;
        Some(current.show_unedited())
    }

    /// The image on screen is not one of a photo any more (cleared, a thumbnail, a multi-photo view).
    pub(crate) fn clear_current(&mut self) {
        self.current = None;
        self.reduced_copy = None;
        self.planes.clear();
    }

    /// The viewer moves to `next`: jobs for other photos are dropped and the full-resolution edit is released.
    pub(crate) fn on_navigation(&mut self, next: &str) {
        if self.backend.is_none() {
            return;
        }
        let key = ignore_case_key(next);
        if self.display_of(&key).is_none() {
            self.display = None;
        }
        self.current = None;
        self.end_reduced();
        self.planes.clear();
        self.focus_sensor(&key);
        self.cancel_jobs_where(|job| job.key != key);
        // A development that failed is tried again when the photo comes back.
        self.edits.retain(|entry| !entry.full && entry.raw_error.is_none());
    }

    /// No single photo is on screen any more (survey, cleared view): its jobs and full-resolution edit go.
    pub(crate) fn leave_photo(&mut self) {
        if self.backend.is_none() {
            return;
        }
        self.current = None;
        self.display = None;
        self.end_reduced();
        self.planes.clear();
        self.focus_sensor("");
        self.cancel_jobs_where(|_| true);
        self.edits.retain(|entry| !entry.full);
    }

    /// The photo is left: no drag or Refresh of it goes on, and its reduced copy is freed.
    fn end_reduced(&mut self) {
        self.dragging = false;
        self.reduced_asked = false;
        self.reduced_copy = None;
        self.refreshed = None;
    }

    /// The denoised picture `base` of the photo at `path` was stored again. When it had been found lost, what failed
    /// without it is dropped and `true` says that the look is to be shown again.
    pub(crate) fn retry_noise(&mut self, path: &str, base: BlobKey) -> bool {
        let key = ignore_case_key(path);
        let lost = self
            .sensor
            .as_ref()
            .is_some_and(|sensor| sensor.retry_noise(&key, base));
        if lost {
            self.cancel_jobs_where(|job| job.key == key);
            self.edits.retain(|entry| entry.key != key);
        }
        lost
    }

    /// What was rendered of the photo at `path`, a failure too, is dropped: a file of its edit was stored again.
    pub(crate) fn drop_renders(&mut self, path: &str) {
        let key = ignore_case_key(path);
        self.cancel_jobs_where(|job| job.key == key);
        self.edits.retain(|entry| entry.key != key);
    }

    /// The file at `path` changed, or another file may be there now.
    pub(crate) fn forget(&mut self, path: &str) {
        if self.backend.is_none() {
            return;
        }
        let key = ignore_case_key(path);
        self.planes.clear();
        if let Some(sensor) = &self.sensor {
            sensor.forget(&key);
        }
        if let Some(lens) = &self.lens {
            lens.forget(&key);
        }
        self.cancel_jobs_where(|job| job.key == key);
        self.edits.retain(|entry| entry.key != key);
        self.unchanged.remove(&key);
        if self.display_of(&key).is_some() {
            self.display = None;
        }
        // A look still to be saved belongs to the picture that was edited.
        if self.overrides.get(&key).is_some_and(|set| set.saved) {
            self.overrides.remove(&key);
        }
        if self.current.as_ref().is_some_and(|current| current.key == key) {
            self.current = None;
            self.reduced_copy = None;
        }
    }

    /// Files were renamed (same pixels): what is known follows them. Jobs on an old name are replaced, and whatever was
    /// known under a new name belonged to another file.
    pub(crate) fn rename(&mut self, renames: &PathKeyMap) {
        if self.backend.is_none() {
            return;
        }
        // Old key to new key and path, resolved all at once so that a chain or a swap cannot mix two photos.
        let moved: HashMap<String, (String, &str)> = renames
            .iter()
            .map(|(old, new)| (ignore_case_key(old), (ignore_case_key(new), new.as_str())))
            .collect();
        if let Some(sensor) = &self.sensor {
            sensor.rename(&moved);
        }
        if let Some(lens) = &self.lens {
            lens.rename(&moved);
        }
        let taken: HashSet<&str> = moved.values().map(|(key, _)| key.as_str()).collect();
        let replaced = |key: &str| taken.contains(key) && !moved.contains_key(key);
        let interrupted = self.current.as_ref().is_some_and(|current| {
            moved.contains_key(&current.key) && self.jobs.iter().any(|job| job.key == current.key)
        });
        self.cancel_jobs_where(|job| moved.contains_key(&job.key) || taken.contains(job.key.as_str()));
        self.edits.retain(|entry| !replaced(&entry.key));
        for entry in &mut self.edits {
            if let Some((key, _)) = moved.get(&entry.key) {
                entry.key.clone_from(key);
            }
        }
        self.unchanged = std::mem::take(&mut self.unchanged)
            .into_iter()
            .filter(|key| !replaced(key))
            .map(|key| moved.get(&key).map_or(key, |(new, _)| new.clone()))
            .collect();
        self.overrides = std::mem::take(&mut self.overrides)
            .into_iter()
            .filter(|(key, _)| !replaced(key))
            .map(|(key, set)| (moved.get(&key).map_or(key, |(new, _)| new.clone()), set))
            .collect();
        self.display = std::mem::take(&mut self.display)
            .filter(|(key, _)| !replaced(key))
            .map(|(key, look)| (moved.get(&key).map_or(key, |(new, _)| new.clone()), look));
        let Some(current) = self.current.as_mut() else {
            return;
        };
        let Some((key, path)) = moved.get(&current.key) else {
            if replaced(&current.key) {
                self.current = None;
            }
            return;
        };
        current.key.clone_from(key);
        (*path).clone_into(&mut current.path);
        let (base, full) = (current.base.clone(), current.full);
        // The job that was to replace the image on screen was for the old name: the same work under the new one.
        let prepared = self.entry(key, &base).is_some_and(|entry| !self.is_stale(entry));
        if interrupted && !self.unchanged.contains(key) && !prepared {
            let look = self.known_look(key);
            self.spawn(path, key.clone(), Some(base.clone()), full, look);
        }
        if let Some(look) = self.display_of(key).filter(|look| !look.is_neutral()) {
            self.spawn_display(path, key.clone(), base, full, look);
        }
    }

    /// Another folder (or a reload): the edits are read again.
    pub(crate) fn reset(&mut self) {
        self.drop_everything();
        self.focus_sensor("");
        self.end_reduced();
        self.display = None;
        self.no_edits = false;
        // A look not saved yet stays: the file must not be read over it.
        self.overrides.retain(|_, set| !set.saved);
        self.edited_here = !self.overrides.is_empty();
        if let Some((source, _)) = &self.backend {
            source.reset();
        }
    }

    /// A job for the photo on screen runs: its picture may still change.
    pub(crate) fn busy_with_current(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|current| self.jobs.iter().any(|job| job.key == current.key))
    }

    /// A job has not been pumped yet.
    pub(crate) fn busy(&self) -> bool {
        !self.jobs.is_empty() || !self.inbox.is_empty()
    }

    pub(crate) fn queued_events(&self) -> usize {
        self.inbox.len()
    }

    /// Hang guard for tests.
    pub(crate) fn wait_for_event(&self, timeout: Duration) -> bool {
        self.inbox.wait_ready(timeout)
    }

    fn drop_everything(&mut self) {
        self.cancel_jobs_where(|_| true);
        self.edits.clear();
        self.unchanged.clear();
        self.current = None;
        self.reduced_copy = None;
        self.planes.clear();
    }

    fn cancel_jobs_where(&mut self, dropped: impl Fn(&Job) -> bool) {
        self.jobs.retain(|job| {
            let unwanted = dropped(job);
            if unwanted {
                job.cancel.cancel();
            }
            !unwanted
        });
    }

    fn entry(&self, key: &str, base: &PlatformImage) -> Option<&Entry> {
        let set = self.overrides.get(key);
        self.edits.iter().find(|entry| {
            entry.key == key && same_platform_image(&entry.base, base) && set.is_none_or(|set| set.look == entry.look)
        })
    }

    /// The look this photo was edited with before, at any size.
    fn look_of_key(&self, key: &str) -> Option<EditLook> {
        self.overrides.get(key).map(|set| set.look.clone()).or_else(|| {
            self.edits
                .iter()
                .find(|entry| entry.key == key)
                .map(|entry| entry.look.clone())
        })
    }

    /// The look that needs no lookup: set by this window, or confirmed since the last save.
    fn known_look(&self, key: &str) -> Option<EditLook> {
        self.overrides.get(key).map(|set| set.look.clone()).or_else(|| {
            self.edits
                .iter()
                .find(|entry| entry.key == key && !entry.stale)
                .map(|entry| entry.look.clone())
        })
    }

    /// Adds `entry` and drops the oldest above the limits.
    fn remember(&mut self, entry: Entry) {
        self.edits.retain(|old| {
            !(entry.full && old.full) && !(old.key == entry.key && same_platform_image(&old.base, &entry.base))
        });
        self.edits.push(entry);
        let on_screen = self.current.as_ref().map(|current| current.key.as_str());
        trim_previews(&mut self.edits, on_screen, MAX_PREVIEW_EDIT_BYTES);
    }

    fn spawn(&mut self, path: &str, key: String, base: Option<PlatformImage>, full: bool, look: Option<EditLook>) {
        self.spawn_job(path, key, base, full, look, Kind::Once, None);
    }

    #[allow(clippy::too_many_arguments)] // What one job is made of.
    fn spawn_job(
        &mut self,
        path: &str,
        key: String,
        base: Option<PlatformImage>,
        full: bool,
        look: Option<EditLook>,
        kind: Kind,
        original: Option<(i32, i32)>,
    ) {
        let Some((source, renderer)) = self.backend.clone() else {
            return;
        };
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let cancel = CancelToken::new();
        // A prefetch must not read a recipe this window has since changed.
        let look = look.or_else(|| self.overrides.get(&key).map(|set| set.look.clone()));
        // The look of the stale image the lookup may confirm: of `base`, or of any size for a prefetch.
        let stale = self
            .edits
            .iter()
            .find(|entry| {
                entry.key == key
                    && entry.stale
                    // Confirming it would keep an image without its lens profile.
                    && !entry.lens_missed
                    && base.as_ref().is_none_or(|base| same_platform_image(&entry.base, base))
            })
            .map(|entry| entry.look.clone());
        // The photo's size, for the render scale: given by a restart, else known here only for the image on screen. A
        // base not known yet is measured on the worker; for any other one the size counts as unknown.
        let original = original.or_else(|| {
            base.as_ref().map(|base| {
                self.current
                    .as_ref()
                    .filter(|current| current.key == key && same_platform_image(&current.base, base))
                    .map_or((0, 0), |current| (current.width, current.height))
            })
        });
        // Only what is put on screen at each move; a base not known yet is the preview, measured on the worker.
        // A sensor base is made by the job: it can be far larger than the shown image, however small that is.
        let raw = look.as_ref().is_some_and(|look| look.raw.is_on());
        let reduce = self.dragging && kind != Kind::Once && (raw || base.as_ref().is_none_or(is_large));
        self.reduced_asked |= reduce;
        let copy = self.reduced_copy.clone().filter(|_| reduce);
        let whole =
            !reduce && self.needs_whole_sensor() && self.current.as_ref().is_some_and(|current| current.key == key);
        // A prefetch leaves the planes of the photo on screen alone.
        let lease = (kind != Kind::Once || base.is_some()).then(|| self.planes.lease());
        self.jobs.push(Job {
            id,
            path: path.to_owned(),
            key,
            base: base.clone(),
            full,
            original,
            cancel: cancel.clone(),
            kind,
            look: look.clone(),
            reduced: reduce,
            developing: false,
            sensor: None,
            whole,
            lens_missed: false,
        });
        let sensor = self.sensor.clone();
        let lens = self.lens.clone();
        // A neighbour's sensor data is never decoded ahead.
        let prefetch = kind == Kind::Once && base.is_none();
        let service = Arc::clone(&self.service);
        let inbox = self.inbox.clone();
        let path = path.to_owned();
        self.runner.run(
            DEVELOP_THREAD,
            Box::new(move || {
                let done = catch_job(
                    || {
                        develop(
                            id,
                            source.as_ref(),
                            &renderer,
                            &service,
                            &path,
                            base,
                            original,
                            look,
                            stale,
                            reduce.then_some(copy),
                            lease.as_ref(),
                            &SensorJob {
                                sensor: sensor.as_deref(),
                                lens: lens.as_deref(),
                                prefetch,
                                whole,
                                developing: &|| {
                                    inbox.send(Done {
                                        id,
                                        base: None,
                                        outcome: Outcome::Developing,
                                        reduced: None,
                                        low: false,
                                        sensor: None,
                                        lens_missed: false,
                                    });
                                },
                            },
                            &cancel,
                        )
                    },
                    |text| {
                        AppLog::global().error(&format!("Edit job panicked path={path}: {text}"), None);
                        Some(Done {
                            id,
                            base: None,
                            outcome: Outcome::Failed,
                            reduced: None,
                            low: false,
                            sensor: None,
                            lens_missed: false,
                        })
                    },
                );
                if let Some(done) = done {
                    inbox.send(done);
                }
                // Behind the answer, so that nothing shown waits for it.
                source.remove_unused_locals();
            }),
        );
    }
}

/// `image` has more pixels than are rendered at each move of a drag.
fn is_large(image: &PlatformImage) -> bool {
    image
        .as_pixels()
        .is_some_and(|pixels| i64::from(pixels.width()) * i64::from(pixels.height()) > LIVE_PIXELS)
}

/// The copy to render in place of `base` while a slider is held: the `kept` one when it is of this image and this
/// healing, else a new one, reduced from the healed picture. `None` when `base` is rendered as it is.
fn reduced_of(
    base: &PlatformImage,
    kept: Option<ReducedCopy>,
    look: &EditLook,
    cancel: &CancelToken,
) -> Option<ReducedCopy> {
    let healing = look.healing();
    if let Some(kept) = kept.filter(|kept| same_platform_image(&kept.base, base) && kept.healing == healing) {
        return Some(kept);
    }
    if !is_large(base) {
        return None;
    }
    let pixels = base.as_pixels()?;
    // A failure here comes again from the render of `base` itself, which reports it.
    let healed = healed_base(pixels, look, cancel).ok()?;
    match shrink(healed.as_deref().unwrap_or(pixels), LIVE_PIXELS) {
        Ok(copy) => copy.map(|copy| ReducedCopy {
            base: base.clone(),
            healing,
            copy: PlatformImage::Pixels(Arc::new(copy)),
        }),
        Err(error) => {
            AppLog::global().error("A reduced copy could not be made", Some(&error));
            None
        }
    }
}

/// The pixel bytes `entry` keeps alive.
fn entry_bytes(entry: &Entry) -> i64 {
    let bytes = |image: &PlatformImage| image.as_pixels().map_or(0, |pixels| pixels.byte_count());
    bytes(&entry.base).saturating_add(entry.image.as_ref().map_or(0, bytes))
}

/// Drops the oldest preview entries above [`MAX_PREVIEW_EDITS`] or `byte_budget`. The newest entry and those of the
/// photo `on_screen` stay. The full-resolution entry is not counted: there is at most one.
fn trim_previews(edits: &mut Vec<Entry>, on_screen: Option<&str>, byte_budget: i64) {
    loop {
        let (count, bytes) = edits
            .iter()
            .filter(|entry| !entry.full)
            .fold((0_usize, 0_i64), |(count, bytes), entry| {
                (count + 1, bytes.saturating_add(entry_bytes(entry)))
            });
        if count <= MAX_PREVIEW_EDITS && bytes <= byte_budget {
            return;
        }
        let newest = edits.len().saturating_sub(1);
        let Some(oldest) = edits
            .iter()
            .enumerate()
            .position(|(at, entry)| !entry.full && at != newest && on_screen != Some(entry.key.as_str()))
        else {
            return;
        };
        edits.remove(oldest);
    }
}

/// Runs `work` with the cache of `lease`, when there is one.
fn leased<T>(lease: Option<&PlaneLease>, work: impl FnOnce() -> T) -> T {
    match lease {
        Some(lease) => lease.run(work),
        None => work(),
    }
}

/// Most pixels of the sensor base that takes the place of a picture of `shown` pixels; `low` while it is dragged.
/// The base is reduced by whole factors only: a limit of exactly `shown` would halve both sides of a sensor a few pixels
/// larger. With four times as many, the base is never smaller than the picture (or is the whole sensor). A dragged base
/// is also held to [`LIVE_PIXELS`], so it may be smaller than the picture until the drag ends.
fn sensor_pixels(shown: i64, low: bool) -> i64 {
    let still = shown.saturating_mul(4);
    if low { still.min(LIVE_PIXELS) } else { still }
}

/// [`DevelopLoader::sensor_source`].
pub(crate) struct SensorSource {
    sensor: Arc<RawSensor>,
    path: String,
    key: String,
    max_pixels: i64,
}

impl SensorSource {
    /// Without the limit of the render on screen: a removal fills the whole picture, also while the photo is fitted.
    pub(crate) fn whole(mut self) -> Self {
        self.max_pixels = i64::MAX;
        self
    }

    /// The base developed with `values`; `None` when there is none. May decode: call it on a worker only.
    pub(crate) fn base(&self, values: BaseValues) -> Option<Arc<PixelBuffer>> {
        let cancel = CancelToken::new();
        let made = self
            .sensor
            .base(&self.path, &self.key, values, self.max_pixels, BaseUse::Read, &cancel);
        made.ok().map(|made| made.pixels)
    }

    /// The sensor data at full size without any denoised picture, which a noise model reads. Decodes: call it on a
    /// worker only.
    pub(crate) fn plain(&self, cancel: &CancelToken) -> Option<LinearImage> {
        self.sensor.plain(&self.path, cancel)
    }
}

/// What a job needs to develop from sensor data, and to correct a photo by the lens database.
struct SensorJob<'a> {
    sensor: Option<&'a RawSensor>,
    lens: Option<&'a LensAnswers>,
    prefetch: bool,
    /// The base is made without a pixel limit, unless it is one of a drag.
    whole: bool,
    /// Told before sensor data is decoded.
    developing: &'a dyn Fn(),
}

/// The worker job: look the edit up (unless known), get the preview (for a prefetch), render. `None` once canceled.
/// A lookup that answers `stale` ends there: the image made with that look is still held. With `reduce` (the copy made
/// before, if any) a large base is rendered from its reduced copy. With a `lease` the render may keep what it made.
#[allow(clippy::too_many_arguments)] // Everything the job owns, passed once from `spawn`.
fn develop(
    id: u64,
    source: &dyn EditSource,
    renderer: &ToneRenderer,
    service: &PreviewImageService,
    path: &str,
    base: Option<PlatformImage>,
    original: Option<(i32, i32)>,
    look: Option<EditLook>,
    stale: Option<EditLook>,
    reduce: Option<Option<ReducedCopy>>,
    lease: Option<&PlaneLease>,
    raw: &SensorJob<'_>,
    cancel: &CancelToken,
) -> Option<Done> {
    let done = |base, outcome| {
        Some(Done {
            id,
            base,
            outcome,
            reduced: None,
            low: false,
            sensor: None,
            lens_missed: false,
        })
    };
    if cancel.is_canceled() {
        return None;
    }
    let look = match look {
        Some(look) => look,
        None => match source.lookup(path) {
            EditAnswer::NoEditsAtAll => return done(base, Outcome::NoEditsAtAll),
            EditAnswer::Unchanged => return done(base, Outcome::Unchanged),
            EditAnswer::Edit(look) if stale.as_ref() == Some(&look) => return done(base, Outcome::Confirmed { look }),
            EditAnswer::Edit(look) => look,
            EditAnswer::Unreadable | EditAnswer::Unloadable => return done(base, Outcome::Failed),
        },
    };
    if cancel.is_canceled() {
        return None;
    }
    if look.raw.is_on() && raw.prefetch {
        return done(base, Outcome::Confirmed { look });
    }
    let (base, original) = match base {
        Some(base) => (base, original.unwrap_or((0, 0))),
        // Joins a running preload of this photo, so the file is not decoded twice.
        None => {
            let preview = match service.peek_cached_preview_path(path) {
                Some(preview) => Ok(preview),
                None => service.preload(path, cancel).wait(),
            };
            match preview {
                Ok(preview) => (
                    preview.platform_image().clone(),
                    (preview.original_width(), preview.original_height()),
                ),
                Err(error) => {
                    if !error.is_canceled() {
                        AppLog::global().error(&format!("Edit preview failed path={path}"), Some(&error));
                    }
                    return done(None, Outcome::Failed);
                }
            }
        }
    };
    if cancel.is_canceled() {
        return None;
    }
    let mut from_sensor = None;
    let mut profile = None;
    let mut low = false;
    // The base made from sensor data takes the place of the preview before anything else: the spots, the reduced copy
    // and the stages all work on it, and what they keep is known by its buffer.
    let (picture, original) = if look.raw.is_on() {
        let Some(sensor) = raw.sensor else {
            let reason = "no decoder for sensor data".to_owned();
            return done(Some(base), Outcome::RawFailed { look, reason });
        };
        // Not smaller than the picture it takes the place of.
        let shown = base.as_pixels().map_or(i64::MAX, |pixels| {
            i64::from(pixels.width()) * i64::from(pixels.height())
        });
        low = reduce.is_some();
        let max_pixels = if raw.whole && !low {
            i64::MAX
        } else {
            sensor_pixels(shown, low)
        };
        let key = ignore_case_key(path);
        if !sensor.is_held(&key) {
            (raw.developing)();
        }
        let usage = BaseUse::of_drag(low);
        match sensor.base(path, &key, BaseValues::of(&look), max_pixels, usage, cancel) {
            Ok(made) => {
                from_sensor = Some(SensorPicture {
                    size: made.sensor,
                    width: made.pixels.width(),
                    limited: made.limited,
                });
                profile = made.profile;
                (PlatformImage::Pixels(made.pixels), made.sensor)
            }
            Err(SensorError::Canceled) if cancel.is_canceled() => return None,
            Err(SensorError::Canceled) => return done(Some(base), Outcome::Failed),
            Err(SensorError::Failed(reason)) => {
                AppLog::global().error(&format!("RAW development failed path={path}: {reason}"), None);
                return done(Some(base), Outcome::RawFailed { look, reason });
            }
        }
    } else {
        (base.clone(), original)
    };
    // A sensor base made for a drag is small enough already.
    let reduced = reduce.and_then(|kept| leased(lease, || reduced_of(&picture, kept, &look, cancel)));
    let rendered = reduced.as_ref().map_or(&picture, |reduced| &reduced.copy);
    // Of the buffer really rendered. An image without pixels has no size.
    let scale = rendered.as_pixels().map_or(RenderScale::FULL, |pixels| {
        RenderScale::of((pixels.width(), pixels.height()), original)
    });
    // The reduced copy is healed already.
    let healed = reduced.is_some() && !look.healing().is_empty();
    let stripped = healed.then(|| look.without_spots());
    // Only a look that asks has the photo file read for its lens.
    let found = raw
        .lens
        .filter(|_| look.asks_database())
        .map(|lens| lens.find(path, &ignore_case_key(path)));
    let lens_missed = found.as_ref().is_some_and(LensFound::is_unreadable);
    let database = found.and_then(|found| found.profile());
    // The profiles go to the renderer only: the look that is kept and compared is that of the recipe.
    let profiled = (profile.is_some() || database.is_some()).then(|| EditLook {
        profile,
        database,
        ..stripped.as_ref().unwrap_or(&look).clone()
    });
    let drawn = profiled.as_ref().or(stripped.as_ref()).unwrap_or(&look);
    let result = leased(lease, || renderer(rendered, drawn, scale, cancel));
    let outcome = match result {
        Ok(Some(image)) => Outcome::Edited { look, image },
        // Nothing besides the healing: the healed copy is the picture.
        Ok(None) if healed => Outcome::Edited {
            look,
            image: rendered.clone(),
        },
        Ok(None) => Outcome::Unchanged,
        Err(LookError::Canceled) => return None,
        Err(error) => {
            AppLog::global().error(&format!("Edit render failed path={path}"), Some(&error));
            // The preview stays on screen: for a sensor development that must be said.
            if look.raw.is_on() {
                let reason = error.to_string();
                Outcome::RawFailed { look, reason }
            } else {
                Outcome::RenderFailed { look }
            }
        }
    };
    let sensor = from_sensor.filter(|_| matches!(outcome, Outcome::Edited { .. }));
    Some(Done {
        id,
        base: Some(base),
        outcome,
        reduced,
        low,
        sensor,
        lens_missed,
    })
}

#[cfg(test)]
mod tests {
    use pr_core::edit::recipe::RawRecipe;
    use pr_imaging::develop::raw_base::make_base;
    use pr_imaging::pixels::{PixelBuffer, PixelLayout};
    use pr_imaging::raw_linear::LinearImage;

    use super::*;

    fn developed_size(width: i32, height: i32, max_pixels: i64) -> (i32, i32) {
        let image = LinearImage {
            width,
            height,
            rgb: vec![0; usize::try_from(width * height * 3).expect("size")],
            scale: 1.0,
        };
        let base = make_base(&image, &RawRecipe::default(), max_pixels).expect("base");
        (base.width(), base.height())
    }

    #[test]
    fn a_sensor_slightly_larger_than_the_picture_is_not_halved() {
        let shown = 600 * 400;
        assert_eq!(developed_size(604, 402, sensor_pixels(shown, false)), (604, 402));
        // Twice the picture: still the whole sensor. Five times: halved, and not below the picture.
        assert_eq!(developed_size(851, 567, sensor_pixels(shown, false)), (851, 567));
        assert_eq!(developed_size(1348, 900, sensor_pixels(shown, false)), (674, 450));
        assert_eq!(sensor_pixels(shown, true), 960_000);
        // A preview below the drag limit: the drag still stops at the limit, not at four times the preview.
        assert_eq!(sensor_pixels(2400 * 1600, true), LIVE_PIXELS);
        assert_eq!(sensor_pixels(i64::MAX, true), LIVE_PIXELS);
        assert_eq!(sensor_pixels(i64::MAX, false), i64::MAX);
    }

    /// 400 bytes.
    fn image() -> Option<PlatformImage> {
        let buffer = PixelBuffer::allocate(10, 10, PixelLayout::Bgr32).ok()?;
        Some(PlatformImage::Pixels(Arc::new(buffer)))
    }

    /// Base and edit: 800 bytes.
    fn entry(key: &str, full: bool) -> Option<Entry> {
        Some(Entry {
            key: key.to_owned(),
            base: image()?,
            full,
            look: EditLook::default(),
            image: image(),
            sensor: None,
            raw_error: None,
            lens_missed: false,
            stale: false,
        })
    }

    fn keys(edits: &[Entry]) -> Vec<&str> {
        edits.iter().map(|entry| entry.key.as_str()).collect()
    }

    fn previews(names: &[&str]) -> Vec<Entry> {
        names.iter().filter_map(|name| entry(name, false)).collect()
    }

    #[test]
    fn trim_previews_over_the_byte_budget_drops_the_oldest_first() {
        let mut edits = previews(&["a", "b", "c"]);
        trim_previews(&mut edits, None, 1600);
        assert_eq!(keys(&edits), ["b", "c"]);
    }

    #[test]
    fn trim_previews_keeps_the_photo_on_screen_and_the_newest_above_the_budget() {
        let mut edits = previews(&["a", "b", "c"]);
        trim_previews(&mut edits, Some("a"), 1);
        assert_eq!(keys(&edits), ["a", "c"]);
    }

    #[test]
    fn trim_previews_does_not_count_the_full_resolution_entry() {
        let mut edits = previews(&["a", "b"]);
        edits.extend(entry("z", true));
        trim_previews(&mut edits, None, 1600);
        assert_eq!(keys(&edits), ["a", "b", "z"]);
    }

    #[test]
    fn trim_previews_keeps_no_more_than_the_count_limit() {
        let mut edits = previews(&["a", "b", "c", "d", "e"]);
        trim_previews(&mut edits, None, i64::MAX);
        assert_eq!(keys(&edits), ["b", "c", "d", "e"]);
    }
}
