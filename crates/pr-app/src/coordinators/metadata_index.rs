//! The one background index of EXIF and XMP values of the open folder. Rust-only, no C# counterpart
//! (`docs/LIGHTROOM-PLAN.md`, L4; ADR-D-2026-12-22 "One metadata index").
//!
//! - nothing is read until [`MetadataIndex::request`] asks, and only for what is not known yet;
//! - one worker reads one photo after another, waiting while the preload is busy ([`PreloadGate`]);
//! - [`MetadataIndex::reset`] (folder change) cancels the worker and drops what it still reports;
//! - a rating, flag or label noted by [`MetadataIndex::note_change`] wins over any scan, whenever the scan read;
//!   a rating or flag whose write succeeded ([`MetadataIndex::settle_change`]) is forgotten by the next reset;
//! - [`PhotoMetadataSource`] takes the EXIF from the decode or the cached bytes when they have it, else opens the
//!   photo once, and reads a sidecar once for the photos that share it;
//! - a failed write ([`MetadataIndex::forget_change`]) outdates every sidecar value read before it, also the one
//!   the worker still holds or reports;
//! - a rename forgets what was read under the old and the new names ([`MetadataIndex::retarget`]);
//! - a deleted or moved photo takes what was read and noted with it ([`MetadataIndex::forget_removed`]), so another
//!   file that gets its name is judged by its own sidecar;
//! - [`MetadataIndex::request_badges`] (the workspace cells, step W7) is a second lane with its own worker: it does not
//!   count as busy and waits at most one gate slice per photo, so a view that needs nothing is not held back and badges
//!   arrive also while the preload never rests, also for photos that a [`MetadataIndex::request`] still has queued.
//!   Whichever lane gets a sidecar first takes it off the other one.
//!
//! The view model owns the index on the UI thread and hands the worker's [`IndexEvent`] back to
//! [`MetadataIndex::complete`] (plan PR L5).

use std::borrow::Cow;
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::fmt;
use std::io;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use pr_core::abstractions::{FileSystem, SourceReadPriority};
use pr_core::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension, is_raw_path, is_video_path};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::meta::{ExifMeta, FlagValue, Loaded, PhotoMeta, Stars, Texts, XmpMeta};
use pr_core::metadata::{
    Flag, Label, LabelNames, XmpChange, XmpMetadata, metadata_key, read, read_jpeg_xmp, read_listed_sidecar,
    read_photo_sidecar, read_photo_xmp, try_read_jpeg_xmp,
};
use pr_core::sync::CancelToken;
use pr_core::text::{eq_ignore_case, ignore_case_key};
use pr_imaging::exif_summary::ExifSummary;
use pr_imaging::metadata_reader::{ExifRead, ExifReader};
use pr_imaging::preload::scheduler::PreloadScheduler;

use crate::coordinators::zoom_detail::{BackgroundRunner, catch_job};
use crate::video::{VideoInfo, VideoInfoSource};
use crate::viewmodels::format::exif::camera_text;

/// How long one wait for the preload lasts before the worker looks at its cancel token again.
pub(crate) const GATE_SLICE: Duration = Duration::from_millis(100);

/// Reads the values of one photo. Called on the worker thread only.
pub trait MetadataSource: Send + Sync {
    /// `None` when the file has no usable EXIF or could not be read.
    fn exif(&self, photo: &str) -> Option<ExifMeta>;
    /// The label names of the other program. Asked once per run of the worker, and only if it reads a sidecar.
    fn label_names(&self) -> LabelNames;
    /// Nothing set when the photo has no sidecar or it cannot be read.
    fn xmp(&self, photo: &str, names: &LabelNames) -> XmpMeta;
    /// Rust-only (R7b): [`xmp`](Self::xmp) of a JPEG while the JPEG switch is on ([`MetadataIndex::set_embedded`]):
    /// its value is its own, not the one of its base name.
    fn xmp_embedded(&self, photo: &str, names: &LabelNames) -> XmpMeta {
        self.xmp(photo, names)
    }
}

/// The reads of [`MetadataSource`] for values that are stored (the library index): a read that failed is an `Err`,
/// never "no EXIF" or "nothing set", and nothing comes from a cache, which may describe an older file. Called on the
/// worker thread only.
pub trait CheckedMetadataSource: Send + Sync {
    /// The label names of the other program, asked once per scan.
    fn stored_label_names(&self) -> LabelNames;
    /// `Ok(None)`: the file was read and has no usable EXIF.
    fn try_exif(&self, photo: &str) -> io::Result<Option<ExifMeta>>;
    /// `sidecar`: the one the listing says `photo` shows; no other is looked for, and it has to be readable.
    /// `embedded`: the JPEG switch, so a JPEG without a sidecar shows the XMP inside itself.
    fn try_xmp(&self, photo: &str, sidecar: Option<&Path>, names: &LabelNames, embedded: bool) -> io::Result<XmpMeta>;
}

/// Lets the preload go first.
pub trait PreloadGate: Send + Sync {
    /// Blocks until no preload work is in flight or `timeout` passed; `true` when idle.
    fn wait_idle(&self, timeout: Duration) -> bool;
}

impl PreloadGate for PreloadScheduler {
    fn wait_idle(&self, timeout: Duration) -> bool {
        self.wait_until_idle(timeout)
    }
}

