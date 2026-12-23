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

use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::abstractions::{Clock, FileReplacer, FileSystem};

use super::model::{Flag, Label, LabelNames, Rating, XmpChange, XmpError};
use super::sidecar::{BackupStore, TEMPLATE, discard, is_sidecar_path, read_bytes, side_path, write_new};
use super::xmp_patch::patch;
use super::xmp_read::{LABEL, MAX_XMP_BYTES, PICK, RATING, text_value};

/// One write, plus one retry when another program changed the file meanwhile.
const ATTEMPTS: u32 = 2;
/// Swaps spent on putting another program's newest save back.
const PUT_BACK_ROUNDS: u32 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    /// The file already says so (or there is no file and nothing to say): nothing was written.
    Unchanged,
    Created,
    Updated,
}

/// What a write replaced, for an undo.
#[derive(Clone, Debug, PartialEq, Eq)]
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
    }
}

/// The text of the field of `change` in a document; empty is absent.
fn current_text(bytes: &[u8], change: &XmpChange) -> Result<Option<String>, XmpError> {
    let property = match change {
        XmpChange::Rating(_) => RATING,
        XmpChange::Flag(_) => PICK,
        XmpChange::Label(_) => LABEL,
    };
    Ok(text_value(bytes, property)?.filter(|text| !text.is_empty()))
}

/// `change` with the label text it writes under `names`, so that it says the same after the names change.
fn as_written(change: &XmpChange, names: &LabelNames) -> XmpChange {
    match change {
        XmpChange::Label(Some(label)) => XmpChange::Label(Some(Label::Custom(names.text_of(label).to_owned()))),
        other => other.clone(),
    }
}

/// What writing `change` over `text`, the old text of its field, replaced.
fn restoring(change: &XmpChange, text: Option<&str>, names: &LabelNames) -> Replaced {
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
    /// The document is refused and stays as it is.
    Xmp(XmpError),
    /// No backup could be made, so nothing was changed.
    Backup(io::Error),
    Io(io::Error),
    /// The swap failed half way; the old content is in `kept`.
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
            SidecarError::Xmp(error) => error.fmt(f),
            SidecarError::Backup(error) => write!(f, "no backup of the XMP file could be made: {error}"),
            SidecarError::Io(error) => error.fmt(f),
            SidecarError::Stranded { error, kept } => {
                write!(f, "{error}; the XMP content is kept in {}", kept.display())
            }
        }
    }
}

impl std::error::Error for SidecarError {}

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

