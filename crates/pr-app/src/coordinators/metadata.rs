//! Rating, flag, label, keyword and text writes. Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, R5a).
//!
//! The view model fixes the target photo at the key press and hands the change to this coordinator, which never reads or
//! writes a file on the UI thread:
//!
//! - writes have their own queue, not the `FileActionGate`: one waiting value per photo and field, the last key wins;
//!   a keyword change adds to or removes from a list and a text change names only some fields, so each one waits and
//!   is written in order;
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
//!   succeed later is offered once more. Memory only, no journal;
//! - a batch ([`MetadataCoordinator::submit_batch`], or [`MetadataCoordinator::submit_batch_each`] with a value per
//!   photo) is one such write per photo, queued in one pass; its records are collected and undone together ([`MetadataCoordinator::take_undo_batch`]);
//! - with the JPEG switch on (R7b) a change goes to two places: the sidecar, when the photo gets one, and the XMP inside
//!   the JPEG ([`WriteRequest`]). Each place succeeds or fails on its own, and an undo remembers each one's old value;
//! - what was written is noted for the index of the library folders ([`MetadataCoordinator::set_library_follow`]);
//! - develop settings ([`MetadataCoordinator::submit_settings`]) wait in the same queue, under the same holds, and have
//!   an Undo of their own;
//! - [`MetadataCoordinator::submit_log_undo`] takes back changes another process recorded. They are never offered to
//!   Undo.

use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::io;
use std::mem::{Discriminant, discriminant};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;

use pr_core::abstractions::{Clock, FileReplacer, FileStat, FileSystem, UiAction};
use pr_core::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension};
use pr_core::file_actions::rename::PathKeyMap;
use pr_core::library::index::LibraryFollow;
use pr_core::library::json_store::LOCK_HANDOVER;
use pr_core::metadata::{
    BackupStore, BackupUsage, Flag, LabelNames, Rating, Replaced, SettingsBlock, SettingsExpected, SettingsRefusal,
    SettingsWrite, SidecarError, SidecarWriter, TargetRefusal, TextEdit, TextField, TextValues, WriteOutcome,
    XmpChange, XmpError, XmpMetadata, metadata_key, read, read_jpeg_xmp, read_photo_sidecar, read_text,
    settings_target, sidecar_target, try_read_jpeg_xmp,
};
use pr_core::settings::metadata_settings::{MetadataSettings, MetadataSettingsFile, MetadataTemplate};
use pr_core::text::dotnet_path::{get_directory_name, get_file_name, get_file_name_without_extension};
use pr_core::text::{eq_ignore_case, ignore_case_key};

use crate::coordinators::collection_paths::mark_library_later;
use crate::coordinators::zoom_detail::{BackgroundRunner, catch_job};
pub use crate::localization::feature_texts::Place;
use crate::localization::feature_texts::{FeatureText, ValueText, text_for};
use crate::localization::settings_xmp_texts;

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
    /// An undo of a change in a JPEG while writing into JPEG files is switched off.
    JpegSwitchedOff,
    /// The old value of one place cannot be written, so an undo left it.
    OldValueUnknown,
    /// Only the JPEG was to be written, and that failed.
    InJpeg(Box<MetadataFailure>),
    /// Two places were to be written: `saved` was, the other one failed with `cause`.
    Partly {
        saved: Place,
        cause: Box<MetadataFailure>,
    },
    /// The photo gets no develop settings.
    SettingsRefused(SettingsRefusal),
    /// `metadata-settings.json` says saving settings is off, and this window did not switch it off itself.
    SettingsSwitchedOff,
}

/// One write of develop settings.
#[derive(Debug, Clone, Copy)]
pub struct SettingsRequest<'a> {
    /// The RAW whose sidecar is written.
    pub photo: &'a str,
    /// `None` removes the app's own settings.
    pub block: Option<&'a SettingsBlock>,
    pub expected: SettingsExpected<'a>,
    /// The JPEG of the pair whose values a new sidecar starts with.
    pub jpeg: Option<&'a str>,
}

/// The part of a change that goes into a JPEG's own XMP.
#[derive(Debug, Clone, Copy)]
pub struct JpegRequest<'a> {
    pub path: &'a str,
    pub change: &'a XmpChange,
    /// Set for an undo, as [`MetadataWriter::write`].
    pub expected: Option<&'a XmpChange>,
}

/// One change and the places it goes to.
#[derive(Debug, Clone, Copy)]
pub struct WriteRequest<'a> {
    /// The change of the sidecar, with its `expected`.
    pub change: &'a XmpChange,
    pub expected: Option<&'a XmpChange>,
    /// False for an undo that only concerns the JPEG.
    pub sidecar: bool,
    pub jpeg: Option<JpegRequest<'a>>,
}

/// A photo the write changed, with its stat before and after.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rewritten {
    pub path: String,
    pub before: FileStat,
    pub after: FileStat,
}

/// What became of each place of a [`WriteRequest`]; `None`: not tried (the photo gets no sidecar, or a new one could
/// not take over the keywords of the JPEG because they are refused).
#[derive(Debug)]
pub struct WriteReport {
    pub sidecar: Option<Result<Replaced, MetadataFailure>>,
    pub jpeg: Option<Result<Replaced, MetadataFailure>>,
    pub rewritten: Option<Rewritten>,
}

impl WriteReport {
    fn succeeded(&self) -> bool {
        matches!(self.sidecar, Some(Ok(_))) || matches!(self.jpeg, Some(Ok(_)))
    }
}

/// Saves one change of one photo. Called on the worker thread only.
pub trait MetadataWriter: Send + Sync {
    /// Returns what was replaced. With `expected` (an undo: the `written` of [`Replaced::Value`]), nothing is changed
    /// unless the field still holds what writing `expected` left there ([`SidecarError::NotExpected`]).
    fn write(&self, photo: &str, change: &XmpChange, expected: Option<&XmpChange>)
    -> Result<Replaced, MetadataFailure>;

    /// [`write`](Self::write) for every place of `request`. A writer without JPEG support writes the sidecar only.
    fn write_places(&self, photo: &str, request: &WriteRequest<'_>) -> WriteReport {
        WriteReport {
            sidecar: Some(self.write(photo, request.change, request.expected)),
            jpeg: None,
            rewritten: None,
        }
    }

    /// Called between two writes of one worker, after one that rewrote a photo and so held the write lock for long.
    fn give_way(&self) {}

    /// Writes or removes develop settings; a writer without that support fails.
    fn write_settings(&self, request: &SettingsRequest<'_>) -> Result<SettingsWrite, MetadataFailure> {
        let _ = request;
        Err(MetadataFailure::Sidecar(SidecarError::Io(io::Error::from(
            io::ErrorKind::Unsupported,
        ))))
    }

    /// What the sidecar of `photo` (or, with the JPEG switch on and no sidecar, the JPEG) says now; empty for a photo without one or with one the parser refuses, `None` when
    /// it cannot be read just now (the values already known then stay).
    fn read(&self, photo: &str) -> Option<XmpMetadata> {
        let _ = photo;
        None
    }
}

/// [`MetadataWriter::read`] of both production writers. `names` is asked only when there is a document to parse. The
/// sidecar wins; with `embedded`, a JPEG without one shows the XMP inside itself.
fn shown_values(
    file_system: &dyn FileSystem,
    photo: &str,
    embedded: bool,
    names: impl FnOnce() -> LabelNames,
) -> Option<XmpMetadata> {
    match read_photo_sidecar(file_system, photo).ok()? {
        None if embedded && extension_in(JPEG_EXTENSIONS, get_extension(photo)) => {
            read_jpeg_xmp(file_system, photo, &names()).ok()
        }
        None => Some(XmpMetadata::default()),
        // A document the parser refuses shows nothing: what it held before is not on disk any more.
        Some(bytes) => Some(read(&bytes, &names()).unwrap_or_default()),
    }
}

/// What the app shows for `photo` with these settings, for a process without a window: the sidecar first, else (with
/// `jpeg_xmp`) the XMP inside a JPEG. `None` when it cannot be read now.
pub fn shown_photo_values(fs: &dyn FileSystem, photo: &str, settings: &MetadataSettings) -> Option<XmpMetadata> {
    shown_values(fs, photo, settings.jpeg_xmp, || settings.label_names.clone())
}

/// Why [`SettingsMetadataWriter::write_sidecar_only`] saved nothing.
#[derive(Debug)]
pub enum SidecarOnlyFailure {
    /// The value to remove is held only inside the JPEG.
    ValueInJpeg,
    /// The JPEG's values could not be taken over.
    JpegUnreadable(io::Error),
    Metadata(MetadataFailure),
}

impl From<MetadataFailure> for SidecarOnlyFailure {
    fn from(failure: MetadataFailure) -> Self {
        Self::Metadata(failure)
    }
}

/// Holds no path, so it can be logged.
impl fmt::Display for SidecarOnlyFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::ValueInJpeg => "the value to remove is held only inside the JPEG",
            Self::JpegUnreadable(_) => "the values inside the JPEG could not be taken over",
            Self::Metadata(_) => "the sidecar was not written",
        })
    }
}

impl std::error::Error for SidecarOnlyFailure {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::JpegUnreadable(error) => Some(error),
            Self::ValueInJpeg | Self::Metadata(_) => None,
        }
    }
}

/// Whether `values` show something that the clearing `change` would remove.
fn shows(values: &XmpMetadata, change: &XmpChange) -> bool {
    match change {
        XmpChange::Rating(_) => values.rating.is_some_and(|rating| rating != Rating::UNRATED),
        XmpChange::Flag(_) => values.flag.is_some_and(|flag| flag != Flag::Unflagged),
        XmpChange::Label(_) => values.label.is_some(),
        XmpChange::Keywords(edit) => edit
            .remove
            .iter()
            .any(|word| values.keywords.iter().any(|held| eq_ignore_case(held, word))),
        XmpChange::Text(edit) => values.text.as_deref().is_some_and(|text| {
            let (edit, _) = edit.narrowed(text);
            edit.set.iter().any(|&(field, _)| !text.get(field).is_empty())
        }),
    }
}

/// Whether a condition of `change` keeps a field of `values` as it is.
fn holds_back(values: &XmpMetadata, change: &XmpChange) -> bool {
    match change {
        XmpChange::Text(edit) => edit.narrowed(&values.text.as_deref().cloned().unwrap_or_default()).1,
        _ => false,
    }
}

/// The failed lock of a change, told again for its other place.
fn again(error: &SidecarError) -> SidecarError {
    match error {
        SidecarError::Io(error) => SidecarError::Io(io::Error::new(error.kind(), error.to_string())),
        _ => SidecarError::Changed,
    }
}

/// The first JPEG with the base name of `photo` in its folder.
fn jpeg_beside(fs: &dyn FileSystem, photo: &str) -> io::Result<Option<String>> {
    let Some(directory) = get_directory_name(photo) else {
        return Ok(None);
    };
    let base = get_file_name_without_extension(photo);
    Ok(fs
        .enumerate_files(Path::new(&directory), &format!("{base}.*"))?
        .into_iter()
        .filter_map(|path| path.into_os_string().into_string().ok())
        .find(|path| {
            extension_in(JPEG_EXTENSIONS, get_extension(path))
                && eq_ignore_case(get_file_name_without_extension(path), base)
        }))
}

