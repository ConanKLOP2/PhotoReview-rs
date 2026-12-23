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
//!   falls back to the saved value by itself;
//! - the sidecar of the photo on screen is read by the same worker (R5b, [`MetadataCoordinator::request_read`]): only the
//!   newest request waits, writes go first, and a hold stops it like a write, so an answer never replaces a newer value;
//! - the newest write that changed a file can be undone once ([`MetadataCoordinator::take_undo`], R6): an ordinary
//!   queued write that is made only while the file still holds what that write left there; one that fails and may
//!   succeed later is offered once more. Memory only, no journal.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pr_core::abstractions::{Clock, FileReplacer, FileSystem, UiAction};
use pr_core::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::metadata::{
    BackupStore, LabelNames, Replaced, SidecarError, SidecarWriter, TargetRefusal, XmpChange, XmpMetadata,
    metadata_key, read, read_photo_sidecar, sidecar_target,
};
use pr_core::settings::metadata_settings::{MetadataSettings, MetadataSettingsFile};
use pr_core::text::dotnet_path::get_file_name;
use pr_core::text::{eq_ignore_case, ignore_case_key};

use crate::coordinators::zoom_detail::{BackgroundRunner, catch_job};
use crate::localization::feature_texts::{FeatureText, ValueText, text_for};

/// Why a change was not saved.
#[derive(Debug)]
pub enum MetadataFailure {
    /// The photo gets no sidecar.
    Refused(TargetRefusal),
    /// `metadata-settings.json` cannot be read, is damaged or is newer: its label names and backup limit are unknown.
    SettingsNotUnderstood,
    /// `metadata-settings.json` says rating is off, and this window did not switch it off itself.
    SwitchedOff,
    Sidecar(SidecarError),
    /// The folder of the photo could not be listed.
    Folder(io::Error),
    Panicked(String),
}

/// Saves one change of one photo. Called on the worker thread only.
pub trait MetadataWriter: Send + Sync {
    /// Returns what was replaced. With `expected` (an undo: the `written` of [`Replaced::Value`]), nothing is changed
    /// unless the field still holds what writing `expected` left there ([`SidecarError::NotExpected`]).
    fn write(&self, photo: &str, change: &XmpChange, expected: Option<&XmpChange>)
    -> Result<Replaced, MetadataFailure>;

    /// What the sidecar of `photo` says now; empty for a photo without one or with one the parser refuses, `None` when
    /// it cannot be read just now (the values already known then stay).
    fn read(&self, photo: &str) -> Option<XmpMetadata> {
        let _ = photo;
        None
    }
}

/// [`MetadataWriter::read`] of both production writers. `names` is asked only when there is a document to parse.
fn shown_values(file_system: &dyn FileSystem, photo: &str, names: impl FnOnce() -> LabelNames) -> Option<XmpMetadata> {
    match read_photo_sidecar(file_system, photo).ok()? {
        None => Some(XmpMetadata::default()),
        // A document the parser refuses shows nothing: what it held before is not on disk any more.
        Some(bytes) => Some(read(&bytes, &names()).unwrap_or_default()),
    }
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
    fn write(
        &self,
        photo: &str,
        change: &XmpChange,
        expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        let target = sidecar_target(self.file_system.as_ref(), photo)
            .map_err(MetadataFailure::Folder)?
            .map_err(MetadataFailure::Refused)?;
        self.writer
            .write_replacing(&target.image, &target.sidecar, change, &(self.label_names)(), expected)
            .map(|(_, replaced)| replaced)
            .map_err(MetadataFailure::Sidecar)
    }

    fn read(&self, photo: &str) -> Option<XmpMetadata> {
        shown_values(self.file_system.as_ref(), photo, || (self.label_names)())
    }
}

/// Where the rating switch is kept. Called on worker threads only.
pub trait RatingStore: Send + Sync {
    /// Whether rating is on.
    fn load_enabled(&self) -> bool;
    /// The user switched in this window; called on the UI thread, before the save runs. Must not block on I/O.
    fn announce(&self, enabled: bool) {
        let _ = enabled;
    }
    /// Keeps the switch; `Err` when the file must be left as it is or cannot be written.
    fn save_enabled(&self, enabled: bool) -> io::Result<()>;
}

/// What the user last chose in this window, as far as it bears on a write.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum OwnChoice {
    /// The file decides.
    #[default]
    None,
    /// Switched on here and not saved yet: the file may still say off.
    Switching,
    /// Switched off here: what still waits was accepted before that and is written.
    Off,
}

