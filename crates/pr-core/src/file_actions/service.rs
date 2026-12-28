//! Port of `PhotoReview.Core/FileActions/FileActionService.cs` (rename delta at 7eaee2a2). Runs ONE journaled file action at a time:
//! [`FileActionService::execute`] (single Move, Copy or Recycle) and [`FileActionService::execute_group`] (one capture group as ONE manifest journal line,
//! with compensation when a member fails). Every action follows Prepared -> mutate -> verify -> Committed/Failed (or Dismissed when the disk is provably
//! unchanged); the journal line format must stay byte-identical to C#. Threading (R0003): every call is BLOCKING on the caller's thread; the C# `Task.Run(..., ct)`
//! hand-off becomes one explicit cancellation check right before the mutation.

use std::collections::HashMap;
use std::fmt;
use std::io::{self, Read};
use std::path::Path;
use std::sync::Arc;

use crate::abstractions::{Clock, CopyCreationProof, FileIdentity, FileStat, FileSystem, RecycleBin};
use crate::catalog::types::get_extension;
use crate::file_actions::case_only_rename::CaseOnlyRename;
use crate::file_actions::companion_texts::{self, CompanionText};
use crate::file_actions::companions::{
    find_companions, find_companions_with_other_raw, is_companion_path, is_sidecar_owning_raw, would_own_base,
};
use crate::file_actions::destination_policy::{self, ActionDestinationCheck};
use crate::file_actions::errors::{self, JournalCodedError};
use crate::file_actions::journal::OperationJournal;
use crate::file_actions::journal_line::{JournalDateTime, JournalEntry};
use crate::file_actions::partial_cleanup;
use crate::file_actions::recovery_retry::same_fingerprint;
use crate::file_actions::rename::{RenameNamePolicy, RenameNameProblem};
use crate::file_actions::transaction::JournalTransaction;
use crate::file_actions::types::{
    CaptureGroupActionRequest, CaptureGroupActionResult, CaptureGroupMemberResult, CompanionReport, FileActionRequest,
    FileActionResult, JournalGroupMember, matches_moved_destination,
};
use crate::file_actions::undo::{FileActionGate, GateFlag, GateToken, MoveOverride};
use crate::io::physical::new_guid_n;
use crate::model::{FileOperationType, JournalState};
use crate::sync::{CancelToken, Canceled};
use crate::text::dotnet_path::{
    PathError, get_directory_name, get_file_name, get_file_name_without_extension, get_full_path, is_path_rooted,
    trim_ending_directory_separator,
};
use crate::text::{eq_ignore_case, ignore_case_key};
use crate::time::DateTimeUtc;

// .NET exception messages that reach the user (`ex.Message`)

/// `OperationCanceledException.Message` (.NET `SR.OperationCanceled`): what C# `ThrowIfCancellationRequested()` raises,
/// i.e. a cancellation noticed at the top of a group loop iteration (preflight or member loop). Also the message of a
/// `Canceled` returned by a move override or a file-system call (C# `throw new OperationCanceledException()`).
pub const OPERATION_CANCELED_MESSAGE: &str = "The operation was canceled.";

/// `TaskCanceledException.Message` (.NET `SR.TaskCanceledException`): what `await Task.Run(mutation, ct)` raises when
/// `ct` is already cancelled when the task would start, i.e. a cancellation noticed at the mutation hand-off point.
/// Pinned by the golden cases `single-*-pre-cancelled`. In a group the loop's own check comes first, so a group shows it only
/// through a race.
pub const TASK_CANCELED_MESSAGE: &str = "A task was canceled.";

/// The localized texts this unit needs: C# `Tr.*` (generated from `en.json`; key in each doc line). pr-core cannot see
/// pr-l10n, so the App composition root passes an implementation over the real catalogs;
/// [`EnglishFileActionTexts`] is the built-in English catalog (what C# shows until a language is set, and what the
/// oracle/golden run with). The UI-language message of a CODED journal error (C# `new JournalCodedException(code)`) is
/// NOT here: it comes from the journal's own catalog, `OperationJournal::texts().localized(key)`, exactly like
/// the coded errors `JournalTransaction` raises, so both always speak the same language.
///
/// The forward-move test seam is [`MoveOverride`] (`Arc<dyn Fn(&Path, &Path) -> io::Result<()>>`): the
/// composition root hands the SAME override to this service and to `UndoService`.
pub trait FileActionTexts: Send + Sync {
    /// C# `Tr.CoreFileActionRenameInvalidName` (`core.fileAction.renameInvalidName`).
    fn core_file_action_rename_invalid_name(&self, name: &str) -> String;
    /// `Tr.CoreFileActionBusy` (`core.fileAction.busy`).
    fn core_file_action_busy(&self) -> String;
    /// `Tr.CoreFileActionGroupNeedsTwoPaths` (`core.fileAction.groupNeedsTwoPaths`).
    fn core_file_action_group_needs_two_paths(&self) -> String;
    /// `Tr.CoreFileActionUnsupportedOperation(operation)` (`core.fileAction.unsupportedOperation`, placeholder
    /// `{operation}` = the enum name). Unreachable in Rust (the enum is closed) but kept for parity of the catalog.
    fn core_file_action_unsupported_operation(&self, operation: FileOperationType) -> String;
    /// `Tr.CoreFileActionNoDestination` (`core.fileAction.noDestination`).
    fn core_file_action_no_destination(&self) -> String;
    /// `Tr.CoreFileActionSameFolder` (`core.fileAction.sameFolder`).
    fn core_file_action_same_folder(&self) -> String;
    /// `Tr.CoreFileActionDestinationExists(path)` (`core.fileAction.destinationExists`, placeholder `{path}`).
    fn core_file_action_destination_exists(&self, path: &str) -> String;
    /// `Tr.CoreFileActionSourceMissing(path)` (`core.fileAction.sourceMissing`, placeholder `{path}`).
    fn core_file_action_source_missing(&self, path: &str) -> String;
    /// `Tr.CoreRecycleUnsupportedDrive(name)` (`core.recycle.unsupportedDrive`, placeholder `{name}`).
    fn core_recycle_unsupported_drive(&self, name: &str) -> String;
    /// `Tr.CoreRecycleBinCannotHold(name)` (`core.recycle.binCannotHold`, placeholder `{name}`).
    fn core_recycle_bin_cannot_hold(&self, name: &str) -> String;
    /// `Tr.CoreGroupActionRollbackFailed(message, count)` (`core.groupAction.rollbackFailed`, placeholders `{message}`,
    /// `{count}`; the number is rendered invariant).
    fn core_group_action_rollback_failed(&self, message: &str, count: usize) -> String;
    /// Rust-only (R4a): a different file holds a sidecar's name at the destination. Default English.
    fn file_action_sidecar_differs(&self, path: &str) -> String {
        companion_texts::english(CompanionText::Differs(path))
    }
    /// Rust-only (R4a): a listed sidecar cannot be inspected. Default English.
    fn file_action_sidecar_unreadable(&self, path: &str) -> String {
        companion_texts::english(CompanionText::Unreadable(path))
    }
    /// Rust-only (R4a): files (names joined with ", ") left at the destination by a failed action. Default English.
    fn file_action_left_at_destination(&self, names: &str) -> String {
        companion_texts::english(CompanionText::AtDestination(names))
    }
    /// Rust-only (R4a): sidecars that stayed behind a photo that left its folder. Default English.
    fn file_action_left_in_source(&self, names: &str) -> String {
        companion_texts::english(CompanionText::StillInSource(names))
    }
    /// Rust-only (R4c): a different file holds a sidecar's new name. Default English.
    fn file_action_sidecar_differs_on_rename(&self, path: &str) -> String {
        companion_texts::english(CompanionText::RenameDiffers(path))
    }
    /// Rust-only (R4c): a listed sidecar cannot be inspected before a rename. Default English.
    fn file_action_sidecar_unreadable_on_rename(&self, path: &str) -> String {
        companion_texts::english(CompanionText::RenameUnreadable(path))
    }
    /// Rust-only (R4c): files left under their new names by a failed rename. Default English.
    fn file_action_left_renamed(&self, names: &str) -> String {
        companion_texts::english(CompanionText::AlreadyRenamed(names))
    }
    /// Rust-only (R4c): files a failed rename left under their old names. Default English.
    fn file_action_left_not_renamed(&self, names: &str) -> String {
        companion_texts::english(CompanionText::NotRenamed(names))
    }
}

/// The built-in English catalog (`assets/languages/en.json`). A test compares every text with the asset.
#[derive(Debug, Default, Clone, Copy)]
pub struct EnglishFileActionTexts;

impl FileActionTexts for EnglishFileActionTexts {
    fn core_file_action_rename_invalid_name(&self, name: &str) -> String {
        format!("The new file name is not valid: {name}")
    }

    fn core_file_action_busy(&self) -> String {
        "A previous operation is still running.".to_owned()
    }
    fn core_file_action_group_needs_two_paths(&self) -> String {
        "A grouped file action needs at least two files.".to_owned()
    }
    fn core_file_action_unsupported_operation(&self, operation: FileOperationType) -> String {
        let name = match operation {
            FileOperationType::Move => "Move",
            FileOperationType::Copy => "Copy",
            FileOperationType::Recycle => "Recycle",
        };
        format!("Operation not supported: {name}")
    }
    fn core_file_action_no_destination(&self) -> String {
        "The action has no destination folder.".to_owned()
    }
    fn core_file_action_same_folder(&self) -> String {
        "Cannot Move/Copy into the source folder itself.".to_owned()
    }
    fn core_file_action_destination_exists(&self, path: &str) -> String {
        format!("The destination already exists: {path}")
    }
    fn core_file_action_source_missing(&self, path: &str) -> String {
        format!("The source does not exist: {path}")
    }
    fn core_recycle_unsupported_drive(&self, name: &str) -> String {
        format!(
            "\"{name}\" is on a removable or network drive that has no Recycle Bin, so it was NOT deleted (it would be removed permanently). Delete it in Explorer if you really want it gone."
        )
    }
    fn core_recycle_bin_cannot_hold(&self, name: &str) -> String {
        format!(
            "\"{name}\" was NOT deleted: the Recycle Bin on this drive is turned off, is smaller than this file, or its settings could not be read, so Windows would delete the file permanently. Check the drive's settings in Recycle Bin > Properties, or delete the file in Explorer if you really want it gone."
        )
    }
    fn core_group_action_rollback_failed(&self, message: &str, count: usize) -> String {
        format!(
            "{message} In addition, {count} file(s) that were already processed could not be put back automatically; check Recovery."
        )
    }
}

/// Read at use time: whether file actions carry the `.xmp`/`.acr` sidecars (`MetadataSettings::carry_sidecars`).
pub type CarrySidecars = Arc<dyn Fn() -> bool + Send + Sync>;

/// Test seam type: see [`FileActionService::with_after_mutation_fault`].
pub type AfterMutationFault = Arc<dyn Fn() -> io::Result<()> + Send + Sync>;

/// C# `FileActionService` (`sealed class`). Thread-safe; share it as `Arc<FileActionService>`: the App, `UndoService`
/// and `RecoveryRetryService`, both through [`FileActionGate`] trait, all use the
/// SAME instance, so its gate is the one file-action gate of the process.
pub struct FileActionService {
    journal: Arc<OperationJournal>,
    pub(super) fs: Arc<dyn FileSystem>,
    clock: Arc<dyn Clock>,
    pub(super) recycle_bin: Arc<dyn RecycleBin>,
    /// C# `_moveOverride`; `None` = `FileSystem::move_file`.
    move_override: Option<MoveOverride>,
    /// test seam: runs right after a Recycle marked its mutation completed (always `None` in production).
    after_mutation_fault: Option<AfterMutationFault>,
    /// Rust-only (R4a); `None` = never carry.
    carry_sidecars: Option<CarrySidecars>,
    texts: Arc<dyn FileActionTexts>,
    /// C# `private int _inProgress` (free / held) as a [`GateFlag`] that remembers WHICH token holds it; every access is
    /// `SeqCst` (C# `Interlocked.CompareExchange` / `Volatile.Read` / `Volatile.Write`).
    in_progress: Arc<GateFlag>,
}

impl fmt::Debug for FileActionService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FileActionService")
            .field("journal", &self.journal)
            .field("move_override", &self.move_override.is_some())
            .field("in_progress", &self.in_progress)
            .finish_non_exhaustive()
    }
}

