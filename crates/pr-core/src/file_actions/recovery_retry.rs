//! Port of `PhotoReview.Core/FileActions/RecoveryRetryService.cs`: re-runs a Failed (or Prepared) journal entry from the Recovery window
//! (single Move/Copy, capture group, Delete group or the undo of one). Every retry takes the app's file-action gate, re-checks the files against the
//! journaled fingerprint first, never overwrites or deletes a destination, and journals through a retry-mode [`JournalTransaction`] (superseded if another writer touched the Id).
//!
//! * Permanent deletion only when the member was journaled Permanent AND the setting is on now AND the drive still has no bin; the Recycle Bin capacity of
//!   the members still pending is checked.
//! * The call is blocking (R0003): the caller runs it on the file-action lane. The C# `await Task.Run(..., ct)` hand-off becomes ONE explicit `cancel.check()?`
//!   (see [`RecoveryRetryService::retry_move_or_copy`]). The order and count of file-system calls is the C# one: one stat per C# `GetFileStat`, no caching.

use std::fmt;
use std::io;
use std::path::Path;
use std::sync::Arc;

use crate::abstractions::{Clock, FileStat, FileSystem, RecycleBin};
use crate::file_actions::case_only_rename::CaseOnlyRename;
use crate::file_actions::companion_texts::{self, CompanionText};
use crate::file_actions::companions::find_companions;
use crate::file_actions::destination_policy::{self, ActionDestinationCheck};
use crate::file_actions::errors;
use crate::file_actions::journal::OperationJournal;
use crate::file_actions::journal_line::{JournalDateTime, JournalEntry, JournalGroupMember};
use crate::file_actions::recovery_check::{
    RecoveryFileCheck, RecoveryGroupMemberCheck, RecoveryPathStatus, RecoveryVerdict, is_delete_sidecar,
    is_stuck_sidecar, sidecars_lack_their_photo,
};
use crate::file_actions::service::{CarrySidecars, is_inside_folder};
use crate::file_actions::transaction::JournalTransaction;
use crate::file_actions::undo::FileActionGate;
use crate::model::{FileOperationType, JournalState};
use crate::sync::{CancelToken, Canceled};
use crate::text::dotnet_path::{get_directory_name, get_file_name, get_full_path};
use crate::text::eq_ignore_case;

fn is_move_or_copy(op_type: FileOperationType) -> bool {
    matches!(op_type, FileOperationType::Move | FileOperationType::Copy)
}

/// A stat length as the journal's `i64`: `None` above `i64::MAX` (never matches a journaled size).
fn length_as_i64(stat: &FileStat) -> Option<i64> {
    i64::try_from(stat.length).ok()
}

/// .NET's `OperationCanceledException.Message` (`SR.OperationCanceled`). C# reports `ex.Message` when a group retry is
/// cancelled mid-loop; [`Canceled`]'s own `Display` is different ("operation canceled"), so a failure that carries a
/// `Canceled` is reported with this text in [`RecoveryRetryResult::message`] (the journal gets the coded
/// `CancelledByUser` English text either way, through `errors::for_journal`).
pub const OPERATION_CANCELED_MESSAGE: &str = "The operation was canceled.";

/// C# `Func<bool>? allowPermanentDelete`: the CURRENT value of the "permanent delete without Recycle Bin" setting.
pub type AllowPermanentDelete = Arc<dyn Fn() -> bool + Send + Sync>;

/// C# `RecoveryRetryResult` (positional record with three defaulted members).
///
/// * `superseded`: the retried entry was already handled by another PhotoReview window (another process sharing
///   the journal appended a newer record for its Id, or is executing it right now). Nothing was mutated or journaled by
///   this retry; the caller drops/refreshes its snapshot (like `DismissOutcome::skipped`).
/// * `journal_persisted == false`: the outcome line could not be appended; `journal_error` holds that append's message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecoveryRetryResult {
    pub succeeded: bool,
    pub message: String,
    pub entry: Option<JournalEntry>,
    /// C# default `true`.
    pub journal_persisted: bool,
    /// C# default `null`.
    pub journal_error: Option<String>,
    /// C# default `false`.
    pub superseded: bool,
}

impl RecoveryRetryResult {
    /// C# `new(succeeded, message, entry)`: the three defaulted members keep their C# defaults
    /// (`journal_persisted: true`, `journal_error: None`, `superseded: false`).
    pub fn new(succeeded: bool, message: impl Into<String>, entry: Option<JournalEntry>) -> Self {
        Self {
            succeeded,
            message: message.into(),
            entry,
            journal_persisted: true,
            journal_error: None,
            superseded: false,
        }
    }

    /// C# `new(succeeded, message, entry, JournalPersisted: false, JournalError: error)`.
    pub fn not_journaled(
        succeeded: bool,
        message: impl Into<String>,
        entry: Option<JournalEntry>,
        journal_error: impl Into<String>,
    ) -> Self {
        Self {
            journal_persisted: false,
            journal_error: Some(journal_error.into()),
            ..Self::new(succeeded, message, entry)
        }
    }
}