/// The production writer and switch over `metadata-settings.json`, which is read at every use (switch, label names,
/// backup cap). It writes no sidecar when the file cannot be understood, or says rating is off because of another window.
pub struct SettingsMetadataWriter {
    file_system: Arc<dyn FileSystem>,
    replacer: Arc<dyn FileReplacer>,
    clock: Arc<dyn Clock>,
    settings_file: PathBuf,
    backup_dir: PathBuf,
    own_choice: Mutex<OwnChoice>,
}

impl SettingsMetadataWriter {
    pub fn new(
        file_system: Arc<dyn FileSystem>,
        replacer: Arc<dyn FileReplacer>,
        clock: Arc<dyn Clock>,
        settings_file: PathBuf,
        backup_dir: PathBuf,
    ) -> Self {
        Self {
            file_system,
            replacer,
            clock,
            settings_file,
            backup_dir,
            own_choice: Mutex::new(OwnChoice::None),
        }
    }

    fn load(&self) -> MetadataSettingsFile {
        MetadataSettingsFile::load(self.file_system.as_ref(), &self.settings_file)
    }

    fn own_choice(&self) -> MutexGuard<'_, OwnChoice> {
        self.own_choice.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sidecars(&self, settings: MetadataSettings) -> SidecarMetadataWriter {
        let store = BackupStore::new(
            Arc::clone(&self.file_system),
            self.backup_dir.clone(),
            settings.backup_cap_bytes,
        );
        let writer = SidecarWriter::new(
            Arc::clone(&self.file_system),
            Arc::clone(&self.replacer),
            Arc::clone(&self.clock),
            store,
        );
        let names = settings.label_names;
        SidecarMetadataWriter::new(Arc::clone(&self.file_system), writer, Box::new(move || names.clone()))
    }
}

impl fmt::Debug for SettingsMetadataWriter {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SettingsMetadataWriter").finish_non_exhaustive()
    }
}

impl MetadataWriter for SettingsMetadataWriter {
    fn write(
        &self,
        photo: &str,
        change: &XmpChange,
        expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        // Taken before the load: a save that ends in between has then already reached the file.
        let choice = *self.own_choice();
        let file = self.load();
        if !file.is_writable() {
            return Err(MetadataFailure::SettingsNotUnderstood);
        }
        if choice == OwnChoice::None && !file.settings.rating_enabled {
            return Err(MetadataFailure::SwitchedOff);
        }
        self.sidecars(file.settings).write(photo, change, expected)
    }

    fn read(&self, photo: &str) -> Option<XmpMetadata> {
        shown_values(self.file_system.as_ref(), photo, || self.load().settings.label_names)
    }
}

impl RatingStore for SettingsMetadataWriter {
    fn load_enabled(&self) -> bool {
        self.load().settings.rating_enabled
    }

    fn announce(&self, enabled: bool) {
        *self.own_choice() = if enabled { OwnChoice::Switching } else { OwnChoice::Off };
    }

    fn save_enabled(&self, enabled: bool) -> io::Result<()> {
        let saved = self.save_switch(enabled);
        // Saved or not, the file decides again; a newer switch off stays.
        let mut choice = self.own_choice();
        if enabled && *choice == OwnChoice::Switching {
            *choice = OwnChoice::None;
        }
        saved
    }
}

impl SettingsMetadataWriter {
    fn save_switch(&self, enabled: bool) -> io::Result<()> {
        let mut file = self.load();
        file.settings.rating_enabled = enabled;
        // The data folder may not exist yet on a first run.
        if let Some(folder) = self.settings_file.parent() {
            self.file_system.create_directory(folder)?;
        }
        file.save(self.file_system.as_ref(), &self.settings_file)
    }
}

/// What the worker reports after one write or read.
#[derive(Debug)]
pub struct MetadataEvent(Done);

#[derive(Debug)]
enum Done {
    Write {
        seq: u64,
        photo: String,
        change: XmpChange,
        stamp: u64,
        /// Set for an undo.
        expected: Option<XmpChange>,
        result: Result<Replaced, MetadataFailure>,
    },
    Read {
        seq: u64,
        photo: String,
        values: Option<XmpMetadata>,
    },
}

