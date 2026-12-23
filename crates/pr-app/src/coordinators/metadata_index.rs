//! The one background index of EXIF and XMP values of the open folder. Rust-only, no C# counterpart
//! (`docs/LIGHTROOM-PLAN.md`, L4; ADR-D-2026-12-22 "One metadata index").
//!
//! - nothing is read until [`MetadataIndex::request`] asks, and only for what is not known yet;
//! - one worker reads one photo after another, waiting while the preload is busy ([`PreloadGate`]);
//! - [`MetadataIndex::reset`] (folder change) cancels the worker and drops what it still reports;
//! - a rating, flag or label noted by [`MetadataIndex::note_change`] wins over any scan, whenever the scan read;
//! - [`PhotoMetadataSource`] takes the EXIF from the decode or the cached bytes when they have it, else opens the
//!   photo once, and reads a sidecar once for the photos that share it.
//!
//! The view model owns the index on the UI thread and hands the worker's [`IndexEvent`] back to
//! [`MetadataIndex::complete`] (plan PR L5).

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use pr_core::abstractions::{FileSystem, SourceReadPriority};
use pr_core::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension, is_raw_path};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::meta::{ExifMeta, FlagValue, Loaded, PhotoMeta, Stars, XmpMeta};
use pr_core::metadata::{Flag, LabelNames, XmpChange, XmpMetadata, metadata_key, read_photo_xmp};
use pr_core::sync::CancelToken;
use pr_core::text::ignore_case_key;
use pr_imaging::exif_summary::ExifSummary;
use pr_imaging::metadata_reader::{ExifRead, ExifReader};
use pr_imaging::preload::scheduler::PreloadScheduler;

use crate::coordinators::zoom_detail::{BackgroundRunner, catch_job};
use crate::viewmodels::format::exif::camera_text;

/// How long one wait for the preload lasts before the worker looks at its cancel token again.
const GATE_SLICE: Duration = Duration::from_millis(100);

/// Reads the values of one photo. Called on the worker thread only.
pub trait MetadataSource: Send + Sync {
    /// `None` when the file has no usable EXIF or could not be read.
    fn exif(&self, photo: &str) -> Option<ExifMeta>;
    /// Nothing set when the photo has no sidecar or it cannot be read.
    fn xmp(&self, photo: &str) -> XmpMeta;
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

/// What a decode or the cached bytes already say about the EXIF, without opening the photo. `None`: they cannot tell.
pub type CachedExif = Box<dyn Fn(&str) -> Option<ExifRead> + Send + Sync>;

/// The label names of the other program, asked at every sidecar read.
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

/// The production [`MetadataSource`].
pub struct PhotoMetadataSource {
    file_system: Arc<dyn FileSystem>,
    label_names: LabelNamesFn,
    cached: CachedExif,
    readers: ExifReaders,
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
        }
    }
}

impl MetadataSource for PhotoMetadataSource {
    fn exif(&self, photo: &str) -> Option<ExifMeta> {
        if let Some(known @ (ExifRead::Found(_) | ExifRead::Absent)) = (self.cached)(photo) {
            return known.summary().map(exif_meta);
        }
        let reader = if extension_in(JPEG_EXTENSIONS, get_extension(photo)) {
            &self.readers.jpeg
        } else if is_raw_path(photo) {
            &self.readers.raw
        } else {
            &self.readers.other
        };
        reader
            .read_exif(photo, SourceReadPriority::Preload)
            .summary()
            .map(exif_meta)
    }

    fn xmp(&self, photo: &str) -> XmpMeta {
        let names = (self.label_names)();
        // A folder or sidecar that cannot be read shows as unrated: the file is left as it is.
        let values = read_photo_xmp(self.file_system.as_ref(), photo, &names).unwrap_or_default();
        xmp_meta(&values, &names)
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
    xmp: Option<XmpMeta>,
}

#[derive(Debug)]
struct Job {
    photo: String,
    needs: Needs,
}

/// Shared with the worker of one folder generation.
#[derive(Debug, Default)]
struct Queue {
    waiting: VecDeque<Job>,
    /// A drain job is submitted and has not decided to end.
    draining: bool,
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

/// The fields this window changed, newer than anything a scan can report.
#[derive(Debug, Default)]
struct Changed {
    rating: Option<Stars>,
    flag: Option<FlagValue>,
    /// `Some(None)`: the label was removed.
    label: Option<Option<String>>,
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
    /// By the path, OrdinalIgnoreCase.
    entries: HashMap<String, Entry>,
    /// By `metadata_key`, so a RAW and its JPEG share it. Kept across folders, like the values the write queue knows.
    changed: HashMap<String, Changed>,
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
            entries: HashMap::new(),
            changed: HashMap::new(),
        }
    }

