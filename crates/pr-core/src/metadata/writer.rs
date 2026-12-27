//! Write one metadata change into a sidecar without ever losing the old content.
//!
//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R2; ADR-D-2026-12-22).
//!
//! For an existing sidecar: read the bytes on disk now, patch them, back the old bytes up, write a flushed temp file
//! next to the sidecar, read the sidecar again (changed: start over once, then fail), swap the files with
//! [`FileReplacer`], then check that the file swapped out is the one that was patched.
//!
//! Remaining race: another program that saves between the last read and the swap has its content swapped out. That is
//! detected afterwards and put back, but the program may see the app's version for that moment, and a process that dies
//! exactly there leaves the other program's content in `<sidecar>.<hex>.old` next to the sidecar. A process that dies
//! before the swap can leave a `.tmp` file; the sidecar itself is then untouched.
//!
//! The writers of this app and of its MCP server can share one lock file ([`SidecarWriter::with_lock`]); the checks
//! above are what remains against every other program.
//!
//! `jpeg_writer.rs` (R7) writes the XMP inside a JPEG through the same swap, put-back and recovery (`Kind`).

use std::borrow::Cow;
use std::fs::File;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use crate::abstractions::{Clock, FileReplacer, FileSystem};
use crate::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension};
use crate::library::json_store::lock_file;

use super::crs::{SettingsBlock, SettingsState, patch_settings, settings_state};
use super::jpeg_writer::MAX_JPEG_FILE_BYTES;
use super::jpeg_xmp::JpegXmpError;
use super::keywords::{KeywordEdit, KeywordLists};
use super::model::{Flag, Label, LabelNames, Rating, XmpChange, XmpError, XmpMetadata};
use super::sidecar::{BackupStore, TEMPLATE, discard, is_sidecar_path, read_bytes, read_up_to, side_path, write_new};
use super::text_fields::{TextEdit, TextField, TextValues};
use super::xmp_patch::{is_writable, patch};
use super::xmp_read::{self, LABEL, MAX_XMP_BYTES, PICK, RATING, text_value};
use super::xmp_text::{property_name, read_text};

/// One write, plus one retry when another program changed the file meanwhile.
pub(super) const ATTEMPTS: u32 = 2;
/// Swaps spent on putting another program's newest save back.
const PUT_BACK_ROUNDS: u32 = 3;

/// What kind of file is swapped: it decides how much is read and what may be deleted afterwards.
#[derive(Clone, Copy)]
pub(super) enum Kind {
    /// An `.xmp` file: another program's content is copied to the backup store, so it may be deleted.
    Sidecar,
    /// A JPEG: too large to copy, so only a file holding what this call wrote (or the original it patched and
    /// compared) is ever deleted.
    Jpeg { max_bytes: usize },
}

impl Kind {
    fn limit(self) -> usize {
        match self {
            Kind::Sidecar => MAX_XMP_BYTES,
            Kind::Jpeg { max_bytes } => max_bytes,
        }
    }

    /// May a file read back from a swap be deleted? `ours`: it was expected to hold what this call wrote. A file read
    /// only in part (an oversized sidecar) never is.
    fn may_discard(self, bytes: &[u8], ours: bool) -> bool {
        match self {
            Kind::Sidecar => bytes.len() <= MAX_XMP_BYTES,
            Kind::Jpeg { .. } => ours,
        }
    }
}

/// How long one write waits for the lock of [`SidecarWriter::with_lock`].
const WRITE_LOCK_WAIT: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    /// The file already says so (or there is no file and nothing to say): nothing was written.
    Unchanged,
    Created,
    Updated,
}

/// What the develop settings of a sidecar must be for a write of them to be made.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsExpected<'a> {
    /// A command: whatever the app may change.
    Anything,
    /// An undo of a removal: still none.
    Absent,
    /// An undo of a write: still the app's own with this digest.
    Digest(&'a str),
}

/// What [`SidecarWriter::write_settings`] did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SettingsWrite {
    pub outcome: WriteOutcome,
    /// The app's own settings the file held before; `None` when it held none.
    pub previous: Option<SettingsBlock>,
}

/// What a write replaced, for an undo.
#[derive(Clone, Debug, PartialEq, Eq)]
// A keyword change is four lists; boxing them would cost every reader of `Value` for a short-lived result.
#[allow(clippy::large_enum_variant)]
pub enum Replaced {
    /// Nothing was written.
    Nothing,
    /// Writing `previous` puts the field back; an absent rating or flag comes back as "0". `written` is the change as
    /// it was made, a label by its exact text: the `expected` of that undo.
    Value { previous: XmpChange, written: XmpChange },
    /// The old text is one this app never writes (such as a rating of -1), so it cannot be put back.
    Unknown,
}

