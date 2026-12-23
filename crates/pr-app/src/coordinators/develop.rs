//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E3; ADR-D-2026-12-22): shows a photo that has a quick edit
//! with that edit applied.
//!
//! [`EditSource`] says which tone a photo has ([`StoreEditSource`] reads `edits.json`, E1); the renderer (E2) builds a new
//! image from the shown one. Both run on a worker. `DevelopLoader` belongs to the presenter: it answers at once from
//! what it has, and hands the edited image over in `pump` when it is ready. The unedited image and the caches are never
//! changed. Without any edit the only work is one job per folder that finds no `edits.json`.
//!
//! Edit mode (E4): [`EditSource::open`] and [`EditSource::save`] read and write one photo's recipe for the view model,
//! and the loader keeps the tone this window set ("override") so that it wins over what was read. While it is being
//! adjusted the photo is rendered from the preview, one render at a time, the latest tone winning.

use std::collections::{HashMap, HashSet};
use std::io::{self, Cursor, Read, Seek};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use pr_core::abstractions::FileSystem;
use pr_core::catalog::generation::GenerationClock;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::{EditBook, EditStore, Fingerprint, Match, identify};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::json_store::StoreError;
use pr_core::sync::CancelToken;
use pr_core::text::ignore_case_key;
use pr_imaging::decode_types::{PlatformImage, SourceBytes};
use pr_imaging::develop::ToneRecipe;
use pr_imaging::develop::render::render_tone;
use pr_imaging::pixels::PixelBufferError;
use pr_imaging::service::PreviewImageService;

use super::zoom_detail::{BackgroundRunner, CompletionInbox, WakeFn, catch_job, same_platform_image};
use crate::misc::app_log::AppLog;

/// The most edited previews kept (the photo on screen, its neighbours and one more); of full-resolution images only one.
pub const MAX_PREVIEW_EDITS: usize = 4;

/// The most pixel bytes (unedited and edited) those previews keep alive. In Original loading mode a "preview" is the
/// full image (45 MP: 360 MB an entry), so the count alone does not bound RAM. The photo on screen and the newest entry
/// stay even above it.
const MAX_PREVIEW_EDIT_BYTES: i64 = 512 * 1024 * 1024;

/// Thread name of the lookup and render job.
const DEVELOP_THREAD: &str = "PhotoReviewRs.Develop";

/// What [`EditSource::lookup`] knows about one photo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditAnswer {
    /// No photo has an edit: nothing needs to be asked again in this folder.
    NoEditsAtAll,
    /// This photo is shown as it is.
    Unchanged,
    /// This photo is shown with this tone.
    Tone(ToneRecipe),
    /// The edits or the photo could not be read now: shown as it is, nothing is remembered.
    Unreadable,
}

/// What edit mode needs of one photo to change and save its recipe.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EditHandle {
    pub recipe: EditRecipe,
    /// Of the picture the recipe belongs to.
    pub fingerprint: Fingerprint,
}