impl FileActionService {
    pub(crate) fn rename_invalid_name(&self, name: &str) -> String {
        self.texts.core_file_action_rename_invalid_name(name)
    }
    /// `new FileActionService(journal, fileSystem, clock, recycleBin)` (no move override, English texts). The C#
    /// `ArgumentNullException` guards have no Rust twin (the arguments cannot be null).
    pub fn new(
        journal: Arc<OperationJournal>,
        fs: Arc<dyn FileSystem>,
        clock: Arc<dyn Clock>,
        recycle_bin: Arc<dyn RecycleBin>,
    ) -> Self {
        Self {
            journal,
            fs,
            clock,
            recycle_bin,
            move_override: None,
            after_mutation_fault: None,
            carry_sidecars: None,
            texts: Arc::new(EnglishFileActionTexts),
            in_progress: Arc::new(GateFlag::new()),
        }
    }

    /// The C# `moveOverride` constructor argument (test seam).
    pub fn with_move_override(mut self, move_override: MoveOverride) -> Self {
        self.move_override = Some(move_override);
        self
    }

    /// test seam: a fault raised right after a Recycle completed its mutation, so a test can run `single_failure`
    /// with `mutation_completed` set (production never sets it).
    pub fn with_after_mutation_fault(mut self, fault: AfterMutationFault) -> Self {
        self.after_mutation_fault = Some(fault);
        self
    }

    /// Rust-only (R4a..R4c, `docs/LIGHTROOM-PLAN.md`): Move, Copy, Recycle and Rename carry the photo's sidecars while
    /// `carry` answers true.
    /// Without this call (the default) nothing is carried and the journal is byte-identical to C#.
    pub fn with_carry_sidecars(mut self, carry: CarrySidecars) -> Self {
        self.carry_sidecars = Some(carry);
        self
    }

    /// Rust-only (R4a..R4c): whether the sidecar switch is on now.
    pub fn carries_sidecars(&self) -> bool {
        self.carry_sidecars.as_ref().is_some_and(|carry| carry())
    }

    /// The UI-language catalog (C# reads the ambient `Tr.*`); default [`EnglishFileActionTexts`].
    pub fn with_texts(mut self, texts: Arc<dyn FileActionTexts>) -> Self {
        self.texts = texts;
        self
    }

    /// C# `IsBusy`: `in_progress != 0` (`SeqCst` load).
    pub fn is_busy(&self) -> bool {
        self.in_progress.is_busy()
    }

    /// C# `TryBegin()`: compare-exchange 0 -> 1 (`SeqCst`); `true` when THIS call took the gate.
    pub fn try_begin(&self) -> Option<GateToken> {
        self.in_progress.try_begin()
    }

    /// C# `LacksRecycleBin(path)`: `!recycle_bin.can_recycle(path)`, i.e. a Recycle of `path` would be a
    /// PERMANENT delete. Callers (App) use it to decide whether the user must confirm.
    pub fn lacks_recycle_bin(&self, path: &str) -> bool {
        !self.recycle_bin.can_recycle(Path::new(path))
    }

    /// C# `ExecuteGroupAsync(request, ct)`. Never returns an error and never panics on file-system failures: every
    /// outcome is a [`CaptureGroupActionResult`].
    ///
    /// Order: gate (`try_begin`; refused => `rejected` result with `core_file_action_busy`, nothing read or journaled, the
    /// gate is NOT released by this call); group id (`crate::io::physical::new_guid_n()`, C# `Guid.NewGuid().ToString("N")`, generated BEFORE the gate check, so a
    /// rejected result carries one too); validation; preflight of every member (missing partners are skipped and
    /// reported); capacity (Recycle); destination folder; ONE Prepared manifest line; mutations in member order;
    /// `Committed`; on failure compensation, inspection, then `Failed` or `Dismissed` (fully rolled back). The gate is
    /// released on every path after the gate was taken (RAII guard dropping the [`GateToken`]).
    ///
    /// A panic inside a `FileSystem`/`RecycleBin` implementation is NOT caught: it
    /// propagates, the guard still releases the gate and the transaction's `Drop` releases the live marker, so the
    /// Prepared line stays for startup reconcile (the C# "unexpected exception" arm has the same disk/journal outcome).
    pub fn execute_group(&self, request: &CaptureGroupActionRequest, cancel: &CancelToken) -> CaptureGroupActionResult {
        let group_id = new_guid_n();
        let Some(gate) = self.try_begin() else {
            return CaptureGroupActionResult::new(
                false,
                true,
                request.operation,
                group_id,
                None,
                Vec::new(),
                Some(self.texts.core_file_action_busy()),
            );
        };
        let mut run = GroupRun::new();
        let result = match self.run_group(request, cancel, &group_id, &mut run) {
            Ok(result) => result,
            Err(failure) => {
                let (mut failed, stuck) = self.group_failure(request.operation, &group_id, &mut run, failure);
                // Rust-only (R4a): a Move/Copy of a capture that carried sidecars names what it left out of place.
                if run.carrying
                    && matches!(request.operation, FileOperationType::Move | FileOperationType::Copy)
                    && run.manifest.iter().any(|member| is_companion_path(&member.source))
                {
                    let message = failed.error.take().unwrap_or_default();
                    let left = self.leftovers(message, request.operation, &run, &failed.members, stuck);
                    failed.rollback_incomplete = left.rollback_incomplete;
                    failed.error = Some(left.message);
                }
                failed
            }
        };
        // C# `finally { tx?.Dispose(); End(); }`: the transaction first, then the gate.
        drop(run);
        drop(gate);
        result
    }

    /// C# `ExecuteAsync(request, ct)`. Never returns an error: every outcome is a [`FileActionResult`].
    ///
    /// Gate refused => `rejected: true`, `succeeded: false`, `destination_path: None`, `size: 0`,
    /// `last_write_utc: DateTimeUtc::MIN`, `error: core_file_action_busy` (no id is generated, nothing is read).
    pub fn execute(&self, request: &FileActionRequest, cancel: &CancelToken) -> FileActionResult {
        let Some(gate) = self.try_begin() else {
            return FileActionResult {
                rejected: true,
                ..FileActionResult::new(
                    false,
                    request.operation,
                    request.source.clone(),
                    None,
                    0,
                    DateTimeUtc::MIN,
                    Some(self.texts.core_file_action_busy()),
                )
            };
        };
        let mut run = SingleRun::new(new_guid_n());
        let result = match self.run_single(request, cancel, &mut run, None) {
            Ok(result) => result,
            Err(failure) => self.single_failure(request, &mut run, failure),
        };
        // C# `finally { tx?.Dispose(); End(); }`: the transaction first, then the gate.
        drop(run);
        drop(gate);
        result
    }

    /// Rust-only (import): a journaled Copy of `source` into `destination_folder` under `file_name`. As every Copy it
    /// never overwrites; unlike [`execute`](Self::execute) it never carries sidecars, so the caller copies each file
    /// under the name it chose.
    pub fn execute_copy_as(
        &self,
        source: &str,
        destination_folder: &str,
        file_name: &str,
        cancel: &CancelToken,
    ) -> FileActionResult {
        let request = FileActionRequest {
            destination: Some(destination_folder.to_owned()),
            ..FileActionRequest::new(source, FileOperationType::Copy)
        };
        let Some(gate) = self.try_begin() else {
            return FileActionResult {
                rejected: true,
                ..FileActionResult::new(
                    false,
                    request.operation,
                    source,
                    None,
                    0,
                    DateTimeUtc::MIN,
                    Some(self.texts.core_file_action_busy()),
                )
            };
        };
        let mut run = SingleRun::new(new_guid_n());
        run.copy_name = Some(file_name.to_owned());
        let result = match self.run_single(&request, cancel, &mut run, None) {
            Ok(result) => result,
            Err(failure) => self.single_failure(&request, &mut run, failure),
        };
        drop(run);
        drop(gate);
        result
    }

    /// Execute a FEAT-RENAME request as a journaled same-folder Move.
    pub(crate) fn execute_rename(
        &self,
        request: &FileActionRequest,
        new_file_name: &str,
        cancel: &CancelToken,
    ) -> FileActionResult {
        let Some(_gate) = self.try_begin() else {
            return FileActionResult {
                rejected: true,
                ..FileActionResult::new(
                    false,
                    request.operation,
                    request.source.clone(),
                    None,
                    0,
                    DateTimeUtc::MIN,
                    Some(self.texts.core_file_action_busy()),
                )
            };
        };
        let mut run = SingleRun::new(new_guid_n());
        let outcome = self.run_single(request, cancel, &mut run, Some(new_file_name));
        outcome.unwrap_or_else(|failure| self.single_failure(request, &mut run, failure))
    }

    /// Execute a group rename using the ordinary group journal and compensation flow.
    pub(crate) fn execute_group_rename(
        &self,
        request: &CaptureGroupActionRequest,
        cancel: &CancelToken,
    ) -> CaptureGroupActionResult {
        let request = request.clone();
        // The group engine below recognizes the rename map in its preflight and mutation branches.
        self.execute_group(&request, cancel)
    }

    // Single action (C# `ExecuteAsync` [482-732])

