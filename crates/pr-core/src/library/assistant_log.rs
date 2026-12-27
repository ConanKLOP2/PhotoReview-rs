//! Rust-only, no C# counterpart: what each changing call of the assistant server replaced, so that the app can take it
//! back. One JSON file per call in the folder `assistant-changes`, so that a damaged or newer file spoils its own
//! entry only.
//!
//! - every access takes the one lock file `log.lock` of the folder, for a bounded time;
//! - a file is written with a durable atomic replace;
//! - a damaged file or a file of a newer version is listed as unreadable and never rewritten;
//! - only names of the form `<UTC time>-<process>-<counter>.json` are read or deleted; they sort by age.
//!
//! ```json
//! {"version": 1, "id": "20260101T1200000000000Z-0000000042-0000000000", "time": "2026-01-01T12:00:00Z",
//!  "tool": "set_marks", "state": "done",
//!  "photos": [{"path": "D:\\photos\\a.cr3", "state": "done", "unknown": false, "changes": [
//!    {"previous": {"kind": "rating", "value": 2}, "written": {"kind": "rating", "value": 5}, "undone": false}]}]}
//! ```

use std::fs::File;
use std::io::{self, Read};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;

use serde::{Deserialize, Serialize};

use super::json_store::{DEFAULT_LOCK_WAIT, StoreError, lock_file};
use crate::abstractions::FileSystem;
use crate::metadata::{Flag, KeywordEdit, Label, Rating, TextEdit, TextField, XmpChange};
use crate::time::{DateTimeUtc, TICKS_PER_SECOND};

const VERSION: u64 = 1;
/// The most entries that are kept, but for calls that may still run.
pub const MAX_ENTRIES: usize = 200;
/// A larger file is not one of ours.
const MAX_BYTES: u64 = 16 * 1024 * 1024;
const LOCK_NAME: &str = "log.lock";
const EXTENSION: &str = ".json";
const TICKS_PER_DAY: i64 = 86_400 * TICKS_PER_SECOND;
/// A call that has not ended and is younger than this may still be writing: it cannot be marked as taken back.
pub const OPEN_CALL_TICKS: i64 = 600 * TICKS_PER_SECOND;