/// Where the edits come from.
pub trait EditSource: Send + Sync {
    /// The edit of the photo at `photo`. Reads files: call it on a worker only.
    fn lookup(&self, photo: &str) -> EditAnswer;
    /// Forgets what was read, so that the next lookup reads again. Called on the UI thread: it must not block.
    fn reset(&self);
    /// The recipe of the photo at `photo` as the edits hold it now, for edit mode. `Err` says why it cannot be edited
    /// (nothing may then be saved over it). Reads files: call it on a worker only.
    fn open(&self, photo: &str) -> Result<EditHandle, String>;
    /// Stores the recipe. Refused ([`photo_changed`]) when another picture is at `photo` now. Call it on a worker only.
    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError>;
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

/// Builds the edited image; `Ok(None)` when the base stays as it is. Runs on a worker.
pub type ToneRenderer =
    Arc<dyn Fn(&PlatformImage, &ToneRecipe) -> Result<Option<PlatformImage>, PixelBufferError> + Send + Sync>;

/// The production [`ToneRenderer`]: the CPU renderer over the pixels. An image without pixels stays as it is.
pub fn render_platform_image(
    base: &PlatformImage,
    tone: &ToneRecipe,
) -> Result<Option<PlatformImage>, PixelBufferError> {
    let Some(pixels) = base.as_pixels() else {
        return Ok(None);
    };
    Ok(render_tone(pixels, tone)?.map(|buffer| PlatformImage::Pixels(Arc::new(buffer))))
}

/// The answer for a recipe: its tone (the crop is not shown yet, plan PR E7), or `Unchanged` when that changes nothing.
fn answer_of(recipe: &EditRecipe) -> EditAnswer {
    let tone = ToneRecipe {
        exposure: recipe.exposure,
        temperature: recipe.temperature,
        tint: recipe.tint,
        contrast: recipe.contrast,
    }
    .clamped();
    if tone.is_neutral() {
        EditAnswer::Unchanged
    } else {
        EditAnswer::Tone(tone)
    }
}

/// The recipe of the picture `reader` holds (neutral when it has none) and the fingerprint to save it under.
fn handle_of<R: Read + Seek + ?Sized>(
    book: &EditBook,
    photo: &str,
    reader: &mut R,
    exists: &dyn Fn(&str) -> bool,
) -> io::Result<EditHandle> {
    let lookup = book.match_photo(photo, reader, exists)?;
    let identity = match lookup.identity {
        Some(identity) => identity,
        None => identify(reader)?,
    };
    let recipe = match lookup.found {
        Match::Exact(recipe) | Match::Changed(recipe) | Match::Cloned { recipe, .. } => recipe,
        Match::None | Match::Ambiguous => EditRecipe::default(),
    };
    Ok(EditHandle {
        recipe,
        fingerprint: identity.fingerprint,
    })
}

/// The bytes of a photo that are already in RAM; never reads the file.
pub type CachedBytes = Box<dyn Fn(&str) -> Option<SourceBytes> + Send + Sync>;

/// [`EditSource`] over `edits.json`. The file is read once per folder (until [`EditSource::reset`]).
pub struct StoreEditSource {
    file_system: Arc<dyn FileSystem>,
    store: EditStore,
    cached: CachedBytes,
    /// Replaced by `reset`, so a lookup that still reads the old file cannot fill the new one.
    book: Mutex<Arc<OnceLock<EditBook>>>,
}

impl std::fmt::Debug for StoreEditSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("StoreEditSource")
            .field("store", &self.store)
            .finish_non_exhaustive()
    }
}

impl StoreEditSource {
    /// Reads nothing yet.
    pub fn new(file_system: Arc<dyn FileSystem>, edits_file: PathBuf, cached: CachedBytes) -> Self {
        Self {
            store: EditStore::new(Arc::clone(&file_system), edits_file),
            file_system,
            cached,
            book: Mutex::new(Arc::default()),
        }
    }

    /// The entries in `cell`, read on first use. `None` when the file cannot be read now (the next call tries again).
    fn entries<'a>(&self, cell: &'a OnceLock<EditBook>) -> Option<&'a EditBook> {
        if let Some(book) = cell.get() {
            return Some(book);
        }
        let loaded = match self.store.load() {
            Ok(book) => book,
            Err(error @ (StoreError::Damaged | StoreError::Newer)) => {
                AppLog::global().error("Edits are not shown", Some(&error));
                EditBook::default()
            }
            Err(error) => {
                AppLog::global().error("Edits could not be read", Some(&error));
                return None;
            }
        };
        Some(cell.get_or_init(|| loaded))
    }
}

