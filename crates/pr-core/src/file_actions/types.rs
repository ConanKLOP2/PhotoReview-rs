//! Port of `PhotoReview.Core/FileActions/{FileFingerprint,FileActionRequest,FileActionResult,
//! CaptureGroupActionRequest,CaptureGroupActionResult,UndoResult,JournalGroupMember}.cs`. Plain data records: each has a
//! `new(..)` taking the C# parameters without a default; other fields hold the C# default and are `pub`.

use crate::abstractions::FileStat;
use crate::catalog::types::CaptureGroup;
use crate::model::FileOperationType;
use crate::time::{DateTimeUtc, TICKS_PER_SECOND};

// Re-exported here because C# kept it next to these records.
pub use super::journal_line::{JournalEntry, JournalGroupMember};

// FileFingerprint (C# `internal static class`)

/// `FileFingerprint.Tolerance` in ticks: the coarsest rounding of a Windows volume (FAT/FAT32 2 s); exFAT (10 ms)
/// and NTFS fall well inside.
pub const FINGERPRINT_TOLERANCE_TICKS: i64 = 2 * TICKS_PER_SECOND;

/// `FileFingerprint.MatchesMovedDestination`: identity check for a file that was MOVED to another
/// place and is compared there against the stamp the source had. The destination volume may store the last-write
/// time with less precision, so equality of the write time is too strict.
///
/// True when `stat.length == size` (exact; a `stat.length` above `i64::MAX` is a mismatch) AND the absolute
/// difference between `stat.last_write_utc` and `recorded_utc`, in ticks, is `<= FINGERPRINT_TOLERANCE_TICKS`
/// (inclusive: exactly 2 s apart still matches, 2 s + 1 tick does not; earlier and later are treated alike).
pub fn matches_moved_destination(stat: &FileStat, size: i64, recorded_utc: DateTimeUtc) -> bool {
    let same_length = matches!(i64::try_from(stat.length), Ok(length) if length == size);
    let tolerance = FINGERPRINT_TOLERANCE_TICKS.unsigned_abs();
    same_length && stat.last_write_utc.ticks().abs_diff(recorded_utc.ticks()) <= tolerance
}

/// A Move, Copy or Recycle of one file. `allow_permanent_delete` is true only after the user enabled the
/// setting and confirmed: it lets Recycle delete permanently on a drive without a Recycle Bin (default false =
/// refuse).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileActionRequest {
    pub source: String,
    pub operation: FileOperationType,
    pub destination: Option<String>,
    pub allow_permanent_delete: bool,
}

impl FileActionRequest {
    /// `destination` = None, `allow_permanent_delete` = false.
    pub fn new(source: impl Into<String>, operation: FileOperationType) -> Self {
        Self {
            source: source.into(),
            operation,
            destination: None,
            allow_permanent_delete: false,
        }
    }
}

/// Result of one file action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileActionResult {
    pub succeeded: bool,
    pub operation: FileOperationType,
    pub source: String,
    pub destination_path: Option<String>,
    pub size: i64,
    pub last_write_utc: DateTimeUtc,
    pub error: Option<String>,
    /// Refused before anything was journaled or touched. Default false.
    pub rejected: bool,
    /// False when the journal line could not be written. Default TRUE.
    pub journal_persisted: bool,
    pub journal_error: Option<String>,
    /// A Recycle that deleted the file permanently. Default false.
    pub permanently_deleted: bool,
    /// A FAILED Move whose source no longer exists on disk (e.g. the size differed after the move, so the result
    /// is unverified). The file is at `destination_path`; the caller must not put `source` back into the review
    /// catalog. Always computed from the file system after the failure, never assumed; false for Copy/Recycle and
    /// successes. Default false.
    pub source_removed: bool,
    /// Source already has the requested exact spelling; no journal line was written.
    pub no_change: bool,
    /// Rust-only (R4a/R4b): what happened to the sidecars of a Move/Copy/Delete. `None` (default): carrying is off or
    /// there is nothing to say.
    pub companions: Option<Box<CompanionReport>>,
    /// Rust-only (R4a): a FAILED action that carried sidecars and left files out of place (a member could not be put
    /// back, a second copy stayed at the destination, or the photo left its folder). `error` names them; the caller must report it even after a folder change.
    /// Default false.
    pub rollback_incomplete: bool,
    /// Rust-only: the Prepared line could not be written, so no file was touched (`journal_persisted` stays true).
    /// Default false.
    pub journal_refused: bool,
}