    /// The C# `try` block of `ExecuteAsync`. Every `Err` goes to [`Self::single_failure`].
    fn run_single<'a>(
        &'a self,
        request: &FileActionRequest,
        cancel: &CancelToken,
        run: &mut SingleRun<'a>,
        rename_file_name: Option<&str>,
    ) -> Result<FileActionResult, ActionFailure> {
        run.rename_operation = rename_file_name.is_some();
        let source = request.source.as_str();
        match request.operation {
            FileOperationType::Move | FileOperationType::Copy => {
                let destination = match request.destination.as_deref() {
                    Some(destination) if !destination.trim().is_empty() => destination,
                    _ => return Err(io::Error::other(self.texts.core_file_action_no_destination()).into()),
                };
                // the whole ActionDestinationPolicy at run time.
                if destination_policy::validate(Some(destination)) != ActionDestinationCheck::Ok {
                    return Err(self.coded_error(errors::DESTINATION_OUTSIDE_SOURCE).into());
                }
                // the destination folder first, then the source folder.
                let rooted = is_path_rooted(destination);
                let source_directory = get_directory_name(source).unwrap_or_default();
                let destination_folder = full_path(&if rename_file_name.is_some() {
                    source_directory.clone()
                } else if rooted {
                    destination.to_owned()
                } else {
                    combine(&source_directory, destination)
                })?;
                let source_folder = full_path(&source_directory)?;
                if rename_file_name.is_none()
                    && is_same_path(&destination_folder, &source_folder).map_err(|err| path_error_to_io(err, source))?
                {
                    return Err(io::Error::other(self.texts.core_file_action_same_folder()).into());
                }
                if rename_file_name.is_none() && !rooted && !is_inside_folder(&destination_folder, &source_folder) {
                    return Err(self.coded_error(errors::DESTINATION_OUTSIDE_SOURCE).into());
                }
                let destination_path = if let Some(name) = rename_file_name {
                    if crate::file_actions::rename::RenameNamePolicy::check_file_name(Some(name))
                        != crate::file_actions::rename::RenameNameProblem::None
                        || get_file_name(name) != name
                    {
                        return Err(io::Error::other(self.texts.core_file_action_rename_invalid_name(name)).into());
                    }
                    combine(&source_folder, name)
                } else if let Some(name) = run.copy_name.as_deref() {
                    if name != get_file_name(source)
                        && (RenameNamePolicy::check_file_name(Some(name)) != RenameNameProblem::None
                            || get_file_name(name) != name)
                    {
                        return Err(io::Error::other(self.texts.core_file_action_rename_invalid_name(name)).into());
                    }
                    combine(&destination_folder, name)
                } else {
                    combine(&destination_folder, get_file_name(source))
                };
                run.destination_path = Some(destination_path.clone());
                // only a relative destination; any non-Ok answer fails closed.
                if rename_file_name.is_none()
                    && !rooted
                    && !matches!(
                        destination_policy::validate_no_escape_via_reparse_point(
                            &source_folder,
                            &destination_path,
                            &*self.fs
                        ),
                        Ok(ActionDestinationCheck::Ok)
                    )
                {
                    return Err(self.coded_error(errors::DESTINATION_OUTSIDE_SOURCE).into());
                }
                // C# rename preflight stats the source before inspecting the target.
                let renamed_source_stat = if rename_file_name.is_some() {
                    Some(
                        self.fs
                            .try_get_file_stat(Path::new(source))?
                            .ok_or_else(|| self.source_missing(source))?,
                    )
                } else {
                    None
                };
                let (conflict, already_named) = if rename_file_name.is_some() {
                    CaseOnlyRename::probe_target(&*self.fs, source, &destination_path)?
                } else {
                    (self.fs.file_exists(Path::new(&destination_path)), false)
                };
                if conflict {
                    return Err(
                        io::Error::other(self.texts.core_file_action_destination_exists(&destination_path)).into(),
                    );
                }
                let source_stat = if let Some(stat) = renamed_source_stat {
                    stat
                } else {
                    self.fs
                        .try_get_file_stat(Path::new(source))?
                        .ok_or_else(|| self.source_missing(source))?
                };
                run.source_size = size_of(&source_stat);
                run.source_last_write = source_stat.last_write_utc;
                if already_named || source == destination_path {
                    let mut result = FileActionResult::new(
                        true,
                        FileOperationType::Move,
                        source,
                        Some(destination_path),
                        run.source_size,
                        run.source_last_write,
                        None,
                    );
                    result.no_change = true;
                    return Ok(result);
                }
                // Rust-only (R4a/R4c): the photo and its sidecars go together, as ONE manifest line, or not at all.
                if self.carries_sidecars() && run.copy_name.is_none() {
                    let mut plan = if rename_file_name.is_some() {
                        self.plan_renamed_companions(source, &destination_path)?
                    } else {
                        self.plan_companions(source, &destination_folder)?
                    };
                    if rename_file_name.is_none() {
                        self.note_arrival(source, &destination_path, &plan.sidecars, &mut plan.report);
                    }
                    if !plan.sidecars.is_empty() {
                        let photo = JournalGroupMember {
                            source: source.to_owned(),
                            destination: Some(destination_path),
                            size: run.source_size,
                            last_write_utc: JournalDateTime::utc(run.source_last_write),
                            permanent: false,
                        };
                        // A rename stays in its folder: nothing to create.
                        let folder = rename_file_name.is_none().then_some(destination_folder.as_str());
                        return Ok(self.run_with_companions(request.operation, cancel, folder, photo, plan));
                    }
                    run.companions = (!plan.report.is_empty()).then(|| Box::new(plan.report));
                }

                // only after every pre-check passed (a missing source never leaves an empty folder).
                if rename_file_name.is_none() {
                    run.created_folders = self.create_destination_folder(&destination_folder)?;
                }

                let prepared = self.prepared_entry(
                    &run.operation_id,
                    request.operation,
                    source,
                    Some(destination_path.clone()),
                    run.source_size,
                    run.source_last_write,
                    None,
                );
                let tx = run
                    .tx
                    .insert(JournalTransaction::new(&self.journal, &*self.clock, prepared, None));
                tx.begin()?;

                // re-check the preflight fingerprint right before the mutation.
                self.verify_source_unchanged(source, Some(&destination_path), run.source_size, run.source_last_write)?;

                let source_path = Path::new(source);
                let target = Path::new(&destination_path);
                if request.operation == FileOperationType::Copy {
                    hand_off(cancel)?;
                    // Create-new copy: a file that appeared after the preflight is never overwritten or claimed.
                    if !self.fs.try_copy_new_with_proof(source_path, target, &run.proof)? {
                        return Err(io::Error::other(
                            self.texts.core_file_action_destination_exists(&destination_path),
                        )
                        .into());
                    }
                    run.copied_stat = self.fs.try_get_file_stat(target)?;
                    tx.verify_destination_stat(run.copied_stat, errors::VERIFY_SIZE_CHANGED)?;
                } else {
                    match &self.move_override {
                        // C# awaits the override directly, with no token: no hand-off check.
                        Some(move_override) => move_override(source_path, target)?,
                        None => {
                            hand_off(cancel)?;
                            self.fs.move_file(source_path, target)?;
                        }
                    }
                    if rename_file_name.is_some() {
                        if CaseOnlyRename::exists_as(&*self.fs, source, Some(&destination_path))? {
                            return Err(self.coded_error(errors::MOVE_SOURCE_NOT_REMOVED).into());
                        }
                        let stat = CaseOnlyRename::stat_as(&*self.fs, &destination_path, Some(source))?
                            .ok_or_else(|| self.coded_error(errors::VERIFY_SIZE_CHANGED))?;
                        if !length_is(&stat, run.source_size) {
                            return Err(self.coded_error(errors::VERIFY_SIZE_CHANGED).into());
                        }
                        tx.mark_mutation_completed();
                    } else {
                        tx.verify_moved(&*self.fs, source, &destination_path, errors::VERIFY_SIZE_CHANGED)?;
                    }
                }

                let (_, journal_error) = tx.commit();
                Ok(FileActionResult {
                    journal_persisted: journal_error.is_none(),
                    journal_error,
                    companions: run.companions.take(),
                    ..FileActionResult::new(
                        true,
                        request.operation,
                        source,
                        Some(destination_path),
                        run.source_size,
                        run.source_last_write,
                        None,
                    )
                })
            }
            FileOperationType::Recycle => {
                let Some(source_stat) = self.fs.try_get_file_stat(Path::new(source))? else {
                    return Err(self.source_missing(source).into());
                };
                run.source_size = size_of(&source_stat);
                run.source_last_write = source_stat.last_write_utc;

                // no Recycle Bin => permanent delete, only when the caller opted in.
                run.permanent = !self.recycle_bin.can_recycle(Path::new(source));
                if run.permanent && !request.allow_permanent_delete {
                    return Err(
                        io::Error::other(self.texts.core_recycle_unsupported_drive(get_file_name(source))).into(),
                    );
                }
                // a bin that cannot hold the file would delete it permanently; not asked for a permanent delete.
                if !run.permanent
                    && !self
                        .recycle_bin
                        .fits_in_recycle_bin(Path::new(source), source_stat.length)
                {
                    return Err(
                        io::Error::other(self.texts.core_recycle_bin_cannot_hold(get_file_name(source))).into(),
                    );
                }

                // Rust-only (R4b): the sidecars go to the bin with the photo, as ONE manifest line.
                if self.carries_sidecars() {
                    let photo = JournalGroupMember {
                        source: source.to_owned(),
                        destination: None,
                        size: run.source_size,
                        last_write_utc: JournalDateTime::utc(run.source_last_write),
                        permanent: run.permanent,
                    };
                    let plan = self.plan_recycle_companions(&photo)?;
                    if !plan.sidecars.is_empty() {
                        return Ok(self.run_with_companions(request.operation, cancel, None, photo, plan));
                    }
                    run.companions = (!plan.report.is_empty()).then(|| Box::new(plan.report));
                }

                let prepared = self.prepared_entry(
                    &run.operation_id,
                    FileOperationType::Recycle,
                    source,
                    None,
                    run.source_size,
                    run.source_last_write,
                    run.permanent.then_some(true),
                );
                let tx = run
                    .tx
                    .insert(JournalTransaction::new(&self.journal, &*self.clock, prepared, None));
                tx.begin()?;

                hand_off(cancel)?;
                // DIVERGENCE: C# goes straight from the first stat to the shell call. Re-stat right
                // before the mutation so a file another program put here after the Prepared line is never deleted
                // (permanent) or recycled under the old fingerprint; nothing is touched when it differs.
                match self.fs.try_get_file_stat(Path::new(source))? {
                    None => return Err(self.source_missing(source).into()),
                    Some(now) if size_of(&now) != run.source_size || now.last_write_utc != run.source_last_write => {
                        return Err(self.coded_error(errors::VERIFY_SIZE_CHANGED).into());
                    }
                    Some(_) => {}
                }
                if run.permanent {
                    self.recycle_bin.delete_permanently(Path::new(source))?;
                } else {
                    self.recycle_bin.send_to_recycle_bin(Path::new(source))?;
                }
                // a shell that reports success while the source is still there is not a recycled file.
                if self.fs.file_exists(Path::new(source)) {
                    return Err(self.coded_error(errors::SOURCE_STILL_EXISTS_AFTER_RECOVERY).into());
                }
                tx.mark_mutation_completed();
                if let Some(fault) = &self.after_mutation_fault {
                    fault()?;
                }

                let (_, journal_error) = tx.commit();
                Ok(FileActionResult {
                    journal_persisted: journal_error.is_none(),
                    journal_error,
                    permanently_deleted: run.permanent,
                    companions: run.companions.take(),
                    ..FileActionResult::new(
                        true,
                        FileOperationType::Recycle,
                        source,
                        None,
                        run.source_size,
                        run.source_last_write,
                        None,
                    )
                })
            }
        }
    }

    /// The C# `catch (Exception ex)` of `ExecuteAsync`.
    fn single_failure(
        &self,
        request: &FileActionRequest,
        run: &mut SingleRun<'_>,
        failure: ActionFailure,
    ) -> FileActionResult {
        let prepared = run.tx.as_ref().is_some_and(JournalTransaction::is_prepared);
        // A transaction is begun as soon as it exists: not prepared means its first append failed.
        let journal_refused = run.tx.is_some() && !prepared;
        // failed before the Prepared line exists: the empty folders this call created go again.
        if !prepared {
            self.remove_created_empty_folders(&run.created_folders);
        }
        // only a destination this Copy provably created and observed.
        if run.proof.destination_created() {
            if let (Some(destination), Some(created)) = (run.destination_path.as_deref(), run.copied_stat.as_ref()) {
                let identity = proven_identity(&run.proof, created, run.source_last_write);
                self.remove_partial_copy(destination, run.source_size, created, identity);
            }
        }
        let mutation_completed = run.tx.as_ref().is_some_and(JournalTransaction::mutation_completed);
        // cancelled while the disk is untouched => Dismissed; otherwise Failed.
        let mut journal_error = None;
        if let Some(tx) = run.tx.as_mut() {
            let dismiss_rename = run.rename_operation && {
                tx.is_prepared()
                    && !mutation_completed
                    && self.is_rename_untouched(
                        &request.source,
                        run.source_size,
                        run.source_last_write,
                        run.destination_path.as_deref(),
                    )
            };
            let dismiss = (is_canceled(&failure.error)
                && tx.is_prepared()
                && !mutation_completed
                && self.is_untouched(
                    &request.source,
                    run.source_size,
                    run.source_last_write,
                    run.destination_path.as_deref(),
                ))
                || dismiss_rename;
            journal_error = if dismiss {
                tx.dismiss_rolled_back().1
            } else {
                tx.fail(&failure.error).1
            };
        }
        // only a journaled Move that then failed can have removed the source; ask the disk.
        // Hardening (no C# test): a single Recycle whose shell call errored after the file was already gone
        // (DeletedPermanently / Failed / Unknown) also reports source_removed, so no phantom catalog entry is restored.
        let recycle_source_gone = request.operation == FileOperationType::Recycle
            && prepared
            && !mutation_completed
            && !self.fs.file_exists(Path::new(&request.source));
        let source_removed = recycle_source_gone
            || !mutation_completed
                && request.operation == FileOperationType::Move
                && prepared
                && !CaseOnlyRename::exists_as(
                    &*self.fs,
                    &request.source,
                    if run.rename_operation {
                        run.destination_path.as_deref()
                    } else {
                        None
                    },
                )
                .unwrap_or(true);

        FileActionResult {
            journal_persisted: journal_error.is_none(),
            journal_error,
            permanently_deleted: run.permanent && mutation_completed,
            source_removed,
            journal_refused,
            ..FileActionResult::new(
                mutation_completed,
                request.operation,
                request.source.clone(),
                run.destination_path.clone(),
                run.source_size,
                run.source_last_write,
                (!mutation_completed).then_some(failure.message),
            )
        }
    }

    // Capture group (C# `ExecuteGroupAsync` [61-283])

    /// The C# `try` block of `ExecuteGroupAsync`. Every `Err` goes to [`Self::group_failure`].
    fn run_group<'a>(
        &'a self,
        request: &CaptureGroupActionRequest,
        cancel: &CancelToken,
        group_id: &str,
        run: &mut GroupRun<'a>,
    ) -> Result<CaptureGroupActionResult, ActionFailure> {
        let operation = request.operation;
        let paths = request.group.paths();
        let Some(first_path) = paths.first().filter(|_| paths.len() >= 2) else {
            return Err(io::Error::other(self.texts.core_file_action_group_needs_two_paths()).into());
        };

        let mut destination_folder: Option<String> = None;
        let mut first_source_folder = String::new();
        let mut rooted = false;
        let rename_targets = request.destination_file_names.as_ref();
        if rename_targets.is_some() && operation != FileOperationType::Move {
            return Err(io::Error::other(self.texts.core_file_action_unsupported_operation(operation)).into());
        }
        if rename_targets.is_none() && matches!(operation, FileOperationType::Move | FileOperationType::Copy) {
            let destination = match request.destination.as_deref() {
                Some(destination) if !destination.trim().is_empty() => destination,
                _ => return Err(io::Error::other(self.texts.core_file_action_no_destination()).into()),
            };
            if destination_policy::validate(Some(destination)) != ActionDestinationCheck::Ok {
                return Err(self.coded_error(errors::DESTINATION_OUTSIDE_SOURCE).into());
            }
            rooted = is_path_rooted(destination);
            // The first source folder BEFORE the destination folder, combined with the FULL first folder.
            first_source_folder = full_path(&get_directory_name(first_path).unwrap_or_default())?;
            let folder = full_path(&if rooted {
                destination.to_owned()
            } else {
                combine(&first_source_folder, destination)
            })?;
            if is_same_path(&folder, &first_source_folder).map_err(|err| path_error_to_io(err, first_path))? {
                return Err(io::Error::other(self.texts.core_file_action_same_folder()).into());
            }
            if !rooted && !is_inside_folder(&folder, &first_source_folder) {
                return Err(self.coded_error(errors::DESTINATION_OUTSIDE_SOURCE).into());
            }
            destination_folder = Some(folder);
        }

        // Rust-only (R4a..R4c): every action carries sidecars while the switch is on.
        let carrying = self.carries_sidecars();
        run.carrying = carrying;
        run.renaming = rename_targets.is_some();
        let mut report = CompanionReport::default();

        // preflight every path, in group order.
        let image_paths = request.group.image_paths();
        let mut members: Vec<JournalGroupMember> = Vec::with_capacity(paths.len());
        let mut already_named: Vec<String> = Vec::new();
        for source in paths {
            cancel.check()?;
            // A stale group: a partner vanished outside the app. Skipped and reported. A stat that FAILS is not a missing
            // partner: it fails the whole group before any journal line (C# `GetFileStat` throws).
            let stat = match self.fs.try_get_file_stat(Path::new(source)) {
                Ok(Some(stat)) => stat,
                Ok(None) => {
                    run.missing.push(source.clone());
                    continue;
                }
                // R4b: a sidecar that cannot be inspected never holds up a Delete: it stays and is reported.
                Err(_) if carrying && operation == FileOperationType::Recycle && is_companion_path(source) => {
                    report.not_recycled.push(source.clone());
                    continue;
                }
                Err(err) => return Err(err.into()),
            };
            // Rust-only (P-498): a listed sidecar that another photo owns too stays, whatever is at the destination.
            // A rename keeps the C# rules for the files the group lists.
            if carrying
                && rename_targets.is_none()
                && is_companion_path(source)
                && self.owned_outside_group(image_paths, source)?
            {
                report.left_behind.push(source.clone());
                continue;
            }
            let mut destination = None;
            if let Some(folder) = &destination_folder {
                let source_folder = full_path(&get_directory_name(source).unwrap_or_default())?;
                if !rooted && !eq_ignore_case(&source_folder, &first_source_folder) {
                    return Err(self.coded_error(errors::DESTINATION_OUTSIDE_SOURCE).into());
                }
                let target = combine(folder, get_file_name(source));
                // NOTE: "exists" BEFORE the reparse check here (the single path does it the other way round).
                if self.fs.file_exists(Path::new(&target)) {
                    // R4a: an identical sidecar at the destination is skipped, a different one stops the action.
                    if carrying && is_companion_path(source) {
                        if self.same_content(source, &stat, &target)? {
                            report.already_there.push(source.clone());
                            continue;
                        }
                        return Err(io::Error::other(self.texts.file_action_sidecar_differs(&target)).into());
                    }
                    return Err(io::Error::other(self.texts.core_file_action_destination_exists(&target)).into());
                }
                if !rooted
                    && !matches!(
                        destination_policy::validate_no_escape_via_reparse_point(&source_folder, &target, &*self.fs),
                        Ok(ActionDestinationCheck::Ok)
                    )
                {
                    return Err(self.coded_error(errors::DESTINATION_OUTSIDE_SOURCE).into());
                }
                destination = Some(target);
            } else if let Some(names) = rename_targets {
                let Some(name) = names.get(source) else {
                    return Err(io::Error::other(
                        self.texts.core_file_action_rename_invalid_name(get_file_name(source)),
                    )
                    .into());
                };
                if crate::file_actions::rename::RenameNamePolicy::check_file_name(Some(name))
                    != crate::file_actions::rename::RenameNameProblem::None
                    || get_file_name(name) != name
                {
                    return Err(io::Error::other(self.texts.core_file_action_rename_invalid_name(name)).into());
                }
                let directory = get_directory_name(source).unwrap_or_default();
                let target = combine(&directory, name);
                let (conflict, already) = CaseOnlyRename::probe_target(&*self.fs, source, &target)?;
                if conflict {
                    return Err(io::Error::other(self.texts.core_file_action_destination_exists(&target)).into());
                }
                if already || target == *source {
                    already_named.push(source.clone());
                    continue;
                }
                destination = Some(target);
            }

            let mut permanent = false;
            if operation == FileOperationType::Recycle {
                permanent = !self.recycle_bin.can_recycle(Path::new(source));
                if permanent && !request.allow_permanent_delete {
                    return Err(
                        io::Error::other(self.texts.core_recycle_unsupported_drive(get_file_name(source))).into(),
                    );
                }
            }

            members.push(JournalGroupMember {
                source: source.clone(),
                destination,
                size: size_of(&stat),
                last_write_utc: JournalDateTime::utc(stat.last_write_utc),
                permanent,
            });
        }

        if rename_targets.is_some() {
            let mut targets = std::collections::HashSet::new();
            for member in &members {
                let target = member.destination.as_deref().unwrap_or_default();
                if !targets.insert(ignore_case_key(target))
                    || members
                        .iter()
                        .any(|other| other.source != member.source && eq_ignore_case(&other.source, target))
                {
                    return Err(io::Error::other(self.texts.core_file_action_destination_exists(target)).into());
                }
            }
            if members.is_empty() && !already_named.is_empty() {
                let mut result =
                    CaptureGroupActionResult::new(true, false, operation, group_id.to_owned(), None, Vec::new(), None);
                result.skipped_missing = (!run.missing.is_empty()).then(|| run.missing.clone());
                return Ok(result);
            }
        }
        // only a sidecar left (or nothing): the photo itself is gone.
        let is_image = |path: &str| image_paths.iter().any(|image| eq_ignore_case(image, path));
        if !members.iter().any(|member| is_image(&member.source)) && !already_named.iter().any(|path| is_image(path)) {
            let gone = run
                .missing
                .iter()
                .find(|path| is_image(path))
                .unwrap_or(first_path)
                .clone();
            return Err(self.source_missing(&gone).into());
        }

        // R4a: the sidecars of the capture's images that the group does not list yet (`.acr`, a second `.xmp`).
        if carrying {
            let listed = |list: &[String], path: &str| list.iter().any(|other| eq_ignore_case(other, path));
            for image in image_paths {
                let Some(member) = members.iter().find(|member| eq_ignore_case(&member.source, image)) else {
                    continue;
                };
                // R4c: a rename gives them the image's new name.
                if rename_targets.is_some() {
                    let new_image = member.destination.clone().unwrap_or_default();
                    let renamed = self.plan_renamed_sidecars(image, &new_image, image_paths, paths, &mut report)?;
                    members.extend(renamed);
                    continue;
                }
                let found = find_companions(&*self.fs, image)?;
                for companion in found.carried() {
                    // The group's own sidecar was handled above. Two images never own the same companion.
                    if listed(paths, &companion.path) {
                        continue;
                    }
                    members.extend(match destination_folder.as_deref() {
                        Some(folder) => {
                            let target = combine(folder, get_file_name(&companion.path));
                            self.plan_sidecar(&companion.path, target, &mut report)?
                        }
                        None => self.plan_recycle_sidecar(&companion.path, &mut report),
                    });
                }
                for left in found
                    .left_behind()
                    .map(|companion| &companion.path)
                    .chain(&found.unresolved)
                {
                    if !listed(paths, left) {
                        report.left_behind.push(left.clone());
                    }
                }
            }
        }
        // Rust-only: what a Move or Copy meets at the destination is said, never refused.
        if carrying && destination_folder.is_some() {
            for image in image_paths {
                let target = members
                    .iter()
                    .find(|member| eq_ignore_case(&member.source, image))
                    .and_then(|member| member.destination.as_deref());
                if let Some(target) = target {
                    self.note_arrival(image, target, &members, &mut report);
                }
            }
        }

        // the bin of each volume must hold all of that volume's members together.
        if operation == FileOperationType::Recycle {
            if carrying {
                members = self.keep_fitting_sidecars(members, &mut report);
            }
            if let Some(overflow) = errors::first_overflow(&*self.recycle_bin, &members) {
                return Err(
                    io::Error::other(self.texts.core_recycle_bin_cannot_hold(get_file_name(&overflow.source))).into(),
                );
            }
        }
        run.manifest = members;

        if let Some(folder) = &destination_folder {
            run.created_folders = self.create_destination_folder(folder)?;
        }
        let (committed, journal_error) = self.run_manifest(operation, cancel, group_id, run)?;
        let any_permanent = run.manifest.iter().any(|member| member.permanent);
        report.not_recycled.append(&mut run.kept);
        report.recycle_unconfirmed.append(&mut run.unconfirmed);
        let complete = run
            .manifest
            .iter()
            .map(|member| CaptureGroupMemberResult::new(member.clone(), true, false))
            .collect();
        Ok(CaptureGroupActionResult {
            journal_persisted: journal_error.is_none(),
            journal_error,
            permanently_deleted: operation == FileOperationType::Recycle && any_permanent,
            skipped_missing: (!run.missing.is_empty()).then(|| run.missing.clone()),
            companions: carrying.then(|| Box::new(report)),
            ..CaptureGroupActionResult::new(
                true,
                false,
                operation,
                group_id,
                Some(Box::new(committed)),
                complete,
                None,
            )
        })
    }

    /// The journaled half of a group action: ONE Prepared manifest line, the members in order, then Committed. An `Err`
    /// leaves `run` for [`Self::group_failure`].
    fn run_manifest<'a>(
        &'a self,
        operation: FileOperationType,
        cancel: &CancelToken,
        group_id: &str,
        run: &mut GroupRun<'a>,
    ) -> Result<(JournalEntry, Option<String>), ActionFailure> {
        let Some(first_member) = run.manifest.first() else {
            return Err(io::Error::other(self.texts.core_file_action_group_needs_two_paths()).into());
        };
        let all_permanent = run.manifest.iter().all(|member| member.permanent);
        let any_permanent = run.manifest.iter().any(|member| member.permanent);
        let prepared = JournalEntry {
            id: new_guid_n(),
            op_type: operation,
            state: JournalState::Prepared,
            source: first_member.source.clone(),
            destination: first_member.destination.clone(),
            size: first_member.size,
            last_write_utc: first_member.last_write_utc,
            timestamp_utc: JournalDateTime::utc(self.clock.utc_now()),
            error: None,
            error_code: None,
            permanent: (all_permanent && any_permanent).then_some(true),
            undo: None,
            group_id: Some(group_id.to_owned()),
            group_members: Some(run.manifest.clone()),
        };
        run.tx
            .insert(JournalTransaction::new(&self.journal, &*self.clock, prepared, None))
            .begin()?;

        // members in manifest order.
        for (index, member) in run.manifest.iter().enumerate() {
            // Rust-only (R4b): a sidecar never fails a Delete; one that cannot go stays and is reported.
            if run.carrying && operation == FileOperationType::Recycle && index > 0 && is_companion_path(&member.source)
            {
                match self.delete_sidecar(member, cancel) {
                    SidecarDelete::Done => run.done.push(member.clone()),
                    SidecarDelete::Unconfirmed => {
                        run.done.push(member.clone());
                        run.unconfirmed.push(member.source.clone());
                    }
                    SidecarDelete::Stays => run.kept.push(member.source.clone()),
                }
                continue;
            }
            cancel.check()?;
            // the manifest holds the preflight fingerprint; a member replaced or removed
            // since then is not moved or copied. Checked before it counts as in flight.
            if matches!(operation, FileOperationType::Move | FileOperationType::Copy) {
                self.verify_source_unchanged(
                    &member.source,
                    member.destination.as_deref(),
                    member.size,
                    member.last_write_utc.value,
                )?;
            }
            run.in_flight = Some(member.clone());
            run.proof = CopyCreationProof::new();
            let source = Path::new(&member.source);
            let destination = member.destination.as_deref().unwrap_or_default();
            match operation {
                FileOperationType::Copy => {
                    hand_off(cancel)?;
                    if !self
                        .fs
                        .try_copy_new_with_proof(source, Path::new(destination), &run.proof)?
                    {
                        return Err(
                            io::Error::other(self.texts.core_file_action_destination_exists(destination)).into(),
                        );
                    }
                    let copied = self.fs.try_get_file_stat(Path::new(destination))?;
                    if let Some(copied) = copied {
                        let created = CreatedCopy {
                            stat: copied,
                            identity: proven_identity(&run.proof, &copied, member.last_write_utc.value),
                        };
                        run.created_copies.insert(ignore_case_key(destination), created);
                    }
                    self.verify_group_destination(member, copied.as_ref())?;
                }
                FileOperationType::Move => {
                    match &self.move_override {
                        // C# awaits the override directly, with no token: no hand-off check.
                        Some(move_override) => move_override(source, Path::new(destination))?,
                        None => {
                            hand_off(cancel)?;
                            self.fs.move_file(source, Path::new(destination))?;
                        }
                    }
                    self.verify_group_move(member)?;
                }
                FileOperationType::Recycle => {
                    hand_off(cancel)?;
                    // DIVERGENCE (hardening, no C# test: intentional): C# goes from the preflight straight to the
                    // shell call for every member. Re-stat right before each mutation (like the single path and the
                    // group retry) so a member replaced or removed after the Prepared line is never recycled or
                    // deleted for good under the old fingerprint, and a vanished one is not counted as done.
                    match self.fs.try_get_file_stat(source)? {
                        None => return Err(self.source_missing(&member.source).into()),
                        Some(now) if !same_fingerprint(&now, member.size, &member.last_write_utc) => {
                            return Err(self.coded_error(errors::VERIFY_SIZE_CHANGED).into());
                        }
                        Some(_) => {}
                    }
                    // a member planned as a permanent delete whose drive now has a bin is not
                    // deleted for good.
                    if member.permanent && self.recycle_bin.can_recycle(source) {
                        return Err(self.coded_error(errors::VERIFY_SIZE_CHANGED).into());
                    }
                    if member.permanent {
                        self.recycle_bin.delete_permanently(source)?;
                    } else {
                        self.recycle_bin.send_to_recycle_bin(source)?;
                    }
                    if self.fs.file_exists(source) {
                        return Err(self.coded_error(errors::SOURCE_STILL_EXISTS_AFTER_RECOVERY).into());
                    }
                }
            }
            run.done.push(member.clone());
            run.in_flight = None;
        }

        let Some(tx) = run.tx.as_mut() else {
            // Unreachable: inserted above.
            return Err(io::Error::other(self.texts.core_file_action_group_needs_two_paths()).into());
        };
        // R4b: the Committed line lists only what went.
        run.manifest.retain(|member| !run.kept.contains(&member.source));
        tx.drop_members(&run.kept);
        tx.mark_mutation_completed();
        Ok(tx.commit())
    }

    /// Rust-only (R4b): one sidecar of a Delete. It only goes while it is still the file the preflight saw, and only
    /// into a bin (permanently only for a capture's own sidecar, confirmed for a drive that still has no bin).
    fn delete_sidecar(&self, member: &JournalGroupMember, cancel: &CancelToken) -> SidecarDelete {
        let source = Path::new(&member.source);
        let unchanged = matches!(self.stat(&member.source), Ok(Some(now))
            if same_fingerprint(&now, member.size, &member.last_write_utc));
        if cancel.is_canceled() || !unchanged || member.permanent == self.recycle_bin.can_recycle(source) {
            return SidecarDelete::Stays;
        }
        let outcome = if member.permanent {
            self.recycle_bin.delete_permanently(source)
        } else {
            self.recycle_bin.send_to_recycle_bin(source)
        };
        if self.fs.file_exists(source) {
            SidecarDelete::Stays
        } else if outcome.is_ok() || member.permanent {
            SidecarDelete::Done
        } else {
            SidecarDelete::Unconfirmed
        }
    }

    /// Rust-only (P-498): whether a sidecar the group lists also belongs to a photo outside the group, or its name is
    /// ambiguous.
    fn owned_outside_group(&self, image_paths: &[String], sidecar: &str) -> io::Result<bool> {
        for image in image_paths {
            let found = find_companions(&*self.fs, image)?;
            let held = found
                .left_behind()
                .map(|companion| &companion.path)
                .chain(&found.unresolved)
                .any(|path| eq_ignore_case(path, sidecar));
            if held {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Rust-only: notes what the sidecars meet where `photo` arrives as `target` (Move or Copy, before anything is
    /// moved): files already there that the photo will share or take over, and its own `travelling` sidecars that a RAW
    /// there will share. It never refuses: a folder that cannot be listed (or does not exist yet) says nothing.
    fn note_arrival(&self, photo: &str, target: &str, travelling: &[JournalGroupMember], report: &mut CompanionReport) {
        let Ok((found, other_raw)) = find_companions_with_other_raw(&*self.fs, target) else {
            return;
        };
        let base = get_file_name_without_extension(photo);
        let base_named = |path: &str| eq_ignore_case(get_file_name_without_extension(path), base);
        for companion in &found.companions {
            let path = &companion.path;
            // Beside a RAW, a photo that is not one does not own the base-named files.
            if other_raw && !is_sidecar_owning_raw(target) && base_named(path) {
                continue;
            }
            // An identical one is already reported as staying in the source.
            if report
                .already_there
                .iter()
                .any(|own| eq_ignore_case(get_file_name(own), get_file_name(path)))
            {
                continue;
            }
            push_once(&mut report.adopted, path);
        }
        if other_raw {
            let own: Vec<String> = travelling
                .iter()
                .map(|member| &member.source)
                .chain(&report.already_there)
                .filter(|path| is_companion_path(path) && base_named(path))
                .cloned()
                .collect();
            for path in &own {
                push_once(&mut report.shared_there, path);
            }
        }
    }

    /// Rust-only (R4b): what a Delete of one photo takes with it. Nothing is changed; `Err` (the folder cannot be
    /// listed) stops the action before any journal line. A permanently deleted photo takes no sidecar.
    fn plan_recycle_companions(&self, photo: &JournalGroupMember) -> io::Result<CompanionPlan> {
        let found = find_companions(&*self.fs, &photo.source)?;
        let mut report = CompanionReport {
            left_behind: found
                .left_behind()
                .map(|companion| companion.path.clone())
                .chain(found.unresolved.iter().cloned())
                .collect(),
            ..CompanionReport::default()
        };
        let mut members = vec![photo.clone()];
        for companion in found.carried() {
            if photo.permanent {
                report.not_recycled.push(companion.path.clone());
            } else {
                members.extend(self.plan_recycle_sidecar(&companion.path, &mut report));
            }
        }
        let mut sidecars = self.keep_fitting_sidecars(members, &mut report);
        sidecars.retain(|member| member.source != photo.source);
        Ok(CompanionPlan { sidecars, report })
    }

    /// Rust-only (R4b): one sidecar as a Delete member; `None` (recorded in `report`) when it cannot be inspected or
    /// has no Recycle Bin.
    fn plan_recycle_sidecar(&self, source: &str, report: &mut CompanionReport) -> Option<JournalGroupMember> {
        match self.stat(source) {
            Ok(Some(stat)) if self.recycle_bin.can_recycle(Path::new(source)) => Some(JournalGroupMember {
                source: source.to_owned(),
                destination: None,
                size: size_of(&stat),
                last_write_utc: JournalDateTime::utc(stat.last_write_utc),
                permanent: false,
            }),
            _ => {
                report.not_recycled.push(source.to_owned());
                None
            }
        }
    }

    /// Rust-only (R4b): `members` without the sidecars the Recycle Bin cannot hold together with the files before
    /// them (recorded in `report`). Photos are always kept: their own capacity check follows.
    fn keep_fitting_sidecars(
        &self,
        members: Vec<JournalGroupMember>,
        report: &mut CompanionReport,
    ) -> Vec<JournalGroupMember> {
        let (sidecars, mut kept): (Vec<_>, Vec<_>) = members
            .into_iter()
            .partition(|member| is_companion_path(&member.source));
        for sidecar in sidecars {
            kept.push(sidecar);
            if errors::first_overflow(&*self.recycle_bin, &kept).is_some() {
                report.not_recycled.extend(kept.pop().map(|member| member.source));
            }
        }
        kept
    }

    /// Rust-only (R4a): what carrying means for one photo. Nothing is changed; `Err` stops the action before any
    /// journal line.
    fn plan_companions(&self, photo: &str, destination_folder: &str) -> io::Result<CompanionPlan> {
        let found = find_companions(&*self.fs, photo)?;
        let mut plan = CompanionPlan::default();
        plan.report.left_behind = found
            .left_behind()
            .map(|companion| companion.path.clone())
            .chain(found.unresolved.iter().cloned())
            .collect();
        for companion in found.carried() {
            let target = combine(destination_folder, get_file_name(&companion.path));
            plan.sidecars
                .extend(self.plan_sidecar(&companion.path, target, &mut plan.report)?);
        }
        Ok(plan)
    }

    /// Rust-only (R4c): what carrying means for the rename of one photo. Nothing is changed; `Err` stops the rename
    /// before any journal line.
    fn plan_renamed_companions(&self, photo: &str, new_photo: &str) -> io::Result<CompanionPlan> {
        let mut plan = CompanionPlan::default();
        let leaving = [photo.to_owned()];
        plan.sidecars = self.plan_renamed_sidecars(photo, new_photo, &leaving, &leaving, &mut plan.report)?;
        Ok(plan)
    }

    /// Rust-only (R4c): the sidecars of `photo` that take its new name along: `<base>.xmp`/`.acr` only while the new
    /// name would make them this photo's alone, `<file>.<ext>.xmp` always. `leaving` are the photos renamed by this
    /// action, `listed` the files the caller handles itself.
    fn plan_renamed_sidecars(
        &self,
        photo: &str,
        new_photo: &str,
        leaving: &[String],
        listed: &[String],
        report: &mut CompanionReport,
    ) -> io::Result<Vec<JournalGroupMember>> {
        let found = find_companions(&*self.fs, photo)?;
        let is_listed = |path: &str| listed.iter().any(|other| eq_ignore_case(other, path));
        for left in found
            .left_behind()
            .map(|companion| &companion.path)
            .chain(&found.unresolved)
        {
            if !is_listed(left) {
                report.left_behind.push(left.clone());
            }
        }
        let directory = get_directory_name(new_photo).unwrap_or_default();
        let mut sidecars = Vec::new();
        for companion in found.carried() {
            if is_listed(&companion.path) {
                continue;
            }
            let name = get_file_name(&companion.path);
            let base_named = eq_ignore_case(
                get_file_name_without_extension(name),
                get_file_name_without_extension(photo),
            );
            if base_named && !would_own_base(&*self.fs, new_photo, leaving)? {
                report.name_taken.push(companion.path.clone());
                continue;
            }
            let stem = if base_named {
                get_file_name_without_extension(new_photo)
            } else {
                get_file_name(new_photo)
            };
            let new_name = format!("{stem}{}", get_extension(name));
            if RenameNamePolicy::check_file_name(Some(&new_name)) != RenameNameProblem::None
                || RenameNamePolicy::exceeds_path_budget(&companion.path, &new_name, false)
            {
                return Err(io::Error::other(
                    self.texts.core_file_action_rename_invalid_name(&new_name),
                ));
            }
            sidecars.extend(self.plan_renamed_sidecar(&companion.path, combine(&directory, &new_name), report)?);
        }
        Ok(sidecars)
    }

    /// Rust-only (R4c): like [`Self::plan_sidecar`] for a new name in the same folder (a case-only rename is not a
    /// file in the way).
    fn plan_renamed_sidecar(
        &self,
        source: &str,
        target: String,
        report: &mut CompanionReport,
    ) -> io::Result<Option<JournalGroupMember>> {
        let Some(stat) = self.stat(source)? else {
            return Err(io::Error::other(
                self.texts.file_action_sidecar_unreadable_on_rename(source),
            ));
        };
        let (conflict, already_named) = CaseOnlyRename::probe_target(&*self.fs, source, &target)?;
        if already_named {
            return Ok(None);
        }
        if conflict {
            if self.same_content(source, &stat, &target)? {
                report.already_there.push(source.to_owned());
                return Ok(None);
            }
            return Err(io::Error::other(
                self.texts.file_action_sidecar_differs_on_rename(&target),
            ));
        }
        Ok(Some(JournalGroupMember {
            source: source.to_owned(),
            destination: Some(target),
            size: size_of(&stat),
            last_write_utc: JournalDateTime::utc(stat.last_write_utc),
            permanent: false,
        }))
    }

    /// One sidecar: the member to carry; `None` when the destination already holds the identical file (recorded in
    /// `report`); an error when it holds a different one or the sidecar cannot be inspected.
    fn plan_sidecar(
        &self,
        source: &str,
        target: String,
        report: &mut CompanionReport,
    ) -> io::Result<Option<JournalGroupMember>> {
        let Some(stat) = self.stat(source)? else {
            return Err(io::Error::other(self.texts.file_action_sidecar_unreadable(source)));
        };
        if self.fs.file_exists(Path::new(&target)) {
            if self.same_content(source, &stat, &target)? {
                report.already_there.push(source.to_owned());
                return Ok(None);
            }
            return Err(io::Error::other(self.texts.file_action_sidecar_differs(&target)));
        }
        Ok(Some(JournalGroupMember {
            source: source.to_owned(),
            destination: Some(target),
            size: size_of(&stat),
            last_write_utc: JournalDateTime::utc(stat.last_write_utc),
            permanent: false,
        }))
    }

    /// Byte equality; a target that cannot be inspected is not identical.
    pub(super) fn same_content(&self, source: &str, source_stat: &FileStat, target: &str) -> io::Result<bool> {
        if self.stat(target)?.is_none_or(|stat| stat.length != source_stat.length) {
            return Ok(false);
        }
        let read = |path: &str| -> io::Result<Vec<u8>> {
            let mut bytes = Vec::new();
            self.fs
                .open_read_shared(Path::new(path), 64 * 1024)?
                .read_to_end(&mut bytes)?;
            Ok(bytes)
        };
        Ok(read(source)? == read(target)?)
    }

    /// Rust-only (R4a..R4c): a single Move/Copy/Delete/Rename that has sidecars runs as a group manifest (photo first)
    /// with the group's compensation, and reports as the single action it is for the caller. `destination_folder` is
    /// `None` for a Delete and for a rename.
    fn run_with_companions(
        &self,
        operation: FileOperationType,
        cancel: &CancelToken,
        destination_folder: Option<&str>,
        photo: JournalGroupMember,
        plan: CompanionPlan,
    ) -> FileActionResult {
        let source = photo.source.clone();
        let destination = photo.destination.clone();
        let (size, last_write) = (photo.size, photo.last_write_utc.value);
        let mut report = plan.report;
        let group_id = new_guid_n();
        let mut run = GroupRun::new();
        run.carrying = true;
        run.single_photo = true;
        run.renaming = destination_folder.is_none() && operation == FileOperationType::Move;
        run.manifest.push(photo);
        run.manifest.extend(plan.sidecars);
        let outcome = destination_folder
            .map_or_else(|| Ok(Vec::new()), |folder| self.create_destination_folder(folder))
            .map_err(ActionFailure::from)
            .and_then(|created| {
                run.created_folders = created;
                self.run_manifest(operation, cancel, &group_id, &mut run)
            });
        let result = |succeeded: bool, error: Option<String>| {
            FileActionResult::new(
                succeeded,
                operation,
                source.clone(),
                destination.clone(),
                size,
                last_write,
                error,
            )
        };
        match outcome {
            Ok((_, journal_error)) => {
                report.members = std::mem::take(&mut run.manifest);
                report.not_recycled.append(&mut run.kept);
                report.recycle_unconfirmed.append(&mut run.unconfirmed);
                FileActionResult {
                    journal_persisted: journal_error.is_none(),
                    journal_error,
                    companions: Some(Box::new(report)),
                    ..result(true, None)
                }
            }
            Err(failure) => {
                let (failed, stuck) = self.group_failure(operation, &group_id, &mut run, failure);
                let left = self.leftovers(
                    failed.error.unwrap_or_default(),
                    operation,
                    &run,
                    &failed.members,
                    stuck,
                );
                FileActionResult {
                    journal_persisted: failed.journal_persisted,
                    journal_error: failed.journal_error,
                    source_removed: left.source_removed,
                    rollback_incomplete: left.rollback_incomplete,
                    journal_refused: failed.journal_refused,
                    ..result(false, Some(left.message))
                }
            }
        }
    }

    /// Rust-only (R4a): what a failed action that carried sidecars left out of place. When something is, `message` is
    /// followed by the names: the files this action left at the destination and, when a photo left its folder, the
    /// files still in the source folder.
    fn leftovers(
        &self,
        mut message: String,
        operation: FileOperationType,
        run: &GroupRun<'_>,
        states: &[CaptureGroupMemberResult],
        stuck: usize,
    ) -> Leftovers {
        let names = |wanted: &dyn Fn(&CaptureGroupMemberResult) -> bool| {
            states
                .iter()
                .filter(|state| wanted(state))
                .map(|state| {
                    // R4c: a file a rename left half way is known by its new name.
                    match state.member.destination.as_deref() {
                        Some(destination) if run.renaming && state.destination_exists => get_file_name(destination),
                        _ => get_file_name(&state.member.source),
                    }
                })
                .collect::<Vec<_>>()
                .join(", ")
        };
        // Only what this action may have put there: a file that merely blocked a member is not named.
        let at_destination = names(&|state| {
            let done = run.done.contains(&state.member);
            let in_flight = run.in_flight.as_ref() == Some(&state.member)
                && if operation == FileOperationType::Copy {
                    run.proof.destination_created()
                } else {
                    // Gone from the source, or the copy a move across volumes left beside a source that is held open.
                    !state.source_exists || self.is_moved_copy(&state.member)
                };
            state.destination_exists && (done || in_flight)
        });
        // A photo that could not be put back (or that a Delete took before it failed) must not return to the review list.
        let source_removed = operation != FileOperationType::Copy
            && run.tx.as_ref().is_some_and(JournalTransaction::is_prepared)
            && run.manifest.iter().any(|member| {
                !is_companion_path(&member.source)
                    && !CaseOnlyRename::exists_as(&*self.fs, &member.source, member.destination.as_deref())
                        .unwrap_or(true)
            });
        let rollback_incomplete = stuck > 0 || source_removed || !at_destination.is_empty();
        if !at_destination.is_empty() {
            let left = if run.renaming {
                self.texts.file_action_left_renamed(&at_destination)
            } else {
                self.texts.file_action_left_at_destination(&at_destination)
            };
            message = format!("{message} {left}");
        }
        if source_removed {
            let in_source = names(&|state| state.source_exists);
            if !in_source.is_empty() {
                let left = if run.renaming {
                    self.texts.file_action_left_not_renamed(&in_source)
                } else {
                    self.texts.file_action_left_in_source(&in_source)
                };
                message = format!("{message} {left}");
            }
        }
        Leftovers {
            message,
            source_removed,
            rollback_incomplete,
        }
    }

    /// Whether the member's destination holds the member's own file (its size and write time).
    fn is_moved_copy(&self, member: &JournalGroupMember) -> bool {
        member.destination.as_deref().is_some_and(|destination| {
            matches!(self.stat(destination), Ok(Some(stat))
                if matches_moved_destination(&stat, member.size, member.last_write_utc.value))
        })
    }

    /// The C# `catch (Exception ex)` of `ExecuteGroupAsync`. The "unexpected exception type" arm has no
    /// twin: see [`Self::execute_group`]. Also returns how many members could not be put back.
    fn group_failure(
        &self,
        operation: FileOperationType,
        group_id: &str,
        run: &mut GroupRun<'_>,
        failure: ActionFailure,
    ) -> (CaptureGroupActionResult, usize) {
        let prepared = run.tx.as_ref().is_some_and(JournalTransaction::is_prepared);
        let journal_refused = run.tx.is_some() && !prepared;
        if !prepared {
            self.remove_created_empty_folders(&run.created_folders);
        }
        // compensate first (the outcome decides what the journal says). Recycle is never compensated.
        let mut stuck = 0;
        if prepared {
            match operation {
                FileOperationType::Copy => {
                    stuck = self.remove_created_copies(
                        &run.done,
                        run.in_flight.as_ref(),
                        run.proof.destination_created(),
                        &run.created_copies,
                    );
                }
                FileOperationType::Move => stuck = self.restore_moved_members(&run.done, run.in_flight.as_ref()),
                FileOperationType::Recycle => {}
            }
        }
        let states: Vec<CaptureGroupMemberResult> = run
            .manifest
            .iter()
            .map(|member| self.inspect_group_member(operation, member, &failure.message))
            .collect();
        // only the user message carries the rollback note; the journal keeps the ORIGINAL failure.
        let message = if stuck > 0 {
            self.texts.core_group_action_rollback_failed(&failure.message, stuck)
        } else {
            failure.message.clone()
        };
        // fully rolled back = every member provably back in its original state.
        let rolled_back = stuck == 0
            && !states.is_empty()
            && prepared
            && matches!(operation, FileOperationType::Move | FileOperationType::Copy)
            && states.iter().all(|state| {
                state.state_known
                    && !state.completed
                    && !state.conflict
                    && state.source_exists
                    && !state.destination_exists
            });
        // Rust-only (R4b): a Delete of one photo cancelled before any file went leaves no Recovery line, like the plain
        // single Delete. A capture group keeps the C# Failed line.
        let cancelled_untouched = run.single_photo
            && operation == FileOperationType::Recycle
            && prepared
            && is_canceled(&failure.error)
            && run
                .manifest
                .iter()
                .all(|member| self.is_untouched(&member.source, member.size, member.last_write_utc.value, None));
        let (entry, journal_error) = match run.tx.as_mut() {
            Some(tx) if rolled_back || cancelled_untouched => tx.dismiss_rolled_back(),
            Some(tx) => tx.fail(&failure.error),
            None => (None, None),
        };
        let permanently_deleted = operation == FileOperationType::Recycle
            && states.iter().any(|state| state.completed && state.member.permanent);
        let result = CaptureGroupActionResult {
            journal_persisted: journal_error.is_none(),
            journal_error,
            permanently_deleted,
            journal_refused,
            skipped_missing: (!run.missing.is_empty()).then(|| run.missing.clone()),
            ..CaptureGroupActionResult::new(
                false,
                false,
                operation,
                group_id,
                entry.map(Box::new),
                states,
                Some(message),
            )
        };
        (result, stuck)
    }

    /// The Prepared line of a single action. TimestampUtc from the SERVICE clock.
    #[allow(clippy::too_many_arguments)] // one argument per JournalEntry field the single action sets
    fn prepared_entry(
        &self,
        id: &str,
        operation: FileOperationType,
        source: &str,
        destination: Option<String>,
        size: i64,
        last_write_utc: DateTimeUtc,
        permanent: Option<bool>,
    ) -> JournalEntry {
        JournalEntry {
            id: id.to_owned(),
            op_type: operation,
            state: JournalState::Prepared,
            source: source.to_owned(),
            destination,
            size,
            last_write_utc: JournalDateTime::utc(last_write_utc),
            timestamp_utc: JournalDateTime::utc(self.clock.utc_now()),
            error: None,
            error_code: None,
            permanent,
            undo: None,
            group_id: None,
            group_members: None,
        }
    }

    /// C# `new FileNotFoundException(Tr.CoreFileActionSourceMissing(path), path)`: kind `NotFound`.
    fn source_missing(&self, path: &str) -> io::Error {
        io::Error::new(
            io::ErrorKind::NotFound,
            self.texts.core_file_action_source_missing(path),
        )
    }

    /// C# `CreateDestinationFolder` (lines 290-302): walks up from `trim_ending_directory_separator(destination_folder)`
    /// while the text is non-empty and `!directory_exists(folder)`, collecting each missing folder (deepest first; the
    /// walk uses `dotnet_path::get_directory_name`, `None` ends it), THEN calls `create_directory(destination_folder)`
    /// (the untrimmed text). Returns the folders this call brought into existence. A `create_directory` error is returned
    /// (C# exception) and nothing is returned as created.
    fn create_destination_folder(&self, destination_folder: &str) -> io::Result<Vec<String>> {
        let mut missing = Vec::new();
        let mut folder = Some(trim_ending_directory_separator(destination_folder).to_owned());
        while let Some(current) = folder {
            if current.is_empty() || self.fs.directory_exists(Path::new(&current)) {
                break;
            }
            folder = get_directory_name(&current);
            missing.push(current);
        }
        self.fs.create_directory(Path::new(destination_folder))?;
        Ok(missing)
    }

    /// C# `RemoveCreatedEmptyFolders` (lines 308-321): for each folder in order, `try_delete_empty_directory`; stop at the
    /// first `false`. Never fails (the Rust trait method cannot fail).
    fn remove_created_empty_folders(&self, created_folders: &[String]) {
        for folder in created_folders {
            if !self.fs.try_delete_empty_directory(Path::new(folder)) {
                return;
            }
        }
    }

    /// C# `RemoveCreatedCopies` (lines 332-382): Copy compensation. `created_copies` is keyed by
    /// `crate::text::ignore_case_key(destination)` (C# `StringComparer.OrdinalIgnoreCase`). Returns the number of files
    /// that could not be cleaned up ("stuck"). A copy is deleted only while it is still exactly the file observed
    /// right after this call created it; sources and the bin are never touched.
    fn remove_created_copies(
        &self,
        done: &[JournalGroupMember],
        in_flight: Option<&JournalGroupMember>,
        in_flight_destination_is_ours: bool,
        created_copies: &HashMap<String, CreatedCopy>,
    ) -> usize {
        let mut stuck = 0;
        for member in done.iter().rev() {
            // `Ok(true)` = stuck; any error = stuck (C# catch).
            let attempt = || -> io::Result<bool> {
                let destination = member_destination(member)?;
                let Some(stat) = self.stat(destination)? else {
                    return Ok(false);
                };
                let ours = created_copies.get(&ignore_case_key(destination)).filter(|created| {
                    length_is(&stat, member.size) && partial_cleanup::is_same_file(&stat, &created.stat)
                });
                let Some(created) = ours else {
                    return Ok(true);
                };
                self.delete_and_confirm(destination, created)
            };
            if attempt().unwrap_or(true) {
                stuck += 1;
            }
        }

        // The in-flight member only when the copy implementation proved it created the destination; its size is
        // NOT compared (a short own copy is deleted).
        if let Some(partial) = in_flight.and_then(|member| member.destination.as_deref()) {
            if in_flight_destination_is_ours {
                let attempt = || -> io::Result<bool> {
                    let Some(now) = self.stat(partial)? else {
                        return Ok(false);
                    };
                    let ours = created_copies
                        .get(&ignore_case_key(partial))
                        .filter(|created| partial_cleanup::is_same_file(&now, &created.stat));
                    let Some(created) = ours else {
                        return Ok(true); // not the file this operation created (or never observed): kept
                    };
                    self.delete_and_confirm(partial, created)
                };
                if attempt().unwrap_or(true) {
                    stuck += 1;
                }
            }
        }
        stuck
    }

    /// Removes the copy, then "is it still there?" (`Ok(true)` = stuck). Differs from C# on purpose (P-473): size and
    /// time, read by path, also match a file put there right after the copy, so the file system must prove it is ours.
    fn delete_and_confirm(&self, path: &str, created: &CreatedCopy) -> io::Result<bool> {
        if !self
            .fs
            .delete_created_copy(Path::new(path), created.identity, &created.stat)?
        {
            return Ok(true);
        }
        Ok(self.fs.file_exists(Path::new(path)))
    }

    /// C# `RestoreMovedMembers` (lines 394-433): Move compensation, with the plain `FileSystem::move_file` (never the
    /// override). Candidates: the in-flight member first (`was_done = false`), then `done` in REVERSE order. Returns stuck.
    /// The in-flight destination is never deleted.
    fn restore_moved_members(&self, done: &[JournalGroupMember], in_flight: Option<&JournalGroupMember>) -> usize {
        let candidates = in_flight
            .map(|member| (member, false))
            .into_iter()
            .chain(done.iter().rev().map(|member| (member, true)));
        let mut stuck = 0;
        for (member, was_done) in candidates {
            // `Ok(true)` = stuck; any error = stuck (C# catch).
            let attempt = || -> io::Result<bool> {
                let destination_path = member_destination(member)?;
                let source = CaseOnlyRename::stat_as(&*self.fs, &member.source, Some(destination_path))?;
                let destination = CaseOnlyRename::stat_as(&*self.fs, destination_path, Some(&member.source))?;
                let destination = match (source, destination) {
                    (Some(_), None) => return Ok(false), // already back
                    // Both present (a conflict) or neither (lost): only a finished member counts as stuck.
                    (Some(_), Some(_)) | (None, None) => return Ok(was_done),
                    (None, Some(destination)) => destination,
                };
                // tolerant of a destination volume that rounds the write time (FAT 2 s).
                if !matches_moved_destination(&destination, member.size, member.last_write_utc.value) {
                    return Ok(true);
                }
                self.fs
                    .move_file(Path::new(destination_path), Path::new(&member.source))?;
                let back = CaseOnlyRename::stat_as(&*self.fs, &member.source, Some(destination_path))?;
                Ok(!back.is_some_and(|back| length_is(&back, member.size))
                    || CaseOnlyRename::exists_as(&*self.fs, destination_path, Some(&member.source))?)
            };
            if attempt().unwrap_or(true) {
                stuck += 1;
            }
        }
        stuck
    }

    /// C# `VerifySourceUnchanged`: the source is still exactly the file the preflight saw (size and write time,
    /// same volume, so an exact compare). Missing is the usual source-missing error, a different file the coded
    /// `VERIFY_SIZE_CHANGED`. Fails before anything is mutated.
    fn verify_source_unchanged(
        &self,
        source: &str,
        destination: Option<&str>,
        size: i64,
        last_write_utc: DateTimeUtc,
    ) -> io::Result<()> {
        let stat =
            CaseOnlyRename::stat_as(&*self.fs, source, destination)?.ok_or_else(|| self.source_missing(source))?;
        if !length_is(&stat, size) || stat.last_write_utc != last_write_utc {
            return Err(self.coded_error(errors::VERIFY_SIZE_CHANGED));
        }
        Ok(())
    }

    /// C# `VerifyGroupDestination` (lines 435-439): `destination` is `None` or its length differs from `member.size`
    /// (compare without wrapping: `i64::try_from(length) != Ok(size)`) => the coded error `VERIFY_SIZE_CHANGED`.
    fn verify_group_destination(&self, member: &JournalGroupMember, destination: Option<&FileStat>) -> io::Result<()> {
        if destination.is_some_and(|stat| length_is(stat, member.size)) {
            Ok(())
        } else {
            Err(self.coded_error(errors::VERIFY_SIZE_CHANGED))
        }
    }

    /// C# `VerifyGroupMove` (lines 441-445): `file_exists(source)` => coded `MOVE_SOURCE_NOT_REMOVED`; else
    /// [`Self::verify_group_destination`] on a fresh `try_get_file_stat(destination)`;
    /// a stat that fails is the action's failure as-is (C# `GetFileStat` throws: no code, raw message).
    fn verify_group_move(&self, member: &JournalGroupMember) -> io::Result<()> {
        if CaseOnlyRename::exists_as(&*self.fs, &member.source, member.destination.as_deref())? {
            return Err(self.coded_error(errors::MOVE_SOURCE_NOT_REMOVED));
        }
        let destination = member
            .destination
            .as_deref()
            .map(|destination| CaseOnlyRename::stat_as(&*self.fs, destination, Some(&member.source)))
            .transpose()?
            .flatten();
        self.verify_group_destination(member, destination.as_ref())
    }

    /// C# `InspectGroupMember` (lines 447-477): the post-failure state of one member. `error` is the ORIGINAL failure's
    /// message. A stat error (P1 seam) => `completed: false, conflict: true, error: Some(err.to_string()),
    /// state_known: false` (source/destination_exists false).
    fn inspect_group_member(
        &self,
        operation: FileOperationType,
        member: &JournalGroupMember,
        error: &str,
    ) -> CaptureGroupMemberResult {
        let inspect = || -> io::Result<CaptureGroupMemberResult> {
            if operation == FileOperationType::Recycle {
                let source = self.stat(&member.source)?;
                let conflict = source.is_some_and(|source| {
                    !length_is(&source, member.size) || source.last_write_utc != member.last_write_utc.value
                });
                return Ok(CaptureGroupMemberResult {
                    error: source.is_some().then(|| error.to_owned()),
                    source_exists: source.is_some(),
                    ..CaptureGroupMemberResult::new(member.clone(), source.is_none(), conflict)
                });
            }

            let destination = match member.destination.as_deref() {
                Some(destination) => CaseOnlyRename::stat_as(&*self.fs, destination, Some(&member.source))?,
                None => None,
            };
            let source = CaseOnlyRename::stat_as(&*self.fs, &member.source, member.destination.as_deref())?;
            let destination_complete = destination.is_some_and(|destination| length_is(&destination, member.size));
            let completed = if operation == FileOperationType::Move {
                source.is_none() && destination_complete
            } else {
                destination_complete
            };
            // A Move member put back made a round trip through the destination volume: tolerant compare.
            // A Copy source never left its volume: exact.
            let source_unchanged = source.is_some_and(|source| {
                if operation == FileOperationType::Move {
                    matches_moved_destination(&source, member.size, member.last_write_utc.value)
                } else {
                    length_is(&source, member.size) && source.last_write_utc == member.last_write_utc.value
                }
            });
            let conflict = !completed && (!source_unchanged || destination.is_some());
            Ok(CaptureGroupMemberResult {
                error: (!completed).then(|| error.to_owned()),
                source_exists: source.is_some(),
                destination_exists: destination.is_some(),
                ..CaptureGroupMemberResult::new(member.clone(), completed, conflict)
            })
        };
        inspect().unwrap_or_else(|err| CaptureGroupMemberResult {
            error: Some(err.to_string()),
            state_known: false,
            ..CaptureGroupMemberResult::new(member.clone(), false, true)
        })
    }

    /// C# `RemovePartialCopy` (lines 739-740). Only called with a raised creation proof and an observed `created`
    /// stat. Differs from C# on purpose (P-473): the file system must prove the file is ours, never a delete by path.
    fn remove_partial_copy(
        &self,
        destination: &str,
        source_size: i64,
        created: &FileStat,
        identity: Option<FileIdentity>,
    ) {
        let destination = Path::new(destination);
        partial_cleanup::remove_if_partial_with(&*self.fs, destination, source_size, created, || {
            // A file that is not proven or cannot be deleted stays for Recovery under the Failed line.
            let _ = self.fs.delete_created_copy(destination, identity, created);
        });
    }

    /// C# `IsUntouched` (lines 744-756): the source stat is `Some` with `length == size` and
    /// `last_write_utc == last_write_utc` (EXACT ticks), and `destination` is `None` or `!file_exists(destination)`. A
    /// stat error (P1 seam) => `false`.
    fn is_untouched(&self, source: &str, size: i64, last_write_utc: DateTimeUtc, destination: Option<&str>) -> bool {
        match self.stat(source) {
            Ok(Some(stat)) => {
                length_is(&stat, size)
                    && stat.last_write_utc == last_write_utc
                    && destination.is_none_or(|destination| !self.fs.file_exists(Path::new(destination)))
            }
            _ => false,
        }
    }

    fn is_rename_untouched(
        &self,
        source: &str,
        size: i64,
        last_write_utc: DateTimeUtc,
        destination: Option<&str>,
    ) -> bool {
        let Some(destination) = destination else { return false };
        match CaseOnlyRename::stat_as(&*self.fs, source, Some(destination)) {
            Ok(Some(stat)) if length_is(&stat, size) && stat.last_write_utc == last_write_utc => {
                if CaseOnlyRename::is_case_only_pair(Some(source), Some(destination)) {
                    true
                } else {
                    self.fs.try_get_file_stat(Path::new(destination)).is_ok_and(|target| {
                        target.is_none_or(|target| !length_is(&target, size) || target.last_write_utc != last_write_utc)
                    })
                }
            }
            _ => false,
        }
    }

    /// The "stat that can fail" seam. C# `GetFileStat` returns `null` for
    /// a missing file and THROWS when the path cannot be inspected. Decided:
    /// `self.fs.try_get_file_stat(Path::new(path))`.
    fn stat(&self, path: &str) -> io::Result<Option<FileStat>> {
        self.fs.try_get_file_stat(Path::new(path))
    }

    /// `new JournalCodedException(code)`: `errors::JournalCodedError::new(code, message).into_io_error()` with
    /// `message = errors::text(code, &|key| self.journal.texts().localized(key))` (UI language; `code` is always one of
    /// the `errors` constants, so `text` cannot fail; an impossible `Err`
    /// falls back to the code itself, without a panic).
    /// `JournalTransaction::fail` later recognizes it (`errors::for_journal`) and stores the code + ENGLISH text.
    fn coded_error(&self, code: &'static str) -> io::Error {
        let texts = self.journal.texts();
        let message = errors::text(code, &|key| texts.localized(key)).unwrap_or_else(|_| code.to_owned());
        JournalCodedError::new(code, message).into_io_error()
    }
}

/// The copy's identity, only while `copied` (read by path after the copy closed) still carries the source's write time.
/// `CopyFileExW` keeps that time; a program that overwrites the copy in place keeps the file id but not the time.
fn proven_identity(proof: &CopyCreationProof, copied: &FileStat, source_time: DateTimeUtc) -> Option<FileIdentity> {
    proof
        .identity()
        .filter(|_| matches_moved_destination(copied, size_of(copied), source_time))
}

/// A destination this group Copy created: what it looked like right after, and which file it is.
struct CreatedCopy {
    stat: FileStat,
    identity: Option<FileIdentity>,
}

/// R4b: what happened to one sidecar of a Delete.
enum SidecarDelete {
    Done,
    /// Gone, although the bin reported a failure.
    Unconfirmed,
    Stays,
}

/// R4a: what [`FileActionService::leftovers`] found.
struct Leftovers {
    message: String,
    source_removed: bool,
    rollback_incomplete: bool,
}

/// The local state of one `ExecuteAsync` call (the C# locals the `catch` block reads).
struct SingleRun<'a> {
    operation_id: String,
    tx: Option<JournalTransaction<'a>>,
    destination_path: Option<String>,
    source_size: i64,
    source_last_write: DateTimeUtc,
    permanent: bool,
    /// raised by the copy implementation itself when it created the destination.
    proof: CopyCreationProof,
    /// the destination right after this Copy created it (ONE stat, reused for the verify and the cleanup).
    copied_stat: Option<FileStat>,
    /// Folders THIS call created for the destination (deepest first).
    created_folders: Vec<String>,
    rename_operation: bool,
    /// Rust-only (import): the file name of the copy when the caller chose it; then nothing is carried.
    copy_name: Option<String>,
    /// R4a: notes about sidecars that did not travel, for a photo that runs the single path.
    companions: Option<Box<CompanionReport>>,
}

/// R4a: the sidecars that travel with one photo, and what to say about the others.
#[derive(Default)]
struct CompanionPlan {
    sidecars: Vec<JournalGroupMember>,
    report: CompanionReport,
}

impl SingleRun<'_> {
    fn new(operation_id: String) -> Self {
        Self {
            operation_id,
            tx: None,
            destination_path: None,
            source_size: 0,
            source_last_write: DateTimeUtc::MIN,
            permanent: false,
            proof: CopyCreationProof::new(),
            copied_stat: None,
            created_folders: Vec::new(),
            rename_operation: false,
            copy_name: None,
            companions: None,
        }
    }
}

/// The local state of one `ExecuteGroupAsync` call (the C# locals the `catch` block reads).
struct GroupRun<'a> {
    tx: Option<JournalTransaction<'a>>,
    /// Empty until the preflight and the capacity check passed.
    manifest: Vec<JournalGroupMember>,
    missing: Vec<String>,
    /// Members whose operation finished and verified.
    done: Vec<JournalGroupMember>,
    /// The member being processed when the failure hit.
    in_flight: Option<JournalGroupMember>,
    /// Ownership of the in-flight Copy destination: only the copy implementation's proof counts.
    proof: CopyCreationProof,
    /// destination key -> what this operation created there (lookup only).
    created_copies: HashMap<String, CreatedCopy>,
    created_folders: Vec<String>,
    /// Rust-only (R4a): this action carries sidecars.
    carrying: bool,
    /// Rust-only (R4c): a same-folder rename, which words its leftovers by name, not by folder.
    renaming: bool,
    /// Rust-only (R4b): the manifest is one photo and its sidecars, not a capture group.
    single_photo: bool,
    /// Rust-only (R4b): sidecars a Delete left where they are.
    kept: Vec<String>,
    /// Rust-only (R4b): sidecars that are gone although the bin reported a failure.
    unconfirmed: Vec<String>,
}