impl EditSource for StoreEditSource {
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
            Some(bytes) => book.match_photo(photo, &mut Cursor::new(&bytes[..]), &exists),
            None => self
                .file_system
                .open_read_shared(Path::new(photo), 64 * 1024)
                .and_then(|mut stream| book.match_photo(photo, &mut *stream, &exists)),
        };
        let lookup = match looked {
            Ok(lookup) => lookup,
            Err(error) => {
                AppLog::global().error(&format!("Edit lookup failed path={photo}"), Some(&error));
                return EditAnswer::Unreadable;
            }
        };
        match lookup.found {
            Match::None | Match::Ambiguous => EditAnswer::Unchanged,
            Match::Exact(recipe) => answer_of(&recipe),
            Match::Changed(recipe) => {
                AppLog::global().info(&format!("Photo changed since it was edited path={photo}"));
                answer_of(&recipe)
            }
            Match::Cloned { recipe, from } => {
                if let Some(identity) = lookup.identity
                    && let Err(error) = self.store.adopt(photo, identity.fingerprint, &from)
                {
                    AppLog::global().error(&format!("Edit could not be copied path={photo}"), Some(&error));
                }
                answer_of(&recipe)
            }
        }
    }

    fn reset(&self) {
        *self.book.lock().unwrap_or_else(PoisonError::into_inner) = Arc::default();
    }

    fn open(&self, photo: &str) -> Result<EditHandle, String> {
        // Read afresh, and refused when it cannot be: a save must not be built on a guess.
        let book = self.store.load().map_err(|error| error.to_string())?;
        let exists = |path: &str| self.file_system.file_exists(Path::new(path));
        // From the file, not from bytes in RAM: those may still be the picture that was there before.
        let handle = self
            .file_system
            .open_read_shared(Path::new(photo), 64 * 1024)
            .and_then(|mut stream| handle_of(&book, photo, &mut *stream, &exists));
        handle.map_err(|error| error.to_string())
    }

    fn save(&self, photo: &str, handle: &EditHandle) -> Result<(), StoreError> {
        match self.file_system.open_read_shared(Path::new(photo), 64 * 1024) {
            Ok(mut stream) => {
                if identify(&mut *stream)?.fingerprint != handle.fingerprint {
                    return Err(photo_changed());
                }
            }
            // Recycled or moved since: the recipe stays with the picture it was made for.
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
        self.store.save(photo, handle.fingerprint, &handle.recipe)
    }
}

// ---- the loader ------------------------------------------------------------------------------------------------------

/// How one job ended.
enum Outcome {
    NoEditsAtAll,
    Unchanged,
    /// The lookup found the tone of a stale entry again: that image stands, nothing was rendered.
    Confirmed {
        tone: ToneRecipe,
    },
    Edited {
        tone: ToneRecipe,
        image: PlatformImage,
    },
    RenderFailed {
        tone: ToneRecipe,
    },
    /// The edit or the preview could not be read, or the job panicked: nothing is remembered.
    Failed,
}

struct Done {
    id: u64,
    /// The image the job edited (a prefetch finds it on the worker).
    base: Option<PlatformImage>,
    outcome: Outcome,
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
    cancel: CancelToken,
    /// A render of the tone being adjusted: it is left to finish when the tone changes again.
    live: bool,
}

/// The tone this window set for a photo.
#[derive(Debug, Clone, Copy)]
struct Override {
    tone: ToneRecipe,
    /// It is in the store; kept until the next folder so that nothing read earlier can win over it.
    saved: bool,
}

/// One edited (or uneditable) image.
struct Entry {
    key: String,
    base: PlatformImage,
    /// `base` is the full-resolution image.
    full: bool,
    tone: ToneRecipe,
    /// `None` when the render failed: the base is shown and it is not tried again.
    image: Option<PlatformImage>,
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
    width: i32,
    height: i32,
    /// The previous edited image is still on screen instead of `base`.
    held: bool,
}

/// What to put on screen for an image right now.
pub(crate) enum Shown {
    /// The image itself.
    Base,
    Edited(PlatformImage),
    /// Nothing yet: keep the edited image that is on screen until `pump` hands over the new one.
    Hold,
}

