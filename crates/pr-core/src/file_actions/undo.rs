//! Port of `PhotoReview.Core/FileActions/UndoService.cs` (`UndoResult` is [`super::types::UndoResult`]).
//!
//! One level of Undo for the current session (nothing is reloaded from the journal at start): a single Move, a single
//! Recycle (shell restore, proven by size AND write time at the original path), or a capture-group Move or Recycle.
//! Every undo that mutates files is itself journaled (Prepared, then Committed/Failed, `Undo: true`) through
//! `JournalTransaction`, and shares the one file-action gate with `FileActionService`.
//!
//! Rust-only: that one level may be a whole batch ([`UndoService::register_batch`]). Its records are undone one per
//! call by the same code as a single action.
//!
//! The C# `async Task` methods are blocking here: the caller runs `undo_last` on the file-action lane, never on the UI
//! thread. Undo state is `&mut self` (one owner); only the gate methods take `&self`. Localized texts come from an
//! injected [`UndoTexts`] because `pr-core` cannot see `pr-l10n`.

use std::collections::{HashMap, VecDeque};
use std::fmt;
use std::io;
use std::mem;
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

use super::case_only_rename::CaseOnlyRename;
use super::companion_texts::{self, CompanionText};
use super::companions::is_companion_path;
use super::errors::{self, JournalCodedError};
use super::journal::OperationJournal;
use super::journal_line::{JournalDateTime, JournalEntry, JournalGroupMember};
use super::transaction::JournalTransaction;
use super::types::{CaptureGroupActionResult, FileActionResult, UndoResult, matches_moved_destination};
use crate::abstractions::{Clock, FileStat, FileSystem, RecycleBin, RestoreSession, SystemClock};
use crate::io::physical::new_guid_n;
use crate::model::{FileOperationType, JournalState};
use crate::text::dotnet_path::{get_directory_name, get_file_name};
use crate::text::{eq_ignore_case, ignore_case_key};
use crate::time::DateTimeUtc;

/// The one file-action gate that `FileActionService` owns. C# passes the whole `FileActionService?`
/// and calls only `TryBegin`/`End`/`IsBusy` on it; Rust takes only that part so this unit does not depend on it.
/// `FileActionService` implements it: `FileActionService`: `try_begin` = compare-exchange free -> held (SeqCst), `is_busy` =
/// load != free. There is no public `end`; a successful `try_begin` returns the
/// [`GateToken`] and only dropping (or [`GateToken::release`]-ing) that token frees the gate, once.
pub trait FileActionGate: Send + Sync {
    /// C# `FileActionService.TryBegin`: takes the gate; `None` when it is already held (nothing to release then).
    fn try_begin(&self) -> Option<GateToken>;
    /// C# `FileActionService.IsBusy`.
    fn is_busy(&self) -> bool;
}

/// Proof that its holder took the gate with a successful [`FileActionGate::try_begin`]. Dropping it (also on a panic)
/// releases the gate exactly once, and only if the gate is still held by THIS token. It is neither `Clone` nor
/// constructible from a gate without a successful begin, so a stale or duplicate release cannot clear the flag of
/// another action (replaces C# `End()`, which stores 0 unconditionally).
#[must_use = "dropping the token releases the gate immediately"]
pub struct GateToken {
    release: Option<Box<dyn FnOnce() + Send + Sync>>,
}

impl GateToken {
    /// Builds a token whose release action runs once, on drop. For `FileActionGate` implementors (see [`GateFlag`]).
    pub fn new(release: impl FnOnce() + Send + Sync + 'static) -> Self {
        Self {
            release: Some(Box::new(release)),
        }
    }

    /// Releases the gate now (same as dropping the token).
    pub fn release(self) {}
}

impl Drop for GateToken {
    fn drop(&mut self) {
        if let Some(release) = self.release.take() {
            release();
        }
    }
}

impl fmt::Debug for GateToken {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("GateToken").finish_non_exhaustive()
    }
}

/// The INV-4 flag behind a gate: 0 = free, otherwise the id of the token that holds it. A token releases with a
/// compare-exchange `id -> 0`, so even a release that somehow ran late can never clear a LATER holder's id.
#[derive(Debug, Default)]
pub struct GateFlag {
    owner: AtomicU64,
    next_id: AtomicU64,
}

impl GateFlag {
    /// A free flag.
    pub fn new() -> Self {
        Self::default()
    }

    /// `owner != 0` (`SeqCst` load).
    pub fn is_busy(&self) -> bool {
        self.owner.load(Ordering::SeqCst) != 0
    }

    /// Compare-exchange free -> held (`SeqCst`); the token of the winner, `None` for every loser.
    pub fn try_begin(self: &Arc<Self>) -> Option<GateToken> {
        // Ids start at 1 (0 means free); a lost race wastes an id, which is harmless.
        let id = self.next_id.fetch_add(1, Ordering::SeqCst).wrapping_add(1).max(1);
        self.owner
            .compare_exchange(0, id, Ordering::SeqCst, Ordering::SeqCst)
            .ok()?;
        let flag = Arc::clone(self);
        Some(GateToken::new(move || {
            // Err = not (or no longer) ours: leave the flag alone.
            let _ = flag.owner.compare_exchange(id, 0, Ordering::SeqCst, Ordering::SeqCst);
        }))
    }
}

/// C# `Func<string, string, Task>? moveOverride`: replaces `FileSystem::move_file` for the reverse move(s) of an undo,
/// called as `(from, to)` = (where the Move put the file, its original path). Production passes none (C#
/// `IMoveOverride` is a test seam of the App composition root). Blocking: the C# delegate's `Task` is awaited at
/// once. An `Arc` so the composition root can hand the SAME override to `FileActionService`.
pub type MoveOverride = Arc<dyn Fn(&Path, &Path) -> io::Result<()> + Send + Sync>;

/// The localized texts this unit needs: C# `Tr.*` (generated from `en.json`; key in each doc line). An implementation
/// over the real catalogs comes from the App composition root; [`EnglishUndoTexts`] is the built-in English catalog,
/// which is what C# uses until a language is set and what the oracle/golden run with.
pub trait UndoTexts: Send + Sync {
    /// `Tr.CoreUndoBusy` (`core.undo.busy`).
    fn core_undo_busy(&self) -> String;
    /// `Tr.CoreUndoNoMoveToUndo` (`core.undo.noMoveToUndo`).
    fn core_undo_no_move_to_undo(&self) -> String;
    /// `Tr.CoreUndoNothingToUndo` (`core.undo.nothingToUndo`).
    fn core_undo_nothing_to_undo(&self) -> String;
    /// `Tr.CoreUndoSourceOrDestinationChanged` (`core.undo.sourceOrDestinationChanged`).
    fn core_undo_source_or_destination_changed(&self) -> String;
    /// `Tr.CoreUndoFingerprintMissing` (`core.undo.fingerprintMissing`).
    fn core_undo_fingerprint_missing(&self) -> String;
    /// `Tr.CoreUndoDestinationChangedAfterMove` (`core.undo.destinationChangedAfterMove`).
    fn core_undo_destination_changed_after_move(&self) -> String;
    /// `Tr.CoreUndoFailed(message)` (`core.undo.failed`, placeholder `{message}`).
    fn core_undo_failed(&self, message: &str) -> String;
    /// `Tr.CoreUndoPermanentlyDeleted(fileName)` (`core.undo.permanentlyDeleted`, placeholder `{fileName}`).
    fn core_undo_permanently_deleted(&self, file_name: &str) -> String;
    /// `Tr.CoreUndoRecycleTargetExists(fileName)` (`core.undo.recycleTargetExists`).
    fn core_undo_recycle_target_exists(&self, file_name: &str) -> String;
    /// `Tr.CoreUndoRecycleRestoreFailed(fileName)` (`core.undo.recycleRestoreFailed`).
    fn core_undo_recycle_restore_failed(&self, file_name: &str) -> String;
    /// `Tr.CoreUndoUnsupported` (`core.undo.unsupported`).
    fn core_undo_unsupported(&self) -> String;
    /// `Tr.CoreUndoGroupPartiallyRestored(restored, total, names)` (`core.undo.groupPartiallyRestored`; the two
    /// numbers are rendered with the invariant culture).
    fn core_undo_group_partially_restored(&self, restored: usize, total: usize, names: &str) -> String;
    /// `Tr.CoreRecoveryAlreadyHandled` (`core.recovery.alreadyHandled`).
    fn core_recovery_already_handled(&self) -> String;
    /// Rust-only (R4a): the photo is back, these sidecars (file names joined with ", ") are not. Default English.
    fn undo_sidecars_not_returned(&self, names: &str) -> String {
        companion_texts::english(CompanionText::NotReturned(names))
    }
}

/// The built-in English catalog (`en.json` at d92d6aae). A test compares every text with
/// `assets/languages/en.json` (see the contract, "C# tests to port").
#[derive(Debug, Default, Clone, Copy)]
pub struct EnglishUndoTexts;

impl UndoTexts for EnglishUndoTexts {
    fn core_undo_busy(&self) -> String {
        "Another operation is in progress.".to_owned()
    }
    fn core_undo_no_move_to_undo(&self) -> String {
        "There is no Move to undo.".to_owned()
    }
    fn core_undo_nothing_to_undo(&self) -> String {
        "There is no recent Move/Delete to undo.".to_owned()
    }
    fn core_undo_source_or_destination_changed(&self) -> String {
        "The source or destination has changed.".to_owned()
    }
    fn core_undo_fingerprint_missing(&self) -> String {
        "The Move fingerprint was not found in the journal.".to_owned()
    }
    fn core_undo_destination_changed_after_move(&self) -> String {
        "The destination file changed after the Move; it will not be undone automatically.".to_owned()
    }
    fn core_undo_failed(&self, message: &str) -> String {
        format!("Could not undo: {message}")
    }
    fn core_undo_permanently_deleted(&self, file_name: &str) -> String {
        format!("\"{file_name}\" was deleted permanently (its drive has no Recycle Bin), so it cannot be restored.")
    }
    fn core_undo_recycle_target_exists(&self, file_name: &str) -> String {
        format!("A file named {file_name} already exists at the original location; restoring would replace it.")
    }
    fn core_undo_recycle_restore_failed(&self, file_name: &str) -> String {
        format!("Could not restore from the Recycle Bin: {file_name}")
    }
    fn core_undo_unsupported(&self) -> String {
        "Undo is not supported for this operation.".to_owned()
    }
    fn core_undo_group_partially_restored(&self, restored: usize, total: usize, names: &str) -> String {
        format!("Restored {restored} of {total} files. Could not restore (deleted permanently): {names}")
    }
    fn core_recovery_already_handled(&self) -> String {
        "This entry was already handled by another PhotoReview window, or is being retried there right now. Nothing \
         was changed; the entry has been removed from this list."
            .to_owned()
    }
}