/// The property text of `change`, `None` when the change removes the property.
fn written_text(change: &XmpChange, names: &LabelNames) -> Option<String> {
    match change {
        XmpChange::Rating(rating) => Some(rating.stars().to_string()),
        XmpChange::Flag(flag) => Some(flag.pick_text().to_owned()),
        XmpChange::Label(label) => label.as_ref().map(|label| names.text_of(label).to_owned()),
        XmpChange::Keywords(_) | XmpChange::Text(_) => None,
    }
}

/// The text of the field of `change` in a document; empty is absent.
fn current_text(bytes: &[u8], change: &XmpChange) -> Result<Option<String>, XmpError> {
    let property = match change {
        XmpChange::Rating(_) => RATING,
        XmpChange::Flag(_) => PICK,
        XmpChange::Label(_) => LABEL,
        XmpChange::Keywords(_) | XmpChange::Text(_) => return Ok(None),
    };
    Ok(text_value(bytes, property)?.filter(|text| !text.is_empty()))
}

/// What the field of a change holds in a document.
pub(super) enum Held {
    Text(Option<String>),
    Keywords(KeywordLists),
    /// The text properties a change asks for, the other ones empty.
    Fields(TextValues),
}

/// `bytes`: the document, `None` when there is none and so nothing is held.
pub(super) fn held(bytes: Option<&[u8]>, change: &XmpChange) -> Result<Held, XmpError> {
    Ok(match change {
        XmpChange::Keywords(_) => Held::Keywords(match bytes {
            Some(bytes) => {
                let document = xmp_read::parse(bytes)?;
                xmp_read::keyword_lists(&xmp_read::descriptions(&document)?)?
            }
            None => KeywordLists::default(),
        }),
        XmpChange::Text(edit) => {
            let document = match bytes {
                Some(bytes) => read_text(bytes)?,
                None => TextValues::default(),
            };
            let mut asked = TextValues::default();
            for &(field, _) in &edit.set {
                if document.is_refused(field) {
                    return Err(XmpError::UnsupportedValue(property_name(field)));
                }
                asked.values[field.index()] = document.get(field).to_vec();
            }
            Held::Fields(asked)
        }
        _ => Held::Text(match bytes {
            Some(bytes) => current_text(bytes, change)?,
            None => None,
        }),
    })
}

impl Held {
    /// Whether the document shows `change` as done.
    pub(super) fn is(&self, change: &XmpChange, names: &LabelNames) -> bool {
        match (self, change) {
            (Held::Keywords(lists), XmpChange::Keywords(edit)) => edit.holds(lists),
            (Held::Fields(values), XmpChange::Text(edit)) => edit
                .set
                .iter()
                .all(|(field, wanted)| values.get(*field) == wanted.as_slice()),
            (Held::Keywords(_) | Held::Fields(_), _) | (Held::Text(_), XmpChange::Keywords(_) | XmpChange::Text(_)) => {
                false
            }
            (Held::Text(text), change) => *text == written_text(change, names),
        }
    }
}

/// `change` as it may be made over the texts of a document, which are asked for only when it has conditions, and
/// whether a field was held back. [`SidecarError::HeldBack`] when one was and no other field would change.
pub(super) fn permitted(
    change: &XmpChange,
    document: impl FnOnce() -> Result<TextValues, XmpError>,
) -> Result<(Cow<'_, XmpChange>, bool), SidecarError> {
    let edit = match change {
        XmpChange::Text(edit) if !edit.only_if.is_empty() => edit,
        _ => return Ok((Cow::Borrowed(change), false)),
    };
    let document = document()?;
    let (edit, held_back) = edit.narrowed(&document);
    // A refused field that has no condition is left in, for its error.
    if held_back
        && edit
            .set
            .iter()
            .all(|(field, wanted)| !document.is_refused(*field) && document.get(*field) == wanted.as_slice())
    {
        return Err(SidecarError::HeldBack);
    }
    Ok((Cow::Owned(XmpChange::Text(edit)), held_back))
}