/// The label text is the configured name of the colour, or the custom text.
fn xmp_meta(values: &XmpMetadata, names: &LabelNames) -> XmpMeta {
    XmpMeta {
        rating: values
            .rating
            .map_or(Stars::UNRATED, |rating| Stars::from_value(i64::from(rating.stars()))),
        flag: values.flag.map_or(FlagValue::Unknown, flag_value),
        label: values.label.as_ref().map(|label| names.text_of(label).to_owned()),
        keywords: Arc::clone(&values.keywords),
        texts: values.text.as_deref().map_or(Texts::None, Texts::of),
    }
}

fn flag_value(flag: Flag) -> FlagValue {
    match flag {
        Flag::Picked => FlagValue::Pick,
        Flag::Rejected => FlagValue::Reject,
        Flag::Unflagged => FlagValue::Unflagged,
    }
}

fn exif_meta(summary: &ExifSummary) -> ExifMeta {
    ExifMeta {
        camera: camera_text(summary.camera_make.as_deref(), summary.camera_model.as_deref()),
        lens: summary.lens_model.clone(),
        iso: summary.iso,
        captured: summary.date_taken,
    }
}

/// Rust-only: the EXIF part of a video is its capture time alone.
fn video_meta(info: &VideoInfo) -> ExifMeta {
    ExifMeta {
        captured: info.captured_local,
        ..ExifMeta::default()
    }
}

/// What a decode or the cached bytes already say about the EXIF, without opening the photo. `None`: they cannot tell.
pub type CachedExif = Box<dyn Fn(&str) -> Option<ExifRead> + Send + Sync>;

/// The label names of the other program, see [`MetadataSource::label_names`].
pub type LabelNamesFn = Arc<dyn Fn() -> LabelNames + Send + Sync>;

/// The header readers, one per kind of file.
pub struct ExifReaders {
    pub jpeg: Arc<dyn ExifReader>,
    pub raw: Arc<dyn ExifReader>,
    /// TIFF, PNG, HEIC and the other containers.
    pub other: Arc<dyn ExifReader>,
}

impl fmt::Debug for ExifReaders {
    /// `dyn ExifReader` has no `Debug`.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ExifReaders").finish_non_exhaustive()
    }
}

impl ExifReaders {
    /// The reader of the kind of file `photo` is.
    fn for_photo(&self, photo: &str) -> &Arc<dyn ExifReader> {
        if extension_in(JPEG_EXTENSIONS, get_extension(photo)) {
            &self.jpeg
        } else if is_raw_path(photo) {
            &self.raw
        } else {
            &self.other
        }
    }
}

/// Rust-only: the three readers as one, for a caller that reads any photo (the lens lookup).
impl ExifReader for ExifReaders {
    fn read_exif(&self, path: &str, priority: SourceReadPriority) -> ExifRead {
        // A video has no EXIF: no reader of pictures opens it.
        if is_video_path(path) {
            return ExifRead::Absent;
        }
        self.for_photo(path).read_exif(path, priority)
    }
}

/// The production [`MetadataSource`].
pub struct PhotoMetadataSource {
    file_system: Arc<dyn FileSystem>,
    label_names: LabelNamesFn,
    cached: CachedExif,
    readers: ExifReaders,
    /// Rust-only: reads videos; without one a video is unreadable.
    videos: Option<Arc<dyn VideoInfoSource>>,
}

impl fmt::Debug for PhotoMetadataSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PhotoMetadataSource").finish_non_exhaustive()
    }
}

impl PhotoMetadataSource {
    pub fn new(
        file_system: Arc<dyn FileSystem>,
        label_names: LabelNamesFn,
        cached: CachedExif,
        readers: ExifReaders,
    ) -> Self {
        Self {
            file_system,
            label_names,
            cached,
            readers,
            videos: None,
        }
    }

    /// Rust-only: where the capture time of a video comes from.
    pub fn with_videos(mut self, videos: Arc<dyn VideoInfoSource>) -> Self {
        self.videos = Some(videos);
        self
    }

    /// `None` when the video could not be read.
    fn video_exif(&self, video: &str) -> Option<ExifMeta> {
        let info = self.videos.as_ref()?.info(video).ok()?;
        Some(video_meta(&info))
    }
}

impl CheckedMetadataSource for PhotoMetadataSource {
    fn stored_label_names(&self) -> LabelNames {
        (self.label_names)()
    }

    fn try_exif(&self, photo: &str) -> io::Result<Option<ExifMeta>> {
        if is_video_path(photo) {
            return match self.video_exif(photo) {
                Some(meta) => Ok(Some(meta)),
                None => Err(io::Error::other("the video could not be read")),
            };
        }
        match self.readers.read_exif(photo, SourceReadPriority::Preload) {
            ExifRead::Found(summary) => Ok(Some(exif_meta(&summary))),
            ExifRead::Absent => Ok(None),
            ExifRead::Failed => Err(io::Error::other("the EXIF could not be read")),
        }
    }