/// C# `(long Size, DateTime LastWriteUtc)` value of `_moveFingerprints`: the identity the Move committed for its
/// destination. Compared with [`super::types::matches_moved_destination`]; `size` is journaled as the undo's `Size`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct MoveFingerprint {
    size: i64,
    last_write_utc: DateTimeUtc,
}

/// Rust-only (R7b): photos this app rewrote in place (XMP inside a JPEG), so their size and write time changed although
/// they are the same photos. An Undo of a Move or Rename made before accepts the new stamp, and only for a file that
/// held exactly the recorded stamp when it was rewritten. Shared with the UI thread, which must not wait for an undo in
/// progress to note one.
#[derive(Debug, Clone, Default)]
pub struct RewriteLog {
    /// By `ignore_case_key` of the path: the stats one file had there, oldest first; all but the first left by a
    /// rewrite. An action may have recorded any of them.
    entries: Arc<Mutex<HashMap<String, Vec<FileStat>>>>,
}

impl RewriteLog {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Vec<FileStat>>> {
        self.entries.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The file at `path` was rewritten from `before` to `after`.
    pub fn note(&self, path: &str, before: FileStat, after: FileStat) {
        let mut entries = self.lock();
        let history = entries.entry(ignore_case_key(path)).or_default();
        if history.last() != Some(&before) {
            *history = vec![before];
        }
        history.push(after);
    }

    /// Whether `current` is what this app's last rewrite at `path` left of the file that was `before`: the same
    /// picture under a new size and time.
    pub fn is_rewrite_of(&self, path: &str, before: FileStat, current: FileStat) -> bool {
        self.lock()
            .get(&ignore_case_key(path))
            .and_then(|history| history.split_last())
            .is_some_and(|(now, earlier)| *now == current && earlier.contains(&before))
    }

    /// The identity to expect at `path` for a file recorded as `size` and `last_write_utc`: that of the last rewrite
    /// when `current` is what it left and the rewritten file was the recorded one, else the recorded identity.
    fn expected(
        &self,
        path: &str,
        size: i64,
        last_write_utc: DateTimeUtc,
        current: Option<FileStat>,
    ) -> (i64, DateTimeUtc) {
        match self.rewritten(path, size, last_write_utc) {
            Some(now) if current == Some(now) => {
                i64::try_from(now.length).map_or((size, last_write_utc), |length| (length, now.last_write_utc))
            }
            _ => (size, last_write_utc),
        }
    }

    /// What the last rewrite at `path` left of the file recorded as `size` and `last_write_utc`; `None` when no noted
    /// rewrite there was of that file.
    fn rewritten(&self, path: &str, size: i64, last_write_utc: DateTimeUtc) -> Option<FileStat> {
        let entries = self.lock();
        let (now, earlier) = entries.get(&ignore_case_key(path))?.split_last()?;
        earlier
            .iter()
            .any(|stat| matches_moved_destination(stat, size, last_write_utc))
            .then_some(*now)
    }

    /// [`expected`](Self::expected) for a file that an earlier try already moved back from `moved` to `path`: it may
    /// have been rewritten at either place, or at both.
    fn expected_back(
        &self,
        moved: &str,
        path: &str,
        size: i64,
        last_write_utc: DateTimeUtc,
        current: Option<FileStat>,
    ) -> (i64, DateTimeUtc) {
        let (size, last_write_utc) = self
            .rewritten(moved, size, last_write_utc)
            .and_then(|now| {
                i64::try_from(now.length)
                    .ok()
                    .map(|length| (length, now.last_write_utc))
            })
            .unwrap_or((size, last_write_utc));
        self.expected(path, size, last_write_utc, current)
    }
}

/// C# `private sealed record UndoActionRecord`. Held in an `Arc` because C# compares it BY REFERENCE
/// (`ReferenceEquals(partial.Action, action)`) and mutates `CurrentFailedEntry` on the object that may still be
/// `_lastUndoAction`: use `Arc::ptr_eq` for identity and the `Mutex` for that one mutable field. (`ptr_eq` cannot
/// see a recycled address: a `PartialGroupUndo` keeps its action alive.)
#[derive(Debug)]
struct UndoActionRecord {
    operation: FileOperationType,
    source: String,
    destination: Option<String>,
    size: i64,
    /// C# `DateTime`: compared by ticks and handed to `RecycleBin::try_restore`; never journaled from here.
    last_write_utc: DateTimeUtc,
    /// Single Recycle: `FileActionResult::permanently_deleted`. Group: Recycle AND every member permanent.
    permanent: bool,
    /// `Some` (non-empty) only for a group action.
    group_members: Option<Vec<JournalGroupMember>>,
    /// Rust-only (R4a/R4b): a group Move or Delete made with sidecar carrying on. A `.xmp`/`.acr` member of a Move comes
    /// back even when edited since, and a sidecar that cannot come back does not hold the photo
    /// (`docs/LIGHTROOM-PLAN.md`, P-500).
    lenient_sidecars: bool,
    /// Rust-only (R4a): a single Move or Delete that carried sidecars (photo first). Like a plain single Move, a Move is
    /// dropped when the photo is gone, because it can never be undone.
    single_photo: bool,
    /// The Failed Recovery line of a part-way group Delete (C# `FailedEntry`), never changed.
    failed_entry: Option<JournalEntry>,
    /// C# `CurrentFailedEntry { get; set; } = FailedEntry`: the latest Failed line this action put in the journal for
    /// its Id; replaced by every successful settle append.
    current_failed_entry: Mutex<Option<JournalEntry>>,
    /// C# `UndoJournalId` / `UndoJournalGroupId` (#547): the journal Ids of a failed single-Recycle undo, reused by
    /// its retry so the later line supersedes the Failed one.
    undo_journal_ids: Option<(String, String)>,
    /// Rust-only (R4b): the same for a single Delete that carried sidecars, which runs as a group undo.
    photo_undo_ids: OnceLock<(String, String)>,
}

impl UndoActionRecord {
    fn current_failed_entry(&self) -> Option<JournalEntry> {
        self.current_failed_entry
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    fn set_current_failed_entry(&self, entry: JournalEntry) {
        *self.current_failed_entry.lock().unwrap_or_else(PoisonError::into_inner) = Some(entry);
    }
}

/// Opaque identity of the current C# `LastUndoAction` object. Holding the token keeps its record alive,
/// so equal-value registrations remain distinct and an address cannot be recycled while remembered by a controller.
#[derive(Debug, Clone)]
pub struct UndoActionIdentity(Arc<UndoActionRecord>);

impl PartialEq for UndoActionIdentity {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for UndoActionIdentity {}
/// C# `private sealed record PartialGroupUndo(object Action, IReadOnlyList<JournalEntry> FailedEntries)`: a group
/// undo that restored members by its own mutations and then failed. `failed_entries` keeps every Failed undo line it
/// wrote, oldest first, so a later successful retry closes ALL of them.
#[derive(Debug)]
struct PartialGroupUndo {
    action: Arc<UndoActionRecord>,
    failed_entries: Vec<JournalEntry>,
}

/// One finished action of a batch, as [`UndoService::register_batch`] takes it.
#[derive(Debug, Clone, Copy)]
pub enum BatchUndoItem<'a> {
    Single(&'a FileActionResult),
    Group(&'a CaptureGroupActionResult),
}

/// What a batch keeps per action: exactly what the single-action slots would hold for it.
struct BatchRecord {
    action: Arc<UndoActionRecord>,
    partial: Option<PartialGroupUndo>,
    /// A plain single Move: its `move_history` pair, on the history only while it is being undone.
    moved: Option<(String, String)>,
}

struct Batch {
    /// Oldest first: the back is undone next, a record that may be retried goes to the front.
    records: VecDeque<BatchRecord>,
    /// Stands for the whole batch in [`UndoService::last_undo_action_identity`].
    identity: Arc<UndoActionRecord>,
    session: Option<Box<dyn RestoreSession>>,
    /// True while one record is being undone; only then does a restore go through `session`.
    stepping: bool,
}

/// C# `UndoService`. See the module docs.
pub struct UndoService {
    journal: Arc<OperationJournal>,
    file_system: Arc<dyn FileSystem>,
    recycle_bin: Arc<dyn RecycleBin>,
    /// C# `_fileActionService` (only its gate is used). `None`: the service's own gate below.
    gate: Option<Arc<dyn FileActionGate>>,
    move_override: Option<MoveOverride>,
    clock: Arc<dyn Clock>,
    texts: Arc<dyn UndoTexts>,
    /// C# `_internalInProgress` (used only when `gate` is `None`).
    own_gate: Arc<GateFlag>,
    /// C# `Stack<(string Source, string Destination)> _moveHistory`: the TOP is the LAST element.
    move_history: Vec<(String, String)>,
    /// C# `Dictionary<string, (long, DateTime)>(StringComparer.OrdinalIgnoreCase)`: keyed by
    /// `crate::text::ignore_case_key(destination)`. Its order never leaks, so a `HashMap` is fine.
    move_fingerprints: HashMap<String, MoveFingerprint>,
    /// Rust-only (R7b): see [`RewriteLog`].
    rewrites: RewriteLog,
    /// C# `_lastUndoAction`.
    last_undo_action: Option<Arc<UndoActionRecord>>,
    /// C# `_partialGroupUndo`.
    partial_group_undo: Option<PartialGroupUndo>,
    /// Never `Some` with no record left.
    batch: Option<Batch>,
}

impl fmt::Debug for UndoService {
    /// The undo state only (the injected services have no `Debug`).
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("UndoService")
            .field("shared_gate", &self.gate.is_some())
            .field("move_override", &self.move_override.is_some())
            .field("move_history", &self.move_history)
            .field("move_fingerprints", &self.move_fingerprints.len())
            .field("last_undo_action", &self.last_undo_action)
            .field("partial_group_undo", &self.partial_group_undo)
            .field("pending_batch", &self.pending_batch())
            .finish_non_exhaustive()
    }
}

// The App keeps the service in a `Mutex` shared by the UI thread (register) and the file-action lane (undo).
const _: fn() = || {
    fn assert_send<T: Send>() {}
    assert_send::<UndoService>();
};

impl UndoService {
    /// C# `new UndoService(journal, fileSystem, recycleBin)`: no file-action service (own gate), no move override,
    /// `SystemClock`. `texts` replaces the ambient `Tr` (pass `Arc::new(EnglishUndoTexts)` in tests).
    pub fn new(
        journal: Arc<OperationJournal>,
        file_system: Arc<dyn FileSystem>,
        recycle_bin: Arc<dyn RecycleBin>,
        texts: Arc<dyn UndoTexts>,
    ) -> Self {
        Self {
            journal,
            file_system,
            recycle_bin,
            gate: None,
            move_override: None,
            clock: Arc::new(SystemClock),
            texts,
            own_gate: Arc::new(GateFlag::new()),
            move_history: Vec::new(),
            move_fingerprints: HashMap::new(),
            rewrites: RewriteLog::default(),
            last_undo_action: None,
            partial_group_undo: None,
            batch: None,
        }
    }