/// What one call changed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// The file name without its extension; set by [`AssistantLog::begin`].
    pub id: String,
    #[serde(with = "stored_time")]
    pub time: DateTimeUtc,
    pub tool: String,
    pub state: EntryState,
    #[serde(default)]
    pub photos: Vec<PhotoRecord>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collection: Option<CollectionRecord>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum EntryState {
    /// The call has not ended, or ended without telling: what it did is not fully known.
    Writing,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PhotoRecord {
    pub path: String,
    pub state: PhotoState,
    pub changes: Vec<ChangeRecord>,
    /// A write of this photo ended without telling what is on disk.
    pub unknown: bool,
}

impl PhotoRecord {
    /// A photo that has not been tried.
    pub fn waiting(path: String) -> Self {
        Self {
            path,
            state: PhotoState::Waiting,
            changes: Vec::new(),
            unknown: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PhotoState {
    Waiting,
    /// Being written: what is on disk is not known from this record.
    Trying,
    Done,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChangeRecord {
    /// `None`: the old value is not known.
    #[serde(with = "stored_previous")]
    pub previous: Option<XmpChange>,
    #[serde(with = "stored_written")]
    pub written: XmpChange,
    pub undone: bool,
}

/// In an entry that is still [`EntryState::Writing`], `added` and `removed` are the files the call asked for, not what it
/// did: an undo must not take them as fact.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CollectionRecord {
    pub name: String,
    pub added: Vec<String>,
    pub removed: Vec<String>,
    /// The call made the collection.
    pub created: bool,
    pub undone: bool,
}

/// One file of the folder.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listed {
    pub id: String,
    /// `None`: damaged, too large or of a newer version.
    pub entry: Option<Entry>,
}

/// The log in one folder. Every call reads or writes; none belongs on the UI thread.
pub struct AssistantLog {
    file_system: Arc<dyn FileSystem>,
    folder: PathBuf,
    lock_wait: Duration,
}

impl std::fmt::Debug for AssistantLog {
    /// `dyn FileSystem` has no `Debug`.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AssistantLog")
            .field("folder", &self.folder)
            .finish_non_exhaustive()
    }
}

impl AssistantLog {
    pub fn new(file_system: Arc<dyn FileSystem>, folder: PathBuf) -> Self {
        Self {
            file_system,
            folder,
            lock_wait: DEFAULT_LOCK_WAIT,
        }
    }

    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.lock_wait = wait;
        self
    }

    /// Writes `entry` as a new file and gives it its id. No other entry goes yet: this one may still change nothing.
    ///
    /// # Errors
    /// Nothing was recorded.
    pub fn begin(&self, entry: &mut Entry) -> Result<(), StoreError> {
        let _lock = self.lock()?;
        entry.id = new_id(entry.time);
        self.write(entry)
    }

    /// Writes `entry` over its file. An entry that is done is one that stays, so then the oldest entries over
    /// [`MAX_ENTRIES`] are deleted.
    ///
    /// # Errors
    /// The file is as it was; a damaged or newer one is never rewritten.
    pub fn update(&self, entry: &Entry) -> Result<(), StoreError> {
        let _lock = self.lock()?;
        self.load(&entry.id)?;
        self.write(entry)?;
        if entry.state == EntryState::Done {
            self.trim(entry);
        }
        Ok(())
    }

    /// Every entry, the newest first. Without a folder there is none, and nothing is created.
    ///
    /// # Errors
    /// The lock or the folder cannot be had.
    pub fn list(&self) -> Result<Vec<Listed>, StoreError> {
        if !self.file_system.directory_exists(&self.folder) {
            return Ok(Vec::new());
        }
        let _lock = self.lock()?;
        let mut listed = Vec::new();
        for id in self.ids()?.into_iter().rev() {
            match self.load(&id) {
                Ok(None) => {}
                Ok(Some(entry)) => listed.push(Listed { id, entry: Some(entry) }),
                Err(_) => listed.push(Listed { id, entry: None }),
            }
        }
        Ok(listed)
    }

    /// Marks the changes at `(photo, change)` of the entry `id`, and its collection change when `collection`, as taken
    /// back. `false`: there is no such entry.
    ///
    /// # Errors
    /// The file is as it was. [`StoreError::Busy`] also for a call that has not ended and is younger than
    /// [`OPEN_CALL_TICKS`]. An older one that still runs takes the marks away again with its next update.
    pub fn mark_undone(&self, id: &str, changes: &[(usize, usize)], collection: bool) -> Result<bool, StoreError> {
        let _lock = self.lock()?;
        let Some(mut entry) = self.load(id)? else {
            return Ok(false);
        };
        let age = DateTimeUtc::now().ticks().saturating_sub(entry.time.ticks());
        if entry.state == EntryState::Writing && age < OPEN_CALL_TICKS {
            return Err(StoreError::Busy);
        }
        for &(photo, change) in changes {
            if let Some(change) = entry
                .photos
                .get_mut(photo)
                .and_then(|photo| photo.changes.get_mut(change))
            {
                change.undone = true;
            }
        }
        if collection && let Some(record) = entry.collection.as_mut() {
            record.undone = true;
        }
        self.write(&entry)?;
        Ok(true)
    }

    /// Deletes the entries `ids`; an id of another form names no file of this log. A call that is still running writes
    /// its file again with its next update.
    ///
    /// # Errors
    /// A file that is there could not be deleted.
    pub fn remove(&self, ids: &[String]) -> Result<(), StoreError> {
        let _lock = self.lock()?;
        for id in ids.iter().filter(|id| is_id(id)) {
            self.file_system.delete(&self.path_of(id))?;
        }
        Ok(())
    }

    fn lock(&self) -> Result<File, StoreError> {
        lock_file(self.file_system.as_ref(), &self.folder.join(LOCK_NAME), self.lock_wait)?.ok_or(StoreError::Busy)
    }

    fn path_of(&self, id: &str) -> PathBuf {
        self.folder.join(format!("{id}{EXTENSION}"))
    }

    /// The ids of the folder, the oldest first.
    fn ids(&self) -> io::Result<Vec<String>> {
        let mut ids: Vec<String> = self
            .file_system
            .enumerate_files(&self.folder, "*")?
            .iter()
            .filter_map(|path| path.file_name()?.to_str()?.strip_suffix(EXTENSION))
            .filter(|id| is_id(id))
            .map(str::to_owned)
            .collect();
        ids.sort();
        Ok(ids)
    }

    /// `None` when there is no file.
    fn load(&self, id: &str) -> Result<Option<Entry>, StoreError> {
        #[derive(Deserialize)]
        struct Head {
            version: u64,
        }
        if !is_id(id) {
            return Ok(None);
        }
        let stream = match self.file_system.open_read_shared(&self.path_of(id), 64 * 1024) {
            Ok(stream) => stream,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.into()),
        };
        let mut bytes = Vec::new();
        stream.take(MAX_BYTES.saturating_add(1)).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_BYTES {
            return Err(StoreError::Damaged);
        }
        match serde_json::from_slice::<Head>(&bytes) {
            Ok(head) if head.version <= VERSION => {}
            Ok(_) => return Err(StoreError::Newer),
            Err(_) => return Err(StoreError::Damaged),
        }
        let mut entry: Entry = serde_json::from_slice(&bytes).map_err(|_| StoreError::Damaged)?;
        // The file name is what a caller can act on.
        id.clone_into(&mut entry.id);
        Ok(Some(entry))
    }

    fn write(&self, entry: &Entry) -> Result<(), StoreError> {
        #[derive(Serialize)]
        struct Document<'a> {
            version: u64,
            #[serde(flatten)]
            entry: &'a Entry,
        }
        let document = Document {
            version: VERSION,
            entry,
        };
        let text = serde_json::to_string(&document).map_err(io::Error::other)?;
        // Written larger, the file would read as damaged from then on.
        if text.len() as u64 > MAX_BYTES {
            return Err(StoreError::TooLarge);
        }
        self.file_system
            .write_all_text_atomic(&self.path_of(&entry.id), &text, true)?;
        Ok(())
    }

    /// Best effort. Damaged and newer files stay, as does a call that may still be running.
    fn trim(&self, newest: &Entry) {
        let Ok(ids) = self.ids() else {
            return;
        };
        let excess = ids.len().saturating_sub(MAX_ENTRIES);
        // With the clock set back the new entry sorts first.
        for id in ids.iter().filter(|id| **id != newest.id).take(excess) {
            let Ok(Some(old)) = self.load(id) else {
                continue;
            };
            if may_still_run(&old, newest.time) {
                continue;
            }
            let _ = self.file_system.delete(&self.path_of(id));
        }
    }
}