/// What a write of what [`SidecarMetadataWriter::over_shown`] left says: a field left out is held back, so a write that
/// changed nothing else says so.
fn told(left_out: bool, done: Result<Replaced, SidecarError>) -> Result<Replaced, SidecarError> {
    match done {
        Ok(Replaced::Nothing) if left_out => Err(SidecarError::HeldBack),
        done => done,
    }
}

/// Where [`SidecarMetadataWriter::over_shown`] finds the texts of the JPEG.
#[derive(Clone, Copy)]
enum Inside<'a> {
    /// The values a new sidecar starts with, already read from the JPEG.
    Seed(&'a XmpMetadata),
    /// The JPEG is only judged: it is not opened when that would download it.
    Judged,
    /// The JPEG gets the write too, so opening it downloads nothing more.
    Written,
}

/// The production [`MetadataWriter`]: the sidecar rules of `pr_core::metadata` over the safe writer.
pub struct SidecarMetadataWriter {
    file_system: Arc<dyn FileSystem>,
    writer: SidecarWriter,
    label_names: Box<dyn Fn() -> LabelNames + Send + Sync>,
    /// Whether opening a file would download it.
    cloud_only: fn(&Path) -> bool,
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
            cloud_only: |_| false,
        }
    }

    /// The texts inside the JPEG that belongs to `photo`: `jpeg` when given, else the photo itself or the one beside it.
    /// Empty without one; `None` when they are not known. `written`: the caller writes into that JPEG anyway.
    fn texts_of_jpeg(&self, photo: &str, jpeg: Option<&str>, names: &LabelNames, written: bool) -> Option<TextValues> {
        let file_system = self.file_system.as_ref();
        let jpeg = match jpeg {
            Some(jpeg) => jpeg.to_owned(),
            None if extension_in(JPEG_EXTENSIONS, get_extension(photo)) => photo.to_owned(),
            None => match jpeg_beside(file_system, photo).ok()? {
                Some(jpeg) => jpeg,
                None => return Some(TextValues::default()),
            },
        };
        if !written && (self.cloud_only)(Path::new(&jpeg)) {
            return None;
        }
        match try_read_jpeg_xmp(file_system, &jpeg, names) {
            Ok(values) => Some(values.text.as_deref().cloned().unwrap_or_default()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Some(TextValues::default()),
            Err(_) => None,
        }
    }

    /// `change` as the sidecar of `photo` may take it, when it has conditions and is no undo, and whether a field was
    /// left out. A field the sidecar has no value for still shows the one inside the JPEG, so it is written only when a
    /// condition names that value or it is the wanted one. [`SidecarError::HeldBack`] when no field is left. Call it under
    /// the write lock.
    fn over_shown<'a>(
        &self,
        photo: &str,
        jpeg: Option<&str>,
        names: &LabelNames,
        expected: Option<&XmpChange>,
        change: &'a XmpChange,
        source: Inside<'_>,
    ) -> Result<(Cow<'a, XmpChange>, bool), SidecarError> {
        let edit = match change {
            XmpChange::Text(edit) if expected.is_none() && !edit.only_if.is_empty() => edit,
            _ => return Ok((Cow::Borrowed(change), false)),
        };
        let sidecar = match read_photo_sidecar(self.file_system.as_ref(), photo).map_err(SidecarError::Io)? {
            Some(bytes) => match read_text(&bytes) {
                Ok(texts) => texts,
                // The write refuses the document and says why.
                Err(_) => return Ok((Cow::Borrowed(change), false)),
            },
            None => TextValues::default(),
        };
        // A removal hides nothing: the value inside the JPEG is shown again.
        let open = |field: TextField, wanted: &[String]| {
            !wanted.is_empty()
                && edit.only_if.iter().any(|(named, _)| *named == field)
                && !sidecar.is_refused(field)
                && sidecar.get(field).is_empty()
        };
        if !edit.set.iter().any(|(field, wanted)| open(*field, wanted)) {
            return Ok((Cow::Borrowed(change), false));
        }
        let inside = match source {
            Inside::Seed(seed) => Some(seed.text.as_deref().cloned().unwrap_or_default()),
            Inside::Judged => self.texts_of_jpeg(photo, jpeg, names, false),
            Inside::Written => self.texts_of_jpeg(photo, jpeg, names, true),
        };
        let mut set = Vec::with_capacity(edit.set.len());
        let mut only_if = edit.only_if.clone();
        for (field, wanted) in &edit.set {
            let field = *field;
            if open(field, wanted) {
                let Some(inside) = &inside else {
                    continue;
                };
                if inside.is_refused(field) {
                    continue;
                }
                let shown = inside.get(field);
                if !shown.is_empty() {
                    let named = edit
                        .only_if
                        .iter()
                        .filter(|(named, _)| *named == field)
                        .all(|(_, old)| old.as_slice() == shown);
                    if !named && wanted.as_slice() != shown {
                        continue;
                    }
                    // The condition becomes what the document that gets the write holds: a new sidecar is judged by the
                    // seed, one that is there has nothing.
                    only_if.retain(|(named, _)| *named != field);
                    let held = match source {
                        Inside::Seed(_) => shown.to_vec(),
                        Inside::Judged | Inside::Written => Vec::new(),
                    };
                    only_if.push((field, held));
                }
            }
            set.push((field, wanted.clone()));
        }
        let left_out = set.len() < edit.set.len();
        if set.is_empty() {
            return Err(SidecarError::HeldBack);
        }
        Ok((Cow::Owned(XmpChange::Text(TextEdit { set, only_if })), left_out))
    }

    /// [`MetadataWriter::write`], with the JPEG that belongs to `photo` when the caller knows it.
    fn write_shown(
        &self,
        photo: &str,
        jpeg: Option<&str>,
        change: &XmpChange,
        expected: Option<&XmpChange>,
    ) -> Result<Replaced, MetadataFailure> {
        let target = sidecar_target(self.file_system.as_ref(), photo)
            .map_err(MetadataFailure::Folder)?
            .map_err(MetadataFailure::Refused)?;
        let names = (self.label_names)();
        let locked = self.writer.locked().map_err(MetadataFailure::Sidecar)?;
        let (change, left_out) = self
            .over_shown(photo, jpeg, &names, expected, change, Inside::Judged)
            .map_err(MetadataFailure::Sidecar)?;
        let done = locked
            .write_seeded(
                &target.image,
                &target.sidecar,
                &change,
                &names,
                expected,
                &XmpMetadata::default(),
            )
            .map(|(_, replaced)| replaced);
        told(left_out, done).map_err(MetadataFailure::Sidecar)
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
        self.write_shown(photo, None, change, expected)
    }

    fn write_places(&self, photo: &str, request: &WriteRequest<'_>) -> WriteReport {
        let Some(jpeg) = request.jpeg else {
            return WriteReport {
                sidecar: Some(self.write(photo, request.change, request.expected)),
                jpeg: None,
                rewritten: None,
            };
        };
        let names = (self.label_names)();
        // Held across both places: another writer in between would make a sidecar from the values this change removes.
        let locked = self.writer.locked();
        let sidecar = match request
            .sidecar
            .then(|| sidecar_target(self.file_system.as_ref(), photo))
        {
            Some(Ok(Ok(target))) => match &locked {
                Err(error) => Some(Err(MetadataFailure::Sidecar(again(error)))),
                Ok(locked) => {
                    // A new sidecar is what gets shown, so it starts with the values the JPEG showed until now. Read
                    // before the JPEG is written.
                    let adds =
                        matches!(request.change, XmpChange::Keywords(edit) if !edit.exact && !edit.add.is_empty());
                    let creates = match request.change {
                        XmpChange::Keywords(_) => adds,
                        // An undo (`expected`) never creates a sidecar.
                        change => !change.clears() && request.expected.is_none(),
                    };
                    let removes_conditionally = is_conditional(request.change) && request.change.clears();
                    // The disk is asked only where the answer matters.
                    let absent = (creates || removes_conditionally) && !self.file_system.file_exists(&target.sidecar);
                    // A condition is judged by the texts inside the JPEG, so XMP the parser refuses (for a rating, say)
                    // must not count as "nothing set".
                    let seed_from = if is_conditional(request.change) {
                        try_read_jpeg_xmp
                    } else {
                        read_jpeg_xmp
                    };
                    let shown = if creates && absent {
                        seed_from(self.file_system.as_ref(), jpeg.path, &names).or_else(|error| {
                            // A JPEG that is gone shows no word: the RAW still gets its rating, flag or label.
                            if !adds && error.kind() == io::ErrorKind::NotFound {
                                Ok(XmpMetadata::default())
                            } else {
                                Err(error)
                            }
                        })
                    } else {
                        Ok(XmpMetadata::default())
                    };
                    match shown {
                        // No sidecar: it would hide the words that could not be taken over. The JPEG write refuses such
                        // lists too and says why. A rating, flag or label still gets its sidecar: a refused list shows no
                        // word that it could hide.
                        Ok(values) if adds && values.keywords_refused => None,
                        // Removals make no sidecar, so there is nothing here to judge the condition by: the JPEG's answer
                        // is the only one.
                        Ok(_) if absent && removes_conditionally => None,
                        Ok(values) => Some(
                            self.over_shown(
                                photo,
                                Some(jpeg.path),
                                &names,
                                request.expected,
                                request.change,
                                if creates && absent {
                                    Inside::Seed(&values)
                                } else {
                                    Inside::Written
                                },
                            )
                            .and_then(|(change, left_out)| {
                                let done = locked
                                    .write_seeded(
                                        &target.image,
                                        &target.sidecar,
                                        &change,
                                        &names,
                                        request.expected,
                                        &values,
                                    )
                                    .map(|(_, replaced)| replaced);
                                told(left_out, done)
                            })
                            .map_err(MetadataFailure::Sidecar),
                        ),
                        // Without the JPEG's words a new sidecar would hide them for good.
                        Err(error) => Some(Err(MetadataFailure::Sidecar(SidecarError::Io(error)))),
                    }
                }
            },
            Some(Err(error)) => Some(Err(MetadataFailure::Folder(error))),
            // A pair shown as its RAW: that RAW gets nothing, which must be said. Not told by comparing the paths: a lone
            // JPEG renamed while its change waited keeps its old name in `photo`.
            Some(Ok(Err(refusal))) if !extension_in(JPEG_EXTENSIONS, get_extension(photo)) => {
                Some(Err(MetadataFailure::Refused(refusal)))
            }
            // The photo gets no sidecar: the JPEG is the only place.
            Some(Ok(Err(_))) | None => None,
        };
        let mut rewritten = None;
        let embedded = locked
            .and_then(|locked| locked.write_jpeg_stamped(Path::new(jpeg.path), jpeg.change, &names, jpeg.expected))
            .map(|(_, replaced, restamp)| {
                rewritten = restamp.map(|restamp| Rewritten {
                    path: jpeg.path.to_owned(),
                    before: restamp.before,
                    after: restamp.after,
                });
                replaced
            })
            .map_err(MetadataFailure::Sidecar);
        WriteReport {
            sidecar,
            jpeg: Some(embedded),
            rewritten,
        }
    }

    fn read(&self, photo: &str) -> Option<XmpMetadata> {
        shown_values(self.file_system.as_ref(), photo, false, || (self.label_names)())
    }

    fn write_settings(&self, request: &SettingsRequest<'_>) -> Result<SettingsWrite, MetadataFailure> {
        let target = settings_target(self.file_system.as_ref(), request.photo)
            .map_err(MetadataFailure::Folder)?
            .map_err(MetadataFailure::SettingsRefused)?;
        let names = (self.label_names)();
        // From before the JPEG is read, so that the seed is still its value when the sidecar is made.
        let locked = self.writer.locked().map_err(MetadataFailure::Sidecar)?;
        let creates = request.block.is_some() && !self.file_system.file_exists(&target.sidecar);
        let seed = match request.jpeg.filter(|_| creates) {
            Some(jpeg) => match read_jpeg_xmp(self.file_system.as_ref(), jpeg, &names) {
                Ok(values) => values,
                Err(error) if error.kind() == io::ErrorKind::NotFound => XmpMetadata::default(),
                // Without the JPEG's values a new sidecar would hide them for good.
                Err(error) => return Err(MetadataFailure::Sidecar(SidecarError::Io(error))),
            },
            None => XmpMetadata::default(),
        };
        locked
            .write_settings(
                &target.image,
                &target.sidecar,
                request.block,
                request.expected,
                &names,
                &seed,
            )
            .map_err(MetadataFailure::Sidecar)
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
    /// Rust-only (R7b): whether ratings are also written into JPEG files.
    fn load_jpeg_xmp(&self) -> bool {
        false
    }
    /// The window now shows, or stops showing, the XMP inside JPEG files. Called on the UI thread. Must not block on
    /// I/O.
    fn show_jpeg_xmp(&self, enabled: bool) {
        let _ = enabled;
    }
    /// [`announce`](Self::announce) for the JPEG switch.
    fn announce_jpeg(&self, enabled: bool) {
        let _ = enabled;
    }
    /// [`save_enabled`](Self::save_enabled) for the JPEG switch.
    fn save_jpeg_xmp(&self, enabled: bool) -> io::Result<()> {
        let _ = enabled;
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    /// Rust-only: whether develop settings may be saved to sidecars.
    fn load_settings_xmp(&self) -> bool {
        false
    }
    /// [`announce`](Self::announce) for that switch.
    fn announce_settings_xmp(&self, enabled: bool) {
        let _ = enabled;
    }
    /// [`save_enabled`](Self::save_enabled) for that switch.
    fn save_settings_xmp(&self, enabled: bool) -> io::Result<()> {
        let _ = enabled;
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    /// Rust-only: whether a rating key shows the next photo.
    fn load_auto_advance(&self) -> bool {
        false
    }
    /// [`save_enabled`](Self::save_enabled) for that switch.
    fn save_auto_advance(&self, enabled: bool) -> io::Result<()> {
        let _ = enabled;
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
    /// Rust-only: the metadata template.
    fn load_template(&self) -> MetadataTemplate {
        MetadataTemplate::default()
    }
    /// [`save_enabled`](Self::save_enabled) for the changed fields of the template; the others stay as stored.
    fn save_template(&self, changes: &[(TextField, Vec<String>)]) -> io::Result<()> {
        let _ = changes;
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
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
    /// Kept across writes, so that each one need not list `backup_dir`.
    backup_usage: Arc<BackupUsage>,
    lock_file: Option<PathBuf>,
    /// [`SidecarMetadataWriter`]'s, kept for each one made.
    cloud_only: fn(&Path) -> bool,
    own_choice: Mutex<OwnChoice>,
    jpeg_choice: Mutex<OwnChoice>,
    settings_choice: Mutex<OwnChoice>,
    /// The JPEG switch as last loaded or chosen: reads of photos do not load the settings for it.
    embedded: AtomicBool,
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
            backup_usage: Arc::default(),
            lock_file: None,
            cloud_only: |_| false,
            own_choice: Mutex::new(OwnChoice::None),
            jpeg_choice: Mutex::new(OwnChoice::None),
            settings_choice: Mutex::new(OwnChoice::None),
            embedded: AtomicBool::new(false),
        }
    }

    /// Every write takes the lock file `path` ([`SidecarWriter::with_lock`]).
    #[must_use]
    pub fn with_lock(mut self, path: PathBuf) -> Self {
        self.lock_file = Some(path);
        self
    }

    /// A JPEG that `cloud_only` names is not opened only to judge a conditional text: the field is held back.
    #[must_use]
    pub fn with_cloud_check(mut self, cloud_only: fn(&Path) -> bool) -> Self {
        self.cloud_only = cloud_only;
        self
    }

    fn load(&self) -> MetadataSettingsFile {
        MetadataSettingsFile::load(self.file_system.as_ref(), &self.settings_file)
    }

    fn own_choice(&self) -> MutexGuard<'_, OwnChoice> {
        self.own_choice.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn jpeg_choice(&self) -> MutexGuard<'_, OwnChoice> {
        self.jpeg_choice.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn settings_choice(&self) -> MutexGuard<'_, OwnChoice> {
        self.settings_choice.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn sidecars(&self, settings: MetadataSettings) -> SidecarMetadataWriter {
        let store = BackupStore::new(
            Arc::clone(&self.file_system),
            self.backup_dir.clone(),
            settings.backup_cap_bytes,
        )
        .with_usage(Arc::clone(&self.backup_usage));
        let mut writer = SidecarWriter::new(
            Arc::clone(&self.file_system),
            Arc::clone(&self.replacer),
            Arc::clone(&self.clock),
            store,
        );
        if let Some(path) = &self.lock_file {
            writer = writer.with_lock(path.clone());
        }
        let names = settings.label_names;
        let mut sidecars =
            SidecarMetadataWriter::new(Arc::clone(&self.file_system), writer, Box::new(move || names.clone()));
        sidecars.cloud_only = self.cloud_only;
        sidecars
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

    fn write_places(&self, photo: &str, request: &WriteRequest<'_>) -> WriteReport {
        // Taken before the load, as in `write`.
        let choice = *self.own_choice();
        let jpeg_choice = *self.jpeg_choice();
        let file = self.load();
        let refusal = || {
            if !file.is_writable() {
                Some(MetadataFailure::SettingsNotUnderstood)
            } else if choice == OwnChoice::None && !file.settings.rating_enabled {
                Some(MetadataFailure::SwitchedOff)
            } else {
                None
            }
        };
        if let Some(failure) = refusal() {
            return WriteReport {
                sidecar: request.sidecar.then_some(Err(failure)),
                jpeg: request.jpeg.and_then(|_| refusal()).map(Err),
                rewritten: None,
            };
        }
        // The photo file is only changed when the file, or a switch being saved here, says so.
        let allowed = match jpeg_choice {
            OwnChoice::Off => false,
            OwnChoice::Switching => true,
            OwnChoice::None => file.settings.jpeg_xmp,
        };
        let writer = self.sidecars(file.settings.clone());
        if allowed || request.jpeg.is_none() {
            return writer.write_places(photo, request);
        }
        // A switch off in this window is not news to the user; one from another window is, and so is an undo.
        let tell = jpeg_choice == OwnChoice::None || request.jpeg.and_then(|jpeg| jpeg.expected).is_some();
        WriteReport {
            sidecar: request.sidecar.then(|| {
                let jpeg = request.jpeg.map(|jpeg| jpeg.path);
                writer.write_shown(photo, jpeg, request.change, request.expected)
            }),
            jpeg: tell.then_some(Err(MetadataFailure::JpegSwitchedOff)),
            rewritten: None,
        }
    }

    fn write_settings(&self, request: &SettingsRequest<'_>) -> Result<SettingsWrite, MetadataFailure> {
        // Taken before the load, as in `write`.
        let choice = *self.settings_choice();
        let file = self.load();
        if !file.is_writable() {
            return Err(MetadataFailure::SettingsNotUnderstood);
        }
        if choice == OwnChoice::None && !file.settings.settings_xmp {
            return Err(MetadataFailure::SettingsSwitchedOff);
        }
        self.sidecars(file.settings).write_settings(request)
    }

    fn give_way(&self) {
        // The lock is polled, not queued for: taken again at once, it starves another window and the MCP server.
        if self.lock_file.is_some() {
            thread::sleep(LOCK_HANDOVER);
        }
    }

    fn read(&self, photo: &str) -> Option<XmpMetadata> {
        let embedded = self.embedded.load(Ordering::SeqCst);
        shown_values(self.file_system.as_ref(), photo, embedded, || {
            self.load().settings.label_names
        })
    }
}

impl RatingStore for SettingsMetadataWriter {
    fn load_enabled(&self) -> bool {
        self.load().settings.rating_enabled
    }

    fn announce(&self, enabled: bool) {
        *self.own_choice() = if enabled { OwnChoice::Switching } else { OwnChoice::Off };
    }

    fn load_jpeg_xmp(&self) -> bool {
        let enabled = self.load().settings.jpeg_xmp;
        // A switch made in this window meanwhile is the newer word on what it shows.
        let choice = self.jpeg_choice();
        if *choice == OwnChoice::None {
            self.embedded.store(enabled, Ordering::SeqCst);
        }
        enabled
    }

    fn show_jpeg_xmp(&self, enabled: bool) {
        self.embedded.store(enabled, Ordering::SeqCst);
    }

    fn announce_jpeg(&self, enabled: bool) {
        *self.jpeg_choice() = if enabled { OwnChoice::Switching } else { OwnChoice::Off };
        self.embedded.store(enabled, Ordering::SeqCst);
    }

    fn save_jpeg_xmp(&self, enabled: bool) -> io::Result<()> {
        let saved = self.save_switch(|settings| settings.jpeg_xmp = enabled);
        let mut choice = self.jpeg_choice();
        if enabled && *choice == OwnChoice::Switching {
            *choice = OwnChoice::None;
        }
        saved
    }

    fn load_settings_xmp(&self) -> bool {
        self.load().settings.settings_xmp
    }

    fn announce_settings_xmp(&self, enabled: bool) {
        *self.settings_choice() = if enabled { OwnChoice::Switching } else { OwnChoice::Off };
    }

    fn save_settings_xmp(&self, enabled: bool) -> io::Result<()> {
        let saved = self.save_switch(|settings| settings.settings_xmp = enabled);
        let mut choice = self.settings_choice();
        if enabled && *choice == OwnChoice::Switching {
            *choice = OwnChoice::None;
        }
        saved
    }

    fn load_auto_advance(&self) -> bool {
        self.load().settings.auto_advance
    }

    fn save_auto_advance(&self, enabled: bool) -> io::Result<()> {
        self.save_switch(|settings| settings.auto_advance = enabled)
    }

    fn load_template(&self) -> MetadataTemplate {
        self.load().settings.template
    }

    fn save_template(&self, changes: &[(TextField, Vec<String>)]) -> io::Result<()> {
        self.save_switch(|settings| {
            for (field, values) in changes {
                settings.template.set(*field, values.clone());
            }
        })
    }

    fn save_enabled(&self, enabled: bool) -> io::Result<()> {
        let saved = self.save_switch(|settings| settings.rating_enabled = enabled);
        // Saved or not, the file decides again; a newer switch off stays.
        let mut choice = self.own_choice();
        if enabled && *choice == OwnChoice::Switching {
            *choice = OwnChoice::None;
        }
        saved
    }
}

impl SettingsMetadataWriter {
    fn save_switch(&self, set: impl FnOnce(&mut MetadataSettings)) -> io::Result<()> {
        let mut file = self.load();
        set(&mut file.settings);
        // The data folder may not exist yet on a first run.
        if let Some(folder) = self.settings_file.parent() {
            self.file_system.create_directory(folder)?;
        }
        file.save(self.file_system.as_ref(), &self.settings_file)
    }
}

impl SettingsMetadataWriter {
    /// One change for a process other than the app's window: only the sidecar is written, never the JPEG (no path here
    /// calls `write_jpeg_stamped`). The settings file alone decides; a switch chosen in this object is not consulted.
    ///
    /// `jpeg` is the JPEG shown together with `photo`: `photo` itself for a JPEG, else that of its pair. With
    /// `jpegXmp` on and no sidecar yet, a new one starts with the values inside it, so that it hides none of them; a
    /// removal of a value that only the JPEG holds is refused. With `None` (a listing that keeps RAW and JPEG apart)
    /// the JPEG of the same base name is looked for, because it shows the new sidecar as well.
    ///
    /// Whatever `jpegXmp` says, a conditional text is also judged by the texts inside that JPEG.
    pub fn write_sidecar_only(
        &self,
        photo: &str,
        change: &XmpChange,
        jpeg: Option<&str>,
    ) -> Result<Replaced, SidecarOnlyFailure> {
        let file = self.load();
        if !file.is_writable() {
            return Err(MetadataFailure::SettingsNotUnderstood.into());
        }
        if !file.settings.rating_enabled {
            return Err(MetadataFailure::SwitchedOff.into());
        }
        let file_system = self.file_system.as_ref();
        let target = sidecar_target(file_system, photo)
            .map_err(MetadataFailure::Folder)?
            .map_err(MetadataFailure::Refused)?;
        let jpeg_xmp = file.settings.jpeg_xmp;
        let names = file.settings.label_names.clone();
        let sidecars = self.sidecars(file.settings);
        // From before the JPEG is read: a value removed meanwhile would come back in the new sidecar.
        let locked = sidecars.writer.locked().map_err(MetadataFailure::Sidecar)?;
        let seeding = if !jpeg_xmp || file_system.file_exists(&target.sidecar) {
            None
        } else if let Some(jpeg) = jpeg {
            Some(jpeg.to_owned())
        } else {
            jpeg_beside(file_system, photo).map_err(MetadataFailure::Folder)?
        };
        let seed = match seeding {
            Some(jpeg) => {
                let values = match try_read_jpeg_xmp(file_system, &jpeg, &names) {
                    Ok(values) => values,
                    Err(error) if error.kind() == io::ErrorKind::NotFound => XmpMetadata::default(),
                    Err(error) => return Err(SidecarOnlyFailure::JpegUnreadable(error)),
                };
                if values.keywords_refused {
                    return Err(SidecarOnlyFailure::JpegUnreadable(io::Error::new(
                        io::ErrorKind::InvalidData,
                        "the keywords are not understood",
                    )));
                }
                if change.clears() {
                    return if shows(&values, change) {
                        Err(SidecarOnlyFailure::ValueInJpeg)
                    } else if holds_back(&values, change) {
                        Err(MetadataFailure::Sidecar(SidecarError::HeldBack).into())
                    } else {
                        Ok(Replaced::Nothing)
                    };
                }
                Some(values)
            }
            None => None,
        };
        let source = seed.as_ref().map_or(Inside::Judged, Inside::Seed);
        let (change, left_out) = sidecars
            .over_shown(photo, jpeg, &names, None, change, source)
            .map_err(MetadataFailure::Sidecar)?;
        let seed = seed.unwrap_or_default();
        let done = locked
            .write_seeded(&target.image, &target.sidecar, &change, &names, None, &seed)
            .map(|(_, replaced)| replaced);
        told(left_out, done).map_err(|error| MetadataFailure::Sidecar(error).into())
    }
}

/// What the worker reports after one write or read.
#[derive(Debug)]
pub struct MetadataEvent(Done);

#[derive(Debug)]
enum Done {
    /// Boxed: much larger than the other variant.
    Write {
        change: Box<Change>,
        report: Box<WriteReport>,
    },
    Read {
        seq: u64,
        photo: String,
        values: Option<XmpMetadata>,
    },
    Settings {
        job: Box<SettingsJob>,
        result: Result<SettingsWrite, MetadataFailure>,
    },
}

/// What a finished write of develop settings did.
#[derive(Debug)]
pub struct SettingsOutcome {
    pub photo: String,
    /// It removed the settings.
    pub removal: bool,
    pub undo: bool,
    pub result: Result<WriteOutcome, MetadataFailure>,
}

/// What a write of settings expects, kept with the job.
#[derive(Debug, Clone)]
enum Expect {
    Anything,
    Absent,
    Digest(String),
}

/// One write of develop settings that is not reported back.
#[derive(Debug, Clone)]
struct SettingsJob {
    seq: u64,
    stamp: u64,
    photo: String,
    block: Option<SettingsBlock>,
    expected: Expect,
    jpeg: Option<String>,
    /// An undo that is a second attempt.
    retry: bool,
}

/// The newest write of settings that changed a file: what an Undo writes back.
#[derive(Debug, Clone)]
struct SettingsUndo {
    stamp: u64,
    photo: String,
    /// The settings before; `None`: there were none.
    block: Option<SettingsBlock>,
    /// The Undo runs only while the file still holds what the write left there.
    expected: Expect,
    jpeg: Option<String>,
    retry: bool,
}

impl MetadataEvent {
    /// The report of a write of develop settings, for [`MetadataCoordinator::complete_settings`].
    pub fn is_settings(&self) -> bool {
        matches!(self.0, Done::Settings { .. })
    }

    /// The photo and change of a label, of keywords or of texts that were written: what the file holds now is the
    /// writer's choice (the label text, words already there, or a new sidecar), so it is read again.
    pub fn written_label(&self) -> Option<(String, XmpChange)> {
        match &self.0 {
            Done::Write { change, report }
                if matches!(
                    change.change,
                    XmpChange::Label(_) | XmpChange::Keywords(_) | XmpChange::Text(_)
                ) && report.succeeded() =>
            {
                Some((change.photo.clone(), change.change.clone()))
            }
            _ => None,
        }
    }
}

impl MetadataEvent {
    /// The photo and change of a rating or flag that was written, by a key or an undo.
    pub fn written_value(&self) -> Option<(String, XmpChange)> {
        match &self.0 {
            Done::Write { change, report }
                if matches!(change.change, XmpChange::Rating(_) | XmpChange::Flag(_)) && report.succeeded() =>
            {
                Some((change.photo.clone(), change.change.clone()))
            }
            _ => None,
        }
    }

    /// The photo and restored value of an undo that succeeded.
    pub fn undone(&self) -> Option<(&str, &XmpChange)> {
        match &self.0 {
            Done::Write { change, report } if change.is_undo() && report.succeeded() => {
                Some((&change.photo, &change.change))
            }
            _ => None,
        }
    }

    /// For a write of [`MetadataCoordinator::submit_log_undo`]: its place in what was submitted, and what became of it.
    pub fn log_undo(&self) -> Option<(usize, LogUndoResult)> {
        let Done::Write { change, report } = &self.0 else {
            return None;
        };
        let at = change.logged?;
        let result = match &report.sidecar {
            Some(Ok(_)) => LogUndoResult::Undone,
            Some(Err(MetadataFailure::Sidecar(SidecarError::NotExpected | SidecarError::HeldBack))) => {
                LogUndoResult::Kept
            }
            Some(Err(MetadataFailure::Sidecar(SidecarError::ImageMissing))) => LogUndoResult::Missing,
            Some(Err(MetadataFailure::Folder(error))) if error.kind() == io::ErrorKind::NotFound => {
                LogUndoResult::Missing
            }
            _ => LogUndoResult::Failed,
        };
        Some((at, result))
    }

    /// The `stamp` the write was submitted with; `None` for a read.
    pub fn stamp(&self) -> Option<u64> {
        match &self.0 {
            Done::Write { change, .. } => Some(change.stamp),
            Done::Read { .. } | Done::Settings { .. } => None,
        }
    }

    /// The photo file this write changed (R7b).
    pub fn rewritten(&self) -> Option<&Rewritten> {
        match &self.0 {
            Done::Write { report, .. } => report.rewritten.as_ref(),
            Done::Read { .. } | Done::Settings { .. } => None,
        }
    }
}

/// The part of an undo record that is in a JPEG.
#[derive(Debug, Clone)]
struct JpegUndo {
    path: String,
    written: XmpChange,
    previous: Option<XmpChange>,
}

/// One recorded change of a sidecar to take back.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogUndo {
    pub photo: String,
    /// What was written; nothing changes unless the file still holds it.
    pub written: XmpChange,
    pub previous: XmpChange,
}

/// What became of one [`LogUndo`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LogUndoResult {
    Undone,
    /// The field no longer holds what was written.
    Kept,
    /// The photo is gone.
    Missing,
    Failed,
}

/// One photo of a batch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BatchChange {
    pub photo: String,
    /// The JPEG the change is also written into, as in [`MetadataCoordinator::submit_to`].
    pub jpeg: Option<String>,
}