impl MetadataEvent {
    /// The photo and change of a label that was written: its text in the file is the writer's choice.
    pub fn written_label(&self) -> Option<(String, XmpChange)> {
        match &self.0 {
            Done::Write {
                photo,
                change: change @ XmpChange::Label(_),
                result: Ok(_),
                ..
            } => Some((photo.clone(), change.clone())),
            _ => None,
        }
    }
}

impl MetadataEvent {
    /// The photo and change of a rating or flag that was written, by a key or an undo.
    pub fn written_value(&self) -> Option<(String, XmpChange)> {
        match &self.0 {
            Done::Write {
                photo,
                change: change @ (XmpChange::Rating(_) | XmpChange::Flag(_)),
                result: Ok(_),
                ..
            } => Some((photo.clone(), change.clone())),
            _ => None,
        }
    }

    /// The photo and restored value of an undo that succeeded.
    pub fn undone(&self) -> Option<(&str, &XmpChange)> {
        match &self.0 {
            Done::Write {
                photo,
                change,
                expected: Some(_),
                result: Ok(_),
                ..
            } => Some((photo, change)),
            _ => None,
        }
    }
}

/// The one change that can be undone.
#[derive(Debug, Clone)]
pub struct UndoRecord {
    seq: u64,
    /// The `stamp` the change was submitted with.
    pub stamp: u64,
    pub photo: String,
    /// What this window wrote, a label by its exact text.
    pub written: XmpChange,
    /// What puts the file back; `None` when the old value cannot be written.
    pub previous: Option<XmpChange>,
    /// An Undo of this change has failed once: it is not offered again when it fails again.
    retry: bool,
}

/// A change that was not saved and that nothing newer replaces, or an undo that failed: what to tell the user.
#[derive(Debug)]
pub struct NotSaved {
    pub photo: String,
    pub change: XmpChange,
    pub failure: MetadataFailure,
    /// The change was an undo.
    pub undo: bool,
}