    /// C# `fileActionService:` argument: share `FileActionService`'s gate (INV-4) instead of the own one.
    pub fn with_gate(mut self, gate: Arc<dyn FileActionGate>) -> Self {
        self.gate = Some(gate);
        self
    }

    /// C# `moveOverride:` argument (test seam).
    pub fn with_move_override(mut self, move_override: MoveOverride) -> Self {
        self.move_override = Some(move_override);
        self
    }

    /// C# `clock:` argument (default `SystemClock`). Stamps the `TimestampUtc` of every journal line this service
    /// writes (Prepared, and the Committed/Failed/Dismissed lines it builds itself).
    pub fn with_clock(mut self, clock: Arc<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// Rust-only (R7b): where the rewrites of photos are noted.
    pub fn rewrite_log(&self) -> RewriteLog {
        self.rewrites.clone()
    }

    /// C# `internal int MoveFingerprintCount` (test seam): number of cached move fingerprints.
    pub fn move_fingerprint_count(&self) -> usize {
        self.move_fingerprints.len()
    }

    /// C# `MoveHistory` (read side), OLDEST FIRST: `last()` is the C# `Peek()`. (C# enumerates a `Stack` top first;
    /// a test that compares the whole history reverses one side.)
    pub fn move_history(&self) -> &[(String, String)] {
        &self.move_history
    }

    /// C# `MoveHistory.Push(...)` from a caller (compatibility path: a pushed entry has no fingerprint and falls back
    /// to the journal, see `undo_move`). Push = `push`, top = last element.
    pub fn move_history_mut(&mut self) -> &mut Vec<(String, String)> {
        &mut self.move_history
    }

    /// C# `LastUndoAction is not null` (the C# property is an opaque `object?`, only ever tested for null).
    /// Snapshot the current Undo slot by reference identity, like C# `ReferenceEquals(LastUndoAction, remembered)`.
    /// This reads only in-memory state and never changes the journal or the slot.
    /// A pending batch has one identity of its own, the same until the batch is gone.
    pub fn last_undo_action_identity(&self) -> Option<UndoActionIdentity> {
        self.batch
            .as_ref()
            .map(|batch| &batch.identity)
            .or(self.last_undo_action.as_ref())
            .map(|action| UndoActionIdentity(Arc::clone(action)))
    }
    pub fn has_last_undo_action(&self) -> bool {
        self.batch.is_some() || self.last_undo_action.is_some()
    }

    /// C# `IsBusy`: the shared gate's `is_busy()` when one was given, else the own flag (SeqCst load).
    pub fn is_busy(&self) -> bool {
        match &self.gate {
            Some(gate) => gate.is_busy(),
            None => self.own_gate.is_busy(),
        }
    }

    /// C# `TryBegin` (INV-4): the shared gate's `try_begin()`, else the own flag's. The token releases the gate on
    /// drop (C# `finally { End(); }`, so a panic inside an undo cannot leave it locked: no public `end`).
    pub fn try_begin(&self) -> Option<GateToken> {
        match &self.gate {
            Some(gate) => gate.try_begin(),
            None => self.own_gate.try_begin(),
        }
    }

    /// C# `Register(FileActionResult)`: makes a successful single Move or Recycle the undoable last action. Contract,
    /// semantics 2.
    pub fn register(&mut self, result: &FileActionResult) {
        let Some((record, moved)) = UndoActionRecord::of_single(result) else {
            return;
        };
        self.batch = None;
        if let Some((source, destination)) = moved {
            self.move_fingerprints
                .insert(ignore_case_key(&destination), record.fingerprint());
            self.move_history.push((source, destination));
        }
        self.last_undo_action = Some(Arc::new(record));
    }

    /// C# `RegisterGroup(CaptureGroupActionResult)`: makes a capture-group Move/Recycle (or the completed members of
    /// a part-way failed group Delete) the undoable last action. Contract, semantics 3.
    pub fn register_group(&mut self, result: &CaptureGroupActionResult) {
        let Some(record) = UndoActionRecord::of_group(result) else {
            return;
        };
        self.batch = None;
        self.last_undo_action = Some(Arc::new(record));
    }

    /// Makes several actions, given in the order they ran, the one undoable last action. Takes what
    /// [`register`](Self::register) and [`register_group`](Self::register_group) would take and returns how many that
    /// is; 0 changes nothing.
    pub fn register_batch(&mut self, items: &[BatchUndoItem<'_>]) -> usize {
        let records: VecDeque<BatchRecord> = items
            .iter()
            .filter_map(|item| match item {
                BatchUndoItem::Single(result) => UndoActionRecord::of_single(result),
                BatchUndoItem::Group(result) => UndoActionRecord::of_group(result).map(|record| (record, None)),
            })
            .map(|(record, moved)| BatchRecord {
                action: Arc::new(record),
                partial: None,
                moved,
            })
            .collect();
        let Some(first) = records.front() else {
            return 0;
        };
        let identity = Arc::new(UndoActionRecord::new(
            first.action.operation,
            first.action.source.clone(),
            None,
            0,
            first.action.last_write_utc,
            false,
            None,
            None,
        ));
        let taken = records.len();
        self.last_undo_action = None;
        self.partial_group_undo = None;
        self.batch = Some(Batch {
            records,
            identity,
            session: None,
            stepping: false,
        });
        taken
    }

    /// How many actions of the batch are still to be undone; `None` without a batch.
    pub fn pending_batch(&self) -> Option<usize> {
        self.batch.as_ref().map(|batch| batch.records.len())
    }

    /// Undoes the newest remaining action of the batch; `None` without a batch. One that may be retried goes behind
    /// all the others, so one Ctrl+Z makes at most [`pending_batch`](Self::pending_batch) calls. Blocking; a busy gate
    /// rejects without changing anything.
    pub fn undo_batch_next(&mut self) -> Option<UndoResult> {
        self.batch.as_ref()?;
        if self.is_busy() {
            return Some(UndoResult {
                rejected: true,
                ..UndoResult::new(false, None, "", None, Some(self.texts.core_undo_busy()))
            });
        }
        let batch = self.batch.as_mut()?;
        let mut record = batch.records.pop_back()?;
        batch.stepping = true;

        // Lend the record to the single-action slots.
        let outer_action = self.last_undo_action.replace(Arc::clone(&record.action));
        let outer_partial = mem::replace(&mut self.partial_group_undo, record.partial.take());
        let history_length = self.move_history.len();
        let outer_fingerprint = record.moved.as_ref().map(|(source, destination)| {
            let key = ignore_case_key(destination);
            let earlier = self.move_fingerprints.insert(key.clone(), record.action.fingerprint());
            self.move_history.push((source.clone(), destination.clone()));
            (key, earlier)
        });

        let outcome = catch_unwind(AssertUnwindSafe(|| self.undo_slot()));

        // Read the slots back: an action left in its slot may be retried.
        self.move_history.truncate(history_length);
        match outer_fingerprint {
            Some((key, Some(earlier))) => {
                self.move_fingerprints.insert(key, earlier);
            }
            Some((key, None)) => {
                self.move_fingerprints.remove(&key);
            }
            None => {}
        }
        let left = mem::replace(&mut self.last_undo_action, outer_action);
        let partial = mem::replace(&mut self.partial_group_undo, outer_partial);
        if let Some(batch) = self.batch.as_mut() {
            batch.stepping = false;
            if outcome.is_err() {
                batch.session = None;
            }
            if let Some(action) = left {
                record.action = action;
                record.partial = partial;
                // Rejected: the gate was taken in between, so nothing ran and the order stays.
                if matches!(&outcome, Ok(result) if result.rejected) {
                    batch.records.push_back(record);
                } else {
                    batch.records.push_front(record);
                }
            }
            if batch.records.is_empty() {
                self.batch = None;
            }
        }
        match outcome {
            Ok(result) => Some(result),
            Err(payload) => resume_unwind(payload),
        }
    }

    /// Ends one Ctrl+Z over the batch: closes its restore session. What is left stays for the next one.
    pub fn end_batch_undo(&mut self) {
        if let Some(batch) = self.batch.as_mut() {
            batch.session = None;
        }
    }

    /// One restore from the bin, through a restore session when one applies: the batch's while a batch record is being
    /// undone, else `shared`, the caller's own for several restores in a row. Either is opened by its first restore.
    fn restore_recycled(
        &mut self,
        path: &Path,
        size: u64,
        last_write_utc: DateTimeUtc,
        shared: Option<&mut Option<Box<dyn RestoreSession>>>,
    ) -> io::Result<bool> {
        let slot = match self.batch.as_mut().filter(|batch| batch.stepping) {
            Some(batch) => Some(&mut batch.session),
            None => shared,
        };
        if let Some(slot) = slot {
            if slot.is_none() {
                *slot = self.recycle_bin.restore_session();
            }
            if let Some(session) = slot.as_mut() {
                let outcome = session.try_restore(path, size, last_write_utc);
                // A session that failed is not asked again.
                if outcome.is_err() {
                    *slot = None;
                }
                return outcome;
            }
        }
        self.recycle_bin.try_restore(path, size, last_write_utc)
    }

    /// C# `UndoMoveAsync`: undoes the Move on TOP of the history (not necessarily the last action). Blocking; takes
    /// the gate itself. Contract, semantics 4.
    pub fn undo_move(&mut self) -> UndoResult {
        let Some(_hold) = self.begin_hold() else {
            return UndoResult {
                rejected: true,
                ..UndoResult::new(
                    false,
                    Some(FileOperationType::Move),
                    "",
                    None,
                    Some(self.texts.core_undo_busy()),
                )
            };
        };
        let Some((source, destination)) = self.move_history.pop() else {
            return UndoResult::new(
                false,
                Some(FileOperationType::Move),
                "",
                None,
                Some(self.texts.core_undo_no_move_to_undo()),
            );
        };
        self.undo_single_move(source, destination)
    }

    /// C# `UndoLastAsync`: undoes the last registered action (Move, Recycle, group Move, group Recycle). Blocking.
    /// Rejected without touching any state while the gate is held. Contract, semantics 5-9. With a batch pending this
    /// is one [`undo_batch_next`](Self::undo_batch_next).
    pub fn undo_last(&mut self) -> UndoResult {
        match self.undo_batch_next() {
            Some(result) => result,
            None => self.undo_slot(),
        }
    }

    /// [`undo_last`](Self::undo_last) of the single-action slot.
    fn undo_slot(&mut self) -> UndoResult {
        if self.is_busy() {
            return UndoResult {
                rejected: true,
                ..UndoResult::new(false, None, "", None, Some(self.texts.core_undo_busy()))
            };
        }
        let Some(action) = self.last_undo_action.clone() else {
            return UndoResult::new(false, None, "", None, Some(self.texts.core_undo_nothing_to_undo()));
        };
        let is_group = action.group_members.as_ref().is_some_and(|members| !members.is_empty());
        match action.operation {
            FileOperationType::Move if is_group => self.undo_group_move(action),
            FileOperationType::Move => self.undo_move(),
            FileOperationType::Recycle if is_group => self.undo_group_recycle(action),
            FileOperationType::Recycle => {
                // Q-R8: deleted permanently on a drive without a Recycle Bin: nothing to restore, say so.
                if action.permanent {
                    self.last_undo_action = None;
                    return UndoResult::new(
                        false,
                        Some(FileOperationType::Recycle),
                        action.source.clone(),
                        None,
                        Some(self.texts.core_undo_permanently_deleted(get_file_name(&action.source))),
                    );
                }
                self.undo_single_recycle(action)
            }
            other => UndoResult::new(
                false,
                Some(other),
                action.source.clone(),
                None,
                Some(self.texts.core_undo_unsupported()),
            ),
        }
    }

    /// Takes the gate and returns its RAII release, or `None` when it is held (C# `if (!TryBegin()) return ...`).
    fn begin_hold(&self) -> Option<GateToken> {
        self.try_begin()
    }

    /// C# `SafeFileExistsAs`: inspection failures are non-critical and fail closed.
    fn safe_file_exists_as(&self, path: &str, twin: &str) -> bool {
        CaseOnlyRename::exists_as(self.file_system.as_ref(), path, Some(twin)).unwrap_or(false)
    }

    /// C# `GetFileStat(path)` (C# returns null for a missing file).
    fn stat(&self, path: &str) -> io::Result<Option<FileStat>> {
        self.file_system.try_get_file_stat(Path::new(path))
    }

    /// C# `new JournalCodedException(code)` raised by this unit (only `errors::VERIFY_SIZE_CHANGED`):
    /// `JournalCodedError::new(code, <journal.texts().localized(catalog key of code)>).into_io_error()`.
    fn coded_error(&self, code: &str) -> io::Error {
        let texts = self.journal.texts();
        // DIVERGENCE: an unknown code (a caller bug, only constants are passed) uses the code as its message.
        let message = errors::text(code, &|key| texts.localized(key)).unwrap_or_else(|_| code.to_owned());
        JournalCodedError::new(code, message).into_io_error()
    }

    /// C# `throw new IOException(message)`.
    fn plain_error(message: String) -> io::Error {
        io::Error::other(message)
    }

    /// The single-Move body of C# `UndoMoveAsync` after the gate was taken and the top entry popped (semantics 4.2+).
    fn undo_single_move(&mut self, source: String, destination: String) -> UndoResult {
        // The destination is gone (deleted/renamed outside the app): this entry can never be undone. Report it once and
        // drop it, otherwise every later Ctrl+Z hits the same dead entry.
        let mut permanently_broken = false;
        let mut move_returned = false;
        // C# `catch (Exception)` settles the popped entry on any failure; a panic is settled the same way before it resumes,
        // or the next Ctrl+Z would undo an older Move.
        let outcome = catch_unwind(AssertUnwindSafe(|| {
            self.try_undo_single_move(&source, &destination, &mut permanently_broken, &mut move_returned)
        }))
        .unwrap_or_else(|payload| {
            self.settle_failed_undo_move(&source, &destination, permanently_broken, move_returned);
            resume_unwind(payload)
        });
        match outcome {
            Ok(journal_error) => {
                // The fingerprint no longer describes anything at Destination: drop it (no unbounded growth).
                self.move_fingerprints.remove(&ignore_case_key(&destination));
                // Only forget the last action when it is this Move.
                let is_this_move = self.last_undo_action.as_ref().is_some_and(|last| {
                    last.operation == FileOperationType::Move
                        && last.group_members.is_none()
                        && eq_ignore_case(&last.source, &source)
                        && last
                            .destination
                            .as_deref()
                            .is_some_and(|last_destination| eq_ignore_case(last_destination, &destination))
                });
                if is_this_move {
                    self.last_undo_action = None;
                }
                UndoResult {
                    journal_error,
                    ..UndoResult::new(true, Some(FileOperationType::Move), source, Some(destination), None)
                }
            }
            Err(ex) => {
                self.settle_failed_undo_move(&source, &destination, permanently_broken, move_returned);
                let returned_unverified = if move_returned && self.is_back(&source, &destination) {
                    vec![source.clone()]
                } else {
                    Vec::new()
                };
                let message = self.texts.core_undo_failed(&ex.to_string());
                UndoResult {
                    returned_unverified,
                    ..UndoResult::new(
                        false,
                        Some(FileOperationType::Move),
                        source,
                        Some(destination),
                        Some(message),
                    )
                }
            }
        }
    }

    /// The file is at `original` and no longer at `moved_to`.
    fn is_back(&self, original: &str, moved_to: &str) -> bool {
        self.safe_file_exists_as(original, moved_to) && !self.safe_file_exists_as(moved_to, original)
    }

    /// The C# `catch` of `UndoMoveAsync`: drops the popped entry when it can never be undone again, else pushes it back.
    fn settle_failed_undo_move(
        &mut self,
        source: &str,
        destination: &str,
        mut permanently_broken: bool,
        move_returned: bool,
    ) {
        // The move itself ran and the file is at Source (only the verification failed): nothing is left at
        // Destination, so the entry can never be undone again. Report once and drop it.
        if move_returned && !permanently_broken && self.is_back(source, destination) {
            permanently_broken = true;
        }
        if permanently_broken {
            self.move_fingerprints.remove(&ignore_case_key(destination));
            let is_move_to_destination = self.last_undo_action.as_ref().is_some_and(|last| {
                last.operation == FileOperationType::Move
                    && last
                        .destination
                        .as_deref()
                        .is_some_and(|last_destination| eq_ignore_case(last_destination, destination))
            });
            if is_move_to_destination {
                self.last_undo_action = None;
            }
        } else {
            self.move_history.push((source.to_owned(), destination.to_owned()));
        }
    }

    /// The C# outer `try` of `UndoMoveAsync`: preflight, fingerprint, journaled reverse move.
    fn try_undo_single_move(
        &mut self,
        source: &str,
        destination: &str,
        permanently_broken: &mut bool,
        move_returned: &mut bool,
    ) -> io::Result<Option<String>> {
        if !CaseOnlyRename::exists_as(self.file_system.as_ref(), destination, Some(source))? {
            *permanently_broken = true;
            return Err(Self::plain_error(self.texts.core_undo_source_or_destination_changed()));
        }
        if CaseOnlyRename::exists_as(self.file_system.as_ref(), source, Some(destination))? {
            return Err(Self::plain_error(self.texts.core_undo_source_or_destination_changed()));
        }
        let destination_stat = CaseOnlyRename::stat_as(self.file_system.as_ref(), destination, Some(source))?;
        let key = ignore_case_key(destination);
        let fingerprint = match self.move_fingerprints.get(&key) {
            Some(fingerprint) => *fingerprint,
            None => {
                // Compatibility fallback for callers that filled the public history directly.
                let committed = self.journal.read_committed_moves()?.into_iter().rev().find(|entry| {
                    entry
                        .destination
                        .as_deref()
                        .is_some_and(|entry_destination| eq_ignore_case(entry_destination, destination))
                });
                let Some(committed) = committed else {
                    return Err(Self::plain_error(self.texts.core_undo_fingerprint_missing()));
                };
                let fingerprint = MoveFingerprint {
                    size: committed.size,
                    last_write_utc: committed.last_write_utc.value,
                };
                self.move_fingerprints.insert(key, fingerprint);
                fingerprint
            }
        };
        let (size, last_write_utc) = self.rewrites.expected(
            destination,
            fingerprint.size,
            fingerprint.last_write_utc,
            destination_stat,
        );
        let fingerprint = MoveFingerprint { size, last_write_utc };
        // Destination-side compare, tolerant of a volume that rounds the write time.
        let Some(destination_stat) = destination_stat
            .filter(|stat| matches_moved_destination(stat, fingerprint.size, fingerprint.last_write_utc))
        else {
            return Err(Self::plain_error(self.texts.core_undo_destination_changed_after_move()));
        };

        // Review r7 (INV-6): the undo is itself a journaled Move (destination -> source).
        let journal = Arc::clone(&self.journal);
        let clock = Arc::clone(&self.clock);
        let prepared = JournalEntry {
            id: new_guid_n(),
            op_type: FileOperationType::Move,
            state: JournalState::Prepared,
            source: destination.to_owned(),
            destination: Some(source.to_owned()),
            size: fingerprint.size,
            // The file as it is now (its stamp may be the destination volume's rounding of the original).
            last_write_utc: JournalDateTime::utc(destination_stat.last_write_utc),
            timestamp_utc: JournalDateTime::utc(clock.utc_now()),
            error: None,
            error_code: None,
            permanent: None,
            undo: Some(true),
            group_id: None,
            group_members: None,
        };
        let mut tx = JournalTransaction::new(&journal, &*clock, prepared, None);
        if let Err(undo_failure) =
            self.reverse_single_move(&mut tx, source, destination, destination_stat, move_returned)
        {
            let _ = tx.fail(&undo_failure);
            return Err(undo_failure);
        }
        // A failed Committed append does not undo the completed move; the result carries the error.
        let (_, journal_error) = tx.commit();
        Ok(journal_error)
    }

    /// The C# inner `try` of `UndoMoveAsync`: Prepared, R18 re-check, reverse move, verification.
    fn reverse_single_move(
        &self,
        tx: &mut JournalTransaction<'_>,
        source: &str,
        destination: &str,
        destination_stat: FileStat,
        move_returned: &mut bool,
    ) -> io::Result<()> {
        tx.begin()?;
        // R18: prove again, right before the mutation, that the file at Destination is the one the preflight verified.
        let unchanged =
            CaseOnlyRename::stat_as(self.file_system.as_ref(), destination, Some(source))?.is_some_and(|before_move| {
                before_move.length == destination_stat.length
                    && before_move.last_write_utc == destination_stat.last_write_utc
            });
        if !unchanged {
            return Err(Self::plain_error(self.texts.core_undo_destination_changed_after_move()));
        }
        // The original folder may have been removed after the Move.
        if let Some(folder) = get_directory_name(source).filter(|folder| !folder.is_empty()) {
            self.file_system.create_directory(Path::new(&folder))?;
        }
        self.reverse_move(destination, source)?;
        *move_returned = true;
        tx.verify_moved(
            self.file_system.as_ref(),
            destination,
            source,
            errors::VERIFY_SIZE_CHANGED,
        )
    }

    /// The reverse move `(from, to)`: the move override when one was given, else `FileSystem::move_file`.
    fn reverse_move(&self, from: &str, to: &str) -> io::Result<()> {
        match &self.move_override {
            Some(move_override) => move_override(Path::new(from), Path::new(to)),
            None => self.file_system.move_file(Path::new(from), Path::new(to)),
        }
    }

    /// The single-Recycle branch of C# `UndoLastAsync` (after the busy and permanent checks).
    fn undo_single_recycle(&mut self, action: Arc<UndoActionRecord>) -> UndoResult {
        let Some(_hold) = self.begin_hold() else {
            return UndoResult {
                rejected: true,
                ..UndoResult::new(
                    false,
                    Some(FileOperationType::Recycle),
                    action.source.clone(),
                    None,
                    Some(self.texts.core_undo_busy()),
                )
            };
        };
        let file_name = get_file_name(&action.source).to_owned();
        // The shell Restore verb would replace (or prompt about) a newer file at the original path.
        if self.file_system.file_exists(Path::new(&action.source)) {
            return UndoResult::new(
                false,
                Some(FileOperationType::Recycle),
                action.source.clone(),
                None,
                Some(self.texts.core_undo_recycle_target_exists(&file_name)),
            );
        }
        // C# #546 (RP-UNDO-RECYCLE-JOURNAL-01): the restore is journaled Prepared -> Committed/Failed first, as a
        // one-member undo group (the shape Reconcile and Recovery settle for an undo of a Recycle). A journal that
        // cannot be written refuses the undo before the bin is touched. #547: a retry reuses the journal Ids.
        let (undo_id, undo_group_id) = action
            .undo_journal_ids
            .clone()
            .unwrap_or_else(|| (new_guid_n(), new_guid_n()));
        let journal = Arc::clone(&self.journal);
        let clock = Arc::clone(&self.clock);
        let last_write_utc = JournalDateTime::utc(action.last_write_utc);
        let prepared = JournalEntry {
            id: undo_id.clone(),
            op_type: FileOperationType::Recycle,
            state: JournalState::Prepared,
            source: action.source.clone(),
            destination: None,
            size: action.size,
            last_write_utc,
            timestamp_utc: JournalDateTime::utc(clock.utc_now()),
            error: None,
            error_code: None,
            permanent: None,
            undo: Some(true),
            group_id: Some(undo_group_id.clone()),
            group_members: Some(vec![JournalGroupMember {
                source: action.source.clone(),
                destination: None,
                size: action.size,
                last_write_utc,
                permanent: false,
            }]),
        };
        let mut tx = JournalTransaction::new(&journal, &*clock, prepared, None);
        if let Err(fault) = tx.begin() {
            return UndoResult::new(
                false,
                Some(FileOperationType::Recycle),
                action.source.clone(),
                None,
                Some(self.texts.core_undo_failed(&fault.to_string())),
            );
        }
        // A bin that fails is not trusted either way: the proof below decides (`Err` is the C# throw).
        let restore_fault = self
            .restore_recycled(
                Path::new(&action.source),
                u64::try_from(action.size).unwrap_or(0),
                action.last_write_utc,
                None,
            )
            .err();
        // R18: the bin's verdict is not the proof; the recycled file itself (size AND write time) must be back.
        let back = match self.stat(&action.source) {
            Ok(back) => back,
            Err(fault) => {
                // C# propagates this stat exception through finally; our UndoResult API reports the fault.
                return UndoResult::new(
                    false,
                    Some(FileOperationType::Recycle),
                    action.source.clone(),
                    None,
                    Some(self.texts.core_undo_failed(&fault.to_string())),
                );
            }
        };
        let restored = back.is_some_and(|back| {
            i64::try_from(back.length) == Ok(action.size) && back.last_write_utc == action.last_write_utc
        });
        if !restored {
            let (message, failure) = match restore_fault {
                None => {
                    let message = self.texts.core_undo_recycle_restore_failed(&file_name);
                    (message.clone(), io::Error::other(message))
                }
                Some(fault) => (self.texts.core_undo_failed(&fault.to_string()), fault),
            };
            let _ = tx.fail(&failure);
            let mut retry = UndoActionRecord::new(
                FileOperationType::Recycle,
                action.source.clone(),
                None,
                action.size,
                action.last_write_utc,
                action.permanent,
                None,
                None,
            );
            retry.undo_journal_ids = Some((undo_id, undo_group_id));
            self.last_undo_action = Some(Arc::new(retry));
            return UndoResult::new(
                false,
                Some(FileOperationType::Recycle),
                action.source.clone(),
                None,
                Some(message),
            );
        }
        tx.mark_mutation_completed();
        // A failed Committed append does not undo the completed restore (same contract as the group undo).
        let (_, journal_error) = tx.commit();
        self.last_undo_action = None;
        UndoResult {
            journal_error,
            ..UndoResult::new(
                true,
                Some(FileOperationType::Recycle),
                action.source.clone(),
                None,
                None,
            )
        }
    }

    /// C# `UndoGroupMoveAsync(action, members)`.
    fn undo_group_move(&mut self, action: Arc<UndoActionRecord>) -> UndoResult {
        let Some(_hold) = self.begin_hold() else {
            return UndoResult {
                rejected: true,
                ..UndoResult::new(
                    false,
                    Some(FileOperationType::Move),
                    action.source.clone(),
                    action.destination.clone(),
                    Some(self.texts.core_undo_busy()),
                )
            };
        };
        let members = action.group_members.clone().unwrap_or_default();
        let journal = Arc::clone(&self.journal);
        let clock = Arc::clone(&self.clock);
        let mut tx: Option<JournalTransaction<'_>> = None;
        // Original paths that are back in place (restored by this call or earlier), reported even on failure.
        let mut restored: Vec<String> = Vec::new();
        let mut restored_by_this_undo = 0usize;
        let mut returned_unverified: Vec<String> = Vec::new();
        let outcome = self.try_undo_group_move(
            &action,
            &members,
            &journal,
            &*clock,
            &mut tx,
            &mut restored,
            &mut restored_by_this_undo,
            &mut returned_unverified,
        );
        match outcome {
            Ok(result) => result,
            Err(ex) => {
                let failed = tx.as_mut().and_then(|tx| tx.fail(&ex).0);
                self.remember_partial_undo(&action, restored_by_this_undo, failed);
                UndoResult {
                    restored_paths: (!restored.is_empty()).then_some(restored),
                    returned_unverified,
                    ..UndoResult::new(
                        false,
                        Some(FileOperationType::Move),
                        action.source.clone(),
                        action.destination.clone(),
                        Some(self.texts.core_undo_failed(&ex.to_string())),
                    )
                }
            }
        }
    }

    /// The C# `try` block of `UndoGroupMoveAsync`.
    #[allow(clippy::too_many_arguments)]
    fn try_undo_group_move<'a>(
        &mut self,
        action: &Arc<UndoActionRecord>,
        members: &[JournalGroupMember],
        journal: &'a OperationJournal,
        clock: &'a dyn Clock,
        tx: &mut Option<JournalTransaction<'a>>,
        restored: &mut Vec<String>,
        restored_by_this_undo: &mut usize,
        returned_unverified: &mut Vec<String>,
    ) -> io::Result<UndoResult> {
        // C# `Select(..).ToArray()`: every undo member is built before the preflight (a missing destination fails first).
        let mut undo_members = Vec::with_capacity(members.len());
        for member in members {
            let Some(moved_to) = member.destination.clone() else {
                return Err(Self::plain_error(self.texts.core_undo_source_or_destination_changed()));
            };
            undo_members.push(JournalGroupMember {
                source: moved_to,
                destination: Some(member.source.clone()),
                size: member.size,
                last_write_utc: member.last_write_utc,
                permanent: false,
            });
        }
        let mut pending: Vec<JournalGroupMember> = Vec::new();
        // R4a: the original paths of the sidecars that stay where they are (never a photo).
        let mut not_returned: Vec<String> = Vec::new();
        for (index, undo_member) in undo_members.iter_mut().enumerate() {
            let original = undo_member.destination.clone().unwrap_or_default();
            let source_stat = CaseOnlyRename::stat_as(self.file_system.as_ref(), &undo_member.source, Some(&original))?;
            let destination_stat =
                CaseOnlyRename::stat_as(self.file_system.as_ref(), &original, Some(&undo_member.source))?;
            // R7b: what the old place holds if an earlier try returned the file and it was rated since.
            let (back_size, back_write_utc) = self.rewrites.expected_back(
                &undo_member.source,
                &original,
                undo_member.size,
                undo_member.last_write_utc.value,
                destination_stat,
            );
            // The moved photo is gone and its old place does not hold it: report once and drop the entry, or every later
            // Ctrl+Z hits it again (same rule as `undo_single_move`).
            if action.single_photo
                && index == 0
                && source_stat.is_none()
                && !destination_stat.is_some_and(|stat| matches_moved_destination(&stat, back_size, back_write_utc))
            {
                self.drop_group_undo(members);
                return Err(Self::plain_error(self.texts.core_undo_source_or_destination_changed()));
            }
            if action.lenient_sidecars && is_companion_path(&original) {
                match (source_stat, destination_stat) {
                    // Its old place is free: it goes back as it is now, edited or not.
                    (Some(now), None) => {
                        undo_member.size = i64::try_from(now.length).unwrap_or(i64::MAX);
                        undo_member.last_write_utc = JournalDateTime::utc(now.last_write_utc);
                        pending.push(undo_member.clone());
                    }
                    // Nothing of it is left to move and its old place holds a file: an earlier try returned it (it may
                    // have been edited before or after), or the user did.
                    (None, Some(_)) => restored.push(original),
                    // The old place is taken, or the moved sidecar is gone: the photo returns without it.
                    (Some(_), Some(_)) | (None, None) => not_returned.push(original),
                }
                continue;
            }
            // R7b: a member this app rewrote since the Move is the same photo under a new stamp.
            let (size, last_write_utc) = self.rewrites.expected(
                &undo_member.source,
                undo_member.size,
                undo_member.last_write_utc.value,
                source_stat,
            );
            if size != undo_member.size || last_write_utc != undo_member.last_write_utc.value {
                undo_member.size = size;
                undo_member.last_write_utc = JournalDateTime::utc(last_write_utc);
            }
            if source_stat.is_some() && destination_stat.is_some() {
                return Err(Self::plain_error(self.texts.core_undo_source_or_destination_changed()));
            }
            // Already back at the original path: only when it is the moved file itself (tolerant compare).
            if source_stat.is_none()
                && destination_stat.is_some_and(|stat| matches_moved_destination(&stat, back_size, back_write_utc))
            {
                undo_member.size = back_size;
                undo_member.last_write_utc = JournalDateTime::utc(back_write_utc);
                restored.push(original);
                continue;
            }
            let Some(source_stat) = source_stat.filter(|stat| {
                destination_stat.is_none()
                    && matches_moved_destination(stat, undo_member.size, undo_member.last_write_utc.value)
            }) else {
                return Err(Self::plain_error(self.texts.core_undo_destination_changed_after_move()));
            };
            // Journal the file as it is now (the stamp the destination volume stored).
            undo_member.last_write_utc = JournalDateTime::utc(source_stat.last_write_utc);
            pending.push(undo_member.clone());
        }
        // A sidecar that stays is not part of the journaled undo.
        undo_members.retain(|member| {
            !not_returned
                .iter()
                .any(|path| member.destination.as_deref() == Some(path.as_str()))
        });
        if pending.is_empty() {
            // Everything is already back: drop the entry instead of failing the same way on every later Ctrl+Z.
            let (resumed, journal_error) = self.resolve_partial_undo(action, &not_returned);
            self.drop_group_undo(members);
            if resumed {
                // Nothing is committed here: a Failed line that stays is all the user would find out.
                return Ok(UndoResult {
                    journal_error,
                    ..self.group_move_success(action, members, &not_returned)
                });
            }
            return Err(Self::plain_error(self.texts.core_recovery_already_handled()));
        }
        let Some(first) = undo_members.first() else {
            return Err(Self::plain_error(self.texts.core_undo_source_or_destination_changed()));
        };
        let id = new_guid_n();
        let group_id = new_guid_n();
        let prepared = JournalEntry {
            id,
            op_type: FileOperationType::Move,
            state: JournalState::Prepared,
            source: first.source.clone(),
            destination: first.destination.clone(),
            size: first.size,
            last_write_utc: first.last_write_utc,
            timestamp_utc: JournalDateTime::utc(clock.utc_now()),
            error: None,
            error_code: None,
            permanent: None,
            undo: Some(true),
            group_id: Some(group_id),
            group_members: Some(undo_members.clone()),
        };
        let tx = tx.insert(JournalTransaction::new(journal, clock, prepared, None));
        tx.begin()?;
        // R18: re-prove every file's journaled identity before the FIRST move, and again right before each move.
        for member in &pending {
            self.require_journaled_identity(member)?;
        }
        for member in &pending {
            self.require_journaled_identity(member)?;
            let original = member.destination.clone().unwrap_or_default();
            if let Some(folder) = get_directory_name(&original).filter(|folder| !folder.is_empty()) {
                self.file_system.create_directory(Path::new(&folder))?;
            }
            self.reverse_move(&member.source, &original)?;
            // C# `FileExists(member.Source) || GetFileStat(original)?.Length != member.Size`: the existence probe runs
            // first and short-circuits, so a file still at its move destination costs no stat of the original path.
            let still_there = CaseOnlyRename::exists_as(self.file_system.as_ref(), &member.source, Some(&original))?;
            if still_there
                || !CaseOnlyRename::stat_as(self.file_system.as_ref(), &original, Some(&member.source))?
                    .is_some_and(|stat| i64::try_from(stat.length) == Ok(member.size))
            {
                // Rust-only (L7): the file is back although its size is not the journaled one.
                if !still_there && self.safe_file_exists_as(&original, &member.source) {
                    returned_unverified.push(original);
                }
                return Err(self.coded_error(errors::VERIFY_SIZE_CHANGED));
            }
            restored.push(original);
            *restored_by_this_undo += 1;
        }
        tx.mark_mutation_completed();
        let (_, journal_error) = tx.commit();
        // A retry that really restored the remaining members completes the earlier partial undo: close its Failed lines.
        // A journal that cannot be written already showed in `journal_error`.
        let _ = self.resolve_partial_undo(action, &not_returned);
        self.drop_group_undo(members);
        Ok(UndoResult {
            journal_error,
            ..self.group_move_success(action, members, &not_returned)
        })
    }

    /// R18 helper of the group Move: the file to move back still has the journaled size and EXACT write time.
    fn require_journaled_identity(&self, member: &JournalGroupMember) -> io::Result<()> {
        let unchanged =
            CaseOnlyRename::stat_as(self.file_system.as_ref(), &member.source, member.destination.as_deref())?
                .is_some_and(|now| {
                    i64::try_from(now.length) == Ok(member.size) && now.last_write_utc == member.last_write_utc.value
                });
        if unchanged {
            Ok(())
        } else {
            Err(Self::plain_error(self.texts.core_undo_destination_changed_after_move()))
        }
    }

    /// The success result of a group Move undo: every member source that came back, in member order, plus (R4a) the
    /// note naming the sidecars that did not.
    fn group_move_success(
        &self,
        action: &UndoActionRecord,
        members: &[JournalGroupMember],
        not_returned: &[String],
    ) -> UndoResult {
        let names = not_returned
            .iter()
            .map(|path| get_file_name(path))
            .collect::<Vec<_>>()
            .join(", ");
        UndoResult {
            restored_paths: Some(
                members
                    .iter()
                    .filter(|member| !not_returned.contains(&member.source))
                    .map(|member| member.source.clone())
                    .collect(),
            ),
            ..UndoResult::new(
                true,
                Some(FileOperationType::Move),
                action.source.clone(),
                action.destination.clone(),
                (!not_returned.is_empty()).then(|| self.texts.undo_sidecars_not_returned(&names)),
            )
        }
    }

    /// C# `UndoGroupRecycleAsync(action, members)`.
    fn undo_group_recycle(&mut self, action: Arc<UndoActionRecord>) -> UndoResult {
        if action.permanent {
            self.last_undo_action = None;
            return UndoResult::new(
                false,
                Some(FileOperationType::Recycle),
                action.source.clone(),
                None,
                Some(self.texts.core_undo_permanently_deleted(get_file_name(&action.source))),
            );
        }
        let Some(_hold) = self.begin_hold() else {
            return UndoResult {
                rejected: true,
                ..UndoResult::new(
                    false,
                    Some(FileOperationType::Recycle),
                    action.source.clone(),
                    None,
                    Some(self.texts.core_undo_busy()),
                )
            };
        };
        let members = action.group_members.clone().unwrap_or_default();
        let journal = Arc::clone(&self.journal);
        let clock = Arc::clone(&self.clock);
        let mut tx: Option<JournalTransaction<'_>> = None;
        // Original paths that are back (restored by this call or earlier); reported even when a later member fails.
        let mut restored: Vec<String> = Vec::new();
        let mut restored_by_this_undo = 0usize;
        let outcome = self.try_undo_group_recycle(
            &action,
            &members,
            &journal,
            &*clock,
            &mut tx,
            &mut restored,
            &mut restored_by_this_undo,
        );
        match outcome {
            Ok(result) => result,
            Err(ex) => {
                let failed = tx.as_mut().and_then(|tx| tx.fail(&ex).0);
                self.remember_partial_undo(&action, restored_by_this_undo, failed);
                // Members that did come back must not stay on the Failed Delete line a fresh Recovery would retry.
                if !restored.is_empty() {
                    let _ = self.settle_failed_delete_line(&action, &restored);
                }
                UndoResult {
                    restored_paths: (!restored.is_empty()).then_some(restored),
                    ..UndoResult::new(
                        false,
                        Some(FileOperationType::Recycle),
                        action.source.clone(),
                        None,
                        Some(self.texts.core_undo_failed(&ex.to_string())),
                    )
                }
            }
        }
    }

    /// The C# `try` block of `UndoGroupRecycleAsync`.
    #[allow(clippy::too_many_arguments)]
    fn try_undo_group_recycle<'a>(
        &mut self,
        action: &Arc<UndoActionRecord>,
        members: &[JournalGroupMember],
        journal: &'a OperationJournal,
        clock: &'a dyn Clock,
        tx: &mut Option<JournalTransaction<'a>>,
        restored: &mut Vec<String>,
        restored_by_this_undo: &mut usize,
    ) -> io::Result<UndoResult> {
        let mut pending: Vec<&JournalGroupMember> = Vec::new();
        let mut unrecoverable: Vec<JournalGroupMember> = Vec::new();
        // R4b: the original paths of the sidecars that stay in the bin (never a photo).
        let mut not_returned: Vec<String> = Vec::new();
        // R7b: members already back and rated since, with the stamp they have now.
        let mut restamped: Vec<(String, i64, DateTimeUtc)> = Vec::new();
        let lenient = |member: &JournalGroupMember| action.lenient_sidecars && is_companion_path(&member.source);
        for member in members {
            // A member deleted permanently cannot be restored; the members that reached the bin still can.
            if member.permanent {
                unrecoverable.push(member.clone());
                continue;
            }
            let existing = match self.stat(&member.source) {
                Ok(existing) => existing,
                Err(_) if lenient(member) => {
                    not_returned.push(member.source.clone());
                    continue;
                }
                Err(err) => return Err(err),
            };
            let Some(existing) = existing else {
                pending.push(member);
                continue;
            };
            // Something is at the original path: "already restored" only when it is the recycled file itself.
            // R7b: it may have been rated since an earlier try restored it.
            let (size, last_write_utc) =
                self.rewrites
                    .expected(&member.source, member.size, member.last_write_utc.value, Some(existing));
            if i64::try_from(existing.length) != Ok(size) || existing.last_write_utc != last_write_utc {
                // A sidecar's place taken does not hold the photo back.
                if lenient(member) {
                    not_returned.push(member.source.clone());
                    continue;
                }
                return Err(Self::plain_error(
                    self.texts
                        .core_undo_recycle_target_exists(get_file_name(&member.source)),
                ));
            }
            if size != member.size || last_write_utc != member.last_write_utc.value {
                restamped.push((member.source.clone(), size, last_write_utc));
            }
            restored.push(member.source.clone());
        }
        if pending.is_empty() {
            self.last_undo_action = None;
            let (resumed, resolve_error) = self.resolve_partial_undo(action, &not_returned);
            if resumed {
                let settle_error = self.settle_failed_delete_line(action, restored);
                return Ok(UndoResult {
                    journal_error: resolve_error.or(settle_error),
                    ..self.group_recycle_success(action, members, restored, &unrecoverable, &not_returned)
                });
            }
            // The failure path settles the Failed Delete line for members the user put back by hand.
            return Err(Self::plain_error(self.texts.core_recovery_already_handled()));
        }
        let undo_members: Vec<JournalGroupMember> = members
            .iter()
            .filter(|member| !member.permanent && !not_returned.contains(&member.source))
            .cloned()
            .map(|mut member| {
                if let Some(&(_, size, written)) = restamped.iter().find(|(path, ..)| *path == member.source) {
                    member.size = size;
                    member.last_write_utc = JournalDateTime::utc(written);
                }
                member
            })
            .collect();
        let Some(first) = undo_members.first() else {
            return Err(Self::plain_error(self.texts.core_recovery_already_handled()));
        };
        // Rust-only (R4b, like C# #547): a retry of one photo's undo supersedes its own Failed line. A capture group
        // gets new Ids every time, as in C#.
        let new_ids = || (new_guid_n(), new_guid_n());
        let (id, group_id) = if action.single_photo {
            action.photo_undo_ids.get_or_init(new_ids).clone()
        } else {
            new_ids()
        };
        let prepared = JournalEntry {
            id,
            op_type: FileOperationType::Recycle,
            state: JournalState::Prepared,
            source: first.source.clone(),
            destination: None,
            size: first.size,
            last_write_utc: first.last_write_utc,
            timestamp_utc: JournalDateTime::utc(clock.utc_now()),
            error: None,
            error_code: None,
            permanent: None,
            undo: Some(true),
            group_id: Some(group_id),
            group_members: Some(undo_members.clone()),
        };
        let tx = tx.insert(JournalTransaction::new(journal, clock, prepared, None));
        tx.begin()?;
        // R4b: sidecars the bin did not give back; the Committed line must not claim them.
        let mut kept_in_bin: Vec<String> = Vec::new();
        // Several files of one Ctrl+Z share one look into the bin.
        let share = pending.len() >= 2;
        let mut session: Option<Box<dyn RestoreSession>> = None;
        for member in pending {
            match self.restore_from_bin(member, share.then_some(&mut session)) {
                Ok(()) => {
                    restored.push(member.source.clone());
                    *restored_by_this_undo += 1;
                }
                Err(_) if lenient(member) => kept_in_bin.push(member.source.clone()),
                Err(err) => return Err(err),
            }
        }
        tx.drop_members(&kept_in_bin);
        not_returned.append(&mut kept_in_bin);
        tx.mark_mutation_completed();
        // No Shell worker stays alive while the journal is written.
        drop(session);
        let (_, journal_error) = tx.commit();
        // A journal that cannot be written already showed in `journal_error`.
        let _ = self.resolve_partial_undo(action, &not_returned);
        let _ = self.settle_failed_delete_line(action, restored);
        self.last_undo_action = None;
        // Partly restorable capture: success for what came back, plus a note naming what cannot.
        Ok(UndoResult {
            journal_error,
            ..self.group_recycle_success(action, members, restored, &unrecoverable, &not_returned)
        })
    }