/// One change that can be undone.
#[derive(Debug, Clone)]
pub struct UndoRecord {
    seq: u64,
    /// The `stamp` the change was submitted with.
    pub stamp: u64,
    pub photo: String,
    /// What this window wrote, a label by its exact text: into the sidecar, or else into the JPEG.
    pub written: XmpChange,
    /// What puts the file back; `None` when the old value cannot be written.
    pub previous: Option<XmpChange>,
    /// What the key asked for: `written` of a keyword change differs from place to place.
    asked: XmpChange,
    /// The sidecar is part of this change.
    sidecar: bool,
    /// The JPEG is part of this change (R7b).
    jpeg: Option<JpegUndo>,
    /// A place left out of this undo, see [`UndoRecord::restorable`].
    skipped: Option<Place>,
    /// An Undo of this change has failed once: it is not offered again when it fails again.
    retry: bool,
}

impl UndoRecord {
    /// The JPEG this change is also in, or only in.
    pub fn jpeg_path(&self) -> Option<&str> {
        self.jpeg.as_ref().map(|jpeg| jpeg.path.as_str())
    }

    /// With two places of which one has an old value that cannot be written: only the other one.
    #[must_use]
    pub fn restorable(mut self) -> Self {
        let Some(jpeg) = self.jpeg.as_ref().filter(|_| self.sidecar) else {
            return self;
        };
        match (self.previous.is_some(), jpeg.previous.clone()) {
            (false, Some(previous)) => {
                self.written = jpeg.written.clone();
                self.previous = Some(previous);
                self.sidecar = false;
                self.skipped = Some(Place::Sidecar);
            }
            (true, None) => {
                self.jpeg = None;
                self.skipped = Some(Place::Jpeg);
            }
            _ => {}
        }
        self
    }