/// The document a sidecar that is about to be created starts from: the values of `seed`, which another place shows until
/// now and the new sidecar would hide. `None`: nothing to take over. A value that cannot be written is left out.
fn seeded(seed: &XmpMetadata, names: &LabelNames, date: &str) -> Result<Option<Vec<u8>>, XmpError> {
    let words: Vec<String> = seed.keywords.iter().filter(|word| is_writable(word)).cloned().collect();
    let changes = [
        seed.rating.map(XmpChange::Rating),
        seed.flag.map(XmpChange::Flag),
        seed.label.clone().map(|label| XmpChange::Label(Some(label))),
        Some(XmpChange::Keywords(KeywordEdit::adding(words))),
        seed.text.as_deref().map(|text| XmpChange::Text(writable_texts(text))),
    ];
    let mut document = None;
    for change in changes.into_iter().flatten().filter(|change| !change.clears()) {
        let base = document.as_deref().unwrap_or(TEMPLATE.as_bytes());
        match patch(base, &change, names, date) {
            Ok(Some(new)) => document = Some(new),
            Ok(None) => {}
            Err(_) if matches!(change, XmpChange::Label(_)) => {}
            Err(XmpError::InvalidText) if matches!(change, XmpChange::Text(_)) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(document)
}

/// The texts of `seed` that can be written, one entry a field that has any.
fn writable_texts(seed: &TextValues) -> TextEdit {
    let set = TextField::ALL
        .into_iter()
        .filter(|field| !seed.is_refused(*field))
        .filter_map(|field| {
            let values: Vec<String> = seed
                .get(field)
                .iter()
                .filter(|value| is_writable(value))
                .cloned()
                .collect();
            (!values.is_empty()).then_some((field, values))
        })
        .collect();
    TextEdit {
        set,
        only_if: Vec::new(),
    }
}

/// `change` with the label text it writes under `names`, so that it says the same after the names change.
fn as_written(change: &XmpChange, names: &LabelNames) -> XmpChange {
    match change {
        XmpChange::Label(Some(label)) => XmpChange::Label(Some(Label::Custom(names.text_of(label).to_owned()))),
        other => other.clone(),
    }
}

/// What writing `change` over `before`, what its field held, replaced.
pub(super) fn restoring(change: &XmpChange, before: &Held, names: &LabelNames) -> Replaced {
    let text = match (change, before) {
        // What was really done, so that the undo touches nothing else.
        (XmpChange::Keywords(edit), Held::Keywords(lists)) => {
            let done = edit.resolved(lists);
            return Replaced::Value {
                previous: XmpChange::Keywords(done.inverse()),
                written: XmpChange::Keywords(done),
            };
        }
        // Only the fields that change, so that the undo leaves the other ones alone.
        (XmpChange::Text(edit), Held::Fields(held)) => {
            let done: Vec<(TextField, Vec<String>)> = edit
                .set
                .iter()
                .filter(|(field, values)| held.get(*field) != values.as_slice())
                .cloned()
                .collect();
            let old: Vec<(TextField, Vec<String>)> = done
                .iter()
                .map(|(field, _)| (*field, held.get(*field).to_vec()))
                .collect();
            return Replaced::Value {
                previous: XmpChange::Text(TextEdit {
                    set: old,
                    only_if: Vec::new(),
                }),
                written: XmpChange::Text(TextEdit {
                    set: done,
                    only_if: Vec::new(),
                }),
            };
        }
        (_, Held::Text(text)) => text.as_deref(),
        (_, Held::Keywords(_) | Held::Fields(_)) => None,
    };
    let previous = match change {
        XmpChange::Rating(_) => match text {
            None => Some(Rating::UNRATED),
            Some(text) => text
                .parse()
                .ok()
                .and_then(Rating::new)
                .filter(|rating| rating.stars().to_string() == text),
        }
        .map(XmpChange::Rating),
        XmpChange::Flag(_) => match text {
            None => Some(Flag::Unflagged),
            Some(text) => Flag::from_pick_text(text),
        }
        .map(XmpChange::Flag),
        // The text itself, not the colour it names now: the names may change before the undo.
        XmpChange::Label(_) => Some(XmpChange::Label(text.map(|text| Label::Custom(text.to_owned())))),
        XmpChange::Keywords(_) | XmpChange::Text(_) => None,
    };
    previous.map_or(Replaced::Unknown, |previous| Replaced::Value {
        previous,
        written: as_written(change, names),
    })
}

#[derive(Debug)]
pub enum SidecarError {
    /// The target is not an `.xmp` file.
    NotASidecar,
    /// The photo is gone, so no sidecar is written for it.
    ImageMissing,
    ReadOnly,
    /// Two files differ only in letter case.
    Ambiguous,
    /// Another program kept changing the file.
    Changed,
    /// The field no longer holds the value the caller expected, so it is left as it is.
    NotExpected,
    /// Nothing was written: a field does not hold what the change is conditional on ([`TextEdit::only_if`]).
    HeldBack,
    /// The document is refused and stays as it is.
    Xmp(XmpError),
    /// The JPEG is refused and stays as it is (never [`JpegXmpError::Xmp`], which is [`Self::Xmp`]).
    Jpeg(JpegXmpError),
    /// No backup could be made, so nothing was changed.
    Backup(io::Error),
    Io(io::Error),
    /// The swap failed half way or could not be checked; content that may be needed is in `kept` (for a JPEG, a whole
    /// photo).
    Stranded {
        error: io::Error,
        kept: PathBuf,
    },
}

impl std::fmt::Display for SidecarError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SidecarError::NotASidecar => f.write_str("not an XMP sidecar path"),
            SidecarError::ImageMissing => f.write_str("the photo no longer exists"),
            SidecarError::ReadOnly => f.write_str("the XMP file is read-only"),
            SidecarError::Ambiguous => f.write_str("several XMP files differ only in letter case"),
            SidecarError::Changed => f.write_str("another program is changing the XMP file"),
            SidecarError::NotExpected => f.write_str("the value in the XMP file has been changed since"),
            SidecarError::HeldBack => f.write_str("a value that was not to be replaced was kept"),
            SidecarError::Xmp(error) => error.fmt(f),
            SidecarError::Jpeg(error) => error.fmt(f),
            SidecarError::Backup(error) => write!(f, "no backup of the XMP file could be made: {error}"),
            SidecarError::Io(error) => error.fmt(f),
            SidecarError::Stranded { error, kept } => {
                let what = if holds_a_photo(kept) {
                    "a full copy of the photo (not only its metadata)"
                } else {
                    "the XMP content"
                };
                write!(f, "{error}; {what} is kept in {}", kept.display())
            }
        }
    }
}