    fn try_xmp(&self, photo: &str, sidecar: Option<&Path>, names: &LabelNames, embedded: bool) -> io::Result<XmpMeta> {
        let file_system = self.file_system.as_ref();
        let values = match sidecar {
            Some(sidecar) => read(&read_listed_sidecar(file_system, sidecar)?, names)
                .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, format!("XMP refused: {error:?}")))?,
            None if embedded => try_read_jpeg_xmp(file_system, photo, names)?,
            None => XmpMetadata::default(),
        };
        Ok(xmp_meta(&values, names))
    }
}

impl MetadataSource for PhotoMetadataSource {
    fn exif(&self, photo: &str) -> Option<ExifMeta> {
        if is_video_path(photo) {
            return self.video_exif(photo);
        }
        if let Some(known @ (ExifRead::Found(_) | ExifRead::Absent)) = (self.cached)(photo) {
            return known.summary().map(exif_meta);
        }
        self.readers
            .read_exif(photo, SourceReadPriority::Preload)
            .summary()
            .map(exif_meta)
    }

    fn label_names(&self) -> LabelNames {
        (self.label_names)()
    }

    fn xmp(&self, photo: &str, names: &LabelNames) -> XmpMeta {
        // A folder or sidecar that cannot be read shows as unrated: the file is left as it is.
        let values = read_photo_xmp(self.file_system.as_ref(), photo, names).unwrap_or_default();
        xmp_meta(&values, names)
    }

    fn xmp_embedded(&self, photo: &str, names: &LabelNames) -> XmpMeta {
        let file_system = self.file_system.as_ref();
        // The sidecar wins, as in the badge.
        let values = match read_photo_sidecar(file_system, photo) {
            Ok(Some(bytes)) => read(&bytes, names).unwrap_or_default(),
            Ok(None) => read_jpeg_xmp(file_system, photo, names).unwrap_or_default(),
            Err(_) => XmpMetadata::default(),
        };
        xmp_meta(&values, names)
    }
}

/// Which values a filter or sort needs.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Needs {
    pub exif: bool,
    pub xmp: bool,
}

impl Needs {
    fn any(self) -> bool {
        self.exif || self.xmp
    }
}

/// What the worker reports after one photo.
#[derive(Debug)]
pub struct IndexEvent {
    generation: u64,
    photo: String,
    exif: Option<Option<ExifMeta>>,
    /// With the sidecar revision it was asked at.
    xmp: Option<(u64, XmpMeta)>,
    /// The renames of this path when it was asked, see `MetadataIndex::moves`.
    moves: u64,
    /// The label names the worker loaded for this photo.
    names: Option<LabelNames>,
    /// From the badge lane.
    badge: bool,
}

impl IndexEvent {
    /// The photo this report is about.
    pub(crate) fn photo(&self) -> &str {
        &self.photo
    }
}

#[derive(Debug)]
struct Job {
    photo: String,
    needs: Needs,
    /// The sidecar revision, see `MetadataIndex::revisions`.
    revision: u64,
    moves: u64,
}

/// Shared with the worker of one folder generation.
#[derive(Debug, Default)]
struct Queue {
    waiting: VecDeque<Job>,
    /// A drain job is submitted and has not decided to end.
    draining: bool,
    /// Sidecar reads for the badges of the cells on screen.
    badges: VecDeque<Job>,
    badges_draining: bool,
}

fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Debug, Default)]
struct Entry {
    meta: PhotoMeta,
    /// Queued or being read.
    asked: Needs,
}

/// Keeps `MetadataIndex::pending` in step with one entry whose `asked` went from `was` to `is`.
fn count_pending(pending: &mut usize, was: bool, is: bool) {
    match (was, is) {
        (false, true) => *pending += 1,
        (true, false) => *pending = pending.saturating_sub(1),
        _ => {}
    }
}

/// A value this window noted. `saved`: its write succeeded, so the next reset may forget it.
#[derive(Debug)]
struct Noted<T> {
    value: T,
    saved: bool,
}

impl<T> Noted<T> {
    fn waiting(value: T) -> Self {
        Self { value, saved: false }
    }
}

/// The fields this window changed, newer than anything a scan can report.
#[derive(Debug, Default)]
struct Changed {
    rating: Option<Noted<Stars>>,
    flag: Option<Noted<FlagValue>>,
    /// `Some(None)`: the label was removed. A written label is forgotten, never marked saved.
    label: Option<Option<Label>>,
}

fn revision_of(revisions: &HashMap<String, u64>, photo: &str) -> u64 {
    revisions.get(&metadata_key(photo)).copied().unwrap_or(0)
}

type Report = Arc<dyn Fn(IndexEvent) + Send + Sync>;