    /// `other` and `self` wrote the same value of the same photo into different places (a key pressed again after
    /// one of the two places failed): one undo takes both back.
    fn absorb(&mut self, other: &Self) {
        let same = match (&self.asked, &other.asked) {
            (XmpChange::Keywords(mine), XmpChange::Keywords(theirs)) => mine == theirs,
            (XmpChange::Text(mine), XmpChange::Text(theirs)) => mine == theirs,
            _ => self.written == other.written,
        };
        if !eq_ignore_case(&self.photo, &other.photo) || !same {
            return;
        }
        if self.sidecar && self.jpeg.is_none() && !other.sidecar {
            self.jpeg.clone_from(&other.jpeg);
        } else if !self.sidecar && other.sidecar && other.jpeg.is_none() {
            self.sidecar = true;
            self.written.clone_from(&other.written);
            self.previous.clone_from(&other.previous);
        }
    }
}

/// What Undo takes back next: one change, or the changes of one batch.
#[derive(Debug)]
struct UndoSlot {
    /// The sequence number of the change, or the first one of the batch: the greater one is newer.
    id: u64,
    batch: bool,
    /// Never empty; one record unless `batch`.
    records: Vec<UndoRecord>,
    /// The records this slot took the place of, for [`UndoRecord::absorb`].
    replaced: Vec<UndoRecord>,
}

