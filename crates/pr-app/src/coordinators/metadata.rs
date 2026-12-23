//! Rating, flag and label writes. Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R5a).
//!
//! The view model fixes the target photo at the key press and hands the change to this coordinator, which never reads or
//! writes a file on the UI thread:
//!
//! - writes have their own queue, not the `FileActionGate`: one waiting value per photo and field, the last key wins;
//! - one worker writes them one after another, and goes on whatever the user opens meanwhile;
//! - a file action first waits for the writes of its photo's base name ([`MetadataCoordinator::has_writes_for`]) and
//!   then holds them back ([`MetadataCoordinator::hold_for`]), so a write accepted during the action runs after it and,
//!   after a rename, under the new name ([`MetadataCoordinator::retarget`]);
//! - [`MetadataCoordinator::value`] is what the last keys asked for over what is known to be saved, so a failed write
//!   falls back to the saved value by itself.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pr_core::abstractions::{FileSystem, UiAction};
use pr_core::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::metadata::{
    LabelNames, SidecarError, SidecarWriter, TargetRefusal, XmpChange, XmpMetadata, metadata_key, sidecar_target,
};
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::{eq_ignore_case, ignore_case_key};

use crate::coordinators::zoom_detail::{BackgroundRunner, catch_job};
use crate::localization::feature_texts::{FeatureText, ValueText, text_for};

/// Why a change was not saved.
#[derive(Debug)]
pub enum MetadataFailure {
    /// The photo gets no sidecar.
    Refused(TargetRefusal),
    Sidecar(SidecarError),
    /// The folder of the photo could not be listed.
    Folder(io::Error),
    Panicked(String),
}

/// Saves one change of one photo. Called on the worker thread only.
pub trait MetadataWriter: Send + Sync {
    fn write(&self, photo: &str, change: &XmpChange) -> Result<(), MetadataFailure>;
}

/// The production [`MetadataWriter`]: the sidecar rules of `pr_core::metadata` over the safe writer.
pub struct SidecarMetadataWriter {
    file_system: Arc<dyn FileSystem>,
    writer: SidecarWriter,
    label_names: Box<dyn Fn() -> LabelNames + Send + Sync>,
}

impl SidecarMetadataWriter {
    /// `label_names` is asked at every write, on the worker thread.
    pub fn new(
        file_system: Arc<dyn FileSystem>,
        writer: SidecarWriter,
        label_names: Box<dyn Fn() -> LabelNames + Send + Sync>,
    ) -> Self {
        Self {
            file_system,
            writer,
            label_names,
        }
    }
}

impl fmt::Debug for SidecarMetadataWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SidecarMetadataWriter").finish_non_exhaustive()
    }
}

impl MetadataWriter for SidecarMetadataWriter {
    fn write(&self, photo: &str, change: &XmpChange) -> Result<(), MetadataFailure> {
        let target = sidecar_target(self.file_system.as_ref(), photo)
            .map_err(MetadataFailure::Folder)?
            .map_err(MetadataFailure::Refused)?;
        self.writer
            .write(&target.image, &target.sidecar, change, &(self.label_names)())
            .map(|_| ())
            .map_err(MetadataFailure::Sidecar)
    }
}

/// What the worker reports after one write.
#[derive(Debug)]
pub struct MetadataEvent {
    seq: u64,
    photo: String,
    change: XmpChange,
    result: Result<(), MetadataFailure>,
}

impl MetadataEvent {
    /// The photo and change of a label that was written: its text in the file is the writer's choice.
    pub fn written_label(&self) -> Option<(String, XmpChange)> {
        let written = self.result.is_ok() && matches!(self.change, XmpChange::Label(_));
        written.then(|| (self.photo.clone(), self.change.clone()))
    }
}

/// A change that was not saved and that nothing newer replaces: what to tell the user.
#[derive(Debug)]
pub struct NotSaved {
    pub photo: String,
    pub change: XmpChange,
    pub failure: MetadataFailure,
}