    /// One member of a group Recycle undo: restored from the bin and proven back.
    fn restore_from_bin(
        &mut self,
        member: &JournalGroupMember,
        shared: Option<&mut Option<Box<dyn RestoreSession>>>,
    ) -> io::Result<()> {
        // An `Err` from the bin is the C# throw and fails the undo with its message.
        let reported = self.restore_recycled(
            Path::new(&member.source),
            u64::try_from(member.size).unwrap_or(0),
            member.last_write_utc.value,
            shared,
        )?;
        let restore_failed = || {
            Self::plain_error(
                self.texts
                    .core_undo_recycle_restore_failed(get_file_name(&member.source)),
            )
        };
        if !reported {
            return Err(restore_failed());
        }
        // R18: the recycled file itself must be back (size and write time), not merely some file at the path.
        let back = self.stat(&member.source)?.is_some_and(|back| {
            i64::try_from(back.length) == Ok(member.size) && back.last_write_utc == member.last_write_utc.value
        });
        if back { Ok(()) } else { Err(restore_failed()) }
    }

    /// The success result of a group Recycle undo: restored member sources in member order, plus the note about the
    /// files deleted permanently and (R4b) the one naming the sidecars that did not come back.
    fn group_recycle_success(
        &self,
        action: &UndoActionRecord,
        members: &[JournalGroupMember],
        restored: &[String],
        unrecoverable: &[JournalGroupMember],
        not_returned: &[String],
    ) -> UndoResult {
        let sidecars = (!not_returned.is_empty()).then(|| {
            let names = not_returned
                .iter()
                .map(|path| get_file_name(path))
                .collect::<Vec<_>>()
                .join(", ");
            self.texts.undo_sidecars_not_returned(&names)
        });
        let notes: Vec<String> = unrecoverable_note(self.texts.as_ref(), members, restored, unrecoverable)
            .into_iter()
            .chain(sidecars)
            .collect();
        UndoResult {
            restored_paths: Some(restored_in_order(members, restored)),
            ..UndoResult::new(
                true,
                Some(FileOperationType::Recycle),
                action.source.clone(),
                None,
                (!notes.is_empty()).then(|| notes.join(" ")),
            )
        }
    }