/// The localized strings the retry needs. C# reads them from the ambient `Tr.*` (`Localizer.Current`); `pr-core`
/// cannot see `pr-l10n`, so the App composition root passes an implementation over the real catalogs (same pattern as
/// `settings::app_settings::SettingsTexts`). [`EnglishRecoveryRetryTexts`] is the built-in English catalog.
///
/// The message of a coded error (`JournalCodedException(code)`) is NOT here: it comes from the journal's own
/// `JournalTexts::localized`, exactly like the coded errors the transaction raises.
pub trait RecoveryRetryTexts: Send + Sync {
    /// `Tr.CoreRecoveryBusy` (`core.recovery.busy`).
    fn core_recovery_busy(&self) -> String;
    /// `Tr.CoreRecoveryCancelledNeedsConfirm` (`core.recovery.cancelledNeedsConfirm`).
    fn core_recovery_cancelled_needs_confirm(&self) -> String;
    /// `Tr.CoreRecoveryOnlyMoveCopy` (`core.recovery.onlyMoveCopy`).
    fn core_recovery_only_move_copy(&self) -> String;
    /// `Tr.CoreRecoveryNoDestination` (`core.recovery.noDestination`).
    fn core_recovery_no_destination(&self) -> String;
    /// `Tr.CoreRecoverySourceMissing` (`core.recovery.sourceMissing`).
    fn core_recovery_source_missing(&self) -> String;
    /// `Tr.CoreRecoverySourceChanged` (`core.recovery.sourceChanged`).
    fn core_recovery_source_changed(&self) -> String;
    /// `Tr.CoreRecoveryDestinationExists` (`core.recovery.destinationExists`).
    fn core_recovery_destination_exists(&self) -> String;
    /// `Tr.CoreRecoveryConflict` (`core.recovery.conflict`).
    fn core_recovery_conflict(&self) -> String;
    /// `Tr.CoreRecoveryDestinationChanged` (`core.recovery.destinationChanged`).
    fn core_recovery_destination_changed(&self) -> String;
    /// `Tr.CoreRecoveryAlreadyHandled` (`core.recovery.alreadyHandled`).
    fn core_recovery_already_handled(&self) -> String;
    /// `Tr.CoreRecoverySucceeded` (`core.recovery.succeeded`).
    fn core_recovery_succeeded(&self) -> String;
    /// `Tr.CoreRecoverySucceededJournalFailed` (`core.recovery.succeededJournalFailed`).
    fn core_recovery_succeeded_journal_failed(&self) -> String;
    /// `Tr.CoreRecoveryCompletedFailureNotJournaled` (`core.recovery.completedFailureNotJournaled`).
    fn core_recovery_completed_failure_not_journaled(&self) -> String;
    /// `Tr.CoreRecycleUnsupportedDrive(name)` (`core.recycle.unsupportedDrive`, placeholder `{name}`).
    fn core_recycle_unsupported_drive(&self, name: &str) -> String;
    /// `Tr.CoreRecycleBinCannotHold(name)` (`core.recycle.binCannotHold`, placeholder `{name}`).
    fn core_recycle_bin_cannot_hold(&self, name: &str) -> String;
    /// `Tr.CoreUndoRecycleTargetExists(fileName)` (`core.undo.recycleTargetExists`, placeholder `{fileName}`).
    fn core_undo_recycle_target_exists(&self, file_name: &str) -> String;
    /// `Tr.CoreUndoRecycleRestoreFailed(fileName)` (`core.undo.recycleRestoreFailed`, placeholder `{fileName}`).
    fn core_undo_recycle_restore_failed(&self, file_name: &str) -> String;
    /// Rust-only (R4b): sidecars a retried Delete left where they are.
    fn recovery_sidecars_not_recycled(&self, names: &str) -> String {
        companion_texts::english(CompanionText::NotRecycled(names))
    }
    /// Rust-only (R4b): sidecars that are gone but may not be in the Recycle Bin.
    fn recovery_sidecars_unconfirmed(&self, names: &str) -> String {
        companion_texts::english(CompanionText::RecycleUnconfirmed(names))
    }
    /// Rust-only (R4b): sidecars a retried undo of a Delete did not bring back.
    fn recovery_sidecars_not_returned(&self, names: &str) -> String {
        companion_texts::english(CompanionText::NotReturned(names))
    }
    /// Rust-only (R4b): a retry refused because the photo of these sidecars cannot be found in the Recycle Bin.
    fn recovery_sidecars_without_photo(&self, names: &str) -> String {
        companion_texts::english(CompanionText::PhotoNotRecycled(names))
    }
}

/// The built-in English catalog (`assets/languages/en.json` at d92d6aae). A test compares every text with the asset
/// (key in each trait doc line).
#[derive(Debug, Default, Clone, Copy)]
pub struct EnglishRecoveryRetryTexts;

impl RecoveryRetryTexts for EnglishRecoveryRetryTexts {
    fn core_recovery_busy(&self) -> String {
        "A file action is still running. Wait for it to finish, then retry.".to_owned()
    }
    fn core_recovery_cancelled_needs_confirm(&self) -> String {
        "You cancelled this operation earlier. Retrying would finish it, so it needs an explicit confirmation in the \
         Recovery window. Nothing was changed."
            .to_owned()
    }
    fn core_recovery_only_move_copy(&self) -> String {
        "Only Move/Copy can be retried; Recycle Bin operations are not retried automatically.".to_owned()
    }
    fn core_recovery_no_destination(&self) -> String {
        "The operation has no destination.".to_owned()
    }
    fn core_recovery_source_missing(&self) -> String {
        "The source no longer exists.".to_owned()
    }
    fn core_recovery_source_changed(&self) -> String {
        "The source has changed; retry refused to protect your data.".to_owned()
    }
    fn core_recovery_destination_exists(&self) -> String {
        "The destination already exists; it will not be overwritten.".to_owned()
    }
    fn core_recovery_conflict(&self) -> String {
        "Files exist at both the source and the destination; retry refused so that nothing is overwritten. Resolve \
         the duplicate by hand."
            .to_owned()
    }
    fn core_recovery_destination_changed(&self) -> String {
        "The file at the destination is no longer the one that was moved; retry refused to protect your data."
            .to_owned()
    }
    fn core_recovery_already_handled(&self) -> String {
        "This entry was already handled by another PhotoReview window, or is being retried there right now. Nothing \
         was changed; the entry has been removed from this list."
            .to_owned()
    }
    fn core_recovery_succeeded(&self) -> String {
        "Retry succeeded.".to_owned()
    }
    fn core_recovery_succeeded_journal_failed(&self) -> String {
        "Retry finished, but the journal could not be written.".to_owned()
    }
    fn core_recovery_completed_failure_not_journaled(&self) -> String {
        "The operation finished, but its failure could not be written to the journal.".to_owned()
    }
    fn core_recycle_unsupported_drive(&self, name: &str) -> String {
        format!(
            "\"{name}\" is on a removable or network drive that has no Recycle Bin, so it was NOT deleted (it would \
             be removed permanently). Delete it in Explorer if you really want it gone."
        )
    }
    fn core_recycle_bin_cannot_hold(&self, name: &str) -> String {
        format!(
            "\"{name}\" was NOT deleted: the Recycle Bin on this drive is turned off, is smaller than this file, or \
             its settings could not be read, so Windows would delete the file permanently. Check the drive's \
             settings in Recycle Bin > Properties, or delete the file in Explorer if you really want it gone."
        )
    }
    fn core_undo_recycle_target_exists(&self, file_name: &str) -> String {
        format!("A file named {file_name} already exists at the original location; restoring would replace it.")
    }
    fn core_undo_recycle_restore_failed(&self, file_name: &str) -> String {
        format!("Could not restore from the Recycle Bin: {file_name}")
    }
}

/// C# `RecoveryRetryService`. Cheap to share behind an `Arc`; every method takes `&self` (C#: no mutable state).
///
/// The C# constructor null checks (`ArgumentNullException` for journal / file system / clock) have no Rust twin: the
/// parameters are not optional. The three optional C# parameters are the `with_*` builders (absent = C# `null`).
pub struct RecoveryRetryService {
    journal: Arc<OperationJournal>,
    file_system: Arc<dyn FileSystem>,
    clock: Arc<dyn Clock>,
    /// C# `IRecycleBin? recycleBin = null`: without it a Delete-group retry is refused (`only_move_copy` text).
    recycle_bin: Option<Arc<dyn RecycleBin>>,
    /// C# `Func<bool>? allowPermanentDelete = null`: read at retry time; `None` = not allowed.
    allow_permanent_delete: Option<AllowPermanentDelete>,
    /// C# `FileActionService? fileActionGate = null` (only `TryBegin`/`End` are used): `None` = no gate (tests).
    file_action_gate: Option<Arc<dyn FileActionGate>>,
    /// Rust-only (R4b): absent or `false` = the C# rules.
    carry_sidecars: Option<CarrySidecars>,
    texts: Arc<dyn RecoveryRetryTexts>,
}