impl NotSaved {
    /// The status line, in the language of `language_code`.
    pub fn message(&self, language_code: &str) -> String {
        let detail;
        let kept;
        let reason = match &self.failure {
            MetadataFailure::Refused(TargetRefusal::LoneJpeg) => FeatureText::LoneJpeg,
            MetadataFailure::Refused(TargetRefusal::ReadOnlyFormat) => FeatureText::ReadOnlyFormat,
            MetadataFailure::Refused(TargetRefusal::SidecarOfAnotherImage) => FeatureText::SidecarOfAnotherImage,
            MetadataFailure::Sidecar(SidecarError::ImageMissing) => FeatureText::PhotoMissing,
            MetadataFailure::Sidecar(SidecarError::ReadOnly) => FeatureText::ReadOnlySidecar,
            MetadataFailure::Sidecar(SidecarError::Ambiguous) => FeatureText::AmbiguousSidecar,
            MetadataFailure::Sidecar(SidecarError::Changed) => FeatureText::SidecarBusy,
            MetadataFailure::Sidecar(SidecarError::Xmp(error)) => {
                detail = error.to_string();
                FeatureText::BadSidecar { detail: &detail }
            }
            MetadataFailure::Sidecar(SidecarError::Backup(error)) => {
                detail = error.to_string();
                FeatureText::NoBackup { detail: &detail }
            }
            MetadataFailure::Sidecar(SidecarError::Stranded { error, kept: path }) => {
                detail = error.to_string();
                kept = path.display().to_string();
                FeatureText::Stranded {
                    kept: &kept,
                    detail: &detail,
                }
            }
            MetadataFailure::Sidecar(error @ (SidecarError::NotASidecar | SidecarError::Io(_))) => {
                detail = error.to_string();
                FeatureText::Failed { detail: &detail }
            }
            MetadataFailure::Folder(error) => {
                detail = error.to_string();
                FeatureText::Failed { detail: &detail }
            }
            MetadataFailure::Panicked(text) => FeatureText::Failed { detail: text },
        };
        let reason = text_for(language_code, reason);
        text_for(
            language_code,
            FeatureText::NotSaved {
                value: field(&self.change),
                file: get_file_name(&self.photo),
                reason: &reason,
            },
        )
    }
}

fn field(change: &XmpChange) -> ValueText {
    match change {
        XmpChange::Rating(_) => ValueText::Rating,
        XmpChange::Flag(_) => ValueText::Flag,
        XmpChange::Label(_) => ValueText::Label,
    }
}

fn apply(values: &mut XmpMetadata, change: &XmpChange) {
    match change {
        XmpChange::Rating(rating) => values.rating = Some(*rating),
        XmpChange::Flag(flag) => values.flag = Some(*flag),
        XmpChange::Label(label) => values.label = label.clone(),
    }
}

/// Folder and base name: the photos a file action moves or renames together, and the owners of `<base>.xmp`.
fn base_key(photo: &str) -> String {
    ignore_case_key(&photo[..photo.len() - get_extension(photo).len()])
}

#[derive(Debug, Clone)]
struct Change {
    seq: u64,
    photo: String,
    change: XmpChange,
}

impl Change {
    fn same_slot(&self, photo: &str, change: &XmpChange) -> bool {
        field(&self.change) == field(change) && eq_ignore_case(&self.photo, photo)
    }
}

/// Which waiting writes must not start now.
#[derive(Debug, Default)]
enum Hold {
    #[default]
    Nothing,
    BaseName(String),
    All,
}

/// Shared with the worker.
#[derive(Debug, Default)]
struct Queue {
    waiting: VecDeque<Change>,
    hold: Hold,
    /// A drain job is submitted and has not decided to end.
    draining: bool,
}

impl Queue {
    fn next_runnable(&self) -> Option<usize> {
        self.waiting.iter().position(|change| match &self.hold {
            Hold::Nothing => true,
            Hold::BaseName(key) => base_key(&change.photo) != *key,
            Hold::All => false,
        })
    }
}

fn lock(queue: &Mutex<Queue>) -> MutexGuard<'_, Queue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

type Report = Arc<dyn Fn(MetadataEvent) + Send + Sync>;

/// The write queue of one window and the values it knows. Owned by the UI thread.
pub struct MetadataCoordinator {
    writer: Arc<dyn MetadataWriter>,
    runner: Arc<dyn BackgroundRunner>,
    report: Report,
    queue: Arc<Mutex<Queue>>,
    next_seq: u64,
    /// Accepted, not reported back and not replaced by a newer key, in key order.
    unsaved: Vec<Change>,
    /// What this window saved, by `metadata_key`.
    saved: HashMap<String, XmpMetadata>,
    /// Waiters of a window close (registered through a shared borrow).
    idle_waiters: Mutex<Vec<UiAction>>,
}

impl fmt::Debug for MetadataCoordinator {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("MetadataCoordinator")
            .field("unsaved", &self.unsaved.len())
            .finish_non_exhaustive()
    }
}

impl MetadataCoordinator {
    /// `report` is called on the worker thread; it must hand the event to [`MetadataCoordinator::complete`] on the UI thread.
    pub fn new(
        writer: Arc<dyn MetadataWriter>,
        runner: Arc<dyn BackgroundRunner>,
        report: impl Fn(MetadataEvent) + Send + Sync + 'static,
    ) -> Self {
        Self {
            writer,
            runner,
            report: Arc::new(report),
            queue: Arc::new(Mutex::new(Queue::default())),
            next_seq: 0,
            unsaved: Vec::new(),
            saved: HashMap::new(),
            idle_waiters: Mutex::new(Vec::new()),
        }
    }

    /// Accept one change of `photo`. A waiting change of the same photo and field is replaced.
    pub fn submit(&mut self, photo: &str, change: XmpChange) {
        self.next_seq = self.next_seq.wrapping_add(1);
        let accepted = Change {
            seq: self.next_seq,
            photo: photo.to_owned(),
            change,
        };
        self.unsaved
            .retain(|other| !other.same_slot(&accepted.photo, &accepted.change));
        self.unsaved.push(accepted.clone());
        {
            let mut queue = lock(&self.queue);
            queue
                .waiting
                .retain(|other| !other.same_slot(&accepted.photo, &accepted.change));
            queue.waiting.push_back(accepted);
        }
        self.start();
    }