impl NotSaved {
    /// The status line, in the language of `language_code`.
    pub fn message(&self, language_code: &str) -> String {
        let detail;
        let kept;
        let reason = match &self.failure {
            MetadataFailure::SettingsNotUnderstood => FeatureText::SettingsNotUnderstood,
            MetadataFailure::SwitchedOff => FeatureText::SwitchedOff,
            MetadataFailure::Refused(TargetRefusal::LoneJpeg) => FeatureText::LoneJpeg,
            MetadataFailure::Refused(TargetRefusal::ReadOnlyFormat) => FeatureText::ReadOnlyFormat,
            MetadataFailure::Refused(TargetRefusal::SidecarOfAnotherImage) => FeatureText::SidecarOfAnotherImage,
            MetadataFailure::Sidecar(SidecarError::ImageMissing) => FeatureText::PhotoMissing,
            MetadataFailure::Sidecar(SidecarError::ReadOnly) => FeatureText::ReadOnlySidecar,
            MetadataFailure::Sidecar(SidecarError::Ambiguous) => FeatureText::AmbiguousSidecar,
            MetadataFailure::Sidecar(SidecarError::Changed) => FeatureText::SidecarBusy,
            MetadataFailure::Sidecar(SidecarError::NotExpected) => FeatureText::ChangedSince,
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
            MetadataFailure::Sidecar(
                error @ (SidecarError::NotASidecar | SidecarError::Jpeg(_) | SidecarError::Io(_)),
            ) => {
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
        let (value, file) = (field(&self.change), get_file_name(&self.photo));
        let reason = &reason;
        text_for(
            language_code,
            if self.undo {
                FeatureText::NotUndone { value, file, reason }
            } else {
                FeatureText::NotSaved { value, file, reason }
            },
        )
    }
}

pub(crate) fn field(change: &XmpChange) -> ValueText {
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

/// A retry cannot cure an undo that failed this way: the field was changed since, no sidecar is written for the photo,
/// the parser refuses the sidecar (also as too large) or the settings file is not understood.
fn is_final(failure: &MetadataFailure) -> bool {
    matches!(
        failure,
        MetadataFailure::Refused(_)
            | MetadataFailure::SettingsNotUnderstood
            | MetadataFailure::Sidecar(
                SidecarError::NotExpected | SidecarError::ImageMissing | SidecarError::Xmp(_) | SidecarError::Jpeg(_),
            )
    )
}

/// The path that reaches the sidecar of `photo` after `renames`; `None` to keep `photo`. The sidecar of a JPEG is its
/// RAW's: a JPEG renamed alone leaves it behind, and its old name still leads there.
fn sidecar_moved_to(renames: &PathKeyMap, photo: &str) -> Option<String> {
    let renamed = renames.get(photo);
    if !extension_in(JPEG_EXTENSIONS, get_extension(photo)) {
        return renamed.cloned();
    }
    let key = metadata_key(photo);
    let (_, raw) = renames
        .iter()
        .find(|(old, _)| !extension_in(JPEG_EXTENSIONS, get_extension(old)) && metadata_key(old) == key)?;
    let together = renamed.filter(|jpeg| metadata_key(jpeg) == metadata_key(raw));
    Some(together.unwrap_or(raw).clone())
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
    stamp: u64,
    /// Set for an undo: see [`MetadataWriter::write`].
    expected: Option<XmpChange>,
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
    /// The one read that waits (sequence number, photo): the newest request.
    read: Option<(u64, String)>,
    hold: Hold,
    /// A drain job is submitted and has not decided to end.
    draining: bool,
}

impl Queue {
    fn allows(&self, photo: &str) -> bool {
        match &self.hold {
            Hold::Nothing => true,
            Hold::BaseName(key) => base_key(photo) != *key,
            Hold::All => false,
        }
    }

    fn next_runnable(&self) -> Option<usize> {
        self.waiting.iter().position(|change| self.allows(&change.photo))
    }

    fn read_runnable(&self) -> bool {
        self.read.as_ref().is_some_and(|(_, photo)| self.allows(photo))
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
    undo: Option<UndoRecord>,
    /// The sequence number of the newest undo that was a second attempt.
    retrying: Option<u64>,
    /// Accepted, not reported back and not replaced by a newer key, in key order.
    unsaved: Vec<Change>,
    /// What the sidecars held at the last read, plus what this window saved since, by `metadata_key`.
    saved: HashMap<String, XmpMetadata>,
    /// By `metadata_key`: the last sequence number before its photo left; a read up to it saw another file.
    forgotten: HashMap<String, u64>,
    /// The newest requested read that has not reported back.
    reading: Option<u64>,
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
            undo: None,
            retrying: None,
            unsaved: Vec::new(),
            saved: HashMap::new(),
            forgotten: HashMap::new(),
            reading: None,
            idle_waiters: Mutex::new(Vec::new()),
        }
    }

    /// Accept one change of `photo`. A waiting change of the same photo and field is replaced.
    pub fn submit(&mut self, photo: &str, change: XmpChange) {
        self.submit_stamped(photo, change, 0);
    }

    /// [`submit`](Self::submit) with the caller's mark of when the key was pressed, kept in the [`UndoRecord`].
    pub fn submit_stamped(&mut self, photo: &str, change: XmpChange, stamp: u64) {
        self.enqueue(photo, change, stamp, None);
    }

    /// The `stamp` of the change that can be undone.
    pub fn undo_stamp(&self) -> Option<u64> {
        self.undo.as_ref().map(|record| record.stamp)
    }

    /// Takes the change that can be undone: one level.
    pub fn take_undo(&mut self) -> Option<UndoRecord> {
        self.undo.take()
    }

    /// Write `previous` for the photo of `record`, but only while the file still holds what `record` wrote. The first
    /// attempt that fails and may succeed later gives the record back ([`complete`](Self::complete)).
    pub fn submit_undo(&mut self, record: &UndoRecord, previous: XmpChange) {
        self.enqueue(&record.photo, previous, record.stamp, Some(record.written.clone()));
        if record.retry {
            self.retrying = Some(self.next_seq);
        }
    }

    fn enqueue(&mut self, photo: &str, change: XmpChange, stamp: u64, expected: Option<XmpChange>) {
        self.next_seq = self.next_seq.wrapping_add(1);
        let accepted = Change {
            seq: self.next_seq,
            photo: photo.to_owned(),
            change,
            stamp,
            expected,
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

    /// Read the sidecar of `photo` on the worker. A read that still waits is replaced.
    pub fn request_read(&mut self, photo: &str) {
        self.next_seq = self.next_seq.wrapping_add(1);
        self.reading = Some(self.next_seq);
        lock(&self.queue).read = Some((self.next_seq, photo.to_owned()));
        self.start();
    }

    /// True while a requested read has not reported back.
    pub fn is_reading(&self) -> bool {
        self.reading.is_some()
    }

    /// Apply a worker report. `Some` when the user must be told.
    pub fn complete(&mut self, event: MetadataEvent) -> Option<NotSaved> {
        let (seq, photo, change, stamp, expected, result) = match event.0 {
            Done::Write {
                seq,
                photo,
                change,
                stamp,
                expected,
                result,
            } => (seq, photo, change, stamp, expected, result),
            Done::Read { seq, photo, values } => {
                if self.reading == Some(seq) {
                    self.reading = None;
                }
                // Changes that still wait stay on top (`value`).
                if let Some(values) = values {
                    let key = metadata_key(&photo);
                    if self.forgotten.get(&key).is_none_or(|&left| seq > left) {
                        self.saved.insert(key, values);
                    }
                }
                return None;
            }
        };
        self.unsaved.retain(|other| other.seq != seq);
        match result {
            Ok(replaced) => {
                apply(self.saved.entry(metadata_key(&photo)).or_default(), &change);
                let (previous, written) = match replaced {
                    Replaced::Nothing => return None,
                    Replaced::Value { previous, written } => (Some(previous), written),
                    Replaced::Unknown => (None, change),
                };
                if expected.is_none() && self.undo.as_ref().is_none_or(|record| record.seq < seq) {
                    self.undo = Some(UndoRecord {
                        seq,
                        stamp,
                        photo,
                        written,
                        previous,
                        retry: false,
                    });
                }
                None
            }
            Err(failure) => {
                // The known value is not the file's any more.
                if matches!(failure, MetadataFailure::Sidecar(SidecarError::NotExpected)) {
                    self.saved.remove(&metadata_key(&photo));
                }
                let undo = expected.is_some();
                // Rust-only (R6): an undo that may succeed later stays on offer for one more attempt, so the next Undo
                // does not revert something older instead; after that it must not block the older one.
                if let Some(written) = expected
                    && !is_final(&failure)
                    && self.retrying != Some(seq)
                    && self.undo.as_ref().is_none_or(|record| record.seq < seq)
                {
                    self.undo = Some(UndoRecord {
                        seq,
                        stamp,
                        photo: photo.clone(),
                        written,
                        previous: Some(change.clone()),
                        retry: true,
                    });
                }
                // A failed undo is always told: the next Undo may revert a file action.
                (undo || !self.unsaved.iter().any(|other| other.same_slot(&photo, &change))).then_some(NotSaved {
                    photo,
                    change,
                    failure,
                    undo,
                })
            }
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
            if let Some(path) = sidecar_moved_to(renames, &change.photo) {
                change.photo = path;
            }
        };
        self.unsaved.iter_mut().for_each(renamed);
        if let Some(record) = self.undo.as_mut()
            && let Some(path) = sidecar_moved_to(renames, &record.photo)
        {
            record.photo = path;
        }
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

    /// `photo` was deleted or moved out of its folder: forget what its sidecar held, also the answer of a read that
    /// is still on its way, so another file that gets the name shows its own values. Changes not yet written stay.
    pub fn forget_removed(&mut self, photo: &str) {
        let key = metadata_key(photo);
        self.saved.remove(&key);
        self.forgotten.insert(key, self.next_seq);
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
            if queue.draining || (queue.next_runnable().is_none() && !queue.read_runnable()) {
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

/// What the worker does next.
enum Job {
    Write(Change),
    Read(u64, String),
}

/// The worker: write, then read, until nothing is runnable.
fn drain(queue: &Mutex<Queue>, writer: &dyn MetadataWriter, report: &(dyn Fn(MetadataEvent) + Send + Sync)) {
    loop {
        let next = {
            let mut queue = lock(queue);
            let mut next = queue
                .next_runnable()
                .and_then(|index| queue.waiting.remove(index))
                .map(Job::Write);
            if next.is_none() && queue.read_runnable() {
                next = queue.read.take().map(|(seq, photo)| Job::Read(seq, photo));
            }
            if next.is_none() {
                queue.draining = false;
            }
            next
        };
        let done = match next {
            None => return,
            Some(Job::Write(Change {
                seq,
                photo,
                change,
                stamp,
                expected,
            })) => {
                let result = catch_job(
                    || writer.write(&photo, &change, expected.as_ref()),
                    |text| Err(MetadataFailure::Panicked(text)),
                );
                Done::Write {
                    seq,
                    photo,
                    change,
                    stamp,
                    expected,
                    result,
                }
            }
            Some(Job::Read(seq, photo)) => {
                let values = catch_job(|| writer.read(&photo), |_| None);
                Done::Read { seq, photo, values }
            }
        };
        report(MetadataEvent(done));
    }
}