impl GroupRun<'_> {
    fn new() -> Self {
        Self {
            tx: None,
            manifest: Vec::new(),
            missing: Vec::new(),
            done: Vec::new(),
            in_flight: None,
            proof: CopyCreationProof::new(),
            created_copies: HashMap::new(),
            created_folders: Vec::new(),
            carrying: false,
            renaming: false,
            single_photo: false,
            kept: Vec::new(),
            unconfirmed: Vec::new(),
        }
    }
}

/// The `await Task.Run(mutation, ct)` hand-off: a token already cancelled refuses to start the mutation.
fn hand_off(cancel: &CancelToken) -> Result<(), ActionFailure> {
    if cancel.is_canceled() {
        Err(ActionFailure::hand_off_canceled())
    } else {
        Ok(())
    }
}

/// `FileStat.Length` as the journal's `long` (saturating, never `as`).
pub(super) fn size_of(stat: &FileStat) -> i64 {
    i64::try_from(stat.length).unwrap_or(i64::MAX)
}

/// `stat.Length == size` without wrapping (a length above `i64::MAX` never matches).
fn length_is(stat: &FileStat, size: i64) -> bool {
    i64::try_from(stat.length) == Ok(size)
}

/// `member.Destination!`: a Move/Copy member always has one; a missing one is a failure (C# `ArgumentNullException`,
/// caught by the compensation as "stuck").
fn member_destination(member: &JournalGroupMember) -> io::Result<&str> {
    member
        .destination
        .as_deref()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Value cannot be null. (Parameter 'path')"))
}