impl std::error::Error for SidecarError {}

/// Whether `kept`, named `<target>.<hex>.<old|tmp>` by [`side_path`], stands beside a JPEG: it is then a whole photo.
fn holds_a_photo(kept: &Path) -> bool {
    kept.file_stem()
        .and_then(|stem| Path::new(stem).file_stem())
        .is_some_and(|target| extension_in(JPEG_EXTENSIONS, get_extension(&target.to_string_lossy())))
}

impl From<io::Error> for SidecarError {
    fn from(error: io::Error) -> Self {
        SidecarError::Io(error)
    }
}

impl From<XmpError> for SidecarError {
    fn from(error: XmpError) -> Self {
        SidecarError::Xmp(error)
    }
}

impl From<JpegXmpError> for SidecarError {
    fn from(error: JpegXmpError) -> Self {
        match error {
            JpegXmpError::Xmp(error) => SidecarError::Xmp(error),
            other => SidecarError::Jpeg(other),
        }
    }
}

pub struct SidecarWriter {
    pub(super) file_system: Arc<dyn FileSystem>,
    pub(super) replacer: Arc<dyn FileReplacer>,
    pub(super) clock: Arc<dyn Clock>,
    pub(super) backups: BackupStore,
    pub(super) max_jpeg_bytes: usize,
    lock: Option<PathBuf>,
    lock_wait: Duration,
}

/// A [`SidecarWriter`] holding its lock: [`SidecarWriter::locked`].
#[derive(Debug)]
pub struct LockedWriter<'a> {
    pub(super) writer: &'a SidecarWriter,
    _lock: Option<File>,
}

impl LockedWriter<'_> {
    /// [`SidecarWriter::write_seeded`] under the lock already held.
    pub fn write_seeded(
        &self,
        image: &Path,
        sidecar: &Path,
        change: &XmpChange,
        names: &LabelNames,
        expected: Option<&XmpChange>,
        seed: &XmpMetadata,
    ) -> Result<(WriteOutcome, Replaced), SidecarError> {
        self.writer.seeded_held(image, sidecar, change, names, expected, seed)
    }

    /// [`SidecarWriter::write_settings`] under the lock already held.
    pub fn write_settings(
        &self,
        image: &Path,
        sidecar: &Path,
        block: Option<&SettingsBlock>,
        expected: SettingsExpected<'_>,
        names: &LabelNames,
        seed: &XmpMetadata,
    ) -> Result<SettingsWrite, SidecarError> {
        self.writer.settings_held(image, sidecar, block, expected, names, seed)
    }
}

impl std::fmt::Debug for SidecarWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SidecarWriter")
            .field("backups", &self.backups)
            .finish_non_exhaustive()
    }
}

impl SidecarWriter {
    pub fn new(
        file_system: Arc<dyn FileSystem>,
        replacer: Arc<dyn FileReplacer>,
        clock: Arc<dyn Clock>,
        backups: BackupStore,
    ) -> Self {
        Self {
            file_system,
            replacer,
            clock,
            backups,
            max_jpeg_bytes: MAX_JPEG_FILE_BYTES,
            lock: None,
            lock_wait: WRITE_LOCK_WAIT,
        }
    }