    /// C# `RememberPartialUndo(action, restoredByThisUndo, failedEntry)`.
    fn remember_partial_undo(
        &mut self,
        action: &Arc<UndoActionRecord>,
        restored_by_this_undo: usize,
        failed_entry: Option<JournalEntry>,
    ) {
        let earlier = self
            .partial_group_undo
            .take_if(|partial| Arc::ptr_eq(&partial.action, action));
        if restored_by_this_undo == 0 && earlier.is_none() {
            return;
        }
        let mut entries = earlier.map(|partial| partial.failed_entries).unwrap_or_default();
        entries.extend(failed_entry);
        self.partial_group_undo = Some(PartialGroupUndo {
            action: Arc::clone(action),
            failed_entries: entries,
        });
    }

    /// C# `ResolvePartialUndo(action)`: ALWAYS clears the remembered partial undo; `true` (after closing its Failed
    /// lines, best effort) only when it belonged to `action`. `not_returned` (R4a): original paths of sidecars that stayed
    /// where they are; the closing lines must not claim they came back.
    /// The second value is the first error of writing those lines.
    fn resolve_partial_undo(
        &mut self,
        action: &Arc<UndoActionRecord>,
        not_returned: &[String],
    ) -> (bool, Option<String>) {
        let Some(partial) = self.partial_group_undo.take() else {
            return (false, None);
        };
        if !Arc::ptr_eq(&partial.action, action) {
            return (false, None);
        }
        let mut journal_error = None;
        for failed in &partial.failed_entries {
            let mut committed = JournalEntry {
                state: JournalState::Committed,
                timestamp_utc: JournalDateTime::utc(self.clock.utc_now()),
                error: None,
                error_code: None,
                ..failed.clone()
            };
            // The photo is first and never in `not_returned`, so the line's own source/destination stay right. An
            // original path is the destination of a Move undo and the source of a Recycle undo.
            if let Some(members) = committed.group_members.as_mut() {
                members.retain(|member| {
                    !not_returned
                        .iter()
                        .any(|path| member.destination.as_deref() == Some(path.as_str()) || member.source == *path)
                });
            }
            // Best effort: a journal that cannot be written only leaves the old Recovery item to be dismissed.
            if let Err(error) = self.journal.append_if_unchanged_since(failed, &[], &committed) {
                journal_error.get_or_insert_with(|| error.to_string());
            }
        }
        (true, journal_error)
    }