/// Still open and younger than a day at `now`; with the clock set back, also one from the future.
fn may_still_run(entry: &Entry, now: DateTimeUtc) -> bool {
    entry.state == EntryState::Writing && now.ticks().saturating_sub(entry.time.ticks()) < TICKS_PER_DAY
}

/// `yyyyMMddTHHmmssfffffffZ-<process, 10 digits>-<counter, 10 digits>`.
fn new_id(time: DateTimeUtc) -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let (year, month, day) = time.date();
    let of_day = time.ticks().rem_euclid(TICKS_PER_DAY);
    let seconds = of_day / TICKS_PER_SECOND;
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}{:07}Z-{:010}-{:010}",
        seconds / 3600,
        seconds / 60 % 60,
        seconds % 60,
        of_day % TICKS_PER_SECOND,
        std::process::id(),
        COUNTER.fetch_add(1, Ordering::Relaxed),
    )
}

fn is_id(id: &str) -> bool {
    /// `d` is a digit, everything else stands for itself.
    const FORM: &[u8] = b"ddddddddTdddddddddddddZ-dddddddddd-dddddddddd";
    id.len() == FORM.len()
        && id.bytes().zip(FORM).all(|(byte, &form)| {
            if form == b'd' {
                byte.is_ascii_digit()
            } else {
                byte == form
            }
        })
}

mod stored_time {
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serializer};

    use crate::time::DateTimeUtc;

    pub(super) fn serialize<S: Serializer>(time: &DateTimeUtc, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&time.to_json())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<DateTimeUtc, D::Error> {
        let text = String::deserialize(deserializer)?;
        DateTimeUtc::parse_json(&text)
            .map(|(time, _)| time)
            .ok_or_else(|| D::Error::custom("not a time"))
    }
}

mod stored_written {
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::StoredChange;
    use crate::metadata::XmpChange;

    pub(super) fn serialize<S: Serializer>(change: &XmpChange, serializer: S) -> Result<S::Ok, S::Error> {
        StoredChange::from(change).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<XmpChange, D::Error> {
        XmpChange::try_from(StoredChange::deserialize(deserializer)?).map_err(D::Error::custom)
    }
}

mod stored_previous {
    use serde::de::Error;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    use super::StoredChange;
    use crate::metadata::XmpChange;