    /// Hold the lock file `path` around the whole of every write, so that writers given the same path, in any process,
    /// take turns: without it, two of them that meet in the put-back can drop a change already reported as saved. A
    /// write that cannot get the lock in 5 s fails with [`SidecarError::Changed`]; one whose lock file cannot be
    /// created or opened fails with [`SidecarError::Io`], as the JSON stores do. Neither writes anything.
    ///
    /// The only lock taken while it is held is that of the backup usage count, which is never held while this one is
    /// waited for. A write blocks while it waits, so it belongs on a worker thread.
    #[must_use]
    pub fn with_lock(mut self, path: PathBuf) -> Self {
        self.lock = Some(path);
        self
    }

    /// Replaces the 5 s wait for the lock of [`with_lock`](Self::with_lock).
    #[must_use]
    pub fn with_lock_wait(mut self, wait: Duration) -> Self {
        self.lock_wait = wait;
        self
    }

    /// The lock of [`with_lock`](Self::with_lock), held until the result is dropped, for a change that reads or writes
    /// more than once. It is not re-entrant: meanwhile, write through the result only.
    pub fn locked(&self) -> Result<LockedWriter<'_>, SidecarError> {
        let file = match &self.lock {
            Some(path) => {
                Some(lock_file(self.file_system.as_ref(), path, self.lock_wait)?.ok_or(SidecarError::Changed)?)
            }
            None => None,
        };
        Ok(LockedWriter {
            writer: self,
            _lock: file,
        })
    }

    /// Refuse JPEG files above `max` bytes instead of [`MAX_JPEG_FILE_BYTES`].
    #[must_use]
    pub fn with_max_jpeg_bytes(mut self, max: usize) -> Self {
        self.max_jpeg_bytes = max;
        self
    }

    /// Apply `change` to the sidecar of `image`, creating it when there is none.
    pub fn write(
        &self,
        image: &Path,
        sidecar: &Path,
        change: &XmpChange,
        names: &LabelNames,
    ) -> Result<WriteOutcome, SidecarError> {
        self.write_replacing(image, sidecar, change, names, None)
            .map(|(outcome, _)| outcome)
    }

    /// [`write`](Self::write) that also says what it replaced. With `expected`, the change is made only while the field
    /// still holds what writing `expected` left there, checked against the bytes that are patched.
    pub fn write_replacing(
        &self,
        image: &Path,
        sidecar: &Path,
        change: &XmpChange,
        names: &LabelNames,
        expected: Option<&XmpChange>,
    ) -> Result<(WriteOutcome, Replaced), SidecarError> {
        self.write_seeded(image, sidecar, change, names, expected, &XmpMetadata::default())
    }

    /// [`write_replacing`](Self::write_replacing) where a sidecar this call creates starts with the values of `seed`,
    /// shown until now from elsewhere. An undo goes back to them.
    pub fn write_seeded(
        &self,
        image: &Path,
        sidecar: &Path,
        change: &XmpChange,
        names: &LabelNames,
        expected: Option<&XmpChange>,
        seed: &XmpMetadata,
    ) -> Result<(WriteOutcome, Replaced), SidecarError> {
        self.locked()?
            .write_seeded(image, sidecar, change, names, expected, seed)
    }

    fn seeded_held(
        &self,
        image: &Path,
        sidecar: &Path,
        change: &XmpChange,
        names: &LabelNames,
        expected: Option<&XmpChange>,
        seed: &XmpMetadata,
    ) -> Result<(WriteOutcome, Replaced), SidecarError> {
        if !is_sidecar_path(sidecar) || is_sidecar_path(image) {
            return Err(SidecarError::NotASidecar);
        }
        // Removals alone make no sidecar. Judged on what was asked: a change that a condition narrows to its removals
        // still takes them out of the values a new sidecar starts with.
        let only_removes = change.clears();
        for _ in 0..ATTEMPTS {
            if !self.file_system.file_exists(image) {
                return Err(SidecarError::ImageMissing);
            }
            let target = self.stored_path(sidecar)?;
            let date = self.clock.utc_now().to_json();
            let old = read_bytes(self.file_system.as_ref(), &target)?;
            // Decided for each attempt: a sidecar that appeared meanwhile gets only what was asked.
            let start = if old.is_none() {
                seeded(seed, names, &date)?
            } else {
                None
            };
            // Narrowed for each attempt, over the bytes that are patched. A new sidecar is judged by the seed itself,
            // which also knows the fields that could not be taken over.
            let (change, held_back) = permitted(change, || match &old {
                Some(old) => read_text(old),
                None => Ok(seed.text.as_deref().cloned().unwrap_or_default()),
            })?;
            let before = held(old.as_deref().or(start.as_deref()), &change)?;
            if let Some(expected) = expected
                && (old.is_none() || !before.is(expected, names))
            {
                return Err(SidecarError::NotExpected);
            }
            let done = match old {
                Some(old) => self.update(image, &target, &old, &change, names, &date)?,
                None if only_removes => Some(WriteOutcome::Unchanged),
                None => self.create(image, &target, &change, names, &date, start.as_deref())?,
            };
            if let Some(outcome) = done {
                let replaced = match outcome {
                    WriteOutcome::Unchanged if held_back => return Err(SidecarError::HeldBack),
                    WriteOutcome::Unchanged => Replaced::Nothing,
                    WriteOutcome::Created | WriteOutcome::Updated => restoring(&change, &before, names),
                };
                return Ok((outcome, replaced));
            }
        }
        Err(SidecarError::Changed)
    }

    /// Write the develop settings `block` into the sidecar of `image`, `None` removing the app's own. A sidecar this
    /// call creates starts with the values of `seed`, as in [`write_seeded`](Self::write_seeded). Settings of another
    /// program are [`XmpError::ForeignSettings`] and the file is left alone.
    pub fn write_settings(
        &self,
        image: &Path,
        sidecar: &Path,
        block: Option<&SettingsBlock>,
        expected: SettingsExpected<'_>,
        names: &LabelNames,
        seed: &XmpMetadata,
    ) -> Result<SettingsWrite, SidecarError> {
        self.locked()?
            .write_settings(image, sidecar, block, expected, names, seed)
    }

    fn settings_held(
        &self,
        image: &Path,
        sidecar: &Path,
        block: Option<&SettingsBlock>,
        expected: SettingsExpected<'_>,
        names: &LabelNames,
        seed: &XmpMetadata,
    ) -> Result<SettingsWrite, SidecarError> {
        if !is_sidecar_path(sidecar) || is_sidecar_path(image) {
            return Err(SidecarError::NotASidecar);
        }
        for _ in 0..ATTEMPTS {
            if !self.file_system.file_exists(image) {
                return Err(SidecarError::ImageMissing);
            }
            let target = self.stored_path(sidecar)?;
            let date = self.clock.utc_now().to_json();
            let old = read_bytes(self.file_system.as_ref(), &target)?;
            let state = match &old {
                Some(old) => settings_state(old)?,
                None => SettingsState::Absent,
            };
            let previous = match state {
                SettingsState::Foreign => return Err(XmpError::ForeignSettings.into()),
                SettingsState::Absent => None,
                SettingsState::Ours(held) => Some(held),
            };
            let as_expected = match expected {
                SettingsExpected::Anything => true,
                // An undo never creates a sidecar.
                SettingsExpected::Absent => old.is_some() && previous.is_none(),
                SettingsExpected::Digest(digest) => previous.as_ref().is_some_and(|held| held.digest() == digest),
            };
            if !as_expected {
                return Err(SidecarError::NotExpected);
            }
            let done = match &old {
                Some(old) => {
                    if self.replacer.is_read_only(&target)? {
                        return Err(SidecarError::ReadOnly);
                    }
                    match patch_settings(old, block, &date)? {
                        None => Some(WriteOutcome::Unchanged),
                        Some(new) => {
                            self.backups
                                .save(self.replacer.as_ref(), &target, old)
                                .map_err(SidecarError::Backup)?;
                            self.commit(Kind::Sidecar, image, &target, old, new)?
                        }
                    }
                }
                None if block.is_none() => Some(WriteOutcome::Unchanged),
                None => {
                    let start = seeded(seed, names, &date)?;
                    let start = start.as_deref().unwrap_or(TEMPLATE.as_bytes());
                    match patch_settings(start, block, &date)? {
                        Some(new) => self.publish(image, &target, &new)?,
                        None => Some(WriteOutcome::Unchanged),
                    }
                }
            };
            if let Some(outcome) = done {
                return Ok(SettingsWrite { outcome, previous });
            }
        }
        Err(SidecarError::Changed)
    }

    /// The path with links resolved and the letter case the file has on disk.
    pub(super) fn stored_path(&self, sidecar: &Path) -> Result<PathBuf, SidecarError> {
        let real = self.file_system.resolve_real_path(sidecar)?;
        let mut names = self.file_system.get_stored_file_names(&real)?;
        if names.len() > 1 {
            return Err(SidecarError::Ambiguous);
        }
        Ok(match (names.pop(), real.parent()) {
            (Some(name), Some(parent)) => parent.join(name),
            _ => real,
        })
    }

    /// `None`: a sidecar appeared meanwhile, try again. `start`: the document it begins from, else the empty one.
    fn create(
        &self,
        image: &Path,
        target: &Path,
        change: &XmpChange,
        names: &LabelNames,
        date: &str,
        start: Option<&[u8]>,
    ) -> Result<Option<WriteOutcome>, SidecarError> {
        // Unchanged by `change`, a document with values from elsewhere is still written: it is what the user asked for.
        let new = match (patch(start.unwrap_or(TEMPLATE.as_bytes()), change, names, date)?, start) {
            (Some(new), _) => new,
            (None, Some(start)) => start.to_vec(),
            (None, None) => return Ok(Some(WriteOutcome::Unchanged)),
        };
        self.publish(image, target, &new)
    }

    /// Create `target` with `new`. `None`: a sidecar appeared meanwhile, try again.
    fn publish(&self, image: &Path, target: &Path, new: &[u8]) -> Result<Option<WriteOutcome>, SidecarError> {
        let file_system = self.file_system.as_ref();
        let temp = side_path(target, "tmp");
        write_new(file_system, &temp, new)?;
        if !file_system.file_exists(image) {
            discard(file_system, &temp);
            return Err(SidecarError::ImageMissing);
        }
        // Never overwrites.
        if let Err(error) = file_system.move_file(&temp, target) {
            discard(file_system, &temp);
            return if file_system.file_exists(target) {
                Ok(None)
            } else {
                Err(error.into())
            };
        }
        Ok(Some(WriteOutcome::Created))
    }

    /// `None`: the sidecar changed meanwhile, try again.
    fn update(
        &self,
        image: &Path,
        target: &Path,
        old: &[u8],
        change: &XmpChange,
        names: &LabelNames,
        date: &str,
    ) -> Result<Option<WriteOutcome>, SidecarError> {
        if self.replacer.is_read_only(target)? {
            return Err(SidecarError::ReadOnly);
        }
        let Some(new) = patch(old, change, names, date)? else {
            return Ok(Some(WriteOutcome::Unchanged));
        };
        self.backups
            .save(self.replacer.as_ref(), target, old)
            .map_err(SidecarError::Backup)?;
        self.commit(Kind::Sidecar, image, target, old, new)
    }

    /// Swap `new` in for `target`, which was read as `old`. `None`: the file changed meanwhile, try again.
    pub(super) fn commit(
        &self,
        kind: Kind,
        image: &Path,
        target: &Path,
        old: &[u8],
        new: Vec<u8>,
    ) -> Result<Option<WriteOutcome>, SidecarError> {
        let file_system = self.file_system.as_ref();
        let temp = side_path(target, "tmp");
        write_new(file_system, &temp, &new)?;
        if let Kind::Jpeg { .. } = kind {
            // The check of the new bytes has to cover what reached the disk, not only what is in memory.
            match read_up_to(file_system, &temp, kind.limit()) {
                Ok(Some(written)) if written == new => {}
                other => {
                    discard(file_system, &temp);
                    other?;
                    return Err(JpegXmpError::Unverified.into());
                }
            }
        }
        let unchanged = read_up_to(file_system, target, kind.limit()).map(|now| now.as_deref() == Some(old));
        if !matches!(unchanged, Ok(true)) || !file_system.file_exists(image) {
            discard(file_system, &temp);
            unchanged?;
            // The next attempt reports a missing photo.
            return Ok(None);
        }
        let displaced = side_path(target, "old");
        self.swap(target, &temp, &displaced)?;

        match read_up_to(file_system, &displaced, kind.limit()) {
            Ok(Some(swapped_out)) if swapped_out == old => {
                discard(file_system, &displaced);
                Ok(Some(WriteOutcome::Updated))
            }
            // Another program saved between the last read and the swap: put its file back.
            Ok(Some(theirs)) => {
                if let Err(error) = self.keep_copy(kind, target, &theirs) {
                    return Err(SidecarError::Stranded { error, kept: displaced });
                }
                self.put_back(kind, target, displaced, theirs, new)?;
                Ok(None)
            }
            // Not checkable: keep the old file next to the sidecar.
            Ok(None) | Err(_) if matches!(kind, Kind::Sidecar) => Ok(Some(WriteOutcome::Updated)),
            // A JPEG that was not compared may be another program's newer photo: not a success.
            Err(error) => Err(SidecarError::Stranded { error, kept: displaced }),
            Ok(None) => Err(io::Error::other("the replaced photo disappeared before it could be checked").into()),
        }
    }

    /// Replace `target` by `replacement`; on failure `target` still holds the old content and `replacement` is gone.
    fn swap(&self, target: &Path, replacement: &Path, displaced: &Path) -> Result<(), SidecarError> {
        let Err(error) = self.replacer.replace(target, replacement, displaced) else {
            return Ok(());
        };
        let file_system = self.file_system.as_ref();
        // Nothing under `displaced`: another program removed or renamed the sidecar, so nothing is stranded.
        if !file_system.file_exists(target)
            && file_system.move_file(displaced, target).is_err()
            && file_system.file_exists(displaced)
        {
            // Both files stay where they are.
            return Err(SidecarError::Stranded {
                error,
                kept: displaced.to_path_buf(),
            });
        }
        discard(file_system, replacement);
        Err(error.into())
    }

    /// Back another program's sidecar content up. An oversized file is read only in part, so no copy is made of it;
    /// it is never deleted either. A JPEG is not copied: it is not deleted unless this call wrote it.
    fn keep_copy(&self, kind: Kind, target: &Path, bytes: &[u8]) -> io::Result<()> {
        if matches!(kind, Kind::Sidecar) && bytes.len() <= MAX_XMP_BYTES {
            self.backups.save(self.replacer.as_ref(), target, bytes)?;
        }
        Ok(())
    }

    /// Delete a file holding `bytes` if [`Kind::may_discard`] allows it, and say whether it did.
    fn retire(&self, kind: Kind, path: &Path, bytes: &[u8], ours: bool) -> bool {
        let may = kind.may_discard(bytes, ours);
        if may {
            discard(self.file_system.as_ref(), path);
        }
        may
    }

    /// Give `target`, which holds `expected` (what this call wrote), the content of `incoming` (another program's,
    /// `incoming_bytes`). A save that lands meanwhile is newer and goes back the same way.
    fn put_back(
        &self,
        kind: Kind,
        target: &Path,
        mut incoming: PathBuf,
        mut incoming_bytes: Vec<u8>,
        mut expected: Vec<u8>,
    ) -> Result<(), SidecarError> {
        let file_system = self.file_system.as_ref();
        let mut ours = true;
        for _ in 0..PUT_BACK_ROUNDS {
            let removed = side_path(target, "old");
            if let Err(error) = self.replacer.replace(target, &incoming, &removed) {
                return Err(self.recover(kind, target, &incoming, &removed, (&expected, ours), error));
            }
            let bytes = match read_up_to(file_system, &removed, kind.limit()) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => return Ok(()),
                Err(error) => return Err(SidecarError::Stranded { error, kept: removed }),
            };
            if bytes == expected {
                if !self.retire(kind, &removed, &bytes, ours) && matches!(kind, Kind::Jpeg { .. }) {
                    return Err(SidecarError::Stranded {
                        error: io::Error::other("another program saved twice; its earlier version is kept"),
                        kept: removed,
                    });
                }
                return Ok(());
            }
            if let Err(error) = self.keep_copy(kind, target, &bytes) {
                return Err(SidecarError::Stranded { error, kept: removed });
            }
            expected = std::mem::replace(&mut incoming_bytes, bytes);
            ours = false;
            incoming = removed;
        }
        Err(SidecarError::Stranded {
            error: io::Error::other("another program keeps saving the XMP file"),
            kept: incoming,
        })
    }

    /// The swap of [`put_back`](Self::put_back) failed: leave the newest external content as `target`. `expected` is
    /// what `target` held before that swap and whether this call wrote it.
    fn recover(
        &self,
        kind: Kind,
        target: &Path,
        incoming: &Path,
        removed: &Path,
        expected: (&[u8], bool),
        error: io::Error,
    ) -> SidecarError {
        let (expected, ours) = expected;
        let file_system = self.file_system.as_ref();
        if file_system.file_exists(target) {
            return if file_system.file_exists(incoming) {
                SidecarError::Stranded {
                    error,
                    kept: incoming.to_path_buf(),
                }
            } else {
                error.into()
            };
        }
        // `target` was renamed to `removed`, or another program took it away.
        let renamed = file_system.file_exists(removed);
        let newer =
            renamed && !matches!(read_up_to(file_system, removed, kind.limit()), Ok(Some(ref now)) if now == expected);
        let source = if newer { removed } else { incoming };
        if file_system.move_file(source, target).is_err()
            && let Some(kept) = [source, incoming, removed]
                .into_iter()
                .find(|path| file_system.file_exists(path))
        {
            return SidecarError::Stranded {
                error,
                kept: kept.to_path_buf(),
            };
        }
        let spare = if newer {
            if let Ok(Some(older)) = read_up_to(file_system, incoming, kind.limit()) {
                self.retire(kind, incoming, &older, false);
            }
            Some(incoming)
        } else if renamed {
            self.retire(kind, removed, expected, ours);
            Some(removed)
        } else {
            None
        };
        match spare {
            // A JPEG that stays beside the photo is named, so that it is not forgotten.
            Some(kept) if matches!(kind, Kind::Jpeg { .. }) && file_system.file_exists(kept) => {
                SidecarError::Stranded {
                    error,
                    kept: kept.to_path_buf(),
                }
            }
            _ => error.into(),
        }
    }
}