    /// C# `SettleFailedDeleteLine(action, restored)` (best effort, never fails the undo).
    fn settle_failed_delete_line(&self, action: &UndoActionRecord, restored: &[String]) -> Option<String> {
        // No error fails the undo, which is complete (C# `IsNonCritical`); it is only reported.
        self.try_settle_failed_delete_line(action, restored)
            .err()
            .map(|error| error.to_string())
    }

    /// The C# `try` block of `SettleFailedDeleteLine`.
    fn try_settle_failed_delete_line(&self, action: &UndoActionRecord, restored: &[String]) -> io::Result<()> {
        let Some(anchor) = action
            .current_failed_entry()
            .filter(|anchor| anchor.state == JournalState::Failed)
        else {
            return Ok(());
        };
        if self.try_settle_from(action, &anchor, restored)? {
            return Ok(());
        }
        // Another writer appended a line for this Id since our last one: re-anchor only on a newer Failed line over a
        // subset of this action's members.
        let Some(latest) = self.journal.read_latest_entry(&anchor.id)? else {
            return Ok(());
        };
        let Some(latest_members) = latest
            .group_members
            .as_ref()
            .filter(|members| latest.state == JournalState::Failed && !members.is_empty())
        else {
            return Ok(());
        };
        if latest == anchor {
            return Ok(());
        }
        let Some(original) = action
            .failed_entry
            .as_ref()
            .and_then(|entry| entry.group_members.as_ref())
            .filter(|members| !members.is_empty())
        else {
            return Ok(());
        };
        let subset = latest_members.iter().all(|member| {
            original
                .iter()
                .any(|original_member| eq_ignore_case(&original_member.source, &member.source))
        });
        if !subset {
            return Ok(());
        }
        self.try_settle_from(action, &latest, restored)?;
        Ok(())
    }

