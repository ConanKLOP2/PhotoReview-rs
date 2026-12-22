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

use super::model::{Flag, LabelNames, Rating, XmpChange, XmpError};
use super::sidecar::{BackupStore, TEMPLATE, discard, is_sidecar_path, read_bytes, side_path, write_new};
use super::xmp_patch::patch;

/// One write, plus one retry when another program changed the file meanwhile.
const ATTEMPTS: u32 = 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    /// The file already says so (or there is no file and nothing to say): nothing was written.
    Unchanged,
    Created,
    Updated,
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
        if !is_sidecar_path(sidecar) || is_sidecar_path(image) {
            return Err(SidecarError::NotASidecar);
        }
        for _ in 0..ATTEMPTS {
            if !self.file_system.file_exists(image) {
                return Err(SidecarError::ImageMissing);
            }
            let target = self.stored_path(sidecar)?;
            let date = self.clock.utc_now().to_json();
            let done = match read_bytes(self.file_system.as_ref(), &target)? {
                Some(old) => self.update(image, &target, &old, change, names, &date)?,
                None => self.create(image, &target, change, names, &date)?,
            };
            if let Some(outcome) = done {
                return Ok(outcome);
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
        self.backups.save(target, old).map_err(SidecarError::Backup)?;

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
                if let Err(error) = self.backups.save(target, &theirs) {
                    return Err(SidecarError::Stranded { error, kept: displaced });
                }
                self.put_back(target, &displaced, &new)?;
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
        if !file_system.file_exists(target) && file_system.move_file(displaced, target).is_err() {
            // Both files stay where they are.
            return Err(SidecarError::Stranded {
                error,
                kept: displaced.to_path_buf(),
            });
        }
        discard(file_system, replacement);
        Err(error.into())
    }

    fn put_back(&self, target: &Path, theirs: &Path, ours: &[u8]) -> Result<(), SidecarError> {
        let file_system = self.file_system.as_ref();
        let removed = side_path(target, "old");
        if let Err(error) = self.replacer.replace(target, theirs, &removed) {
            // `theirs` must not be deleted, wherever it is now.
            if !file_system.file_exists(target) {
                let _ = file_system.move_file(theirs, target);
            }
            return Err(SidecarError::Stranded {
                error,
                kept: theirs.to_path_buf(),
            });
        }
        if let Ok(Some(bytes)) = read_bytes(file_system, &removed) {
            // A third save landed on the app's version: keep it.
            if bytes != ours && self.backups.save(target, &bytes).is_err() {
                return Ok(());
            }
            discard(file_system, &removed);
        }
        Ok(())
    }
}