    pub(super) fn serialize<S: Serializer>(change: &Option<XmpChange>, serializer: S) -> Result<S::Ok, S::Error> {
        change.as_ref().map(StoredChange::from).serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<XmpChange>, D::Error> {
        Option::<StoredChange>::deserialize(deserializer)?
            .map(XmpChange::try_from)
            .transpose()
            .map_err(D::Error::custom)
    }
}

/// [`XmpChange`] in the file. An unknown kind or field makes the entry unreadable rather than wrong.
#[derive(Serialize, Deserialize)]
#[serde(tag = "kind", content = "value", rename_all = "lowercase", deny_unknown_fields)]
enum StoredChange {
    Rating(u8),
    Flag(StoredFlag),
    Label(Option<StoredLabel>),
    Keywords(StoredKeywords),
    Text(StoredText),
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum StoredFlag {
    Rejected,
    Unflagged,
    Picked,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum StoredLabel {
    Red,
    Yellow,
    Green,
    Blue,
    Custom(String),
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredKeywords {
    add: Vec<String>,
    remove: Vec<String>,
    add_paths: Vec<String>,
    remove_paths: Vec<String>,
    exact: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoredText {
    set: Vec<(StoredField, Vec<String>)>,
    only_if: Vec<(StoredField, Vec<String>)>,
}

#[derive(Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
enum StoredField {
    Title,
    Caption,
    Creator,
    Copyright,
    UsageTerms,
    City,
    Country,
}

impl From<TextField> for StoredField {
    fn from(field: TextField) -> Self {
        match field {
            TextField::Title => Self::Title,
            TextField::Caption => Self::Caption,
            TextField::Creator => Self::Creator,
            TextField::Copyright => Self::Copyright,
            TextField::UsageTerms => Self::UsageTerms,
            TextField::City => Self::City,
            TextField::Country => Self::Country,
        }
    }
}

impl From<StoredField> for TextField {
    fn from(field: StoredField) -> Self {
        match field {
            StoredField::Title => Self::Title,
            StoredField::Caption => Self::Caption,
            StoredField::Creator => Self::Creator,
            StoredField::Copyright => Self::Copyright,
            StoredField::UsageTerms => Self::UsageTerms,
            StoredField::City => Self::City,
            StoredField::Country => Self::Country,
        }
    }
}

impl From<&XmpChange> for StoredChange {
    fn from(change: &XmpChange) -> Self {
        let fields = |list: &[(TextField, Vec<String>)]| {
            list.iter()
                .map(|(field, values)| (StoredField::from(*field), values.clone()))
                .collect()
        };
        match change {
            XmpChange::Rating(rating) => Self::Rating(rating.stars()),
            XmpChange::Flag(flag) => Self::Flag(match flag {
                Flag::Rejected => StoredFlag::Rejected,
                Flag::Unflagged => StoredFlag::Unflagged,
                Flag::Picked => StoredFlag::Picked,
            }),
            XmpChange::Label(label) => Self::Label(label.as_ref().map(|label| match label {
                Label::Red => StoredLabel::Red,
                Label::Yellow => StoredLabel::Yellow,
                Label::Green => StoredLabel::Green,
                Label::Blue => StoredLabel::Blue,
                Label::Custom(text) => StoredLabel::Custom(text.clone()),
            })),
            XmpChange::Keywords(edit) => Self::Keywords(StoredKeywords {
                add: edit.add.clone(),
                remove: edit.remove.clone(),
                add_paths: edit.add_paths.clone(),
                remove_paths: edit.remove_paths.clone(),
                exact: edit.exact,
            }),
            XmpChange::Text(edit) => Self::Text(StoredText {
                set: fields(&edit.set),
                only_if: fields(&edit.only_if),
            }),
        }
    }
}

impl TryFrom<StoredChange> for XmpChange {
    type Error = &'static str;

    fn try_from(stored: StoredChange) -> Result<Self, Self::Error> {
        let fields = |list: Vec<(StoredField, Vec<String>)>| {
            list.into_iter()
                .map(|(field, values)| (TextField::from(field), values))
                .collect()
        };
        Ok(match stored {
            StoredChange::Rating(stars) => Self::Rating(Rating::new(stars).ok_or("not a rating")?),
            StoredChange::Flag(flag) => Self::Flag(match flag {
                StoredFlag::Rejected => Flag::Rejected,
                StoredFlag::Unflagged => Flag::Unflagged,
                StoredFlag::Picked => Flag::Picked,
            }),
            StoredChange::Label(label) => Self::Label(label.map(|label| match label {
                StoredLabel::Red => Label::Red,
                StoredLabel::Yellow => Label::Yellow,
                StoredLabel::Green => Label::Green,
                StoredLabel::Blue => Label::Blue,
                StoredLabel::Custom(text) => Label::Custom(text),
            })),
            StoredChange::Keywords(edit) => Self::Keywords(KeywordEdit {
                add: edit.add,
                remove: edit.remove,
                add_paths: edit.add_paths,
                remove_paths: edit.remove_paths,
                exact: edit.exact,
            }),
            StoredChange::Text(edit) => Self::Text(TextEdit {
                set: fields(edit.set),
                only_if: fields(edit.only_if),
            }),
        })
    }
}