    /// C# `TrySettleFrom(action, anchor, restored)`.
    fn try_settle_from(
        &self,
        action: &UndoActionRecord,
        anchor: &JournalEntry,
        restored: &[String],
    ) -> io::Result<bool> {
        let Some(members) = anchor.group_members.as_ref().filter(|members| !members.is_empty()) else {
            return Ok(false);
        };
        let remaining: Vec<JournalGroupMember> = members
            .iter()
            .filter(|member| !restored.iter().any(|path| eq_ignore_case(path, &member.source)))
            .cloned()
            .collect();
        let timestamp_utc = JournalDateTime::utc(self.clock.utc_now());
        let replacement = match remaining.first() {
            None => JournalEntry {
                state: JournalState::Dismissed,
                timestamp_utc,
                error: None,
                error_code: None,
                ..anchor.clone()
            },
            Some(first) => JournalEntry {
                timestamp_utc,
                source: first.source.clone(),
                destination: first.destination.clone(),
                size: first.size,
                last_write_utc: first.last_write_utc,
                group_members: Some(remaining.clone()),
                ..anchor.clone()
            },
        };
        if !self.journal.append_if_unchanged_since(anchor, &[], &replacement)? {
            return Ok(false);
        }
        action.set_current_failed_entry(replacement);
        Ok(true)
    }