/// An image `pump` puts on screen in place of the one shown.
pub(crate) struct Developed {
    pub(crate) image: PlatformImage,
    pub(crate) width: i32,
    pub(crate) height: i32,
}

/// See the module documentation. UI thread only.
pub(crate) struct DevelopLoader {
    service: Arc<PreviewImageService>,
    runner: Arc<dyn BackgroundRunner>,
    inbox: CompletionInbox<Done>,
    backend: Option<(Arc<dyn EditSource>, ToneRenderer)>,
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
    /// A tone was set in this folder: "no photo has an edit" from a book read earlier is not to be believed.
    edited_here: bool,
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
            edits: Vec::new(),
            unchanged: HashSet::new(),
            jobs: Vec::new(),
            current: None,
            no_edits: false,
            overrides: HashMap::new(),
            edited_here: false,
            next_id: 0,
        }
    }

    pub(crate) fn set_backend(&mut self, source: Arc<dyn EditSource>, renderer: ToneRenderer) {
        self.backend = Some((source, renderer));
    }

    /// Edits are connected at all.
    pub(crate) fn is_connected(&self) -> bool {
        self.backend.is_some()
    }

    /// Whether any photo may have an edit.
    pub(crate) fn is_active(&self) -> bool {
        self.backend.is_some() && !self.no_edits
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
        self.current = Some(Current {
            path: path.to_owned(),
            key: key.clone(),
            base: base.clone(),
            full,
            token,
            width,
            height,
            held: false,
        });
        if !self.is_active() || self.unchanged.contains(&key) || self.is_reset(&key) {
            return Shown::Base;
        }
        // A pending prefetch may turn out to be for this very image: `pump` starts another job when it is not.
        let pending = self.jobs.iter().any(|job| {
            job.key == key
                && job
                    .base
                    .as_ref()
                    .map_or(!job.live, |other| same_platform_image(other, base))
        });
        if let Some(entry) = self.entry(&key, base) {
            let image = entry.image.clone();
            if self.is_stale(entry) {
                // Held: the lookup may end without an edit, and then `base` belongs on screen.
                if let Some(current) = self.current.as_mut() {
                    current.held = image.is_some();
                }
                if !pending {
                    self.spawn(path, key, Some(base.clone()), full, None);
                }
            }
            return image.map_or(Shown::Base, Shown::Edited);
        }
        let tone = self.tone_of_key(&key);
        if !pending {
            let known = self.known_tone(&key);
            self.spawn(path, key, Some(base.clone()), full, known);
        }
        // Edited before, at another size: the unedited pixels must not flash in between.
        if swap && tone.is_some() {
            if let Some(current) = self.current.as_mut() {
                current.held = true;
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
            || self.edits.iter().any(|entry| entry.key == key && !self.is_stale(entry))
            || self.jobs.iter().any(|job| job.key == key)
        {
            return;
        }
        self.spawn(path, key, None, false, None);
    }

    /// Takes the finished jobs; the image to put on screen, if the current one has one now.
    pub(crate) fn pump(&mut self, clock: &GenerationClock) -> Option<Developed> {
        let mut developed = None;
        for done in self.inbox.drain() {
            // A job that was dropped is ignored.
            let Some(at) = self.jobs.iter().position(|job| job.id == done.id) else {
                continue;
            };
            let mut job = self.jobs.remove(at);
            let base = done.base.or_else(|| job.base.take());
            if job.live {
                developed = self.finish_live(&job, base, done.outcome, clock).or(developed);
                continue;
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
                // Read before a tone of this window was saved: like a failed job, nothing is remembered.
                Outcome::NoEditsAtAll => self.drop_stale(&job.key),
                Outcome::Unchanged => {
                    self.drop_stale(&job.key);
                    if !self.overrides.contains_key(&job.key) {
                        self.unchanged.insert(job.key.clone());
                    }
                    respawn = false;
                }
                Outcome::Confirmed { tone } => self.confirm(&job.key, tone),
                Outcome::Edited { tone, image } => {
                    self.confirm(&job.key, tone);
                    if let Some(base) = base {
                        self.remember(Entry {
                            key: job.key.clone(),
                            base,
                            full: job.full,
                            tone,
                            image: Some(image),
                            stale: false,
                        });
                    }
                }
                Outcome::RenderFailed { tone } => {
                    self.confirm(&job.key, tone);
                    if let Some(base) = base {
                        self.remember(Entry {
                            key: job.key.clone(),
                            base,
                            full: job.full,
                            tone,
                            image: None,
                            stale: false,
                        });
                    }
                }
                Outcome::Failed => self.drop_stale(&job.key),
            }
            developed = self.settle(&job.key, is_current_base, respawn, clock).or(developed);
        }
        developed
    }

    /// Edit mode set the tone of the photo at `path`: it wins from now on. The image to show at once, if there is one;
    /// else a render of the preview is started (or, when one is running, follows it).
    pub(crate) fn adjust(&mut self, path: &str, tone: ToneRecipe, clock: &GenerationClock) -> Option<Developed> {
        self.backend.as_ref()?;
        let set = Override {
            tone: tone.clamped(),
            saved: false,
        };
        self.apply_override(ignore_case_key(path), set, clock)
    }

    /// Edit mode read the stored tone of the photo at `path`: the screen shows it. The image to show at once, if there
    /// is one.
    pub(crate) fn show_stored(&mut self, path: &str, tone: ToneRecipe, clock: &GenerationClock) -> Option<Developed> {
        self.backend.as_ref()?;
        let tone = tone.clamped();
        let key = ignore_case_key(path);
        // A tone of this window that is not stored yet wins.
        if self.overrides.get(&key).is_some_and(|set| !set.saved) {
            return None;
        }
        // Nothing edited is shown or known: an unedited photo does not turn the lookups on.
        if tone.is_neutral() && self.tone_of_key(&key).is_none() {
            return None;
        }
        self.apply_override(key, Override { tone, saved: true }, clock)
    }

    fn apply_override(&mut self, key: String, set: Override, clock: &GenerationClock) -> Option<Developed> {
        let tone = set.tone;
        self.overrides.insert(key.clone(), set);
        self.unchanged.remove(&key);
        self.no_edits = false;
        self.edited_here = true;
        // Lookups and full-resolution renders of the earlier tone.
        self.cancel_jobs_where(|job| job.key == key && !job.live);
        let current = self
            .current
            .as_mut()
            .filter(|current| current.key == key && clock.is_navigation_current(current.token))?;
        current.held = false;
        let (base, full) = (current.base.clone(), current.full);
        let (width, height) = (current.width, current.height);
        let image = if tone.is_neutral() {
            Some(base)
        } else if let Some(entry) = self.entry(&key, &base) {
            Some(entry.image.clone().unwrap_or(base))
        } else {
            // A tone that is not being adjusted needs no preview first: the image on screen is edited.
            if set.saved && full {
                self.settle_full(clock);
            } else {
                self.spawn_live();
            }
            None
        };
        image.map(|image| Developed { image, width, height })
    }

    /// The tone stopped changing: when the full-resolution image is on screen, it is edited too.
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
        let Some(tone) = self.overrides.get(&key).map(|set| set.tone) else {
            return;
        };
        let covered = tone.is_neutral()
            || self.entry(&key, &base).is_some()
            || self
                .jobs
                .iter()
                .any(|job| job.key == key && job.base.as_ref().is_some_and(|other| same_platform_image(other, &base)));
        if covered {
            return;
        }
        self.cancel_jobs_where(|job| job.key == key && job.live);
        self.spawn(&path, key, Some(base), full, Some(tone));
    }

    /// The save of the tone of the photo at `path` ended. When it failed, the stored edit counts again.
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

    /// A recipe was stored: other photos of the same picture have it too. What was looked up for photos without a tone
    /// of this window is asked for again: the one on screen and the running prefetches now, a prepared one when it is
    /// next shown or prefetched. Until then its edit stays, so that the unedited picture does not flash.
    fn ask_again(&mut self, saved: &str) {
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
            .filter(|job| !keep.contains(&job.key) && on_screen.as_ref() != Some(&job.key))
            .map(|job| (job.path.clone(), job.key.clone(), job.base.clone(), job.full))
            .collect();
        // These may have read the edits as they were before the save.
        self.cancel_jobs_where(|job| !keep.contains(&job.key));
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
            current.held |= shown_edit;
            let (path, key) = (current.path.clone(), current.key.clone());
            let (base, full) = (current.base.clone(), current.full);
            self.spawn(&path, key, Some(base), full, None);
        }
        for (path, key, base, full) in restart {
            self.spawn(&path, key, base, full, None);
        }
    }

    /// `entry` has to be looked up again before it is relied on; a tone of this window needs no lookup.
    fn is_stale(&self, entry: &Entry) -> bool {
        entry.stale && !self.overrides.contains_key(&entry.key)
    }

    /// A lookup (or a render) says the photo `key` has `tone` now: stale entries of another tone go.
    fn confirm(&mut self, key: &str, tone: ToneRecipe) {
        self.edits
            .retain(|entry| entry.key != key || !entry.stale || entry.tone == tone);
        for entry in self.edits.iter_mut().filter(|entry| entry.key == key) {
            entry.stale = false;
        }
    }

    /// Nothing confirmed the stale entries of `key`: they are not shown again.
    fn drop_stale(&mut self, key: &str) {
        self.edits.retain(|entry| entry.key != key || !entry.stale);
    }

    /// The tone of this photo was set back to nothing in this window.
    fn is_reset(&self, key: &str) -> bool {
        self.overrides.get(key).is_some_and(|set| set.tone.is_neutral())
    }

    /// One render at preview size of the adjusted photo on screen, unless one of it is running: its end starts the next.
    fn spawn_live(&mut self) {
        let Some(current) = self.current.as_ref() else {
            return;
        };
        let Some(tone) = self.overrides.get(&current.key).map(|set| set.tone) else {
            return;
        };
        if tone.is_neutral() || self.jobs.iter().any(|job| job.key == current.key) {
            return;
        }
        // With the full-resolution image on screen the worker fetches the preview; else the shown image is the preview.
        let base = (!current.full).then(|| current.base.clone());
        let (path, key) = (current.path.clone(), current.key.clone());
        self.spawn_job(&path, key, base, false, Some(tone), true);
    }

    /// The end of a live render: shown even when the tone has moved on, and then the latest one is rendered.
    fn finish_live(
        &mut self,
        job: &Job,
        base: Option<PlatformImage>,
        outcome: Outcome,
        clock: &GenerationClock,
    ) -> Option<Developed> {
        let (tone, image) = match outcome {
            Outcome::Edited { tone, image } => (tone, Some(image)),
            Outcome::RenderFailed { tone } => (tone, None),
            _ => return self.release_held(clock),
        };
        if let Some(base) = base {
            self.remember(Entry {
                key: job.key.clone(),
                base,
                full: false,
                tone,
                image: image.clone(),
                stale: false,
            });
        }
        let wanted = self.overrides.get(&job.key).map(|set| set.tone);
        if wanted.is_some_and(|wanted| wanted.is_neutral()) {
            return None;
        }
        let current = self
            .current
            .as_ref()
            .filter(|current| current.key == job.key && clock.is_navigation_current(current.token))?;
        // A preview must not replace an up-to-date full-resolution edit.
        if current.full && self.entry(&job.key, &current.base).is_some() {
            return None;
        }
        let (width, height) = (current.width, current.height);
        let developed = match image {
            Some(image) => {
                if let Some(current) = self.current.as_mut() {
                    current.held = false;
                }
                Some(Developed { image, width, height })
            }
            None => self.release_held(clock),
        };
        if wanted.is_some_and(|wanted| wanted != tone) {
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
            if let Some(image) = entry.and_then(|entry| entry.image.clone()) {
                let developed = Developed {
                    image,
                    width: current.width,
                    height: current.height,
                };
                if let Some(current) = self.current.as_mut() {
                    current.held = false;
                }
                return Some(developed);
            }
            return self.release_held(clock);
        }
        // The job was a prefetch of another decode of this photo (or could not decode it): edit what is on screen.
        if entry.is_none() && !self.jobs.iter().any(|job| job.key == key) {
            let (path, base, full) = (current.path.clone(), current.base.clone(), current.full);
            let tone = self.known_tone(key);
            self.spawn(&path, key.to_owned(), Some(base), full, tone);
        }
        None
    }

    /// When an older edited image is still on screen and nothing will replace it: the image that belongs there.
    fn release_held(&mut self, clock: &GenerationClock) -> Option<Developed> {
        let current = self
            .current
            .as_mut()
            .filter(|current| current.held && clock.is_navigation_current(current.token))?;
        current.held = false;
        Some(Developed {
            image: current.base.clone(),
            width: current.width,
            height: current.height,
        })
    }

    /// The image on screen is not one of a photo any more (cleared, a thumbnail, a multi-photo view).
    pub(crate) fn clear_current(&mut self) {
        self.current = None;
    }

    /// The viewer moves to `next`: jobs for other photos are dropped and the full-resolution edit is released.
    pub(crate) fn on_navigation(&mut self, next: &str) {
        if self.backend.is_none() {
            return;
        }
        let key = ignore_case_key(next);
        self.current = None;
        self.cancel_jobs_where(|job| job.key != key);
        self.edits.retain(|entry| !entry.full);
    }

    /// No single photo is on screen any more (survey, cleared view): its jobs and full-resolution edit go.
    pub(crate) fn leave_photo(&mut self) {
        if self.backend.is_none() {
            return;
        }
        self.current = None;
        self.cancel_jobs_where(|_| true);
        self.edits.retain(|entry| !entry.full);
    }

    /// The file at `path` changed, or another file may be there now.
    pub(crate) fn forget(&mut self, path: &str) {
        if self.backend.is_none() {
            return;
        }
        let key = ignore_case_key(path);
        self.cancel_jobs_where(|job| job.key == key);
        self.edits.retain(|entry| entry.key != key);
        self.unchanged.remove(&key);
        // A tone still to be saved belongs to the picture that was edited.
        if self.overrides.get(&key).is_some_and(|set| set.saved) {
            self.overrides.remove(&key);
        }
        if self.current.as_ref().is_some_and(|current| current.key == key) {
            self.current = None;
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
            let tone = self.known_tone(key);
            self.spawn(path, key.clone(), Some(base), full, tone);
        }
    }

    /// Another folder (or a reload): the edits are read again.
    pub(crate) fn reset(&mut self) {
        self.drop_everything();
        self.no_edits = false;
        // A tone not saved yet stays: the file must not be read over it.
        self.overrides.retain(|_, set| !set.saved);
        self.edited_here = !self.overrides.is_empty();
        if let Some((source, _)) = &self.backend {
            source.reset();
        }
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
            entry.key == key && same_platform_image(&entry.base, base) && set.is_none_or(|set| set.tone == entry.tone)
        })
    }

    /// The tone this photo was edited with before, at any size.
    fn tone_of_key(&self, key: &str) -> Option<ToneRecipe> {
        self.overrides
            .get(key)
            .map(|set| set.tone)
            .or_else(|| self.edits.iter().find(|entry| entry.key == key).map(|entry| entry.tone))
    }

    /// The tone that needs no lookup: set by this window, or confirmed since the last save.
    fn known_tone(&self, key: &str) -> Option<ToneRecipe> {
        self.overrides.get(key).map(|set| set.tone).or_else(|| {
            self.edits
                .iter()
                .find(|entry| entry.key == key && !entry.stale)
                .map(|entry| entry.tone)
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

    fn spawn(&mut self, path: &str, key: String, base: Option<PlatformImage>, full: bool, tone: Option<ToneRecipe>) {
        self.spawn_job(path, key, base, full, tone, false);
    }

    fn spawn_job(
        &mut self,
        path: &str,
        key: String,
        base: Option<PlatformImage>,
        full: bool,
        tone: Option<ToneRecipe>,
        live: bool,
    ) {
        let Some((source, renderer)) = self.backend.clone() else {
            return;
        };
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let cancel = CancelToken::new();
        // A prefetch must not read a recipe this window has since changed.
        let tone = tone.or_else(|| self.overrides.get(&key).map(|set| set.tone));
        // The tone of the stale image the lookup may confirm: of `base`, or of any size for a prefetch.
        let stale = self
            .edits
            .iter()
            .find(|entry| {
                entry.key == key
                    && entry.stale
                    && base.as_ref().is_none_or(|base| same_platform_image(&entry.base, base))
            })
            .map(|entry| entry.tone);
        self.jobs.push(Job {
            id,
            path: path.to_owned(),
            key,
            base: base.clone(),
            full,
            cancel: cancel.clone(),
            live,
        });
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
                            tone,
                            stale,
                            &cancel,
                        )
                    },
                    |text| {
                        AppLog::global().error(&format!("Edit job panicked path={path}: {text}"), None);
                        Some(Done {
                            id,
                            base: None,
                            outcome: Outcome::Failed,
                        })
                    },
                );
                if let Some(done) = done {
                    inbox.send(done);
                }
            }),
        );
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