impl fmt::Debug for RecoveryRetryService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RecoveryRetryService")
            .field("has_recycle_bin", &self.recycle_bin.is_some())
            .field("has_allow_permanent_delete", &self.allow_permanent_delete.is_some())
            .field("has_file_action_gate", &self.file_action_gate.is_some())
            .finish_non_exhaustive()
    }
}

impl RecoveryRetryService {
    /// C# `new RecoveryRetryService(journal, fileSystem, clock)`, plus the UI texts the C# code takes from `Tr`
    /// (tests pass `Arc::new(EnglishRecoveryRetryTexts)`). `clock` stamps the Prepared/Committed/Failed lines (it is
    /// the clock handed to the transaction, NOT the journal's own clock).
    pub fn new(
        journal: Arc<OperationJournal>,
        file_system: Arc<dyn FileSystem>,
        clock: Arc<dyn Clock>,
        texts: Arc<dyn RecoveryRetryTexts>,
    ) -> Self {
        Self {
            journal,
            file_system,
            clock,
            recycle_bin: None,
            allow_permanent_delete: None,
            file_action_gate: None,
            carry_sidecars: None,
            texts,
        }
    }

    /// C# `recycleBin` argument.
    pub fn with_recycle_bin(mut self, recycle_bin: Arc<dyn RecycleBin>) -> Self {
        self.recycle_bin = Some(recycle_bin);
        self
    }

    /// C# `allowPermanentDelete` argument: called at retry time, exactly once per Delete-group (non-undo) retry that
    /// reaches the permanent-delete rule, BEFORE looking for a Permanent member (C# `?.Invoke()` is the third operand
    /// of an `&&` chain). Never called for Move/Copy groups, undo groups or single entries.
    pub fn with_allow_permanent_delete(mut self, allow_permanent_delete: AllowPermanentDelete) -> Self {
        self.allow_permanent_delete = Some(allow_permanent_delete);
        self
    }

    /// C# `fileActionGate` argument: the app's file-action gate (`FileActionService` implements [`FileActionGate`] for
    /// `FileActionService`).
    pub fn with_file_action_gate(mut self, gate: Arc<dyn FileActionGate>) -> Self {
        self.file_action_gate = Some(gate);
        self
    }

    /// Rust-only (R4b): the app's sidecar switch, read at every retry. While it answers `true`, the `.xmp`/`.acr` files of
    /// a Delete (or of its undo) never hold up the photo. That a sidecar of a Delete only goes after its own photo holds
    /// whatever it answers (R4c): the line may have been written while it was on.
    pub fn with_carry_sidecars(mut self, carry: CarrySidecars) -> Self {
        self.carry_sidecars = Some(carry);
        self
    }

    /// Rust-only (R4b): the bin the retry asks, for the Recovery window's check.
    pub fn recycle_bin(&self) -> Option<Arc<dyn RecycleBin>> {
        self.recycle_bin.clone()
    }

    /// Rust-only (R4b): whether the sidecar rules apply now.
    pub fn carries_sidecars(&self) -> bool {
        self.carry_sidecars.as_ref().is_some_and(|carry| carry())
    }

    /// C# `RetryMoveOrCopyAsync(failed, confirmedFinishCancelled, ct)`. Blocking (R0003).
    ///
    /// Order: gate (`try_begin`; refused => busy result, NOTHING read or journaled, the gate
    /// is NOT released because this call does not own it); then `Self::retry_core`; the gate taken here is released
    /// on every path (the `GateToken` drops, also on `Err` and on panic).
    ///
    /// `Err(Canceled)` reproduces the C# `TaskCanceledException` that escapes `await Task.Run(..., ct)` when `cancel`
    /// is already cancelled at the hand-off: AFTER every pre-check passed and BEFORE the live-marker check / Prepared
    /// append (single) or the transaction (group). A refusal decided earlier is returned as `Ok` even when cancelled.
    /// A cancellation noticed inside the group loop is NOT an `Err`: it is a journaled failure (`CancelledByUser`).
    pub fn retry_move_or_copy(
        &self,
        failed: &JournalEntry,
        confirmed_finish_cancelled: bool,
        cancel: &CancelToken,
    ) -> Result<RecoveryRetryResult, Canceled> {
        // refused before anything is read or journaled; the gate is not ours, so it is not released.
        let _guard = match &self.file_action_gate {
            Some(gate) => {
                let Some(token) = gate.try_begin() else {
                    return Ok(RecoveryRetryResult::new(false, self.texts.core_recovery_busy(), None));
                };
                Some(token)
            }
            None => None,
        };
        self.retry_core(failed, confirmed_finish_cancelled, cancel)
    }

    /// C# `RetryCoreAsync`: cancelled-needs-confirm, group routing (`group_members` is `Some` AND non-empty), single
    /// Move/Copy validation and pre-checks, `prepared`, then the hand-off check and [`Self::execute_retry`].
    fn retry_core(
        &self,
        failed: &JournalEntry,
        confirmed_finish_cancelled: bool,
        cancel: &CancelToken,
    ) -> Result<RecoveryRetryResult, Canceled> {
        let texts = &*self.texts;
        if !confirmed_finish_cancelled && failed.error_code.as_deref() == Some(errors::CANCELLED_BY_USER) {
            return Ok(RecoveryRetryResult::new(
                false,
                texts.core_recovery_cancelled_needs_confirm(),
                None,
            ));
        }
        if failed.group_members.as_ref().is_some_and(|members| !members.is_empty()) {
            return self.retry_group(failed, cancel);
        }
        if !is_move_or_copy(failed.op_type) {
            return Ok(RecoveryRetryResult::new(
                false,
                texts.core_recovery_only_move_copy(),
                None,
            ));
        }
        let destination = match failed.destination.as_deref() {
            Some(destination) if !is_null_or_white_space(Some(destination)) => destination,
            _ => {
                return Ok(RecoveryRetryResult::new(
                    false,
                    texts.core_recovery_no_destination(),
                    None,
                ));
            }
        };
        let source_stat = match self.precheck_single(failed, destination) {
            Ok(Ok(stat)) => stat,
            Ok(Err(message)) => return Ok(RecoveryRetryResult::new(false, message, None)),
            // C# catch filter around the pre-checks: a path the file system rejects is a failed retry, not a crash.
            Err(err) => return Ok(RecoveryRetryResult::new(false, err.to_string(), None)),
        };

        // `size` stays failed.size: precheck_single only returns a stat whose length equals it (same_fingerprint).
        // Keeps Undo / Permanent / the group fields: dropping Undo turns a retried undo-Move into a redo after a restart.
        let prepared = JournalEntry {
            state: JournalState::Prepared,
            error: None,
            error_code: None,
            last_write_utc: JournalDateTime::utc(source_stat.last_write_utc),
            timestamp_utc: JournalDateTime::utc(self.clock.utc_now()),
            ..failed.clone()
        };

        // The C# `await Task.Run(..., ct)` hand-off.
        cancel.check()?;
        Ok(self.execute_retry(failed, prepared))
    }