    /// C# `DropGroupUndo(members)`: forgets every member destination's fingerprint and the last action.
    fn drop_group_undo(&mut self, members: &[JournalGroupMember]) {
        for member in members {
            if let Some(destination) = &member.destination {
                self.move_fingerprints.remove(&ignore_case_key(destination));
            }
        }
        self.last_undo_action = None;
    }
}

impl UndoActionRecord {
    /// The identity a single Move committed for its destination.
    fn fingerprint(&self) -> MoveFingerprint {
        MoveFingerprint {
            size: self.size,
            last_write_utc: self.last_write_utc,
        }
    }

    /// The record C# `Register` makes, and for a plain Move its history pair; `None`: the result is not undoable.
    fn of_single(result: &FileActionResult) -> Option<(Self, Option<(String, String)>)> {
        if !result.succeeded || result.rejected {
            return None;
        }
        // R4a/R4b: a Move or Delete that carried sidecars is undone as the manifest it was journaled as.
        let carried = result
            .companions
            .as_deref()
            .map(|report| report.members.as_slice())
            .filter(|members| !members.is_empty() && result.operation != FileOperationType::Copy);
        if let Some(members) = carried {
            let mut record = Self::new(
                result.operation,
                result.source.clone(),
                result.destination_path.clone(),
                result.size,
                result.last_write_utc,
                false,
                Some(members.to_vec()),
                None,
            );
            record.lenient_sidecars = true;
            record.single_photo = true;
            return Some((record, None));
        }
        match (result.operation, result.destination_path.as_deref()) {
            (FileOperationType::Move, Some(destination)) if !destination.is_empty() => {
                let record = Self::new(
                    FileOperationType::Move,
                    result.source.clone(),
                    Some(destination.to_owned()),
                    result.size,
                    result.last_write_utc,
                    false,
                    None,
                    None,
                );
                Some((record, Some((result.source.clone(), destination.to_owned()))))
            }
            (FileOperationType::Recycle, _) => {
                let record = Self::new(
                    FileOperationType::Recycle,
                    result.source.clone(),
                    None,
                    result.size,
                    result.last_write_utc,
                    result.permanently_deleted,
                    None,
                    None,
                );
                Some((record, None))
            }
            _ => None,
        }
    }

    /// The record C# `RegisterGroup` makes; `None`: the result is not undoable.
    fn of_group(result: &CaptureGroupActionResult) -> Option<Self> {
        if result.rejected {
            return None;
        }
        let entry = result.entry.as_deref();
        let members: Vec<JournalGroupMember> = if result.succeeded {
            // An empty member list is rejected by the `members.first()` check below (no separate guard needed).
            entry.and_then(|entry| entry.group_members.clone())?
        } else if result.operation == FileOperationType::Recycle {
            // A group Delete that failed part-way: the members that already reached the bin still deserve a Ctrl+Z.
            let completed: Vec<JournalGroupMember> = result
                .members
                .iter()
                .filter(|member| member.completed)
                .map(|member| member.member.clone())
                .collect();
            if completed.is_empty() {
                return None;
            }
            completed
        } else {
            return None;
        };
        if !matches!(result.operation, FileOperationType::Move | FileOperationType::Recycle) {
            return None;
        }
        let first = members.first()?;
        let source = entry.map_or_else(|| first.source.clone(), |entry| entry.source.clone());
        // C# `result.Entry?.Destination ?? members[0].Destination`: a null entry destination falls back too.
        let destination = entry
            .and_then(|entry| entry.destination.clone())
            .or_else(|| first.destination.clone());
        let size = entry.map_or(first.size, |entry| entry.size);
        let last_write_utc = entry.map_or(first.last_write_utc.value, |entry| entry.last_write_utc.value);
        // Permanence is per member: only a capture whose EVERY member was deleted permanently has nothing to restore.
        let permanent = result.operation == FileOperationType::Recycle && members.iter().all(|member| member.permanent);
        let failed_entry = entry
            .filter(|entry| {
                !result.succeeded
                    && entry.state == JournalState::Failed
                    && entry.group_members.as_ref().is_some_and(|members| !members.is_empty())
            })
            .cloned();
        let mut record = Self::new(
            result.operation,
            source,
            destination,
            size,
            last_write_utc,
            permanent,
            Some(members),
            failed_entry,
        );
        // Only a Move or a Delete reaches this point.
        record.lenient_sidecars = result.companions.is_some();
        Some(record)
    }

    /// C# `new UndoActionRecord(...)` with `CurrentFailedEntry = FailedEntry`.
    #[allow(clippy::too_many_arguments)]
    fn new(
        operation: FileOperationType,
        source: String,
        destination: Option<String>,
        size: i64,
        last_write_utc: DateTimeUtc,
        permanent: bool,
        group_members: Option<Vec<JournalGroupMember>>,
        failed_entry: Option<JournalEntry>,
    ) -> Self {
        Self {
            operation,
            source,
            destination,
            size,
            last_write_utc,
            permanent,
            group_members,
            lenient_sidecars: false,
            single_photo: false,
            current_failed_entry: Mutex::new(failed_entry.clone()),
            failed_entry,
            undo_journal_ids: None,
            photo_undo_ids: OnceLock::new(),
        }
    }
}

/// C# `RestoredInOrder(members, restored)`: the member sources that are in `restored` (OrdinalIgnoreCase), in MEMBER
/// order, each as the member spells it.
fn restored_in_order(members: &[JournalGroupMember], restored: &[String]) -> Vec<String> {
    members
        .iter()
        .filter(|member| restored.iter().any(|path| eq_ignore_case(path, &member.source)))
        .map(|member| member.source.clone())
        .collect()
}

/// C# `UnrecoverableNote(members, restored, unrecoverable)`: `None` when nothing is unrecoverable, else
/// `core_undo_group_partially_restored(restored_in_order(..).len(), members.len(), <file names of the unrecoverable
/// members joined by ", ">)`.
fn unrecoverable_note(
    texts: &dyn UndoTexts,
    members: &[JournalGroupMember],
    restored: &[String],
    unrecoverable: &[JournalGroupMember],
) -> Option<String> {
    if unrecoverable.is_empty() {
        return None;
    }
    let names = unrecoverable
        .iter()
        .map(|member| get_file_name(&member.source))
        .collect::<Vec<_>>()
        .join(", ");
    Some(texts.core_undo_group_partially_restored(restored_in_order(members, restored).len(), members.len(), &names))
}