/// The index of one window. Owned by the UI thread.
pub struct MetadataIndex {
    source: Arc<dyn MetadataSource>,
    gate: Arc<dyn PreloadGate>,
    runner: Arc<dyn BackgroundRunner>,
    report: Report,
    generation: u64,
    cancel: CancelToken,
    queue: Arc<Mutex<Queue>>,
    /// By the path, OrdinalIgnoreCase. Ordered, so that the photos of one `metadata_key` are found without a search.
    entries: BTreeMap<String, Entry>,
    /// How many `entries` have something `asked`: every change of that goes through `count_pending`.
    pending: usize,
    /// Entries looked at to outdate sidecar values; a test holds this against the size of the folder.
    examined: u64,
    /// By the path: badge reads queued or running. Not counted by `is_busy`.
    badge_asked: HashSet<String>,
    /// By `metadata_key`, so a RAW and its JPEG share it. What still waits for its write is kept across folders.
    changed: HashMap<String, Changed>,
    /// By `metadata_key`: counts what made a sidecar value out of date (a written label, a failed write, a rename).
    revisions: HashMap<String, u64>,
    /// By the path, OrdinalIgnoreCase: counts the renames from or to it. A report asked before one is another file's.
    moves: HashMap<String, u64>,
    /// Counts the writes and renames this window heard of; no reset takes it back, see [`MetadataIndex::fill`].
    writes: u64,
    /// By `metadata_key`: the count of `writes` at the last one.
    written: HashMap<String, u64>,
    /// The count of `writes` at the last change of the JPEG switch.
    switched: u64,
    /// As the worker last loaded them; only used to show a label key that is not written yet.
    names: LabelNames,
    /// Rust-only (R7b): the JPEG switch of the window, shared with the worker.
    embedded: Arc<AtomicBool>,
}

impl fmt::Debug for MetadataIndex {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetadataIndex")
            .field("generation", &self.generation)
            .field("entries", &self.entries.len())
            .finish_non_exhaustive()
    }
}

impl Drop for MetadataIndex {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

impl MetadataIndex {
    /// `report` is called on the worker thread; it must hand the event to [`MetadataIndex::complete`] on the UI thread.
    pub fn new(
        source: Arc<dyn MetadataSource>,
        gate: Arc<dyn PreloadGate>,
        runner: Arc<dyn BackgroundRunner>,
        report: impl Fn(IndexEvent) + Send + Sync + 'static,
    ) -> Self {
        Self {
            source,
            gate,
            runner,
            report: Arc::new(report),
            generation: 0,
            cancel: CancelToken::new(),
            queue: Arc::new(Mutex::new(Queue::default())),
            entries: BTreeMap::new(),
            pending: 0,
            examined: 0,
            badge_asked: HashSet::new(),
            changed: HashMap::new(),
            revisions: HashMap::new(),
            moves: HashMap::new(),
            writes: 0,
            written: HashMap::new(),
            switched: 0,
            names: LabelNames::default(),
            embedded: Arc::default(),
        }
    }

    /// Another folder (or a reload): stop reading and forget what was read, and the noted values that are written
    /// (another program may have changed the file since). A value whose write still waits stays.
    pub fn reset(&mut self) {
        self.cancel.cancel();
        self.cancel = CancelToken::new();
        self.generation = self.generation.wrapping_add(1);
        self.queue = Arc::new(Mutex::new(Queue::default()));
        self.entries.clear();
        self.pending = 0;
        self.badge_asked.clear();
        self.revisions.clear();
        self.moves.clear();
        self.changed.retain(|_, changed| {
            if changed.rating.as_ref().is_some_and(|noted| noted.saved) {
                changed.rating = None;
            }
            if changed.flag.as_ref().is_some_and(|noted| noted.saved) {
                changed.flag = None;
            }
            changed.rating.is_some() || changed.flag.is_some() || changed.label.is_some()
        });
        self.debug_check_pending();
    }

    /// Read what `needs` names and is neither known nor already asked for, in the order of `photos`.
    pub fn request<'a>(&mut self, photos: impl IntoIterator<Item = &'a str>, needs: Needs) {
        {
            let mut queue = lock(&self.queue);
            // Where each photo already waits, so asking for the other half does not queue it twice.
            let mut waiting: HashMap<String, usize> = queue
                .waiting
                .iter()
                .enumerate()
                .map(|(index, job)| (ignore_case_key(&job.photo), index))
                .collect();
            for photo in photos {
                let key = ignore_case_key(photo);
                let entry = self.entries.entry(key.clone()).or_default();
                let wanted = Needs {
                    exif: needs.exif && !entry.asked.exif && entry.meta.exif.ready().is_none(),
                    xmp: needs.xmp && !entry.asked.xmp && entry.meta.xmp.ready().is_none(),
                };
                if !wanted.any() {
                    continue;
                }
                count_pending(&mut self.pending, entry.asked.any(), true);
                entry.asked.exif |= wanted.exif;
                entry.asked.xmp |= wanted.xmp;
                let revision = revision_of(&self.revisions, photo);
                let moves = self.moves.get(&key).copied().unwrap_or(0);
                if let Some(job) = waiting.get(&key).and_then(|&index| queue.waiting.get_mut(index)) {
                    job.needs.exif |= wanted.exif;
                    job.needs.xmp |= wanted.xmp;
                    job.revision = revision;
                } else {
                    waiting.insert(key, queue.waiting.len());
                    queue.waiting.push_back(Job {
                        photo: photo.to_owned(),
                        needs: wanted,
                        revision,
                        moves,
                    });
                }
            }
        }
        self.start();
    }