    /// The single pre-check block of `RetryCoreAsync` (inside its `try`): `Ok(Ok(stat))` = the source stat to journal;
    /// `Ok(Err(message))` = refusal (source missing / changed, destination exists); `Err(e)` = the stat seam failed
    /// (C# catch filter: the result message is `e.to_string()`).
    fn precheck_single(&self, failed: &JournalEntry, destination: &str) -> io::Result<Result<FileStat, String>> {
        let texts = &*self.texts;
        let fs = &*self.file_system;
        if !CaseOnlyRename::exists_as(fs, &failed.source, Some(destination))? {
            return Ok(Err(texts.core_recovery_source_missing()));
        }
        let stat = match CaseOnlyRename::stat_as(fs, &failed.source, Some(destination))? {
            Some(stat) if same_fingerprint(&stat, failed.size, &failed.last_write_utc) => stat,
            _ => return Ok(Err(texts.core_recovery_source_changed())),
        };
        if CaseOnlyRename::exists_as(fs, destination, Some(&failed.source))? {
            return Ok(Err(texts.core_recovery_destination_exists()));
        }
        Ok(Ok(stat))
    }

    /// C# `RetryGroupAsync`: type check, live check, `RecoveryFileCheck`, pending members, refusals, per-member
    /// pre-check, capacity, `prepared`, hand-off check, [`Self::execute_group_retry`].
    fn retry_group(&self, failed: &JournalEntry, cancel: &CancelToken) -> Result<RecoveryRetryResult, Canceled> {
        let texts = &*self.texts;
        let is_recycle = failed.op_type == FileOperationType::Recycle;
        let is_undo = failed.undo == Some(true);
        if !is_move_or_copy(failed.op_type) && !is_recycle {
            return Ok(RecoveryRetryResult::new(
                false,
                texts.core_recovery_only_move_copy(),
                None,
            ));
        }
        if self.journal.live_operations().is_live(&failed.id) {
            return Ok(self.already_handled());
        }

        // Rust-only (R4b): the switch is read once for the whole retry.
        let carrying = self.carries_sidecars();
        let check = RecoveryFileCheck::new(Arc::clone(&self.file_system))
            .with_carry_sidecars(Arc::new(move || carrying))
            .check(failed);
        let members = match (check.verdict, check.group_members.as_deref()) {
            (RecoveryVerdict::CanRetry, Some(members)) => members,
            (verdict, members) => {
                // Rust-only (R4b): the check does not count a stuck sidecar, so "nothing left to do" may still leave
                // one behind: name it instead of the C# sentences.
                if let Some(report) = members
                    .filter(|_| carrying)
                    .and_then(|members| self.only_stuck_sidecars_left(failed, verdict, members))
                {
                    return Ok(report);
                }
                return Ok(match verdict {
                    RecoveryVerdict::AlreadyDone => self.already_handled(),
                    RecoveryVerdict::Conflict => RecoveryRetryResult::new(false, texts.core_recovery_conflict(), None),
                    RecoveryVerdict::DestinationChanged => {
                        RecoveryRetryResult::new(false, texts.core_recovery_destination_changed(), None)
                    }
                    _ => RecoveryRetryResult::new(false, texts.core_recovery_source_changed(), None),
                });
            }
        };

        let mut pending = select_pending(failed, members);
        let mut sidecars = SidecarRetry {
            active: carrying && is_recycle,
            ..SidecarRetry::default()
        };
        if sidecars.active {
            sidecars.set_aside_stuck(failed, members, &mut pending);
        }
        if pending.is_empty() {
            return Ok(self.already_handled());
        }
        let recycle_bin = self.recycle_bin.as_deref();
        if is_recycle && recycle_bin.is_none() {
            return Ok(RecoveryRetryResult::new(
                false,
                texts.core_recovery_only_move_copy(),
                None,
            ));
        }
        // Same rule as the first run (FileActionService): permanent deletion needs the setting NOW; refused before
        // anything is mutated. The setting is read once, before looking for a Permanent member.
        if is_recycle && !is_undo {
            sidecars.permanent_allowed = self.allow_permanent_delete.as_ref().is_some_and(|allow| allow());
        }
        if is_recycle && !is_undo && !sidecars.permanent_allowed {
            if let Some(item) = pending
                .iter()
                .find(|item| item.member.permanent && !sidecars.owns(failed, &item.member))
            {
                let name = get_file_name(&item.member.source);
                return Ok(RecoveryRetryResult::new(
                    false,
                    texts.core_recycle_unsupported_drive(name),
                    None,
                ));
            }
        }
        // R4c: asked whatever the switch says now, since the line may have been written while it was on.
        if is_recycle && !is_undo {
            if let Some(refusal) = self.hold_sidecars_without_photo(failed, &mut pending, &mut sidecars) {
                return Ok(RecoveryRetryResult::new(false, refusal, None));
            }
        }
        // A sidecar never refuses the retry: it is checked when its turn comes.
        let strict: Vec<RecoveryGroupMemberCheck> = pending
            .iter()
            .filter(|item| !sidecars.owns(failed, &item.member))
            .cloned()
            .collect();
        match self.precheck_group_members(failed, &strict) {
            Ok(None) => {}
            Ok(Some(message)) => return Ok(RecoveryRetryResult::new(false, message, None)),
            Err(err) => return Ok(RecoveryRetryResult::new(false, err.to_string(), None)),
        }

        // a volume's bin must hold its pending members TOGETHER, not just each one alone.
        if let (true, false, Some(bin)) = (is_recycle, is_undo, recycle_bin) {
            let mut members: Vec<JournalGroupMember> = strict.iter().map(|item| item.member.clone()).collect();
            if let Some(overflow) = errors::first_overflow(bin, &members) {
                let name = get_file_name(&overflow.source);
                return Ok(RecoveryRetryResult::new(
                    false,
                    texts.core_recycle_bin_cannot_hold(name),
                    None,
                ));
            }
            // A sidecar the bin cannot hold on top of the files before it stays.
            if sidecars.active {
                pending.retain(|item| {
                    if !sidecars.owns(failed, &item.member) {
                        return true;
                    }
                    members.push(item.member.clone());
                    let fits = errors::first_overflow(bin, &members).is_none();
                    if !fits {
                        members.pop();
                        sidecars.kept.push(item.member.source.clone());
                    }
                    fits
                });
            }
        }

        // Size and last write are kept: the group fingerprint is per member.
        let prepared = JournalEntry {
            state: JournalState::Prepared,
            error: None,
            error_code: None,
            timestamp_utc: JournalDateTime::utc(self.clock.utc_now()),
            ..failed.clone()
        };

        // The C# `await Task.Run(..., ct)` hand-off.
        cancel.check()?;
        Ok(self.execute_group_retry(failed, prepared, &pending, &mut sidecars, cancel))
    }

