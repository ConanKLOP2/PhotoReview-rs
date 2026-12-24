//! Port of `IRecycleBin.cs`.
//!
//! AGENTS.md: never run code that deletes from, sweeps or empties the user's real Recycle Bin, tests included. Tests
//! use `pr_test_support::FakeRecycleBin`.

use std::io;
use std::path::Path;

use crate::time::DateTimeUtc;

/// Several restores that share one look into the bin. Dropping it ends the session.
pub trait RestoreSession: Send {
    /// [`RecycleBin::try_restore`] through this session. After an `Err` the session is dropped, not asked again.
    fn try_restore(&mut self, path: &Path, size: u64, last_write_utc: DateTimeUtc) -> io::Result<bool>;
}

pub trait RecycleBin: Send + Sync {
    /// Moves `path` to the Recycle Bin (restorable).
    fn send_to_recycle_bin(&self, path: &Path) -> io::Result<()>;

    /// True when `path` is on a volume that really has a Recycle Bin (local fixed drive). Removable, network, UNC
    /// and unknown volumes return false and are refused by `send_to_recycle_bin`. Default true (fakes).
    fn can_recycle(&self, path: &Path) -> bool {
        let _ = path;
        true
    }

    /// Permanent delete (not restorable). Only after the user enabled "allow permanent delete" AND confirmed;
    /// never for a path where [`can_recycle`](Self::can_recycle) is true. Default: unsupported.
    fn delete_permanently(&self, path: &Path) -> io::Result<()> {
        let _ = path;
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }

    /// Tries to restore `original_path` from the bin, matching the recorded size and last write time.
    /// `Ok(true)` = restored; `Ok(false)` = no matching item (not in the bin, other size/time, the original path is
    /// occupied again); `Err` = the bin could not be asked or the restore itself failed (C# `TryRestore` throwing a
    /// COM/shell error). Undo/recovery report the error's message instead of "could not
    /// restore", and a failure is never mistaken for "item not found" (INV-5).
    fn try_restore(
        &self,
        original_path: &Path,
        expected_size: u64,
        expected_last_write_utc: DateTimeUtc,
    ) -> io::Result<bool>;

    /// A session for restoring many files in a row; `None` (default): each goes through
    /// [`try_restore`](Self::try_restore).
    fn restore_session(&self) -> Option<Box<dyn RestoreSession>> {
        None
    }

    /// true only when the bin of `path`'s volume is known to accept `file_size` bytes. False when that bin
    /// is off, too small, or unreadable: the shell would then delete PERMANENTLY without asking, so the caller must
    /// refuse. Only asked when [`can_recycle`](Self::can_recycle) is true. Default true (fakes).
    fn fits_in_recycle_bin(&self, path: &Path, file_size: u64) -> bool {
        let _ = (path, file_size);
        true
    }

    /// read-only question "is the file recorded as `original_path`, `expected_size` bytes, last written
    /// `expected_last_write_utc`, in the Recycle Bin right now?" (the same metadata match as [`try_restore`](Self::try_restore),
    /// without restoring anything). `Ok(true)` = at least one such item; `Ok(false)` = none; `Err` = the bin could not be
    /// asked (INV-5: never mistaken for "not in the bin"). Default: `Unsupported`, so a bin that cannot answer never
    /// confirms a recycle by guess.
    fn contains_recycled_item(
        &self,
        original_path: &Path,
        expected_size: u64,
        expected_last_write_utc: DateTimeUtc,
    ) -> io::Result<bool> {
        let _ = (original_path, expected_size, expected_last_write_utc);
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}