    /// Apply a worker report. `Some` when the user must be told.
    pub fn complete(&mut self, event: MetadataEvent) -> Option<NotSaved> {
        let MetadataEvent {
            seq,
            photo,
            change,
            result,
        } = event;
        self.unsaved.retain(|other| other.seq != seq);
        match result {
            Ok(()) => {
                apply(self.saved.entry(metadata_key(&photo)).or_default(), &change);
                None
            }
            Err(failure) => (!self.unsaved.iter().any(|other| other.same_slot(&photo, &change))).then_some(NotSaved {
                photo,
                change,
                failure,
            }),
        }
    }

    /// The values to show for `photo`: the saved ones, under what the keys asked for since.
    pub fn value(&self, photo: &str) -> XmpMetadata {
        let key = metadata_key(photo);
        let mut values = self.saved.get(&key).cloned().unwrap_or_default();
        for change in self.unsaved.iter().filter(|change| metadata_key(&change.photo) == key) {
            apply(&mut values, &change.change);
        }
        values
    }

    /// True while an accepted change is not reported back.
    pub fn is_busy(&self) -> bool {
        !self.unsaved.is_empty()
    }

    /// True while a change of the same field and sidecar as `change` of `photo` is not reported back.
    pub fn has_newer_write(&self, photo: &str, change: &XmpChange) -> bool {
        let key = metadata_key(photo);
        self.unsaved
            .iter()
            .any(|other| field(&other.change) == field(change) && metadata_key(&other.photo) == key)
    }

    /// True while a change of `photo`, or of a file with the same base name, is not reported back.
    pub fn has_writes_for(&self, photo: &str) -> bool {
        let key = base_key(photo);
        self.unsaved.iter().any(|change| base_key(&change.photo) == key)
    }

    /// Do not start writes for the base name of `photo` until [`release`](Self::release).
    pub fn hold_for(&mut self, photo: &str) {
        lock(&self.queue).hold = Hold::BaseName(base_key(photo));
    }

    /// Do not start any write until [`release`](Self::release).
    pub fn hold_all(&mut self) {
        lock(&self.queue).hold = Hold::All;
    }

    /// Let the held writes run.
    pub fn release(&mut self) {
        lock(&self.queue).hold = Hold::Nothing;
        self.start();
    }

    /// Files were renamed: waiting changes and known values follow them.
    pub fn retarget(&mut self, renames: &PathKeyMap) {
        let renamed = |change: &mut Change| {
            if let Some(path) = renames.get(&change.photo) {
                change.photo.clone_from(path);
            }
        };
        self.unsaved.iter_mut().for_each(renamed);
        lock(&self.queue).waiting.iter_mut().for_each(renamed);
        for (old, new) in renames.iter() {
            // The known values are the sidecar's, which moves with its RAW: a JPEG renamed alone leaves them there.
            if extension_in(JPEG_EXTENSIONS, get_extension(old)) {
                continue;
            }
            if let Some(values) = self.saved.remove(&metadata_key(old)) {
                self.saved.insert(metadata_key(new), values);
            }
        }
    }

    /// Keep `waiter` until nothing is left to write ([`take_idle_waiters`](Self::take_idle_waiters)).
    pub fn add_idle_waiter(&self, waiter: UiAction) {
        self.idle_waiters
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(waiter);
    }

    /// The waiters to run now: empty while anything is left to write.
    pub fn take_idle_waiters(&mut self) -> Vec<UiAction> {
        if self.is_busy() {
            return Vec::new();
        }
        std::mem::take(self.idle_waiters.get_mut().unwrap_or_else(PoisonError::into_inner))
    }

    /// Submit a drain job when there is a runnable write and none is running.
    fn start(&self) {
        {
            let mut queue = lock(&self.queue);
            if queue.draining || queue.next_runnable().is_none() {
                return;
            }
            queue.draining = true;
        }
        let queue = Arc::clone(&self.queue);
        let writer = Arc::clone(&self.writer);
        let report = Arc::clone(&self.report);
        self.runner.run(
            "metadata-write",
            Box::new(move || drain(&queue, writer.as_ref(), report.as_ref())),
        );
    }
}

/// The worker: write until nothing is runnable.
fn drain(queue: &Mutex<Queue>, writer: &dyn MetadataWriter, report: &(dyn Fn(MetadataEvent) + Send + Sync)) {
    loop {
        let next = {
            let mut queue = lock(queue);
            let next = queue.next_runnable().and_then(|index| queue.waiting.remove(index));
            if next.is_none() {
                queue.draining = false;
            }
            next
        };
        let Some(Change { seq, photo, change }) = next else {
            return;
        };
        let result = catch_job(
            || writer.write(&photo, &change),
            |text| Err(MetadataFailure::Panicked(text)),
        );
        report(MetadataEvent {
            seq,
            photo,
            change,
            result,
        });
    }
}