    /// Rust-only (R4b): the refusal naming the stuck sidecars of a line whose other files are all done (gone for a
    /// Delete, back for its undo). `None` = no stuck sidecar, or something else is wrong too.
    fn only_stuck_sidecars_left(
        &self,
        failed: &JournalEntry,
        verdict: RecoveryVerdict,
        members: &[RecoveryGroupMemberCheck],
    ) -> Option<RecoveryRetryResult> {
        if !matches!(
            verdict,
            RecoveryVerdict::AlreadyDone
                | RecoveryVerdict::RecycleUnverifiable
                | RecoveryVerdict::PermanentlyDeleted
                | RecoveryVerdict::PartiallyPermanentlyDeleted
        ) {
            return None;
        }
        let mut sidecars = SidecarRetry::default();
        sidecars.set_aside_stuck(failed, members, &mut Vec::new());
        let notes = self.sidecar_notes(failed, &sidecars);
        (!notes.is_empty()).then(|| RecoveryRetryResult::new(false, notes.join(" "), None))
    }

    /// Rust-only (R4b): when [`sidecars_lack_their_photo`], every pending sidecar stays. `Some(message)` = nothing else
    /// is pending, so the retry is refused (the Recovery check, given the same bin, does not offer it).
    fn hold_sidecars_without_photo(
        &self,
        failed: &JournalEntry,
        pending: &mut Vec<RecoveryGroupMemberCheck>,
        sidecars: &mut SidecarRetry,
    ) -> Option<String> {
        if !sidecars_lack_their_photo(failed, pending, self.recycle_bin.as_deref()) {
            return None;
        }
        let mut held = Vec::new();
        pending.retain(|item| {
            let sidecar = is_delete_sidecar(failed, &item.member);
            if sidecar {
                held.push(item.member.source.clone());
            }
            !sidecar
        });
        if pending.is_empty() {
            return Some(self.texts.recovery_sidecars_without_photo(&file_names(&held)));
        }
        sidecars.kept.append(&mut held);
        None
    }

    /// Rust-only (R4b): whether one of the line's photos still carries this sidecar, asked of the folder now (a RAW
    /// copied in since owns `<base>.xmp`). A folder that cannot be listed answers `false`.
    fn still_carried(&self, failed: &JournalEntry, sidecar: &str) -> bool {
        failed
            .group_members
            .as_deref()
            .unwrap_or_default()
            .iter()
            .filter(|member| !is_delete_sidecar(failed, member))
            .any(|photo| {
                find_companions(&*self.file_system, &photo.source).is_ok_and(|found| {
                    found
                        .carried()
                        .any(|companion| eq_ignore_case(&companion.path, sidecar))
                })
            })
    }

    /// Rust-only (R4b): one sidecar of a retried Delete, like the first run: it only goes while it is the journaled file
    /// and its photo's, and a failure leaves it where it is.
    fn retry_sidecar_delete(&self, failed: &JournalEntry, member: &JournalGroupMember, sidecars: &mut SidecarRetry) {
        let source = Path::new(&member.source);
        let unchanged = matches!(self.stat(&member.source), Ok(Some(now))
            if same_fingerprint(&now, member.size, &member.last_write_utc));
        let bin = self.recycle_bin.as_deref().filter(|bin| {
            unchanged
                && self.still_carried(failed, &member.source)
                && member.permanent != bin.can_recycle(source)
                && (!member.permanent || sidecars.permanent_allowed)
        });
        let Some(bin) = bin else {
            sidecars.kept.push(member.source.clone());
            return;
        };
        let outcome = if member.permanent {
            bin.delete_permanently(source)
        } else {
            bin.send_to_recycle_bin(source)
        };
        if self.file_system.file_exists(source) {
            sidecars.kept.push(member.source.clone());
        } else if outcome.is_err() && !member.permanent {
            sidecars.unconfirmed.push(member.source.clone());
        }
    }

    /// Rust-only (R4b): one sidecar of a retried undo of a Delete; one that does not come back is left in the bin.
    fn retry_sidecar_restore(&self, member: &JournalGroupMember, sidecars: &mut SidecarRetry) {
        let source = Path::new(&member.source);
        let back = !member.permanent
            && !self.file_system.file_exists(source)
            && self
                .recycle_bin
                .as_deref()
                .zip(u64::try_from(member.size).ok())
                .is_some_and(|(bin, size)| {
                    matches!(bin.try_restore(source, size, member.last_write_utc.value), Ok(true))
                })
            && self.is_restored_file(member).unwrap_or(false);
        if !back {
            sidecars.kept.push(member.source.clone());
        }
    }

    /// The per-member pre-check loop of `RetryGroupAsync` (inside its `try`): `Ok(None)` = every pending member still
    /// matches; `Ok(Some(message))` = refusal (always `core_recovery_source_changed`); `Err(e)` = the stat seam failed
    /// (result message `e.to_string()`). Stops at the first refusal or error.
    fn precheck_group_members(
        &self,
        failed: &JournalEntry,
        pending: &[RecoveryGroupMemberCheck],
    ) -> io::Result<Option<String>> {
        let source_changed = || Ok(Some(self.texts.core_recovery_source_changed()));
        let fs = &*self.file_system;
        let is_recycle = failed.op_type == FileOperationType::Recycle;
        let is_undo = failed.undo == Some(true);
        for item in pending {
            let member = &item.member;
            if is_recycle && is_undo {
                // No file-system call for an undo member.
                if member.permanent {
                    return source_changed();
                }
            } else if is_recycle {
                let Some(bin) = self.recycle_bin.as_deref() else {
                    return source_changed(); // unreachable: refused by the caller
                };
                let source = Path::new(&member.source);
                let unchanged = self
                    .stat(&member.source)?
                    .is_some_and(|stat| same_fingerprint(&stat, member.size, &member.last_write_utc));
                // Permanent but the drive has a bin now: never delete permanently. Not permanent but no bin: the
                // shell would delete it permanently.
                if !unchanged
                    || member.permanent && bin.can_recycle(source)
                    || !member.permanent && !bin.can_recycle(source)
                {
                    return source_changed();
                }
            } else {
                let unchanged = CaseOnlyRename::stat_as(fs, &member.source, member.destination.as_deref())?
                    .is_some_and(|stat| same_fingerprint(&stat, member.size, &member.last_write_utc));
                if !unchanged {
                    return source_changed();
                }
                let Some(destination) = member.destination.as_deref() else {
                    return source_changed();
                };
                if is_null_or_white_space(Some(destination))
                    || CaseOnlyRename::exists_as(fs, destination, Some(&member.source))?
                {
                    return source_changed();
                }
            }
        }
        Ok(None)
    }