/// The worker job: look the tone up (unless known), get the preview (for a prefetch), render. `None` once canceled.
/// A lookup that answers `stale` ends there: the image made with that tone is still held.
#[allow(clippy::too_many_arguments)] // Everything the job owns, passed once from `spawn`.
fn develop(
    id: u64,
    source: &dyn EditSource,
    renderer: &ToneRenderer,
    service: &PreviewImageService,
    path: &str,
    base: Option<PlatformImage>,
    tone: Option<ToneRecipe>,
    stale: Option<ToneRecipe>,
    cancel: &CancelToken,
) -> Option<Done> {
    let done = |base, outcome| Some(Done { id, base, outcome });
    if cancel.is_canceled() {
        return None;
    }
    let tone = match tone {
        Some(tone) => tone,
        None => match source.lookup(path) {
            EditAnswer::NoEditsAtAll => return done(base, Outcome::NoEditsAtAll),
            EditAnswer::Unchanged => return done(base, Outcome::Unchanged),
            EditAnswer::Tone(tone) if stale == Some(tone) => return done(base, Outcome::Confirmed { tone }),
            EditAnswer::Tone(tone) => tone,
            EditAnswer::Unreadable => return done(base, Outcome::Failed),
        },
    };
    if cancel.is_canceled() {
        return None;
    }
    let base = match base {
        Some(base) => base,
        // Joins a running preload of this photo, so the file is not decoded twice.
        None => {
            let preview = match service.peek_cached_preview_path(path) {
                Some(preview) => Ok(preview),
                None => service.preload(path, cancel).wait(),
            };
            match preview {
                Ok(preview) => preview.platform_image().clone(),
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
    let outcome = match renderer(&base, &tone) {
        Ok(Some(image)) => Outcome::Edited { tone, image },
        Ok(None) => Outcome::Unchanged,
        Err(error) => {
            AppLog::global().error(&format!("Edit render failed path={path}"), Some(&error));
            Outcome::RenderFailed { tone }
        }
    };
    done(Some(base), outcome)
}

#[cfg(test)]
mod tests {
    use pr_imaging::pixels::{PixelBuffer, PixelLayout};

    use super::*;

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
            tone: ToneRecipe::default(),
            image: image(),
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