    /// A check for a worker: which of the photos it is given are not flagged as rejected on disk now. A command that
    /// removes the rejected photos asks it, as another program may have taken a flag back since the values were read.
    /// A sidecar that cannot be read counts as not rejected.
    pub fn no_longer_rejected(&self) -> impl FnOnce(&[String]) -> Vec<String> + Send + 'static + use<> {
        let worker = self.worker();
        move |photos| {
            catch_job(
                || {
                    let names = worker.source.label_names();
                    photos
                        .iter()
                        .filter(|photo| {
                            let xmp = if worker.reads_itself(photo) {
                                worker.source.xmp_embedded(photo, &names)
                            } else {
                                worker.source.xmp(photo, &names)
                            };
                            xmp.flag != FlagValue::Reject
                        })
                        .cloned()
                        .collect()
                },
                |_| photos.to_vec(),
            )
        }
    }

    /// The photos whose badges are on screen: reads the sidecar values that are not known. Replaces the badge reads that
    /// have not started. Not counted by [`is_busy`](Self::is_busy).
    pub fn request_badges<'a>(&mut self, photos: impl IntoIterator<Item = &'a str>) {
        {
            let mut queue = lock(&self.queue);
            for job in queue.badges.drain(..) {
                self.badge_asked.remove(&ignore_case_key(&job.photo));
            }
            for photo in photos {
                let key = ignore_case_key(photo);
                // One that only waits in the view's queue is not known: that lane may reach it much later.
                let known = self
                    .entries
                    .get(&key)
                    .is_some_and(|entry| entry.meta.xmp.ready().is_some());
                if known || !self.badge_asked.insert(key.clone()) {
                    continue;
                }
                queue.badges.push_back(Job {
                    photo: photo.to_owned(),
                    needs: Needs { exif: false, xmp: true },
                    revision: revision_of(&self.revisions, photo),
                    moves: self.moves.get(&key).copied().unwrap_or(0),
                });
            }
        }
        self.start_badges();
    }

    /// Take this before reading the values that are later given to [`fill`](Self::fill).
    pub fn write_mark(&self) -> u64 {
        self.writes
    }

    /// Takes over values that another reader (the library query) holds for files that are unchanged on disk, so that a
    /// filter or sort reads none of them again. Call it after the [`reset`](Self::reset) of the view that shows them.
    /// A value already known stays. `since` is the [`write_mark`](Self::write_mark) from before the other reader
    /// started: no sidecar value is taken for a photo that was written, renamed or removed after it, so the next
    /// [`request`](Self::request) reads that one from the disk.
    pub fn fill<'a>(
        &mut self,
        since: u64,
        names: LabelNames,
        photos: impl IntoIterator<Item = (&'a str, &'a PhotoMeta)>,
    ) {
        self.names = names;
        for (photo, meta) in photos {
            let outdated =
                self.switched > since || self.written.get(&metadata_key(photo)).is_some_and(|&at| at > since);
            let entry = self.entries.entry(ignore_case_key(photo)).or_default();
            if entry.meta.exif.ready().is_none() {
                entry.meta.exif.clone_from(&meta.exif);
            }
            // Values of an older index lack the texts: the next request reads the file for all of them.
            let complete = meta.xmp.ready().is_none_or(|xmp| xmp.texts != Texts::Unknown);
            if !outdated && complete && entry.meta.xmp.ready().is_none() {
                entry.meta.xmp.clone_from(&meta.xmp);
            }
        }
    }

    fn mark_written(&mut self, key: String) {
        self.writes += 1;
        self.written.insert(key, self.writes);
    }

    /// The label a label text of [`meta`](Self::meta) stands for.
    pub fn label_of(&self, text: &str) -> Option<Label> {
        self.names.label_of(text)
    }

    /// `event` brings label names that differ from the held ones: the label of any photo may show differently.
    pub(crate) fn changes_label_names(&self, event: &IndexEvent) -> bool {
        event.generation == self.generation && event.names.as_ref().is_some_and(|names| *names != self.names)
    }

    /// Apply a worker report. `false` when it belongs to an older folder and was dropped.
    pub fn complete(&mut self, event: IndexEvent) -> bool {
        if event.generation != self.generation {
            return false;
        }
        if let Some(names) = event.names {
            self.names = names;
        }
        let key = ignore_case_key(&event.photo);
        self.badge_asked.remove(&key);
        if event.moves != self.moves.get(&key).copied().unwrap_or(0) {
            return false;
        }
        let entry = self.entries.entry(key).or_default();
        let was_pending = entry.asked.any();
        if let Some(exif) = event.exif {
            entry.meta.exif = Loaded::Ready(exif);
            entry.asked.exif = false;
        }
        let mut read_for_view = false;
        if let Some((revision, xmp)) = event.xmp
            && revision == revision_of(&self.revisions, &event.photo)
        {
            entry.meta.xmp = Loaded::Ready(xmp);
            let queued_by_view = std::mem::take(&mut entry.asked.xmp);
            read_for_view = event.badge && queued_by_view;
        }
        count_pending(&mut self.pending, was_pending, entry.asked.any());
        if read_for_view {
            self.drop_waiting_sidecar(&event.photo);
        }
        true
    }

    /// The badge lane read the sidecar of `photo`: the view's queue need not read it again.
    fn drop_waiting_sidecar(&self, photo: &str) {
        let mut queue = lock(&self.queue);
        let Some(at) = queue.waiting.iter().position(|job| eq_ignore_case(&job.photo, photo)) else {
            return;
        };
        if let Some(job) = queue.waiting.get_mut(at) {
            job.needs.xmp = false;
            if !job.needs.any() {
                queue.waiting.remove(at);
            }
        }
    }

    /// What is known about `photo`, with the changes of this window over what was read.
    pub fn meta(&self, photo: &str) -> PhotoMeta {
        self.meta_cow(photo).into_owned()
    }

    /// [`meta`](Self::meta) without a copy, unless this window changed a field of `photo`.
    pub fn meta_cow(&self, photo: &str) -> Cow<'_, PhotoMeta> {
        // Nothing is laid over an unread sidecar, so an unknown photo is just the default.
        let Some(entry) = self.entries.get(&ignore_case_key(photo)) else {
            return Cow::Owned(PhotoMeta::default());
        };
        if self.changed.is_empty() || entry.meta.xmp.ready().is_none() {
            return Cow::Borrowed(&entry.meta);
        }
        let Some(changed) = self.changed.get(&metadata_key(photo)) else {
            return Cow::Borrowed(&entry.meta);
        };
        let mut meta = entry.meta.clone();
        if let Loaded::Ready(xmp) = &mut meta.xmp {
            if let Some(noted) = &changed.rating {
                xmp.rating = noted.value;
            }
            if let Some(noted) = &changed.flag {
                xmp.flag = noted.value;
            }
            if let Some(label) = &changed.label {
                xmp.label = label.as_ref().map(|label| self.names.text_of(label).to_owned());
            }
        }
        Cow::Owned(meta)
    }

    /// True while a requested value is not reported yet.
    pub fn is_busy(&self) -> bool {
        self.pending > 0
    }

    /// How many photos still wait for a requested value.
    pub fn pending_count(&self) -> usize {
        self.pending
    }

    /// The counter against a scan of all entries; debug builds only, after the rare changes.
    fn debug_check_pending(&self) {
        debug_assert_eq!(
            self.pending,
            self.entries.values().filter(|entry| entry.asked.any()).count()
        );
    }

    /// A rating, flag or label key was accepted for `photo`.
    pub fn note_change(&mut self, photo: &str, change: &XmpChange) {
        self.mark_written(metadata_key(photo));
        // Keywords and texts are not noted: they are read from the file again after the write.
        if matches!(change, XmpChange::Keywords(_) | XmpChange::Text(_)) {
            return;
        }
        let changed = self.changed.entry(metadata_key(photo)).or_default();
        match change {
            XmpChange::Rating(rating) => {
                changed.rating = Some(Noted::waiting(Stars::from_value(i64::from(rating.stars()))));
            }
            XmpChange::Flag(flag) => changed.flag = Some(Noted::waiting(flag_value(*flag))),
            XmpChange::Label(label) => changed.label = Some(label.clone()),
            XmpChange::Keywords(_) | XmpChange::Text(_) => {}
        }
    }

    /// The write of `change` succeeded and nothing newer waits: the noted value stays until the next reset.
    pub fn settle_change(&mut self, photo: &str, change: &XmpChange) {
        self.mark_written(metadata_key(photo));
        let Some(changed) = self.changed.get_mut(&metadata_key(photo)) else {
            return;
        };
        match change {
            XmpChange::Rating(_) => {
                if let Some(noted) = changed.rating.as_mut() {
                    noted.saved = true;
                }
            }
            XmpChange::Flag(_) => {
                if let Some(noted) = changed.flag.as_mut() {
                    noted.saved = true;
                }
            }
            XmpChange::Label(_) | XmpChange::Keywords(_) | XmpChange::Text(_) => {}
        }
    }

    /// The write of `change` is over (it failed, or only the file knows the text it wrote): drop it and forget the
    /// sidecar values, so the next request reads the disk again.
    pub fn forget_change(&mut self, photo: &str, change: &XmpChange) {
        let key = self.drop_noted(photo, change);
        self.outdate_sidecar(&key);
    }

    /// [`forget_change`](Self::forget_change) for many photos, in one pass over what is held.
    pub fn forget_changes(&mut self, changes: &[(String, XmpChange)]) {
        let keys: HashSet<String> = changes
            .iter()
            .map(|(photo, change)| self.drop_noted(photo, change))
            .collect();
        self.outdate_sidecars(&keys);
    }

    /// Drops the noted value of `change` and returns the key of `photo`.
    fn drop_noted(&mut self, photo: &str, change: &XmpChange) -> String {
        let key = metadata_key(photo);
        self.mark_written(key.clone());
        if let Some(changed) = self.changed.get_mut(&key) {
            match change {
                XmpChange::Rating(_) => changed.rating = None,
                XmpChange::Flag(_) => changed.flag = None,
                XmpChange::Label(_) => changed.label = None,
                XmpChange::Keywords(_) | XmpChange::Text(_) => {}
            }
        }
        key
    }

    /// Rust-only (R7b): whether a JPEG without a sidecar shows the XMP inside itself. A change forgets every sidecar
    /// value, also those still on their way.
    pub fn set_embedded(&mut self, on: bool) {
        if self.embedded.swap(on, Ordering::SeqCst) == on {
            return;
        }
        self.writes += 1;
        self.switched = self.writes;
        // A badge read has no entry before its report.
        let keys: HashSet<String> = self
            .entries
            .keys()
            .chain(&self.badge_asked)
            .map(|path| metadata_key(path))
            .collect();
        for key in &keys {
            *self.revisions.entry(key.clone()).or_default() += 1;
        }
        let mut waiting = HashSet::new();
        {
            let mut queue = lock(&self.queue);
            for job in &mut queue.waiting {
                if job.needs.xmp {
                    job.revision = revision_of(&self.revisions, &job.photo);
                    waiting.insert(ignore_case_key(&job.photo));
                }
            }
            // A badge read that runs now reports the old way and is dropped: it may be asked for again.
            self.badge_asked.clear();
            for job in &mut queue.badges {
                job.revision = revision_of(&self.revisions, &job.photo);
                self.badge_asked.insert(ignore_case_key(&job.photo));
            }
        }
        for (path, entry) in &mut self.entries {
            entry.meta.xmp = Loaded::Pending;
            let was_pending = entry.asked.any();
            entry.asked.xmp = waiting.contains(path);
            count_pending(&mut self.pending, was_pending, entry.asked.any());
        }
        self.debug_check_pending();
    }

    /// Forget the sidecar values of `key`, also those the worker still holds or reports.
    fn outdate_sidecar(&mut self, key: &str) {
        self.outdate_sidecars(&HashSet::from([key.to_owned()]));
    }

    fn outdate_sidecars(&mut self, keys: &HashSet<String>) {
        for key in keys {
            *self.revisions.entry(key.clone()).or_default() += 1;
        }
        // A photo that still waits is read after the write, so its report counts; one already read is asked again.
        let mut waiting = HashSet::new();
        for job in &mut lock(&self.queue).waiting {
            if job.needs.xmp && keys.contains(&metadata_key(&job.photo)) {
                job.revision = revision_of(&self.revisions, &job.photo);
                waiting.insert(ignore_case_key(&job.photo));
            }
        }
        for key in keys {
            // Only the key itself and `<key>.<extension>` can have it.
            for prefix in [key.clone(), format!("{key}.")] {
                let exact = prefix.len() == key.len();
                let held = self.entries.range_mut(prefix.clone()..).take_while(|(path, _)| {
                    if exact {
                        **path == prefix
                    } else {
                        path.starts_with(&prefix)
                    }
                });
                for (path, entry) in held {
                    self.examined += 1;
                    if metadata_key(path) == *key {
                        entry.meta.xmp = Loaded::Pending;
                        let was_pending = entry.asked.any();
                        entry.asked.xmp = waiting.contains(path);
                        count_pending(&mut self.pending, was_pending, entry.asked.any());
                    }
                }
            }
        }
        self.debug_check_pending();
    }

    /// How many entries were looked at to outdate sidecar values since the index was made.
    pub fn entries_examined(&self) -> u64 {
        self.examined
    }

    /// Files were renamed: the changes of this window follow their sidecar, and what was read under the old and the new
    /// names is forgotten, so the next request reads it again.
    pub fn retarget(&mut self, renames: &PathKeyMap) {
        let paths: HashSet<String> = renames
            .iter()
            .flat_map(|(old, new)| [ignore_case_key(old), ignore_case_key(new)])
            .collect();
        self.forget_paths(&paths);
        // The other photos of a base name read the sidecar that moved.
        let sidecars: HashSet<String> = renames
            .iter()
            .flat_map(|(old, new)| [metadata_key(old), metadata_key(new)])
            .collect();
        for key in &sidecars {
            self.mark_written(key.clone());
            self.outdate_sidecar(key);
        }
        for (old, new) in renames.iter() {
            // As in the write queue: a JPEG renamed alone leaves the sidecar with its RAW.
            if extension_in(JPEG_EXTENSIONS, get_extension(old)) {
                continue;
            }
            if let Some(changed) = self.changed.remove(&metadata_key(old)) {
                self.changed.insert(metadata_key(new), changed);
            }
        }
    }

    /// `photo` was deleted or moved out of its folder: forget what was read under its name, also what is still on its
    /// way. `keep_changes`: a write for its base name still waits, so what this window noted stays until it is over.
    pub fn forget_removed(&mut self, photo: &str, keep_changes: bool) {
        self.forget_paths(&HashSet::from([ignore_case_key(photo)]));
        let key = metadata_key(photo);
        if !keep_changes {
            self.changed.remove(&key);
        }
        self.mark_written(key.clone());
        self.outdate_sidecar(&key);
    }

    /// The files at `paths` (`ignore_case_key`) are not the ones read or asked about any more.
    fn forget_paths(&mut self, paths: &HashSet<String>) {
        for path in paths {
            *self.moves.entry(path.clone()).or_default() += 1;
            if let Some(entry) = self.entries.remove(path) {
                count_pending(&mut self.pending, entry.asked.any(), false);
            }
            self.badge_asked.remove(path);
        }
        {
            let mut queue = lock(&self.queue);
            queue
                .waiting
                .retain(|job| !paths.contains(&ignore_case_key(&job.photo)));
            queue.badges.retain(|job| !paths.contains(&ignore_case_key(&job.photo)));
        }
        self.debug_check_pending();
    }

    /// Submit a drain job when something waits and none is running.
    fn start(&self) {
        {
            let mut queue = lock(&self.queue);
            if queue.draining || queue.waiting.is_empty() {
                return;
            }
            queue.draining = true;
        }
        let worker = self.worker();
        self.runner.run("metadata-index", Box::new(move || worker.drain()));
    }

    /// As [`start`](Self::start), for the badge lane.
    fn start_badges(&self) {
        {
            let mut queue = lock(&self.queue);
            if queue.badges_draining || queue.badges.is_empty() {
                return;
            }
            queue.badges_draining = true;
        }
        let worker = self.worker();
        self.runner
            .run("metadata-badges", Box::new(move || worker.drain_badges()));
    }

    fn worker(&self) -> Worker {
        Worker {
            generation: self.generation,
            cancel: self.cancel.clone(),
            queue: Arc::clone(&self.queue),
            source: Arc::clone(&self.source),
            gate: Arc::clone(&self.gate),
            report: Arc::clone(&self.report),
            embedded: Arc::clone(&self.embedded),
        }
    }
}