    /// C# `ExecuteGroupRetry`: one retry-mode transaction around the per-member mutations; maps the outcome.
    fn execute_group_retry(
        &self,
        failed: &JournalEntry,
        prepared: JournalEntry,
        pending: &[RecoveryGroupMemberCheck],
        sidecars: &mut SidecarRetry,
        cancel: &CancelToken,
    ) -> RecoveryRetryResult {
        let mut tx = JournalTransaction::new(&self.journal, &*self.clock, prepared, Some(failed.clone()));
        match self.run_group_members(&mut tx, failed, pending, sidecars, cancel) {
            Ok(false) => self.already_handled(),
            Ok(true) => {
                // The Committed line must not claim the sidecars that stayed.
                tx.drop_members(&sidecars.kept);
                let mut result = self.committed_result(&mut tx);
                for note in self.sidecar_notes(failed, sidecars) {
                    result.message = format!("{} {note}", result.message);
                }
                result
            }
            Err(err) => {
                let (entry, fail_error) = tx.fail(&err);
                if tx.superseded() {
                    return self.already_handled();
                }
                match fail_error {
                    // A retry never undoes the members it already completed.
                    None => RecoveryRetryResult::new(tx.mutation_completed(), Self::failure_message(&err), entry),
                    Some(fail_error) => RecoveryRetryResult::not_journaled(
                        tx.mutation_completed(),
                        self.texts.core_recovery_completed_failure_not_journaled(),
                        entry,
                        fail_error,
                    ),
                }
            }
        }
    }

    /// Rust-only (R4b): what to say after a successful retry about the sidecars.
    fn sidecar_notes(&self, failed: &JournalEntry, sidecars: &SidecarRetry) -> Vec<String> {
        let mut notes = Vec::new();
        if !sidecars.kept.is_empty() {
            let names = file_names(&sidecars.kept);
            notes.push(if failed.undo == Some(true) {
                self.texts.recovery_sidecars_not_returned(&names)
            } else {
                self.texts.recovery_sidecars_not_recycled(&names)
            });
        }
        if !sidecars.unconfirmed.is_empty() {
            notes.push(
                self.texts
                    .recovery_sidecars_unconfirmed(&file_names(&sidecars.unconfirmed)),
            );
        }
        notes
    }

    /// The body of the C# group `try` block (`TryBegin`, members loop, `MarkMutationCompleted`), as a `Result` so that
    /// every failure reaches the single catch arm in [`Self::execute_group_retry`]. `Ok(false)` = `TryBegin` said
    /// superseded. A `Canceled` is carried as `io::Error::other(Canceled)` so that `errors::for_journal` codes it
    /// `CancelledByUser`.
    fn run_group_members(
        &self,
        tx: &mut JournalTransaction<'_>,
        failed: &JournalEntry,
        pending: &[RecoveryGroupMemberCheck],
        sidecars: &mut SidecarRetry,
        cancel: &CancelToken,
    ) -> io::Result<bool> {
        if !tx.try_begin()? {
            return Ok(false);
        }
        let texts = &*self.texts;
        let fs = &*self.file_system;
        let is_recycle = failed.op_type == FileOperationType::Recycle;
        let is_undo = failed.undo == Some(true);
        for item in pending {
            if cancel.check().is_err() {
                return Err(io::Error::other(Canceled));
            }
            let member = &item.member;
            let source = Path::new(&member.source);
            let name = get_file_name(&member.source);
            if sidecars.owns(failed, member) {
                // After the photos (they come first in the line, and a photo that fails ends the loop).
                if is_undo {
                    self.retry_sidecar_restore(member, sidecars);
                } else {
                    self.retry_sidecar_delete(failed, member, sidecars);
                }
                continue;
            }
            // R4c: with the switch off, a sidecar that another photo owns by now still stays where it is.
            if !is_undo && is_delete_sidecar(failed, member) && !self.still_carried(failed, &member.source) {
                sidecars.kept.push(member.source.clone());
                continue;
            }
            if is_recycle {
                let Some(bin) = self.recycle_bin.as_deref() else {
                    // Unreachable: refused before the transaction.
                    return Err(Self::plain_error(texts.core_recovery_only_move_copy()));
                };
                if is_undo {
                    // this member was Missing at the pre-check (it is in the bin). Whatever sits at its path now
                    // is not the recycled file: never count it as restored, never ask the shell to replace it.
                    if fs.file_exists(source) {
                        return Err(Self::plain_error(texts.core_undo_recycle_target_exists(name)));
                    }
                    if member.permanent {
                        return Err(Self::plain_error(texts.core_recovery_source_changed()));
                    }
                    // DIVERGENCE: a negative journaled size (hand-edited journal) cannot be passed to the bin (`u64`);
                    // it counts as "restore failed" without asking the bin.
                    let restored = match u64::try_from(member.size) {
                        Ok(size) => bin.try_restore(source, size, member.last_write_utc.value)?,
                        Err(_) => false,
                    };
                    if !restored || !self.is_restored_file(member)? {
                        return Err(Self::plain_error(texts.core_undo_recycle_restore_failed(name)));
                    }
                } else {
                    // the pre-check ran before the
                    // Prepared line, so re-stat right before the mutation (like the Move/Copy branch); a file replaced
                    // or gone since is never recycled or deleted for good under the old fingerprint.
                    let unchanged = self
                        .stat(&member.source)?
                        .is_some_and(|stat| same_fingerprint(&stat, member.size, &member.last_write_utc));
                    if !unchanged {
                        return Err(Self::plain_error(texts.core_recovery_source_changed()));
                    }
                    if member.permanent {
                        // only on a drive that still has no bin.
                        if bin.can_recycle(source) {
                            return Err(Self::plain_error(texts.core_recovery_source_changed()));
                        }
                        bin.delete_permanently(source)?;
                    } else {
                        bin.send_to_recycle_bin(source)?;
                    }
                }
                if !is_undo && fs.file_exists(source) {
                    return Err(self.coded_error(errors::SOURCE_STILL_EXISTS_AFTER_RECOVERY));
                }
                if is_undo && !self.is_restored_file(member)? {
                    return Err(Self::plain_error(texts.core_undo_recycle_restore_failed(name)));
                }
            } else {
                let unchanged = CaseOnlyRename::stat_as(fs, &member.source, member.destination.as_deref())?
                    .is_some_and(|stat| same_fingerprint(&stat, member.size, &member.last_write_utc));
                if !unchanged {
                    return Err(Self::plain_error(texts.core_recovery_source_changed()));
                }
                let destination = match member.destination.as_deref() {
                    Some(destination)
                        if !is_null_or_white_space(Some(destination))
                            && !CaseOnlyRename::exists_as(fs, destination, Some(&member.source))? =>
                    {
                        destination
                    }
                    _ => return Err(Self::plain_error(texts.core_recovery_destination_exists())),
                };
                self.refuse_escape_via_reparse_point(&member.source, destination)?;
                // IsNullOrWhiteSpace here (IsNullOrEmpty on the single path).
                if let Some(folder) = get_directory_name(destination) {
                    if !is_null_or_white_space(Some(&folder)) {
                        fs.create_directory(Path::new(&folder))?;
                    }
                }
                if failed.op_type == FileOperationType::Copy {
                    self.copy_new_or_keep_leftover(&member.source, destination)?;
                    let copied = self.stat(destination)?;
                    if copied.as_ref().and_then(length_as_i64) != Some(member.size) {
                        return Err(self.coded_error(errors::RETRY_VERIFY_FAILED));
                    }
                } else {
                    fs.move_file(source, Path::new(destination))?;
                    // NOT `verify_moved`: the group path reports RetryVerifyFailed for both checks.
                    if CaseOnlyRename::exists_as(fs, &member.source, Some(destination))?
                        || self.stat(destination)?.as_ref().and_then(length_as_i64) != Some(member.size)
                    {
                        return Err(self.coded_error(errors::RETRY_VERIFY_FAILED));
                    }
                }
            }
        }
        tx.mark_mutation_completed();
        Ok(true)
    }