/// `Path.GetFullPath(path)` as the action's failure (C# exception message).
fn full_path(path: &str) -> io::Result<String> {
    get_full_path(path).map_err(|err| path_error_to_io(err, path))
}

/// `destination_folder.StartsWith(source_folder.TrimEnd('\\') + "\\", OrdinalIgnoreCase)` (`TrimEnd` trims ALL trailing
/// backslashes; no `to_lowercase`).
pub(crate) fn is_inside_folder(destination_folder: &str, source_folder: &str) -> bool {
    let prefix = format!("{}\\", source_folder.trim_end_matches('\\'));
    ignore_case_key(destination_folder).starts_with(&ignore_case_key(&prefix))
}

/// C# `IsSamePath` (lines 771-776): both sides through `get_full_path` then `trim_ending_directory_separator`, compared
/// OrdinalIgnoreCase (`crate::text::eq_ignore_case`). The inputs are already full paths here, so the `Err` arm is never
/// reached in practice; it is returned, not swallowed (C# would throw into the action's catch).
fn is_same_path(first: &str, second: &str) -> Result<bool, PathError> {
    let first = get_full_path(first)?;
    let second = get_full_path(second)?;
    Ok(eq_ignore_case(
        trim_ending_directory_separator(&first),
        trim_ending_directory_separator(&second),
    ))
}