fn retarget_record(record: &mut UndoRecord, renames: &PathKeyMap) {
    if let Some(jpeg) = record.jpeg.as_mut()
        && let Some(path) = renames.get(&jpeg.path)
    {
        jpeg.path.clone_from(path);
    }
    let moved = if record.sidecar {
        sidecar_moved_to(renames, &record.photo)
    } else {
        renames.get(&record.photo).cloned()
    };
    if let Some(path) = moved {
        record.photo = path;
    }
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
    /// True when nothing went wrong: every place that was tried kept the value it holds because of a condition of the
    /// change ([`TextEdit::only_if`](pr_core::metadata::TextEdit)).
    pub fn held_back(&self) -> bool {
        match &self.failure {
            MetadataFailure::InJpeg(cause) => is_held_back(cause),
            failure => is_held_back(failure),
        }
    }

    /// The status line, in the language of `language_code`.
    pub fn message(&self, language_code: &str) -> String {
        let (value, file) = (field(&self.change), get_file_name(&self.photo));
        if let MetadataFailure::Partly { saved, cause } = &self.failure {
            let saved = *saved;
            let reason = reason_text(cause, saved == Place::Sidecar, language_code);
            let reason = &reason;
            return text_for(
                language_code,
                if self.undo {
                    FeatureText::PartlyUndone {
                        value,
                        file,
                        saved,
                        reason,
                    }
                } else {
                    FeatureText::PartlySaved {
                        value,
                        file,
                        saved,
                        reason,
                    }
                },
            );
        }
        let reason = reason_text(&self.failure, false, language_code);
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

/// Why `failure` happened, in the language of `language_code`; `in_jpeg`: it was writing into the photo file.
pub(crate) fn reason_text(failure: &MetadataFailure, in_jpeg: bool, language_code: &str) -> String {
    let detail;
    let kept;
    let reason = match failure {
        MetadataFailure::InJpeg(cause) => return reason_text(cause, true, language_code),
        MetadataFailure::SettingsRefused(refusal) => return settings_xmp_texts::refused(language_code, *refusal),
        MetadataFailure::SettingsSwitchedOff => return settings_xmp_texts::switched_off(language_code),
        MetadataFailure::Sidecar(SidecarError::Xmp(XmpError::TurnedElsewhere)) => {
            return settings_xmp_texts::turned(language_code);
        }
        MetadataFailure::Sidecar(SidecarError::Xmp(XmpError::ForeignSettings)) => {
            return settings_xmp_texts::foreign(language_code);
        }
        MetadataFailure::Partly { saved, cause } => {
            return reason_text(cause, *saved == Place::Sidecar, language_code);
        }
        MetadataFailure::JpegSwitchedOff => FeatureText::JpegSwitchedOff,
        MetadataFailure::OldValueUnknown => FeatureText::OldValueUnknown,
        MetadataFailure::SettingsNotUnderstood => FeatureText::SettingsNotUnderstood,
        MetadataFailure::SwitchedOff => FeatureText::SwitchedOff,
        MetadataFailure::Refused(TargetRefusal::LoneJpeg) => FeatureText::LoneJpeg,
        MetadataFailure::Refused(TargetRefusal::ReadOnlyFormat) => FeatureText::ReadOnlyFormat,
        MetadataFailure::Refused(TargetRefusal::SidecarOfAnotherImage) => FeatureText::SidecarOfAnotherImage,
        MetadataFailure::Sidecar(SidecarError::ImageMissing) => FeatureText::PhotoMissing,
        MetadataFailure::Sidecar(SidecarError::ReadOnly) if in_jpeg => FeatureText::JpegReadOnly,
        MetadataFailure::Sidecar(SidecarError::ReadOnly) => FeatureText::ReadOnlySidecar,
        MetadataFailure::Sidecar(SidecarError::Ambiguous) => FeatureText::AmbiguousSidecar,
        MetadataFailure::Sidecar(SidecarError::Changed) if in_jpeg => FeatureText::JpegBusy,
        MetadataFailure::Sidecar(SidecarError::Changed) => FeatureText::SidecarBusy,
        MetadataFailure::Sidecar(SidecarError::NotExpected | SidecarError::HeldBack) => FeatureText::ChangedSince,
        MetadataFailure::Sidecar(SidecarError::Xmp(error)) => {
            detail = error.to_string();
            if in_jpeg {
                FeatureText::JpegKept { detail: &detail }
            } else {
                FeatureText::BadSidecar { detail: &detail }
            }
        }
        MetadataFailure::Sidecar(SidecarError::Backup(error)) => {
            detail = error.to_string();
            if in_jpeg {
                FeatureText::JpegNoBackup { detail: &detail }
            } else {
                FeatureText::NoBackup { detail: &detail }
            }
        }
        MetadataFailure::Sidecar(SidecarError::Stranded { error, kept: path }) => {
            detail = error.to_string();
            kept = path.display().to_string();
            if in_jpeg {
                FeatureText::JpegStranded {
                    kept: &kept,
                    detail: &detail,
                }
            } else {
                FeatureText::Stranded {
                    kept: &kept,
                    detail: &detail,
                }
            }
        }
        MetadataFailure::Sidecar(error @ (SidecarError::NotASidecar | SidecarError::Jpeg(_) | SidecarError::Io(_))) => {
            detail = error.to_string();
            if in_jpeg {
                FeatureText::JpegKept { detail: &detail }
            } else {
                FeatureText::Failed { detail: &detail }
            }
        }
        MetadataFailure::Folder(error) => {
            detail = error.to_string();
            FeatureText::Failed { detail: &detail }
        }
        MetadataFailure::Panicked(text) => FeatureText::Failed { detail: text },
    };
    text_for(language_code, reason)
}

pub(crate) fn field(change: &XmpChange) -> ValueText {
    match change {
        XmpChange::Rating(_) => ValueText::Rating,
        XmpChange::Flag(_) => ValueText::Flag,
        XmpChange::Label(_) => ValueText::Label,
        XmpChange::Keywords(_) => ValueText::Keywords,
        XmpChange::Text(_) => ValueText::Info,
    }
}

fn apply(values: &mut XmpMetadata, change: &XmpChange) {
    match change {
        XmpChange::Rating(rating) => values.rating = Some(*rating),
        XmpChange::Flag(flag) => values.flag = Some(*flag),
        XmpChange::Label(label) => values.label = label.clone(),
        XmpChange::Keywords(edit) => {
            let removed: HashSet<String> = edit.remove.iter().map(|word| ignore_case_key(word)).collect();
            let mut words: Vec<String> = values
                .keywords
                .iter()
                .filter(|word| !removed.contains(&ignore_case_key(word)))
                .cloned()
                .collect();
            let mut shown: HashSet<String> = words.iter().map(|word| ignore_case_key(word)).collect();
            words.extend(
                edit.add
                    .iter()
                    .filter(|word| shown.insert(ignore_case_key(word)))
                    .cloned(),
            );
            values.keywords = words.into();
        }
        XmpChange::Text(edit) => {
            let mut text = values.text.as_deref().cloned().unwrap_or_default();
            for (field, new) in &edit.set {
                text.values[field.index()].clone_from(new);
            }
            values.text = (text != TextValues::default()).then(|| Arc::new(text));
        }
    }
}

fn is_held_back(failure: &MetadataFailure) -> bool {
    matches!(failure, MetadataFailure::Sidecar(SidecarError::HeldBack))
}

/// A text change that may have written only a part of what it names.
fn is_conditional(change: &XmpChange) -> bool {
    matches!(change, XmpChange::Text(edit) if !edit.only_if.is_empty())
}

/// [`learn`] for what a place did with `asked`. Of a change with conditions only the written fields are known to be
/// saved; with nothing written and nothing held back, every field holds what was asked.
fn learn_done(saved: &mut HashMap<String, Known>, key: String, asked: &XmpChange, done: &Replaced) {
    match done {
        _ if !is_conditional(asked) => learn(saved, key, asked),
        Replaced::Value { written, .. } => learn(saved, key, written),
        Replaced::Nothing => learn(saved, key, asked),
        Replaced::Unknown => {
            saved.remove(&key);
        }
    }
}

/// Lays a saved `change` over the known values of `key`. A keyword change only adds or removes and a text change names
/// only some fields, so without known values there is nothing to lay it over: the new word or field alone would be
/// wrong until the file is read.
fn learn(saved: &mut HashMap<String, Known>, key: String, change: &XmpChange) {
    if matches!(change, XmpChange::Keywords(_) | XmpChange::Text(_)) {
        if let Some(known) = saved.get_mut(&key).filter(|known| known.read) {
            apply(&mut known.values, change);
        }
    } else {
        apply(&mut saved.entry(key).or_default().values, change);
    }
}

/// What is known of the values of one photo.
#[derive(Default)]
struct Known {
    values: XmpMetadata,
    /// A read brought them. A saved rating, flag or label alone says nothing about the other fields.
    read: bool,
}

/// A retry cannot cure an undo that failed this way: the field was changed since, no sidecar is written for the photo,
/// the parser refuses the sidecar (also as too large) or the settings file is not understood.
fn is_final(failure: &MetadataFailure) -> bool {
    match failure {
        MetadataFailure::InJpeg(cause) | MetadataFailure::Partly { cause, .. } => is_final(cause),
        MetadataFailure::Refused(_)
        | MetadataFailure::SettingsRefused(_)
        | MetadataFailure::SettingsNotUnderstood
        | MetadataFailure::OldValueUnknown
        | MetadataFailure::Sidecar(
            SidecarError::NotExpected
            | SidecarError::HeldBack
            | SidecarError::ImageMissing
            | SidecarError::Xmp(_)
            | SidecarError::Jpeg(_),
        ) => true,
        _ => false,
    }
}

/// What one place replaced, as `(previous, written)`; `change` is what was asked of it.
fn replaced_in(
    result: Option<&Result<Replaced, MetadataFailure>>,
    change: &XmpChange,
) -> Option<(Option<XmpChange>, XmpChange)> {
    match result? {
        Ok(Replaced::Value { previous, written }) => Some((Some(previous.clone()), written.clone())),
        Ok(Replaced::Unknown) => Some((None, change.clone())),
        Ok(Replaced::Nothing) | Err(_) => None,
    }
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

/// The JPEG part of a [`Change`].
#[derive(Debug, Clone)]
struct JpegPart {
    path: String,
    value: XmpChange,
    /// Set for an undo.
    expected: Option<XmpChange>,
}

#[derive(Debug, Clone)]
struct Change {
    seq: u64,
    photo: String,
    change: XmpChange,
    stamp: u64,
    /// Set for an undo of the sidecar: see [`MetadataWriter::write`].
    expected: Option<XmpChange>,
    sidecar: bool,
    jpeg: Option<JpegPart>,
    /// An undo leaves this place: its old value cannot be written.
    skipped: Option<Place>,
    /// The first sequence number of the batch this belongs to.
    batch: Option<u64>,
    /// An undo that is a second attempt.
    retry: bool,
    /// Its place in a [`MetadataCoordinator::submit_log_undo`].
    logged: Option<usize>,
    /// `metadata_key` of `photo`, kept because every shown photo is compared with every waiting change.
    key: String,
    jpeg_key: Option<String>,
}

impl Change {
    /// A change asked for by a key, not yet numbered.
    fn pressed(photo: &str, change: XmpChange, stamp: u64, jpeg: Option<&str>) -> Self {
        let jpeg = jpeg.map(|path| JpegPart {
            path: path.to_owned(),
            value: change.clone(),
            expected: None,
        });
        Self {
            seq: 0,
            photo: photo.to_owned(),
            change,
            stamp,
            expected: None,
            sidecar: true,
            jpeg,
            skipped: None,
            batch: None,
            retry: false,
            logged: None,
            key: String::new(),
            jpeg_key: None,
        }
    }

    /// The undo of `record` that writes `previous`, not yet numbered.
    fn undoing(record: &UndoRecord, previous: XmpChange) -> Self {
        let jpeg = record.jpeg.as_ref().and_then(|jpeg| {
            // With both places each one gets its own old value back.
            let value = if record.sidecar {
                jpeg.previous.clone()?
            } else {
                previous.clone()
            };
            Some(JpegPart {
                path: jpeg.path.clone(),
                value,
                expected: Some(jpeg.written.clone()),
            })
        });
        Self {
            seq: 0,
            photo: record.photo.clone(),
            change: previous,
            stamp: record.stamp,
            expected: record.sidecar.then(|| record.written.clone()),
            sidecar: record.sidecar,
            jpeg,
            skipped: record.skipped,
            batch: None,
            retry: record.retry,
            logged: None,
            key: String::new(),
            jpeg_key: None,
        }
    }

    /// The record that offers this undo again for the places chosen; `None` when none of them is part of it.
    fn record_of_undo(&self, photo: &str, sidecar: bool, jpeg: bool) -> Option<UndoRecord> {
        let in_sidecar = self.expected.as_ref().filter(|_| sidecar);
        let in_jpeg = self.jpeg.as_ref().filter(|_| jpeg).and_then(|part| {
            Some(JpegUndo {
                path: part.path.clone(),
                written: part.expected.clone()?,
                previous: Some(part.value.clone()),
            })
        });
        let has_sidecar = in_sidecar.is_some();
        let (previous, written) = match in_sidecar {
            Some(written) => (Some(self.change.clone()), written.clone()),
            None => in_jpeg
                .as_ref()
                .map(|part| (part.previous.clone(), part.written.clone()))?,
        };
        Some(UndoRecord {
            seq: self.seq,
            stamp: self.stamp,
            photo: photo.to_owned(),
            written,
            previous,
            asked: self.change.clone(),
            sidecar: has_sidecar,
            jpeg: in_jpeg,
            skipped: None,
            retry: self.retry,
        })
    }

    fn rekey(&mut self) {
        self.key = metadata_key(&self.photo);
        self.jpeg_key = self.jpeg.as_ref().map(|jpeg| metadata_key(&jpeg.path));
    }

    /// What a newer change replaces: the same field of the same photo. A keyword or text change replaces nothing (its
    /// number makes the slot its own): it changes only a part, so the older one still has to be written. An undo from
    /// the log neither replaces nor is replaced, so that each one reports.
    fn slot(&self) -> (String, Discriminant<XmpChange>, u64) {
        let own = if self.logged.is_some() || matches!(self.change, XmpChange::Keywords(_) | XmpChange::Text(_)) {
            self.seq
        } else {
            0
        };
        (ignore_case_key(&self.photo), discriminant(&self.change), own)
    }

    /// Whether this change makes a failure of `change` of `photo` not worth telling.
    fn same_slot(&self, photo: &str, change: &XmpChange) -> bool {
        self.logged.is_none()
            && !matches!(change, XmpChange::Keywords(_) | XmpChange::Text(_))
            && field(&self.change) == field(change)
            && eq_ignore_case(&self.photo, photo)
    }

    fn is_undo(&self) -> bool {
        self.expected.is_some() || self.jpeg.as_ref().is_some_and(|jpeg| jpeg.expected.is_some())
    }

    /// The photo or its JPEG has the base name `key`.
    fn has_base(&self, key: &str) -> bool {
        base_key(&self.photo) == key || self.jpeg.as_ref().is_some_and(|jpeg| base_key(&jpeg.path) == key)
    }

    /// The photo or its JPEG shows its values under `key`.
    fn has_values_key(&self, key: &str) -> bool {
        self.key == key || self.jpeg_key.as_deref() == Some(key)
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
    settings: VecDeque<SettingsJob>,
    /// The one read that waits (sequence number, photo): the newest request.
    read: Option<(u64, String)>,
    hold: Hold,
    /// A drain job is submitted and has not decided to end.
    draining: bool,
}

impl Queue {
    fn allows_change(&self, change: &Change) -> bool {
        match &self.hold {
            Hold::Nothing => true,
            Hold::BaseName(key) => !change.has_base(key),
            Hold::All => false,
        }
    }

    fn allows(&self, photo: &str) -> bool {
        match &self.hold {
            Hold::Nothing => true,
            Hold::BaseName(key) => base_key(photo) != *key,
            Hold::All => false,
        }
    }

    fn next_runnable(&self) -> Option<usize> {
        self.waiting.iter().position(|change| self.allows_change(change))
    }

    /// Whether the worker takes the write lock again next.
    fn has_runnable_write(&self) -> bool {
        self.next_runnable().is_some() || self.next_settings().is_some()
    }

    fn next_settings(&self) -> Option<usize> {
        self.settings.iter().position(|job| self.allows(&job.photo))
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
    undo: Option<UndoSlot>,
    /// The `stamp` of the last batch that had something to offer.
    offered_batch: Option<u64>,
    /// Accepted, not reported back and not replaced by a newer key, in key order.
    unsaved: Vec<Change>,
    /// Writes of develop settings not reported back.
    unsaved_settings: Vec<SettingsJob>,
    settings_undo: Option<SettingsUndo>,
    /// What the sidecars held at the last read, plus what this window saved since, by `metadata_key`.
    saved: HashMap<String, Known>,
    /// By `metadata_key`: the last sequence number before its photo left; a read up to it saw another file.
    forgotten: HashMap<String, u64>,
    /// The newest requested read that has not reported back.
    reading: Option<u64>,
    /// Waiters of a window close (registered through a shared borrow).
    idle_waiters: Mutex<Vec<UiAction>>,
    /// The index of the library folders, told what was written.
    library: Option<Arc<LibraryFollow>>,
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
            offered_batch: None,
            unsaved: Vec::new(),
            unsaved_settings: Vec::new(),
            settings_undo: None,
            saved: HashMap::new(),
            forgotten: HashMap::new(),
            reading: None,
            idle_waiters: Mutex::new(Vec::new()),
            library: None,
        }
    }

    /// What is written from here on is noted for the index of the library folders, which the owner flushes.
    pub fn set_library_follow(&mut self, follow: Arc<LibraryFollow>) {
        self.library = Some(follow);
    }

    /// Accept one change of `photo`. A waiting change of the same photo and field is replaced.
    pub fn submit(&mut self, photo: &str, change: XmpChange) {
        self.submit_stamped(photo, change, 0);
    }

    /// [`submit`](Self::submit) with the caller's mark of when the key was pressed, kept in the [`UndoRecord`].
    pub fn submit_stamped(&mut self, photo: &str, change: XmpChange, stamp: u64) {
        self.submit_to(photo, change, stamp, None);
    }

    /// [`submit_stamped`](Self::submit_stamped) that also writes into the JPEG `jpeg` (R7b).
    pub fn submit_to(&mut self, photo: &str, change: XmpChange, stamp: u64, jpeg: Option<&str>) {
        self.enqueue(vec![Change::pressed(photo, change, stamp, jpeg)], false);
    }

    /// The same `change` for every photo of `photos`, undone as one.
    pub fn submit_batch(&mut self, photos: &[BatchChange], change: &XmpChange, stamp: u64) {
        let changes = photos
            .iter()
            .map(|one| Change::pressed(&one.photo, change.clone(), stamp, one.jpeg.as_deref()))
            .collect();
        self.enqueue(changes, true);
    }

    /// [`submit_batch`](Self::submit_batch) with a change per photo, undone as one. All changes are of one kind (all
    /// keywords or all ratings): the Undo is named by any one of them. Of a photo named twice the last rating wins;
    /// every keyword change is written.
    pub fn submit_batch_each(&mut self, changes: &[(BatchChange, XmpChange)], stamp: u64) {
        let changes = changes
            .iter()
            .map(|(one, change)| Change::pressed(&one.photo, change.clone(), stamp, one.jpeg.as_deref()))
            .collect();
        self.enqueue(changes, true);
    }

    /// Queue `block` (`None`: remove) for the sidecar of the RAW `photo`. A new sidecar starts with the values of
    /// `jpeg`.
    pub fn submit_settings(&mut self, photo: &str, block: Option<SettingsBlock>, jpeg: Option<&str>, stamp: u64) {
        self.enqueue_settings(SettingsJob {
            seq: 0,
            stamp,
            photo: photo.to_owned(),
            block,
            expected: Expect::Anything,
            jpeg: jpeg.map(str::to_owned),
            retry: false,
        });
    }

    /// The `stamp` of the write of settings that can be undone.
    pub fn settings_undo_stamp(&self) -> Option<u64> {
        self.settings_undo.as_ref().map(|undo| undo.stamp)
    }

    /// Takes that Undo and queues it: it writes only while the file still holds what the write left there.
    pub fn submit_settings_undo(&mut self) {
        let Some(undo) = self.settings_undo.take() else {
            return;
        };
        self.enqueue_settings(SettingsJob {
            seq: 0,
            stamp: undo.stamp,
            photo: undo.photo,
            block: undo.block,
            expected: undo.expected,
            jpeg: undo.jpeg,
            retry: undo.retry,
        });
    }

    fn enqueue_settings(&mut self, mut job: SettingsJob) {
        self.next_seq = self.next_seq.wrapping_add(1);
        job.seq = self.next_seq;
        self.unsaved_settings.push(job.clone());
        lock(&self.queue).settings.push_back(job);
        self.start();
    }

    /// Apply the report of a write of settings; `None` for every other report.
    pub fn complete_settings(&mut self, event: MetadataEvent) -> Option<SettingsOutcome> {
        let Done::Settings { job, result } = event.0 else {
            return None;
        };
        let job = *job;
        self.unsaved_settings.retain(|other| other.seq != job.seq);
        let undo = !matches!(job.expected, Expect::Anything);
        let removal = job.block.is_none();
        let offer = match &result {
            Ok(write) if !undo && write.outcome != WriteOutcome::Unchanged => Some(SettingsUndo {
                stamp: job.stamp,
                photo: job.photo.clone(),
                block: write.previous.clone(),
                expected: job
                    .block
                    .as_ref()
                    .map_or(Expect::Absent, |block| Expect::Digest(block.digest())),
                jpeg: job.jpeg.clone(),
                retry: false,
            }),
            // As a rating: an undo that may succeed later stays on offer for one more attempt.
            Err(failure) if undo && !job.retry && !is_final(failure) => Some(SettingsUndo {
                stamp: job.stamp,
                photo: job.photo.clone(),
                block: job.block.clone(),
                expected: job.expected.clone(),
                jpeg: job.jpeg.clone(),
                retry: true,
            }),
            _ => None,
        };
        if let Some(offer) = offer
            && self.settings_undo.as_ref().is_none_or(|held| held.stamp <= offer.stamp)
        {
            self.settings_undo = Some(offer);
        }
        Some(SettingsOutcome {
            photo: job.photo,
            removal,
            undo,
            result: result.map(|write| write.outcome),
        })
    }

    /// The `stamp` of the change or batch that can be undone.
    pub fn undo_stamp(&self) -> Option<u64> {
        self.undo
            .as_ref()
            .and_then(|slot| slot.records.first())
            .map(|record| record.stamp)
    }

    /// Whether a write of the batch with `stamp` replaced something that could be taken back.
    pub fn batch_offered(&self, stamp: u64) -> bool {
        self.offered_batch == Some(stamp)
    }

    /// Takes the change that can be undone: one level. `None` when it is a batch, which stays.
    pub fn take_undo(&mut self) -> Option<UndoRecord> {
        self.undo
            .take_if(|slot| !slot.batch)
            .and_then(|slot| slot.records.into_iter().next())
    }

    /// The records of the batch that can be undone, without taking them.
    pub fn undo_batch(&self) -> Option<&[UndoRecord]> {
        self.undo
            .as_ref()
            .filter(|slot| slot.batch)
            .map(|slot| slot.records.as_slice())
    }

    /// [`take_undo`](Self::take_undo) for a batch, each record [`restorable`](UndoRecord::restorable). A record without
    /// `previous` cannot be undone and is for the caller to report.
    pub fn take_undo_batch(&mut self) -> Option<Vec<UndoRecord>> {
        let slot = self.undo.take_if(|slot| slot.batch)?;
        Some(slot.records.into_iter().map(UndoRecord::restorable).collect())
    }

    /// Write `previous` for the photo of `record`, but only while the file still holds what `record` wrote. The first
    /// attempt that fails and may succeed later gives the record back ([`complete`](Self::complete)).
    pub fn submit_undo(&mut self, record: &UndoRecord, previous: XmpChange) {
        self.enqueue(vec![Change::undoing(record, previous)], false);
    }

    /// [`submit_undo`](Self::submit_undo) for every record with a `previous`; those that fail come back as one batch.
    pub fn submit_undo_batch(&mut self, records: &[UndoRecord]) {
        let changes = records
            .iter()
            .filter_map(|record| Some(Change::undoing(record, record.previous.clone()?)))
            .collect();
        self.enqueue(changes, true);
    }

    /// Write `previous` into the sidecar of each photo, but only while the file still holds what `written` left there.
    /// Never into a JPEG and never offered to Undo, also when it fails; each one reports
    /// ([`MetadataEvent::log_undo`]).
    pub fn submit_log_undo(&mut self, undos: &[LogUndo], stamp: u64) {
        let changes = undos
            .iter()
            .enumerate()
            .map(|(at, undo)| Change {
                expected: Some(undo.written.clone()),
                // A failed one is not offered again.
                retry: true,
                logged: Some(at),
                ..Change::pressed(&undo.photo, undo.previous.clone(), stamp, None)
            })
            .collect();
        self.enqueue(changes, false);
    }

    /// Drop the changes submitted with `stamp` that the worker has not taken, and return their photos. A dropped undo
    /// stays on offer.
    pub fn cancel_waiting(&mut self, stamp: u64) -> Vec<String> {
        let mut cancelled = Vec::new();
        lock(&self.queue).waiting.retain(|change| {
            let keep = change.stamp != stamp;
            if !keep {
                cancelled.push(change.clone());
            }
            keep
        });
        let numbers: HashSet<u64> = cancelled.iter().map(|change| change.seq).collect();
        self.unsaved.retain(|change| !numbers.contains(&change.seq));
        for change in cancelled
            .iter()
            .filter(|change| change.is_undo() && change.logged.is_none())
        {
            if let Some(mut record) = change.record_of_undo(&change.photo, true, true) {
                record.skipped = change.skipped;
                self.offer(record, change.batch);
            }
        }
        cancelled.into_iter().map(|change| change.photo).collect()
    }

    /// Number `accepted`, let it replace what waits for the same photo and field, and start the worker once.
    fn enqueue(&mut self, mut accepted: Vec<Change>, batch: bool) {
        let id = self.next_seq.wrapping_add(1);
        for change in &mut accepted {
            self.next_seq = self.next_seq.wrapping_add(1);
            change.seq = self.next_seq;
            change.batch = batch.then_some(id);
            change.rekey();
        }
        // A photo named twice: the last one wins.
        let mut slots = HashSet::new();
        accepted.reverse();
        accepted.retain(|change| slots.insert(change.slot()));
        accepted.reverse();
        self.unsaved.retain(|other| !slots.contains(&other.slot()));
        self.unsaved.extend(accepted.iter().cloned());
        {
            let mut queue = lock(&self.queue);
            queue.waiting.retain(|other| !slots.contains(&other.slot()));
            queue.waiting.extend(accepted);
        }
        self.start();
    }

    /// Keep `record` for Undo unless what is on offer is newer.
    fn offer(&mut self, mut record: UndoRecord, batch: Option<u64>) {
        if batch.is_some() {
            self.offered_batch = Some(record.stamp);
        }
        let id = batch.unwrap_or(record.seq);
        let joins = match &self.undo {
            Some(slot) if batch.is_some() && slot.batch && slot.id == id => true,
            Some(slot) if slot.id >= id => return,
            _ => false,
        };
        if !joins {
            let replaced = self.undo.take().map(|slot| slot.records).unwrap_or_default();
            self.undo = Some(UndoSlot {
                id,
                batch: batch.is_some(),
                records: Vec::new(),
                replaced,
            });
        }
        if let Some(slot) = self.undo.as_mut() {
            if !record.retry {
                for older in &slot.replaced {
                    record.absorb(older);
                }
            }
            slot.records.push(record);
        }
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
        let (written, report) = match event.0 {
            Done::Write { change, report } => (change, report),
            Done::Read { seq, photo, values } => {
                if self.reading == Some(seq) {
                    self.reading = None;
                }
                // Changes that still wait stay on top (`value`).
                if let Some(values) = values {
                    let key = metadata_key(&photo);
                    if self.forgotten.get(&key).is_none_or(|&left| seq > left) {
                        self.saved.insert(key, Known { values, read: true });
                    }
                }
                return None;
            }
            Done::Settings { .. } => return None,
        };
        let undo = written.is_undo();
        let asked = *written;
        let Change {
            seq,
            ref photo,
            ref change,
            stamp,
            sidecar: asked_sidecar,
            ref jpeg,
            skipped,
            batch,
            retry,
            ..
        } = asked;
        self.unsaved.retain(|other| other.seq != seq);
        let WriteReport {
            sidecar,
            jpeg: embedded,
            rewritten: _,
        } = *report;
        // A JPEG without a sidecar that was renamed while this waited: the write followed the file, so does its name.
        let photo = match jpeg.as_ref() {
            Some(part)
                if extension_in(JPEG_EXTENSIONS, get_extension(photo))
                    && matches!(sidecar, None | Some(Err(MetadataFailure::Refused(_)))) =>
            {
                part.path.clone()
            }
            _ => photo.clone(),
        };
        let mut keys = vec![metadata_key(&photo)];
        if let Some(part) = jpeg.as_ref() {
            let key = metadata_key(&part.path);
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        // The sidecar is what is shown; the JPEG counts when it is the only place.
        match (&sidecar, &embedded) {
            (Some(Ok(done)), _) => learn_done(&mut self.saved, metadata_key(&photo), change, done),
            // An undo of the JPEG alone: a sidecar may hold another value, so only the disk knows what is shown now.
            (None, Some(Ok(_))) if undo && !asked_sidecar => {
                for key in &keys {
                    self.saved.remove(key);
                }
            }
            (None, Some(Ok(done))) => {
                let value = jpeg.as_ref().map_or(change, |part| &part.value);
                for key in &keys {
                    learn_done(&mut self.saved, key.clone(), value, done);
                }
            }
            // A RAW that gets no sidecar, with a key of its own (DNG): only its JPEG holds the value.
            (Some(Err(MetadataFailure::Refused(_))), Some(Ok(done))) => {
                if let Some(part) = jpeg.as_ref() {
                    let key = metadata_key(&part.path);
                    if key != metadata_key(&photo) {
                        learn_done(&mut self.saved, key, &part.value, done);
                    }
                }
            }
            _ => {}
        }
        // The known value is not the file's any more.
        if [&sidecar, &embedded].iter().any(|result| {
            matches!(
                result,
                Some(Err(MetadataFailure::Sidecar(
                    SidecarError::NotExpected | SidecarError::HeldBack
                )))
            )
        }) {
            for key in &keys {
                self.saved.remove(key);
            }
        }
        if !undo {
            let in_sidecar = replaced_in(sidecar.as_ref(), change);
            let in_jpeg = jpeg.as_ref().and_then(|part| {
                replaced_in(embedded.as_ref(), &part.value).map(|(previous, written)| JpegUndo {
                    path: part.path.clone(),
                    written,
                    previous,
                })
            });
            let has_sidecar = in_sidecar.is_some();
            let primary = in_sidecar.or_else(|| {
                in_jpeg
                    .as_ref()
                    .map(|part| (part.previous.clone(), part.written.clone()))
            });
            if let Some((previous, written)) = primary {
                let record = UndoRecord {
                    seq,
                    stamp,
                    photo: photo.clone(),
                    written,
                    previous,
                    asked: change.clone(),
                    sidecar: has_sidecar,
                    jpeg: in_jpeg,
                    skipped: None,
                    retry: false,
                };
                self.offer(record, batch);
            }
        } else if !retry {
            // Rust-only (R6): an undo that may succeed later stays on offer for one more attempt, so the next Undo
            // does not revert something older instead; after that it must not block the older one. Only the places
            // that failed are offered again.
            let again = |result: &Option<Result<Replaced, MetadataFailure>>| matches!(result, Some(Err(failure)) if !is_final(failure));
            if let Some(mut record) = asked.record_of_undo(&photo, again(&sidecar), again(&embedded)) {
                record.retry = true;
                self.offer(record, batch);
            }
        }
        let sidecar_saved = matches!(sidecar, Some(Ok(_)));
        let jpeg_saved = matches!(embedded, Some(Ok(_)));
        let mut errors = (sidecar.and_then(Result::err), embedded.and_then(Result::err));
        // A value kept in one place is nothing to tell next to a place that was saved, nor next to a real failure.
        if errors.0.as_ref().is_some_and(is_held_back) && (jpeg_saved || errors.1.is_some()) {
            errors.0 = None;
        }
        if errors.1.as_ref().is_some_and(is_held_back) && (sidecar_saved || errors.0.is_some()) {
            errors.1 = None;
        }
        let failure = match errors {
            (None, None) => skipped.map(|place| MetadataFailure::Partly {
                saved: match place {
                    Place::Sidecar => Place::Jpeg,
                    Place::Jpeg => Place::Sidecar,
                },
                cause: Box::new(MetadataFailure::OldValueUnknown),
            }),
            (Some(cause), None) if jpeg_saved => Some(MetadataFailure::Partly {
                saved: Place::Jpeg,
                cause: Box::new(cause),
            }),
            (None, Some(cause)) if sidecar_saved => Some(MetadataFailure::Partly {
                saved: Place::Sidecar,
                cause: Box::new(cause),
            }),
            (None, Some(cause)) => Some(MetadataFailure::InJpeg(Box::new(cause))),
            (Some(cause), _) => Some(cause),
        }?;
        // A failed undo is always told: the next Undo may revert a file action.
        (undo || !self.unsaved.iter().any(|other| other.same_slot(&photo, change))).then_some(NotSaved {
            photo,
            change: change.clone(),
            failure,
            undo,
        })
    }

    /// The sidecar of `photo` was read: an empty [`Self::value`] then means that it holds nothing.
    pub fn is_read(&self, photo: &str) -> bool {
        self.saved.get(&metadata_key(photo)).is_some_and(|known| known.read)
    }

    /// The values to show for `photo`: the saved ones, under what the keys asked for since.
    pub fn value(&self, photo: &str) -> XmpMetadata {
        let key = metadata_key(photo);
        let known = self.saved.get(&key);
        let mut values = known.map(|known| known.values.clone()).unwrap_or_default();
        let read = known.is_some_and(|known| known.read);
        for change in self.unsaved.iter().filter(|change| change.has_values_key(&key)) {
            // As in `learn`: keywords and texts are not laid over values that were never read.
            if read || !matches!(change.change, XmpChange::Keywords(_) | XmpChange::Text(_)) {
                match &change.change {
                    // Not over a value that the condition keeps.
                    XmpChange::Text(edit) if !edit.only_if.is_empty() => {
                        let (edit, _) = edit.narrowed(&values.text.as_deref().cloned().unwrap_or_default());
                        apply(&mut values, &XmpChange::Text(edit));
                    }
                    other => apply(&mut values, other),
                }
            }
        }
        values
    }

    /// True when the values of `photo` were read, so that [`value`](Self::value) speaks for its files.
    pub fn is_known(&self, photo: &str) -> bool {
        self.saved.get(&metadata_key(photo)).is_some_and(|known| known.read)
    }

    /// True while an accepted change is not reported back.
    pub fn is_busy(&self) -> bool {
        !self.unsaved.is_empty() || !self.unsaved_settings.is_empty()
    }

    /// True while a change of the same field and sidecar as `change` of `photo` is not reported back.
    pub fn has_newer_write(&self, photo: &str, change: &XmpChange) -> bool {
        let key = metadata_key(photo);
        self.unsaved
            .iter()
            .any(|other| field(&other.change) == field(change) && other.has_values_key(&key))
    }

    /// True while a change of `photo`, or of a file with the same base name, is not reported back.
    pub fn has_writes_for(&self, photo: &str) -> bool {
        let key = base_key(photo);
        self.unsaved.iter().any(|change| change.has_base(&key))
            || self.unsaved_settings.iter().any(|job| base_key(&job.photo) == key)
    }

    /// True while a change submitted with `stamp` is not reported back.
    pub fn has_writes_stamped(&self, stamp: u64) -> bool {
        self.unsaved.iter().any(|change| change.stamp == stamp)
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
            if let Some(jpeg) = change.jpeg.as_mut()
                && let Some(path) = renames.get(&jpeg.path)
            {
                jpeg.path.clone_from(path);
            }
            // Without a sidecar the photo is just the file that was asked for.
            let moved = if change.sidecar {
                sidecar_moved_to(renames, &change.photo)
            } else {
                renames.get(&change.photo).cloned()
            };
            if let Some(path) = moved {
                change.photo = path;
            }
            change.rekey();
        };
        self.unsaved.iter_mut().for_each(renamed);
        if let Some(slot) = self.undo.as_mut() {
            for record in slot.records.iter_mut().chain(slot.replaced.iter_mut()) {
                retarget_record(record, renames);
            }
        }
        lock(&self.queue).waiting.iter_mut().for_each(renamed);
        let moved = |path: &mut String| {
            if let Some(new) = renames.get(path) {
                path.clone_from(new);
            }
        };
        let moved_job = |job: &mut SettingsJob| {
            moved(&mut job.photo);
            job.jpeg.as_mut().into_iter().for_each(moved);
        };
        self.unsaved_settings.iter_mut().for_each(moved_job);
        lock(&self.queue).settings.iter_mut().for_each(moved_job);
        if let Some(undo) = self.settings_undo.as_mut() {
            moved(&mut undo.photo);
            undo.jpeg.as_mut().into_iter().for_each(moved);
        }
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

    /// Forget every known value, also those a read still on its way may bring: where values are read from changed.
    pub fn forget_saved(&mut self) {
        for key in self.saved.keys() {
            self.forgotten.insert(key.clone(), self.next_seq);
        }
        self.saved.clear();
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
            if queue.draining
                || (queue.next_runnable().is_none() && queue.next_settings().is_none() && !queue.read_runnable())
            {
                return;
            }
            queue.draining = true;
        }
        let queue = Arc::clone(&self.queue);
        let writer = Arc::clone(&self.writer);
        let report = Arc::clone(&self.report);
        let library = self.library.clone();
        let runner = Arc::clone(&self.runner);
        self.runner.run(
            "metadata-write",
            Box::new(move || {
                drain(
                    &queue,
                    writer.as_ref(),
                    report.as_ref(),
                    library.as_ref(),
                    runner.as_ref(),
                );
            }),
        );
    }
}

/// What the worker does next.
enum Job {
    Write(Box<Change>),
    Settings(Box<SettingsJob>),
    Read(u64, String),
}

/// The worker: write, then read, until nothing is runnable.
fn drain(
    queue: &Mutex<Queue>,
    writer: &dyn MetadataWriter,
    report: &(dyn Fn(MetadataEvent) + Send + Sync),
    library: Option<&Arc<LibraryFollow>>,
    runner: &dyn BackgroundRunner,
) {
    loop {
        let next = {
            let mut queue = lock(queue);
            let mut next = queue
                .next_runnable()
                .and_then(|index| queue.waiting.remove(index))
                .map(|change| Job::Write(Box::new(change)));
            if next.is_none() {
                next = queue
                    .next_settings()
                    .and_then(|index| queue.settings.remove(index))
                    .map(|job| Job::Settings(Box::new(job)));
            }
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
            Some(Job::Write(change)) => {
                let request = WriteRequest {
                    change: &change.change,
                    expected: change.expected.as_ref(),
                    sidecar: change.sidecar,
                    jpeg: change.jpeg.as_ref().map(|jpeg| JpegRequest {
                        path: &jpeg.path,
                        change: &jpeg.value,
                        expected: jpeg.expected.as_ref(),
                    }),
                };
                let report = catch_job(
                    || writer.write_places(&change.photo, &request),
                    |text| {
                        let failed = Some(Err(MetadataFailure::Panicked(text)));
                        let (sidecar, jpeg) = if change.sidecar { (failed, None) } else { (None, failed) };
                        WriteReport {
                            sidecar,
                            jpeg,
                            rewritten: None,
                        }
                    },
                );
                // Before the report: who hears of the write finds it noted.
                if let Some(library) = library {
                    note_written(library, &change, &report);
                }
                Done::Write {
                    change,
                    report: Box::new(report),
                }
            }
            Some(Job::Settings(job)) => {
                let request = SettingsRequest {
                    photo: &job.photo,
                    block: job.block.as_ref(),
                    expected: match &job.expected {
                        Expect::Anything => SettingsExpected::Anything,
                        Expect::Absent => SettingsExpected::Absent,
                        Expect::Digest(digest) => SettingsExpected::Digest(digest),
                    },
                    jpeg: job.jpeg.as_deref(),
                };
                let result = catch_job(
                    || writer.write_settings(&request),
                    |text| Err(MetadataFailure::Panicked(text)),
                );
                Done::Settings { job, result }
            }
            Some(Job::Read(seq, photo)) => {
                let values = catch_job(|| writer.read(&photo), |_| None);
                Done::Read { seq, photo, values }
            }
        };
        let rewrote = matches!(&done, Done::Write { report, .. } if report.rewritten.is_some());
        report(MetadataEvent(done));
        // Not here: a mark may wait for the index, and the next write would wait with it.
        if let Some(library) = library {
            mark_library_later(library, runner);
        }
        if rewrote && lock(queue).has_runnable_write() {
            writer.give_way();
        }
    }
}

/// Notes what a write changed in the values the photo shows; nothing after a failure that left the files as they were.
fn note_written(library: &LibraryFollow, change: &Change, report: &WriteReport) {
    let panicked =
        |place: &Option<Result<Replaced, MetadataFailure>>| matches!(place, Some(Err(MetadataFailure::Panicked(_))));
    // A JPEG that was saved while the sidecar failed is shown only without a sidecar, which the report does not tell.
    let half = matches!(&report.sidecar, Some(Err(failure)) if !matches!(failure, MetadataFailure::Refused(_)))
        && matches!(report.jpeg, Some(Ok(_)));
    // A writer that panicked may have written.
    let unknown = !matches!(report.sidecar, Some(Ok(_))) && (panicked(&report.sidecar) || panicked(&report.jpeg));
    if half || unknown {
        library.doubted(&change.photo);
        return;
    }
    let shown = match (&report.sidecar, &report.jpeg) {
        (Some(Ok(replaced)), _) => Some((change.photo.as_str(), replaced, &change.change, true)),
        // The JPEG is shown only when the photo has no sidecar.
        (None | Some(Err(MetadataFailure::Refused(_))), Some(Ok(replaced))) => change
            .jpeg
            .as_ref()
            .map(|jpeg| (jpeg.path.as_str(), replaced, &jpeg.value, false)),
        _ => None,
    };
    let Some((photo, replaced, asked, in_sidecar)) = shown else {
        return;
    };
    match replaced {
        Replaced::Value { written, .. } => library.changed(photo, written, in_sidecar),
        Replaced::Unknown => library.changed(photo, asked, in_sidecar),
        Replaced::Nothing => {}
    }
}