    /// C# `ExecuteRetry` (single Move/Copy): live check, transaction, outcome mapping.
    fn execute_retry(&self, failed: &JournalEntry, prepared: JournalEntry) -> RecoveryRetryResult {
        // another process is executing this Id right now.
        if self.journal.live_operations().is_live(&failed.id) {
            return self.already_handled();
        }
        let destination = failed.destination.as_deref().unwrap_or_default(); // validated non-blank by the caller
        let mut tx = JournalTransaction::new(&self.journal, &*self.clock, prepared, Some(failed.clone()));
        match self.run_single(&mut tx, failed, destination) {
            Ok(false) => self.already_handled(),
            Ok(true) => self.committed_result(&mut tx),
            Err(err) => {
                let (entry, fail_error) = tx.fail(&err);
                if tx.superseded() {
                    return self.already_handled();
                }
                match fail_error {
                    // A journaled failure is reported as a failure, even when the mutation completed.
                    None => RecoveryRetryResult::new(false, Self::failure_message(&err), entry),
                    Some(fail_error) => {
                        let completed = tx.mutation_completed();
                        let message = if completed {
                            self.texts.core_recovery_completed_failure_not_journaled()
                        } else {
                            Self::failure_message(&err)
                        };
                        RecoveryRetryResult::not_journaled(completed, message, entry, fail_error)
                    }
                }
            }
        }
    }

    /// The body of the C# single `try` block: `TryBegin` (`Ok(false)` = superseded), re-stat, create folder,
    /// mutate, verify.
    fn run_single(
        &self,
        tx: &mut JournalTransaction<'_>,
        failed: &JournalEntry,
        destination: &str,
    ) -> io::Result<bool> {
        if !tx.try_begin()? {
            return Ok(false);
        }
        let fs = &*self.file_system;
        let source = failed.source.as_str();
        // a different file may have taken the source path since the pre-checks. `prepared` carries the stat the
        // pre-check read, so a replacement is never moved/copied under the old operation.
        let prepared = tx.prepared();
        let unchanged = CaseOnlyRename::stat_as(fs, source, failed.destination.as_deref())?
            .is_some_and(|stat| same_fingerprint(&stat, prepared.size, &prepared.last_write_utc));
        if !unchanged {
            return Err(Self::plain_error(self.texts.core_recovery_source_changed()));
        }
        self.refuse_escape_via_reparse_point(source, destination)?;
        // IsNullOrEmpty here: a whitespace folder IS created.
        if let Some(folder) = get_directory_name(destination) {
            if !folder.is_empty() {
                fs.create_directory(Path::new(&folder))?;
            }
        }
        if failed.op_type == FileOperationType::Copy {
            self.copy_new_or_keep_leftover(source, destination)?;
            tx.verify_destination(fs, destination, errors::RETRY_VERIFY_FAILED)?;
        } else {
            fs.move_file(Path::new(source), Path::new(destination))?;
            tx.verify_moved(fs, source, destination, errors::RETRY_VERIFY_FAILED)?;
        }
        Ok(true)
    }

    /// The destination-containment check again at retry time (C# does not repeat it): a subfolder of the photo
    /// folder may have been swapped for a junction / symlink since the first run. The journal holds only the joined path, so
    /// "relative destination" is read off it: a destination whose folder is textually inside the source's folder must still
    /// resolve inside it, else the same coded error as the normal action (`DestinationOutsideSource`). Any other destination
    /// (an absolute folder elsewhere, a rename, an undo back to the parent) is not checked.
    fn refuse_escape_via_reparse_point(&self, source: &str, destination: &str) -> io::Result<()> {
        let full_folder = |path: &str| get_full_path(&get_directory_name(path).unwrap_or_default()).ok();
        // A path without a full folder cannot have been joined from a relative destination: left to the mutation itself.
        let (Some(source_folder), Some(destination_folder)) = (full_folder(source), full_folder(destination)) else {
            return Ok(());
        };
        if !is_inside_folder(&destination_folder, &source_folder) {
            return Ok(());
        }
        match destination_policy::validate_no_escape_via_reparse_point(&source_folder, destination, &*self.file_system)
        {
            Ok(ActionDestinationCheck::Ok) => Ok(()),
            _ => Err(self.coded_error(errors::DESTINATION_OUTSIDE_SOURCE)),
        }
    }

    /// C# `CopyNewOrKeepLeftover`: `try_copy_new` returning `false` => an `io::Error` whose message is
    /// `core_recovery_destination_exists`; an `Err` from the copy propagates unchanged. NEVER deletes the destination.
    fn copy_new_or_keep_leftover(&self, source: &str, destination: &str) -> io::Result<()> {
        if self
            .file_system
            .try_copy_new(Path::new(source), Path::new(destination))?
        {
            Ok(())
        } else {
            Err(Self::plain_error(self.texts.core_recovery_destination_exists()))
        }
    }