struct Worker {
    generation: u64,
    cancel: CancelToken,
    queue: Arc<Mutex<Queue>>,
    source: Arc<dyn MetadataSource>,
    gate: Arc<dyn PreloadGate>,
    report: Report,
    embedded: Arc<AtomicBool>,
}

impl Worker {
    /// A JPEG while the JPEG switch is on: its values may be inside itself, so no other photo shares them.
    fn reads_itself(&self, photo: &str) -> bool {
        self.embedded.load(Ordering::SeqCst) && extension_in(JPEG_EXTENSIONS, get_extension(photo))
    }

    /// The badge lane: one gate slice per photo at most, so the badges arrive under a preload that never rests.
    fn drain_badges(&self) {
        let mut names: Option<LabelNames> = None;
        loop {
            if !self.cancel.is_canceled() {
                // Whether it became idle does not matter: the read goes on after the slice.
                self.gate.wait_idle(GATE_SLICE);
            }
            let next = {
                let mut queue = lock(&self.queue);
                let next = if self.cancel.is_canceled() {
                    None
                } else {
                    queue.badges.pop_front()
                };
                if next.is_none() {
                    queue.badges_draining = false;
                }
                next
            };
            let Some(Job {
                photo, revision, moves, ..
            }) = next
            else {
                return;
            };
            let had_names = names.is_some();
            let loaded =
                names.get_or_insert_with(|| catch_job(|| self.source.label_names(), |_| LabelNames::default()));
            let xmp = if self.reads_itself(&photo) {
                catch_job(|| self.source.xmp_embedded(&photo, loaded), |_| XmpMeta::default())
            } else {
                catch_job(|| self.source.xmp(&photo, loaded), |_| XmpMeta::default())
            };
            if self.cancel.is_canceled() {
                continue;
            }
            (self.report)(IndexEvent {
                generation: self.generation,
                photo,
                exif: None,
                xmp: Some((revision, xmp)),
                moves,
                names: names.clone().filter(|_| !had_names),
                badge: true,
            });
        }
    }