/// .NET `Path.Combine(first, second)` (two arguments, Windows): `second` rooted (`dotnet_path::is_path_rooted`) =>
/// `second`; `first` empty => `second`; `second` empty => `first`; else `first + second` when `first` ends with `'\\'`
/// or `'/'` (NOT `':'`: `"C:" + "x"` is `"C:\x"`), otherwise `first + "\\" + second`. No normalization of any kind.
/// Candidate for `text::dotnet_path` (open question 5).
pub(super) fn combine(first: &str, second: &str) -> String {
    if first.is_empty() {
        return second.to_owned();
    }
    if second.is_empty() {
        return first.to_owned();
    }
    if is_path_rooted(second) {
        return second.to_owned();
    }
    if first.ends_with(['\\', '/']) {
        format!("{first}{second}")
    } else {
        format!("{first}\\{second}")
    }
}

/// True when `err` is a cancellation: an `io::Error` wrapping `crate::sync::Canceled` (look through `get_ref()`, the
/// same rule as `errors::for_journal`). C# `ex is OperationCanceledException`.
fn is_canceled(err: &io::Error) -> bool {
    err.get_ref()
        .is_some_and(<dyn std::error::Error + Send + Sync>::is::<Canceled>)
}

/// One failure of an action: the C# `catch (Exception ex)` value, split in two because Rust cannot have both halves in
/// one `io::Error`:
///
/// * `error` goes to `JournalTransaction::fail` / `is_canceled`. A cancellation MUST be exactly
///   `io::Error::other(Canceled)` (or a fake's error wrapping `Canceled`): `errors::for_journal` recognizes ONLY a
///   `Canceled` directly inside the `io::Error`, and stores `CancelledByUser`. A wrapper type carrying its own text
///   would be journaled as an uncoded failure.
/// * `message` is C# `ex.Message`, used for the result's `error`, the member states and the rollback note:
///   `error.to_string()` for every non-cancellation; for a cancellation the .NET text of the place that raised it
///   ([`OPERATION_CANCELED_MESSAGE`] for `cancel.check()` and for a `Canceled` returned by a fake / the override,
///   [`TASK_CANCELED_MESSAGE`] for the `Task.Run(.., ct)` hand-off check). `Canceled`'s own Display
///   ("operation canceled") never reaches a result.
#[derive(Debug)]
struct ActionFailure {
    error: io::Error,
    message: String,
}