    /// C# `IsRestoredFile`: a stat of `member.source` exists and matches the member's fingerprint
    /// ([`same_fingerprint`]). `Err` = the stat seam failed (C#: `GetFileStat` threw inside the loop => failure).
    fn is_restored_file(&self, member: &JournalGroupMember) -> io::Result<bool> {
        Ok(self
            .stat(&member.source)?
            .is_some_and(|stat| same_fingerprint(&stat, member.size, &member.last_write_utc)))
    }

    /// Every stat of this unit goes through here (C# `_fileSystem.GetFileStat(path)`, which may THROW). With the
    /// seam `self.file_system.try_get_file_stat(Path::new(path))`. Exactly one file-system
    /// stat call per invocation.
    fn stat(&self, path: &str) -> io::Result<Option<FileStat>> {
        self.file_system.try_get_file_stat(Path::new(path))
    }

    /// C# `AlreadyHandled()`: `succeeded: false`, `core_recovery_already_handled`, no entry, `superseded: true`
    /// (`journal_persisted` keeps its default `true`).
    fn already_handled(&self) -> RecoveryRetryResult {
        RecoveryRetryResult {
            superseded: true,
            ..RecoveryRetryResult::new(false, self.texts.core_recovery_already_handled(), None)
        }
    }

    /// The success arm shared by the single and group paths (C# `tx.Commit(out commitError)` and its mapping).
    fn committed_result(&self, tx: &mut JournalTransaction<'_>) -> RecoveryRetryResult {
        let (committed, commit_error) = tx.commit();
        match commit_error {
            None => RecoveryRetryResult::new(true, self.texts.core_recovery_succeeded(), Some(committed)),
            Some(commit_error) => RecoveryRetryResult::not_journaled(
                true,
                self.texts.core_recovery_succeeded_journal_failed(),
                Some(committed),
                commit_error,
            ),
        }
    }

    /// `new JournalCodedException(code)`: `errors::JournalCodedError::new(code, errors::text(code, ui))` turned into an
    /// `io::Error` (`into_io_error`), where `ui` = `|key| self.journal.texts().localized(key)`. `code` is always one of
    /// the `errors` constants here, so `text` cannot fail; an impossible `Err`
    /// falls back to the code itself, without a panic.
    fn coded_error(&self, code: &'static str) -> io::Error {
        let journal_texts = self.journal.texts();
        let message = errors::text(code, &|key| journal_texts.localized(key)).unwrap_or_else(|_| code.to_owned());
        errors::JournalCodedError::new(code, message).into_io_error()
    }

    /// C# `ex.Message` of a failure: [`OPERATION_CANCELED_MESSAGE`] when `err` carries a [`Canceled`] (look through
    /// `io::Error::get_ref`), otherwise `err.to_string()` (free text).
    fn failure_message(err: &io::Error) -> String {
        if err
            .get_ref()
            .is_some_and(|inner| inner.downcast_ref::<Canceled>().is_some())
        {
            OPERATION_CANCELED_MESSAGE.to_owned()
        } else {
            err.to_string()
        }
    }

    /// `new IOException(message)`: `io::Error::other(message)` (Display = `message`, no code).
    fn plain_error(message: String) -> io::Error {
        io::Error::other(message)
    }
}

/// Rust-only (R4b): the sidecar side of one retry of a Delete line or of its undo.
#[derive(Debug, Default)]
struct SidecarRetry {
    /// Carrying is on and the line is a Recycle: otherwise the C# rules apply to every member.
    active: bool,
    /// The permanent-delete setting, as read for this retry.
    permanent_allowed: bool,
    /// Sidecars that stay where they are; they leave the Committed line.
    kept: Vec<String>,
    /// Sidecars that are gone although the bin reported a failure.
    unconfirmed: Vec<String>,
}

impl SidecarRetry {
    /// Whether `member` follows the sidecar rules (it never holds up the retry).
    fn owns(&self, failed: &JournalEntry, member: &JournalGroupMember) -> bool {
        self.active && is_delete_sidecar(failed, member)
    }

    /// Takes the sidecars nothing can be done with out of `pending` and records them.
    fn set_aside_stuck(
        &mut self,
        failed: &JournalEntry,
        members: &[RecoveryGroupMemberCheck],
        pending: &mut Vec<RecoveryGroupMemberCheck>,
    ) {
        for item in members.iter().filter(|item| is_stuck_sidecar(failed, item)) {
            pending.retain(|other| other.member.source != item.member.source);
            self.kept.push(item.member.source.clone());
        }
    }
}

/// The file names of `paths`, joined with ", ".
fn file_names(paths: &[String]) -> String {
    paths
        .iter()
        .map(|path| get_file_name(path))
        .collect::<Vec<_>>()
        .join(", ")
}

/// The members a group retry still has to process (C# `pending` in `RetryGroupAsync`), in member order:
///
/// * Move/Copy: members whose own verdict is `CanRetry`;
/// * Recycle with `undo == Some(true)` (undo of a Delete): members whose SOURCE status is `Missing` (restore them);
/// * Recycle otherwise (Delete): members whose verdict is `NotRecycled` (still on disk); those already recycled or
///   deleted permanently are left alone.
///
/// Pure (no I/O): `members` is `RecoveryCheckResult::group_members` of the `RecoveryFileCheck::check` result.
pub fn select_pending(failed: &JournalEntry, members: &[RecoveryGroupMemberCheck]) -> Vec<RecoveryGroupMemberCheck> {
    let is_recycle = failed.op_type == FileOperationType::Recycle;
    let is_undo = failed.undo == Some(true);
    members
        .iter()
        .filter(|member| {
            if !is_recycle {
                member.verdict() == RecoveryVerdict::CanRetry
            } else if is_undo {
                member.source().status == RecoveryPathStatus::Missing
            } else {
                member.verdict() == RecoveryVerdict::NotRecycled
            }
        })
        .cloned()
        .collect()
}

/// The journaled fingerprint still matches a stat: `length == size` (as `i64`; a `u64` length above `i64::MAX`
/// never matches) AND `last_write_utc == recorded.value` (ticks only: the `unspecified` flag is ignored, like .NET
/// `DateTime ==`, which ignores `Kind`).
pub fn same_fingerprint(stat: &FileStat, size: i64, recorded: &JournalDateTime) -> bool {
    length_as_i64(stat) == Some(size) && stat.last_write_utc == recorded.value
}

/// C# `string.IsNullOrWhiteSpace(value)` (`char::is_whitespace` = .NET `char.IsWhiteSpace` for every BMP char;
/// the same rule is used elsewhere).
pub fn is_null_or_white_space(value: Option<&str>) -> bool {
    value.is_none_or(|value| value.chars().all(char::is_whitespace))
}