impl FileActionResult {
    /// Defaults: `rejected` false, `journal_persisted` TRUE, `journal_error` None, `permanently_deleted` false,
    /// `source_removed` false, `companions` None, `rollback_incomplete` false, `journal_refused` false.
    pub fn new(
        succeeded: bool,
        operation: FileOperationType,
        source: impl Into<String>,
        destination_path: Option<String>,
        size: i64,
        last_write_utc: DateTimeUtc,
        error: Option<String>,
    ) -> Self {
        Self {
            succeeded,
            operation,
            source: source.into(),
            destination_path,
            size,
            last_write_utc,
            error,
            rejected: false,
            journal_persisted: true,
            journal_error: None,
            permanently_deleted: false,
            source_removed: false,
            no_change: false,
            companions: None,
            rollback_incomplete: false,
            journal_refused: false,
        }
    }
}

/// A Move, Copy or Recycle to apply to every member of one capture group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureGroupActionRequest {
    pub group: CaptureGroup,
    pub operation: FileOperationType,
    pub destination: Option<String>,
    pub allow_permanent_delete: bool,
    /// Optional source-path to complete target-file-name map.
    pub destination_file_names: Option<super::rename::PathKeyMap>,
}

impl CaptureGroupActionRequest {
    /// `destination` = None, `allow_permanent_delete` = false.
    pub fn new(group: CaptureGroup, operation: FileOperationType) -> Self {
        Self {
            group,
            operation,
            destination: None,
            allow_permanent_delete: false,
            destination_file_names: None,
        }
    }
}

/// Post-action state for one image or sidecar in a capture group.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaptureGroupMemberResult {
    pub member: JournalGroupMember,
    pub completed: bool,
    pub conflict: bool,
    pub error: Option<String>,
    /// Default false.
    pub source_exists: bool,
    /// Default false.
    pub destination_exists: bool,
    /// False when the file system could not be asked. Default TRUE.
    pub state_known: bool,
}

impl CaptureGroupMemberResult {
    /// Defaults: `error` None, `source_exists` false, `destination_exists` false, `state_known` TRUE.
    pub fn new(member: JournalGroupMember, completed: bool, conflict: bool) -> Self {
        Self {
            member,
            completed,
            conflict,
            error: None,
            source_exists: false,
            destination_exists: false,
            state_known: true,
        }
    }
}

/// Result of one journaled capture-group action.
#[derive(Debug, Clone, PartialEq)]
pub struct CaptureGroupActionResult {
    pub succeeded: bool,
    pub rejected: bool,
    pub operation: FileOperationType,
    pub group_id: String,
    /// The manifest journal line, when one was written. Boxed: `JournalEntry` is large.
    pub entry: Option<Box<JournalEntry>>,
    pub members: Vec<CaptureGroupMemberResult>,
    pub error: Option<String>,
    /// Default TRUE.
    pub journal_persisted: bool,
    pub journal_error: Option<String>,
    /// Default false.
    pub permanently_deleted: bool,
    /// Partner files that were missing and skipped. Default None.
    pub skipped_missing: Option<Vec<String>>,
    /// Rust-only (R4a/R4b): `Some` when a Move/Copy/Delete of this capture ran with sidecar carrying on; its sidecar
    /// members are then undone leniently. Default None.
    pub companions: Option<Box<CompanionReport>>,
    /// Rust-only (R4b): a FAILED Move/Copy of a capture that carried sidecars and left files out of place. `error`
    /// names them; the caller must report it even after a folder change. Default false.
    pub rollback_incomplete: bool,
    /// Rust-only: the Prepared line could not be written, so no file was touched (`journal_persisted` stays true).
    /// Default false.
    pub journal_refused: bool,
}

impl CaptureGroupActionResult {
    /// Defaults: `journal_persisted` TRUE, `journal_error` None, `permanently_deleted` false, `skipped_missing` None,
    /// `companions` None, `rollback_incomplete` false, `journal_refused` false.
    pub fn new(
        succeeded: bool,
        rejected: bool,
        operation: FileOperationType,
        group_id: impl Into<String>,
        entry: Option<Box<JournalEntry>>,
        members: Vec<CaptureGroupMemberResult>,
        error: Option<String>,
    ) -> Self {
        Self {
            succeeded,
            rejected,
            operation,
            group_id: group_id.into(),
            entry,
            members,
            error,
            journal_persisted: true,
            journal_error: None,
            permanently_deleted: false,
            skipped_missing: None,
            companions: None,
            rollback_incomplete: false,
            journal_refused: false,
        }
    }
}

/// Result of undoing a file action (Move or Recycle).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoResult {
    pub succeeded: bool,
    /// `None` when there was nothing to undo (C# `FileOperationType?`).
    pub operation: Option<FileOperationType>,
    pub source: String,
    pub destination: Option<String>,
    pub error_message: Option<String>,
    /// Default false.
    pub rejected: bool,
    /// Group undo: the paths that were restored. Default None.
    pub restored_paths: Option<Vec<String>>,
    /// Rust-only (L7), the undo twin of `source_removed`: original paths of a failed Move undo whose file is back
    /// although its check failed. Not part of `restored_paths`. Default empty.
    pub returned_unverified: Vec<String>,
    /// Rust-only (no C# twin: C# drops it): why the Committed line of a successful undo could not be
    /// written. `None` (default) means it was written, or nothing had to be written.
    pub journal_error: Option<String>,
}