impl ActionFailure {
    /// The `await Task.Run(mutation, ct)` refusal: `io::Error::other(Canceled)` + [`TASK_CANCELED_MESSAGE`].
    fn hand_off_canceled() -> Self {
        Self {
            error: io::Error::other(Canceled),
            message: TASK_CANCELED_MESSAGE.to_owned(),
        }
    }
}

impl From<io::Error> for ActionFailure {
    /// `message` = [`OPERATION_CANCELED_MESSAGE`] when [`is_canceled`], else `error.to_string()`.
    fn from(error: io::Error) -> Self {
        let message = if is_canceled(&error) {
            OPERATION_CANCELED_MESSAGE.to_owned()
        } else {
            error.to_string()
        };
        Self { error, message }
    }
}

impl From<Canceled> for ActionFailure {
    /// `cancel.check()?` (C# `ThrowIfCancellationRequested()`): `io::Error::other(Canceled)` +
    /// [`OPERATION_CANCELED_MESSAGE`].
    fn from(canceled: Canceled) -> Self {
        Self {
            error: io::Error::other(canceled),
            message: OPERATION_CANCELED_MESSAGE.to_owned(),
        }
    }
}

/// A `get_full_path` failure of `path` as the C# exception it stands for, turned into the action's failure: kind
/// `InvalidInput` for [`PathError::Argument`] (`ArgumentException`), `Other` for [`PathError::TooLong`]
/// (`PathTooLongException`). The message is the .NET `ex.Message`, NOT `PathError`'s Display: `"The path is empty.
/// (Parameter 'path')"` for an empty / blank path (.NET `SR.Arg_PathEmpty`; the only `Argument` case this unit reaches
/// in practice is a source without a folder, `GetFullPath("")`, golden `single-move-source-without-folder`),
/// `"Null character in path. (Parameter 'path')"` for a NUL, and the .NET `SR.IO_PathTooLong_Path` text with the path.
fn path_error_to_io(err: PathError, path: &str) -> io::Error {
    match err {
        // A path holding a NUL is never empty or blank, so the .NET "empty" check (made first) cannot win here.
        PathError::Argument if path.contains('\0') => io::Error::new(
            io::ErrorKind::InvalidInput,
            "Null character in path. (Parameter 'path')",
        ),
        PathError::Argument => io::Error::new(io::ErrorKind::InvalidInput, "The path is empty. (Parameter 'path')"),
        PathError::TooLong => io::Error::other(format!(
            "The path '{path}' is too long, or a component of the specified path is too long."
        )),
    }
}

// The one file-action gate, as the other file-action services see it (forwards to the inherent methods)

impl FileActionGate for FileActionService {
    fn try_begin(&self) -> Option<GateToken> {
        FileActionService::try_begin(self)
    }
    fn is_busy(&self) -> bool {
        FileActionService::is_busy(self)
    }
}

/// Rust-only: adds `path` to `list` unless it is there in another letter case.
fn push_once(list: &mut Vec<String>, path: &str) {
    if !list.iter().any(|other| eq_ignore_case(other, path)) {
        list.push(path.to_owned());
    }
}
