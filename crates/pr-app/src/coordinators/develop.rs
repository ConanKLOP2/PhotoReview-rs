//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E3; ADR-D-2026-12-22): shows a photo that has a quick edit
//! with that edit applied.
//!
//! [`EditSource`] says which tone a photo has ([`StoreEditSource`] reads `edits.json`, E1); the renderer (E2) builds a new
//! image from the shown one. Both run on a worker. `DevelopLoader` belongs to the presenter: it answers at once from
//! what it has, and hands the edited image over in `pump` when it is ready. The unedited image and the caches are never
//! changed. Without any edit the only work is one job per folder that finds no `edits.json`.

use std::collections::{HashMap, HashSet};
use std::io::Cursor;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::Duration;

use pr_core::abstractions::FileSystem;
use pr_core::catalog::generation::GenerationClock;
use pr_core::edit::recipe::EditRecipe;
use pr_core::edit::store::{EditBook, EditStore, Match};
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

/// Where the edits come from.
pub trait EditSource: Send + Sync {
    /// The edit of the photo at `photo`. Reads files: call it on a worker only.
    fn lookup(&self, photo: &str) -> EditAnswer;
    /// Forgets what was read, so that the next lookup reads again. Called on the UI thread: it must not block.
    fn reset(&self);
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
}

// ---- the loader ------------------------------------------------------------------------------------------------------

/// How one job ended.
enum Outcome {
    NoEditsAtAll,
    Unchanged,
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
    key: String,
    /// `None` for a prefetch.
    base: Option<PlatformImage>,
    /// `base` is the full-resolution image.
    full: bool,
    cancel: CancelToken,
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
            next_id: 0,
        }
    }

    pub(crate) fn set_backend(&mut self, source: Arc<dyn EditSource>, renderer: ToneRenderer) {
        self.backend = Some((source, renderer));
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
        if !self.is_active() {
            self.current = None;
            return Shown::Base;
        }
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
        if self.unchanged.contains(&key) {
            return Shown::Base;
        }
        if let Some(entry) = self.entry(&key, base) {
            return entry.image.clone().map_or(Shown::Base, Shown::Edited);
        }
        let tone = self.tone_of_key(&key);
        // A pending prefetch may turn out to be for this very image: `pump` starts another job when it is not.
        let pending = self
            .jobs
            .iter()
            .any(|job| job.key == key && job.base.as_ref().is_none_or(|other| same_platform_image(other, base)));
        if !pending {
            self.spawn(path, key, Some(base.clone()), full, tone);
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
            || self.edits.iter().any(|entry| entry.key == key)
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
            let job = self.jobs.remove(at);
            let base = done.base.or(job.base);
            let is_current_base = self.current.as_ref().is_some_and(|current| {
                current.key == job.key
                    && base
                        .as_ref()
                        .is_some_and(|base| same_platform_image(base, &current.base))
            });
            let mut respawn = true;
            match done.outcome {
                Outcome::NoEditsAtAll => {
                    developed = self.release_held(clock).or(developed);
                    self.drop_everything();
                    self.no_edits = true;
                    continue;
                }
                Outcome::Unchanged => {
                    self.unchanged.insert(job.key.clone());
                    respawn = false;
                }
                Outcome::Edited { tone, image } => {
                    if let Some(base) = base {
                        self.remember(Entry {
                            key: job.key.clone(),
                            base,
                            full: job.full,
                            tone,
                            image: Some(image),
                        });
                    }
                }
                Outcome::RenderFailed { tone } => {
                    if let Some(base) = base {
                        self.remember(Entry {
                            key: job.key.clone(),
                            base,
                            full: job.full,
                            tone,
                            image: None,
                        });
                    }
                }
                Outcome::Failed => {}
            }
            developed = self.settle(&job.key, is_current_base, respawn, clock).or(developed);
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
            let tone = self.tone_of_key(key);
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

    /// The file at `path` changed, or another file may be there now.
    pub(crate) fn forget(&mut self, path: &str) {
        if self.backend.is_none() {
            return;
        }
        let key = ignore_case_key(path);
        self.cancel_jobs_where(|job| job.key == key);
        self.edits.retain(|entry| entry.key != key);
        self.unchanged.remove(&key);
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
        if interrupted && !self.unchanged.contains(key) && self.entry(key, &base).is_none() {
            let tone = self.tone_of_key(key);
            self.spawn(path, key.clone(), Some(base), full, tone);
        }
    }

    /// Another folder (or a reload): the edits are read again.
    pub(crate) fn reset(&mut self) {
        self.drop_everything();
        self.no_edits = false;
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
        self.edits
            .iter()
            .find(|entry| entry.key == key && same_platform_image(&entry.base, base))
    }

    /// The tone this photo was edited with before, at any size.
    fn tone_of_key(&self, key: &str) -> Option<ToneRecipe> {
        self.edits.iter().find(|entry| entry.key == key).map(|entry| entry.tone)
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
        let Some((source, renderer)) = self.backend.clone() else {
            return;
        };
        self.next_id = self.next_id.wrapping_add(1);
        let id = self.next_id;
        let cancel = CancelToken::new();
        self.jobs.push(Job {
            id,
            key,
            base: base.clone(),
            full,
            cancel: cancel.clone(),
        });
        let service = Arc::clone(&self.service);
        let inbox = self.inbox.clone();
        let path = path.to_owned();
        self.runner.run(
            DEVELOP_THREAD,
            Box::new(move || {
                let done = catch_job(
                    || develop(id, source.as_ref(), &renderer, &service, &path, base, tone, &cancel),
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
#[allow(clippy::too_many_arguments)] // Everything the job owns, passed once from `spawn`.
fn develop(
    id: u64,
    source: &dyn EditSource,
    renderer: &ToneRenderer,
    service: &PreviewImageService,
    path: &str,
    base: Option<PlatformImage>,
    tone: Option<ToneRecipe>,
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