impl UndoResult {
    /// Defaults: `rejected` false, `restored_paths` None, `returned_unverified` empty, `journal_error` None.
    pub fn new(
        succeeded: bool,
        operation: Option<FileOperationType>,
        source: impl Into<String>,
        destination: Option<String>,
        error_message: Option<String>,
    ) -> Self {
        Self {
            succeeded,
            operation,
            source: source.into(),
            destination,
            error_message,
            rejected: false,
            restored_paths: None,
            returned_unverified: Vec::new(),
            journal_error: None,
        }
    }
}

// Companions of one photo (Rust-only: no C# counterpart, `docs/LIGHTROOM-PLAN.md` R3)

/// What a Move, Copy or Delete did with the sidecars (R4a, R4b).
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct CompanionReport {
    /// One photo only: the journaled manifest, the photo first then its sidecars. Empty when nothing travelled with the
    /// photo, and for a capture group (whose members are on its result).
    pub members: Vec<JournalGroupMember>,
    /// Sidecars that stay because another photo owns them too, or their name is ambiguous.
    pub left_behind: Vec<String>,
    /// R4c: sidecars a Rename left under the old name because under the new one they would not be the photo's alone.
    pub name_taken: Vec<String>,
    /// Sidecars skipped because the destination already holds an identical file; the source one stays.
    pub already_there: Vec<String>,
    /// R4b: sidecars a Delete left where they are because they could not be moved to the Recycle Bin.
    pub not_recycled: Vec<String>,
    /// R4b: sidecars that are gone although the Delete reported a failure, so they may not be in the Recycle Bin.
    pub recycle_unconfirmed: Vec<String>,
    /// Move, Copy: sidecars already at the destination that the arriving photo now shares or takes over (their paths
    /// there).
    pub adopted: Vec<String>,
    /// Move, Copy: the photo's own sidecars that a RAW already at the destination shares (their source paths).
    pub shared_there: Vec<String>,
}

impl CompanionReport {
    /// Nothing travelled and nothing to say.
    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
            && self.left_behind.is_empty()
            && self.name_taken.is_empty()
            && self.already_there.is_empty()
            && self.not_recycled.is_empty()
            && self.recycle_unconfirmed.is_empty()
            && self.adopted.is_empty()
            && self.shared_there.is_empty()
    }
}

/// The kind of a companion file that sits beside a photo.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CompanionKind {
    /// An XMP sidecar (`.xmp`).
    Xmp,
    /// An Adobe Camera Raw settings file (`.acr`).
    Acr,
}

/// One `.xmp` or `.acr` file found beside a photo, with the exact spelling stored on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Companion {
    pub path: String,
    pub kind: CompanionKind,
    /// More than one photo of the folder owns this file (two RAWs with one base name, or two non-RAW images with one base
    /// name and no RAW), or it belongs to a RAW the app cannot open. It is not carried: the caller leaves it where it is
    /// and says so.
    pub shared: bool,
}

/// One photo and the companions found for it. Built by `companions::find_companions`; this is NOT a [`CaptureGroup`] and
/// triggers no group prompt.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct PhotoCompanions {
    pub photo: String,
    /// Order: `<base>.xmp`, `<base>.acr`, then `<file>.<ext>.xmp`.
    pub companions: Vec<Companion>,
    /// Paths that could not be resolved to one file: two spellings of one name in a case-sensitive folder, or a name that is
    /// not valid UTF-8. They are never carried; the caller reports them.
    pub unresolved: Vec<String>,
}

impl PhotoCompanions {
    /// The companions that travel with the photo (not shared).
    pub fn carried(&self) -> impl Iterator<Item = &Companion> {
        self.companions.iter().filter(|companion| !companion.shared)
    }

    /// The companions that stay where they are because another photo owns them too.
    pub fn left_behind(&self) -> impl Iterator<Item = &Companion> {
        self.companions.iter().filter(|companion| companion.shared)
    }
}

/// A Move, Copy or Recycle of one photo plus its companions. The companions were probed when the action was built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanionActionRequest {
    pub request: FileActionRequest,
    pub companions: PhotoCompanions,
}

impl CompanionActionRequest {
    /// `companions` is the lookup for `request.source`.
    pub fn new(request: FileActionRequest, companions: PhotoCompanions) -> Self {
        Self { request, companions }
    }

    /// The paths that travel with the photo, in lookup order.
    pub fn carried_paths(&self) -> Vec<&str> {
        self.companions
            .carried()
            .map(|companion| companion.path.as_str())
            .collect()
    }
}