    /// Another folder (or a reload): stop reading and forget what was read.
    pub fn reset(&mut self) {
        self.cancel.cancel();
        self.cancel = CancelToken::new();
        self.generation = self.generation.wrapping_add(1);
        self.queue = Arc::new(Mutex::new(Queue::default()));
        self.entries.clear();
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
                entry.asked.exif |= wanted.exif;
                entry.asked.xmp |= wanted.xmp;
                if let Some(job) = waiting.get(&key).and_then(|&index| queue.waiting.get_mut(index)) {
                    job.needs.exif |= wanted.exif;
                    job.needs.xmp |= wanted.xmp;
                } else {
                    waiting.insert(key, queue.waiting.len());
                    queue.waiting.push_back(Job {
                        photo: photo.to_owned(),
                        needs: wanted,
                    });
                }
            }
        }
        self.start();
    }

    /// Apply a worker report. `false` when it belongs to an older folder and was dropped.
    pub fn complete(&mut self, event: IndexEvent) -> bool {
        if event.generation != self.generation {
            return false;
        }
        let entry = self.entries.entry(ignore_case_key(&event.photo)).or_default();
        if let Some(exif) = event.exif {
            entry.meta.exif = Loaded::Ready(exif);
            entry.asked.exif = false;
        }
        if let Some(xmp) = event.xmp {
            entry.meta.xmp = Loaded::Ready(xmp);
            entry.asked.xmp = false;
        }
        true
    }

    /// What is known about `photo`, with the changes of this window over what was read.
    pub fn meta(&self, photo: &str) -> PhotoMeta {
        let mut meta = self
            .entries
            .get(&ignore_case_key(photo))
            .map(|entry| entry.meta.clone())
            .unwrap_or_default();
        if let (Loaded::Ready(xmp), Some(changed)) = (&mut meta.xmp, self.changed.get(&metadata_key(photo))) {
            if let Some(rating) = changed.rating {
                xmp.rating = rating;
            }
            if let Some(flag) = changed.flag {
                xmp.flag = flag;
            }
            if let Some(label) = &changed.label {
                xmp.label.clone_from(label);
            }
        }
        meta
    }

    /// True while a requested value is not reported yet.
    pub fn is_busy(&self) -> bool {
        self.entries.values().any(|entry| entry.asked.any())
    }

    /// A rating, flag or label key was accepted for `photo`.
    pub fn note_change(&mut self, photo: &str, change: &XmpChange, names: &LabelNames) {
        let changed = self.changed.entry(metadata_key(photo)).or_default();
        match change {
            XmpChange::Rating(rating) => changed.rating = Some(Stars::from_value(i64::from(rating.stars()))),
            XmpChange::Flag(flag) => changed.flag = Some(flag_value(*flag)),
            XmpChange::Label(label) => {
                changed.label = Some(label.as_ref().map(|label| names.text_of(label).to_owned()));
            }
        }
    }

    /// The write of `change` failed: drop it and forget the sidecar values, so the next request reads the disk again.
    pub fn forget_change(&mut self, photo: &str, change: &XmpChange) {
        let key = metadata_key(photo);
        if let Some(changed) = self.changed.get_mut(&key) {
            match change {
                XmpChange::Rating(_) => changed.rating = None,
                XmpChange::Flag(_) => changed.flag = None,
                XmpChange::Label(_) => changed.label = None,
            }
        }
        for (path, entry) in &mut self.entries {
            if metadata_key(path) == key {
                entry.meta.xmp = Loaded::Pending;
            }
        }
    }

    /// Files were renamed: the changes of this window follow their sidecar.
    pub fn retarget(&mut self, renames: &PathKeyMap) {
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

    /// Submit a drain job when something waits and none is running.
    fn start(&self) {
        {
            let mut queue = lock(&self.queue);
            if queue.draining || queue.waiting.is_empty() {
                return;
            }
            queue.draining = true;
        }
        let worker = Worker {
            generation: self.generation,
            cancel: self.cancel.clone(),
            queue: Arc::clone(&self.queue),
            source: Arc::clone(&self.source),
            gate: Arc::clone(&self.gate),
            report: Arc::clone(&self.report),
        };
        self.runner.run("metadata-index", Box::new(move || worker.drain()));
    }
}

struct Worker {
    generation: u64,
    cancel: CancelToken,
    queue: Arc<Mutex<Queue>>,
    source: Arc<dyn MetadataSource>,
    gate: Arc<dyn PreloadGate>,
    report: Report,
}

impl Worker {
    /// Read until nothing waits or the folder is over.
    fn drain(&self) {
        // The sidecars read by this run: a RAW and its JPEG share one.
        let mut sidecars: HashMap<String, XmpMeta> = HashMap::new();
        loop {
            while !self.cancel.is_canceled() && !self.gate.wait_idle(GATE_SLICE) {}
            let next = {
                let mut queue = lock(&self.queue);
                let next = if self.cancel.is_canceled() {
                    None
                } else {
                    queue.waiting.pop_front()
                };
                if next.is_none() {
                    queue.draining = false;
                }
                next
            };
            let Some(Job { photo, needs }) = next else {
                return;
            };
            let exif = needs.exif.then(|| catch_job(|| self.source.exif(&photo), |_| None));
            let xmp = needs.xmp.then(|| {
                sidecars
                    .entry(metadata_key(&photo))
                    .or_insert_with(|| catch_job(|| self.source.xmp(&photo), |_| XmpMeta::default()))
                    .clone()
            });
            if self.cancel.is_canceled() {
                continue;
            }
            (self.report)(IndexEvent {
                generation: self.generation,
                photo,
                exif,
                xmp,
            });
        }
    }
}