    /// Read until nothing waits or the folder is over.
    fn drain(&self) {
        // The sidecars read by this run: a RAW and its JPEG share one.
        let mut sidecars: HashMap<String, (u64, XmpMeta)> = HashMap::new();
        let mut names: Option<LabelNames> = None;
        loop {
            while !self.cancel.is_canceled() && !self.gate.wait_idle(GATE_SLICE) {}
            let next = {
                let mut queue = lock(&self.queue);
                let next = if self.cancel.is_canceled() {
                    None
                } else {
                    queue.waiting.pop_front()
                };
                if let Some(job) = next.as_ref().filter(|job| job.needs.xmp) {
                    // This read serves the badge too.
                    queue.badges.retain(|badge| !eq_ignore_case(&badge.photo, &job.photo));
                }
                if next.is_none() {
                    queue.draining = false;
                }
                next
            };
            let Some(Job {
                photo,
                needs,
                revision,
                moves,
            }) = next
            else {
                return;
            };
            let had_names = names.is_some();
            let exif = needs.exif.then(|| catch_job(|| self.source.exif(&photo), |_| None));
            let xmp = needs.xmp.then(|| {
                if self.reads_itself(&photo) {
                    let names =
                        names.get_or_insert_with(|| catch_job(|| self.source.label_names(), |_| LabelNames::default()));
                    let xmp = catch_job(|| self.source.xmp_embedded(&photo, names), |_| XmpMeta::default());
                    return (revision, xmp);
                }
                let key = metadata_key(&photo);
                if let Some((read_at, xmp)) = sidecars.get(&key)
                    && *read_at == revision
                {
                    return (revision, xmp.clone());
                }
                let names =
                    names.get_or_insert_with(|| catch_job(|| self.source.label_names(), |_| LabelNames::default()));
                let xmp = catch_job(|| self.source.xmp(&photo, names), |_| XmpMeta::default());
                sidecars.insert(key, (revision, xmp.clone()));
                (revision, xmp)
            });
            if self.cancel.is_canceled() {
                continue;
            }
            (self.report)(IndexEvent {
                generation: self.generation,
                photo,
                exif,
                xmp,
                moves,
                names: names.clone().filter(|_| !had_names),
                badge: false,
            });
        }
    }
}