pub struct SidecarWriter {
    file_system: Arc<dyn FileSystem>,
    replacer: Arc<dyn FileReplacer>,
    clock: Arc<dyn Clock>,
    backups: BackupStore,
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
        }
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
            let old_text = match &old {
                Some(bytes) => current_text(bytes, change)?,
                None => None,
            };
            if let Some(expected) = expected
                && (old.is_none() || old_text != written_text(expected, names))
            {
                return Err(SidecarError::NotExpected);
            }
            let done = match old {
                Some(old) => self.update(image, &target, &old, change, names, &date)?,
                None => self.create(image, &target, change, names, &date)?,
            };
            if let Some(outcome) = done {
                let replaced = match outcome {
                    WriteOutcome::Unchanged => Replaced::Nothing,
                    WriteOutcome::Created | WriteOutcome::Updated => restoring(change, old_text.as_deref(), names),
                };
                return Ok((outcome, replaced));
            }
        }
        Err(SidecarError::Changed)
    }

    /// The path with links resolved and the letter case the file has on disk.
    fn stored_path(&self, sidecar: &Path) -> Result<PathBuf, SidecarError> {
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

    /// `None`: a sidecar appeared meanwhile, try again.
    fn create(
        &self,
        image: &Path,
        target: &Path,
        change: &XmpChange,
        names: &LabelNames,
        date: &str,
    ) -> Result<Option<WriteOutcome>, SidecarError> {
        let clears = matches!(
            change,
            XmpChange::Rating(Rating::UNRATED) | XmpChange::Flag(Flag::Unflagged) | XmpChange::Label(None)
        );
        if clears {
            return Ok(Some(WriteOutcome::Unchanged));
        }
        let Some(new) = patch(TEMPLATE.as_bytes(), change, names, date)? else {
            return Ok(Some(WriteOutcome::Unchanged));
        };
        let file_system = self.file_system.as_ref();
        let temp = side_path(target, "tmp");
        write_new(file_system, &temp, &new)?;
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

        let file_system = self.file_system.as_ref();
        let temp = side_path(target, "tmp");
        write_new(file_system, &temp, &new)?;
        let unchanged = read_bytes(file_system, target).map(|now| now.as_deref() == Some(old));
        if !matches!(unchanged, Ok(true)) || !file_system.file_exists(image) {
            discard(file_system, &temp);
            unchanged?;
            // The next attempt reports a missing photo.
            return Ok(None);
        }
        let displaced = side_path(target, "old");
        self.swap(target, &temp, &displaced)?;

        match read_bytes(file_system, &displaced) {
            Ok(Some(swapped_out)) if swapped_out == old => {
                discard(file_system, &displaced);
                Ok(Some(WriteOutcome::Updated))
            }
            // Another program saved between the last read and the swap: put its file back.
            Ok(Some(theirs)) => {
                if let Err(error) = self.keep_copy(target, &theirs) {
                    return Err(SidecarError::Stranded { error, kept: displaced });
                }
                self.put_back(target, displaced, theirs, new)?;
                Ok(None)
            }
            // Not checkable: keep the old file next to the sidecar.
            Ok(None) | Err(_) => Ok(Some(WriteOutcome::Updated)),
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

    /// Back another program's content up. An oversized file is read only in part, so no copy is made of it; it is
    /// never deleted either.
    fn keep_copy(&self, target: &Path, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() <= MAX_XMP_BYTES {
            self.backups.save(self.replacer.as_ref(), target, bytes)?;
        }
        Ok(())
    }

    /// Delete a file holding `bytes`, unless they are only the start of it.
    fn discard_read(&self, path: &Path, bytes: &[u8]) {
        if bytes.len() <= MAX_XMP_BYTES {
            discard(self.file_system.as_ref(), path);
        }
    }

    /// Give `target`, which holds `expected`, the content of `incoming` (another program's, `incoming_bytes`). A save
    /// that lands meanwhile is newer and goes back the same way.
    fn put_back(
        &self,
        target: &Path,
        mut incoming: PathBuf,
        mut incoming_bytes: Vec<u8>,
        mut expected: Vec<u8>,
    ) -> Result<(), SidecarError> {
        let file_system = self.file_system.as_ref();
        for _ in 0..PUT_BACK_ROUNDS {
            let removed = side_path(target, "old");
            if let Err(error) = self.replacer.replace(target, &incoming, &removed) {
                return Err(self.recover(target, &incoming, &removed, &expected, error));
            }
            let bytes = match read_bytes(file_system, &removed) {
                Ok(Some(bytes)) => bytes,
                Ok(None) => return Ok(()),
                Err(error) => return Err(SidecarError::Stranded { error, kept: removed }),
            };
            if bytes == expected {
                self.discard_read(&removed, &bytes);
                return Ok(());
            }
            if let Err(error) = self.keep_copy(target, &bytes) {
                return Err(SidecarError::Stranded { error, kept: removed });
            }
            expected = std::mem::replace(&mut incoming_bytes, bytes);
            incoming = removed;
        }
        Err(SidecarError::Stranded {
            error: io::Error::other("another program keeps saving the XMP file"),
            kept: incoming,
        })
    }

    /// The swap of [`put_back`](Self::put_back) failed: leave the newest external content as `target`.
    fn recover(
        &self,
        target: &Path,
        incoming: &Path,
        removed: &Path,
        expected: &[u8],
        error: io::Error,
    ) -> SidecarError {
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
        let newer = renamed && !matches!(read_bytes(file_system, removed), Ok(Some(ref now)) if now == expected);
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
        if newer {
            if let Ok(Some(older)) = read_bytes(file_system, incoming) {
                self.discard_read(incoming, &older);
            }
        } else if renamed {
            self.discard_read(removed, expected);
        }
        error.into()
    }
}
