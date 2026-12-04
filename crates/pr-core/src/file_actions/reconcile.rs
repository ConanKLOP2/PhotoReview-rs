//! The FEAT-RENAME stored-spelling delta is ported from the C# source named below at 7eaee2a2.
//! Port of the startup-reconcile half of `PhotoReview.Core/FileActions/OperationJournal.cs` (C# baseline d92d6aae):
//! `ReconcilePendingOperations` (lines 457-488), `ReconcileOne` (490-520), the ADR 0003 "older builds" downgrade guard
//! `RepairGroupLinesSettledByOlderBuild` + `SettledByOlderBuildText` (522-578), `TryReconcileAppend` (583-594),
//! `AppendIfLatestIs` (596-612), `IsRecordedDestination` (619-620), `IsGroupMemberCompleted` (622-647),
//! `AppendIfStillPending` (653-666), `IsExecuting` (841) and `WithOutcome` (844-853). INV-6, PARITY F-11, F-14, F-15.
//! Contract: `contracts/W3-03.md`.
//!
//! The rest of `OperationJournal` (append, reads, Dismiss, compaction) is W3-01 (`file_actions::journal`). This module
//! reaches the journal only through [`ReconcileJournal`], which `OperationJournal` implements, so the reconcile rules
//! live here and the journal file handling there. `OperationJournal::reconcile_pending_operations` (W3-01) is a one-line
//! delegate to [`reconcile_pending_operations`].
//!
//! **Rules** (contract W3-03, "Semantics notes"):
//! * Only the LATEST line of an Id counts (FA-01: a reconcile-coded `Failed` right after a `Committed` is not the
//!   latest, W3-02 `journal_rules::is_stale_reconcile_after_committed`).
//! * A latest `Prepared` entry stamped before `prepared_before_utc` and without a live marker is judged from the files:
//!   Move = source gone AND destination is the recorded file; Copy = destination is the recorded file; Recycle = source
//!   gone AND (P-331, when a bin is wired and the entry is not a permanent delete, C# #542) the file is in the Recycle
//!   Bin; a group = every member completed. The verdict
//!   is appended only when the Id's raw last line is STILL
//!   `Prepared` and the Id is still not live (re-read under the journal gate).
//! * Downgrade guard (ADR 0003, "older builds"): an Id whose latest line has no members although an earlier line had
//!   them was settled by an older build. The members are restored on a new line; a `Committed` verdict is re-checked
//!   against every member and becomes `Failed` with [`SETTLED_BY_OLDER_BUILD_TEXT`] (no code) when one is incomplete.
//!   `Dismissed` is left alone. Idempotent: the repaired line carries the members, so the next run finds nothing.
//! * One entry that cannot be judged or appended never stops the others: it stays as it is and the next start retries.

use std::collections::HashMap;
use std::io;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;

use crate::abstractions::{Clock, FileStat, FileSystem, LiveOperationRegistry, Log, RecycleBin, panic_message};
use crate::file_actions::case_only_rename::CaseOnlyRename;
use crate::file_actions::errors::{PENDING_UNCONFIRMED, SOURCE_STILL_EXISTS_AFTER_RECOVERY};
use crate::file_actions::journal_line::{JournalDateTime, JournalEntry, JournalGroupMember};
use crate::file_actions::journal_rules::is_stale_reconcile_after_committed;
use crate::file_actions::types::matches_moved_destination;
use crate::model::{FileOperationType, JournalState};
use crate::time::DateTimeUtc;

/// C# `OperationJournal.SettledByOlderBuildText` (internal const): the English `Error` of a group line an older build
/// settled as Committed although not every member is in place (ADR 0003 downgrade guard). Deliberately written WITHOUT an
/// `ErrorCode`: a reconcile code after a Committed line is ignored by every reader (FA-01), and this verdict follows
/// exactly such a line. Persisted text: never change it (the journal format is byte-identical to C#).
pub const SETTLED_BY_OLDER_BUILD_TEXT: &str = "This capture group was settled by an older PhotoReview build that only tracks its first file; not every file was found in its expected place.";

/// What the reconcile needs from the journal. Implemented by `OperationJournal` (W3-01, in `journal.rs`: it needs the
/// private fields and the gate). Tests use the real journal over `FakeFileSystem` (a fake journal would re-implement the
/// very file rules under test).
///
/// All methods are blocking. The journal gate is reentrant (W3-01 `ReentrantGate`, like C# `lock`), but `decide`
/// callbacks never call back into the journal anyway.
pub trait ReconcileJournal {
    /// The journal's file system (C# `_fileSystem`): every file check of the reconcile goes through it.
    fn file_system(&self) -> &dyn FileSystem;
    /// The journal's clock (C# `_clock`): the `TimestampUtc` of every outcome line. NOT the startup clock.
    fn clock(&self) -> &dyn Clock;
    /// C# `LiveOperations` (Q-R27): an Id whose marker is live is executing somewhere and is never judged.
    fn live_operations(&self) -> &dyn LiveOperationRegistry;
    /// P-331: the Recycle Bin asked before a single Recycle whose source is gone is confirmed. `None` (default) = no bin is
    /// wired and the source being gone is trusted (C# R15 as is); an `Err` of the bin leaves the entry Prepared.
    fn recycle_bin(&self) -> Option<&dyn RecycleBin> {
        None
    }
    /// C# `JournalErrors.EnglishText(code)`: the invariant English text stored next to a reconcile code (the journal's
    /// English catalog, `JournalTexts::english(errors::catalog_key(code))`; never the UI language).
    fn english_text(&self, code: &str) -> String;
    /// C# `ReadEntries`: under the journal gate, every line `journal_line::try_parse` accepts, in file order (UTF-8, BOM
    /// skipped, `\r\n` / `\n` / `\r` line ends like `StreamReader.ReadLine`). A missing journal file is `Ok` with no call.
    /// Open/read errors are returned (C#: the exception propagates).
    fn read_entries(&self, handle: &mut dyn FnMut(JournalEntry)) -> io::Result<()>;
    /// The compare-and-append primitive under C# `AppendIfStillPending` / `AppendIfLatestIs`: under ONE hold of the
    /// journal gate, collect the entries whose `id` equals `id` (ordinal) in file order with the same reader as
    /// [`read_entries`](Self::read_entries), call `decide` with them, and when it returns `Some(entry)` append `entry`
    /// exactly like `OperationJournal::append` (directory creation, torn-tail newline, unrepresentable-path refusal,
    /// sharing-violation retries, durability) and return `Ok(true)`. `None` appends nothing: `Ok(false)`. A missing
    /// journal gives `decide(&[])`. Read and append errors are returned as `Err` (nothing appended).
    fn append_if(&self, id: &str, decide: &mut dyn FnMut(&[JournalEntry]) -> Option<JournalEntry>) -> io::Result<bool>;
}

/// C# `OperationJournal.ReconcilePendingOperations(DateTime? preparedBeforeUtc)`.
///
/// Returns the outcome lines this call appended whose verdict the caller must know, in append order: first the
/// downgrade-guard lines whose state CHANGED (only Committed -> Failed), in the order the Ids first appear in the journal
/// WITH members; then one line per reconciled Prepared entry, in the order the Ids first appear in the journal. Repair
/// lines that only restore the members (state unchanged) are appended but not returned.
///
/// `prepared_before_utc`: only Prepared entries whose `timestamp_utc.value` is strictly before it are judged (startup
/// passes the moment it began, so this process's own in-flight actions are never judged). `None` judges every one.
///
/// `diagnostics` receives the per-entry warnings C# writes to `FileLog.Default` (W3-01 passes its configured log, by
/// default `FileLog::default_instance()`):
/// * `"Journal reconcile: skipped {id}: {message}"` when judging one Prepared entry panicked (C#: a file check threw);
/// * `"Journal reconcile: skipped group repair of {id}: {message}"` when repairing one group panicked;
/// * `"Journal reconcile: could not append outcome for {id}: {error}"` when an outcome append (or its re-read) failed.
///
/// `{message}` of a panic is `abstractions::panic_message(payload)`; `{error}` is the `io::Error` display text.
///
/// `Err` only when the initial full read of the journal fails (C#: the exception escapes; `startup_recovery`
/// catches it). Everything after that read is per entry and never fails the call. An `Err` of `append_if` (its re-read
/// or its append; C# catches `IOException` and `UnauthorizedAccessException`, Rust: every `io::Error`) is the
/// "could not append outcome" warning; a PANIC anywhere in one entry's judgement or append is the "skipped" warning
/// (C#: any other exception, caught by the per-entry `catch (Exception) when not OutOfMemory`).
pub fn reconcile_pending_operations(
    journal: &dyn ReconcileJournal,
    prepared_before_utc: Option<DateTimeUtc>,
    diagnostics: &dyn Log,
) -> io::Result<Vec<JournalEntry>> {
    let (mut latest, history) = compute_latest_entries(journal)?;
    let mut reconciled = repair_group_lines_settled_by_older_build(journal, &mut latest, &history, diagnostics);

    // C# `latestEntries.Values.Where(Prepared).ToList()`: a snapshot after the repair pass, in first-appearance order.
    let prepared: Vec<JournalEntry> = latest
        .values()
        .filter(|entry| entry.state == JournalState::Prepared)
        .cloned()
        .collect();
    for pending in &prepared {
        if let Some(cutoff) = prepared_before_utc {
            // C# `DateTime >= DateTime` compares ticks and ignores the Kind (an Unspecified stamp compares raw).
            if pending.timestamp_utc.value.ticks() >= cutoff.ticks() {
                continue;
            }
        }
        match catch_unwind(AssertUnwindSafe(|| reconcile_one(journal, pending, diagnostics))) {
            Ok(Some(outcome)) => reconciled.push(outcome),
            Ok(None) => {}
            Err(payload) => diagnostics.warn(&format!(
                "Journal reconcile: skipped {}: {}",
                pending.id,
                panic_message(payload.as_ref())
            )),
        }
    }
    Ok(reconciled)
}

/// The `(GroupId, GroupMembers)` of the LAST line of an Id that carried a non-empty member list.
type GroupHistory = (Option<String>, Vec<JournalGroupMember>);

/// An insertion-ordered map keyed by Id (C# `Dictionary<string, T>` with `StringComparer.Ordinal`, which enumerates in
/// first-insertion order because nothing is ever removed). Re-assigning an existing key keeps its position.
#[derive(Debug)]
struct OrderedById<T> {
    order: Vec<String>,
    by_id: HashMap<String, T>,
}

impl<T> Default for OrderedById<T> {
    fn default() -> Self {
        Self {
            order: Vec::new(),
            by_id: HashMap::new(),
        }
    }
}

impl<T> OrderedById<T> {
    fn get(&self, id: &str) -> Option<&T> {
        self.by_id.get(id)
    }

    /// Inserts or replaces; a new key goes to the end, an existing one keeps its position.
    fn set(&mut self, id: &str, value: T) {
        if self.by_id.insert(id.to_owned(), value).is_none() {
            self.order.push(id.to_owned());
        }
    }

    /// Values in first-insertion order of their keys.
    fn values(&self) -> impl Iterator<Item = &T> {
        self.order.iter().filter_map(|id| self.by_id.get(id))
    }

    fn keys(&self) -> impl Iterator<Item = &str> {
        self.order.iter().map(String::as_str)
    }
}

/// C# `ComputeLatestEntries(groupHistory)`: one pass over [`ReconcileJournal::read_entries`]. For every entry, in file
/// order: (1) when `group_members` is `Some` and NON-EMPTY, `history[id] = (group_id, members)` (the LAST such line
/// wins, position of the first); (2) unless `is_stale_reconcile_after_committed(entry, latest.get(id))`,
/// `latest[id] = entry`. Step 1 runs before the stale check, so a stale line still records its members.
fn compute_latest_entries(
    journal: &dyn ReconcileJournal,
) -> io::Result<(OrderedById<JournalEntry>, OrderedById<GroupHistory>)> {
    let mut latest = OrderedById::<JournalEntry>::default();
    let mut history = OrderedById::<GroupHistory>::default();
    journal.read_entries(&mut |entry: JournalEntry| {
        if let Some(members) = entry.group_members.as_ref().filter(|members| !members.is_empty()) {
            history.set(&entry.id, (entry.group_id.clone(), members.clone()));
        }
        if !is_stale_reconcile_after_committed(&entry, latest.get(&entry.id)) {
            let id = entry.id.clone();
            latest.set(&id, entry);
        }
    })?;
    Ok((latest, history))
}

/// C# `RepairGroupLinesSettledByOlderBuild` + its local `RepairOne`, for every Id of `history` in order. Each Id runs
/// inside `catch_unwind`; a panic logs `"Journal reconcile: skipped group repair of {id}: {message}"` to `diagnostics`
/// and leaves `latest` for that Id as it was. Returns the repair lines whose state CHANGED (in order).
///
/// `RepairOne(id)`: return when `latest[id]` has non-empty members or is `Dismissed`. `restored` = `latest[id]` with
/// `group_id`/`group_members` from `history[id]`. `Prepared` -> `latest[id] = restored`, return (judged by the main loop).
/// Live -> return. `outcome` = `restored`, or, when `restored` is `Committed` and NOT every member is completed,
/// `restored` with `state = Failed`, `timestamp_utc = JournalDateTime::utc(journal.clock().utc_now())`,
/// `error = Some(SETTLED_BY_OLDER_BUILD_TEXT)`, `error_code = None`. Append through [`append_if_latest_is`]`(latest[id],
/// outcome)` wrapped in [`try_reconcile_append`]; on `true`: `latest[id] = outcome`, and the result gets `outcome`
/// when its state differs from `restored`'s.
fn repair_group_lines_settled_by_older_build(
    journal: &dyn ReconcileJournal,
    latest: &mut OrderedById<JournalEntry>,
    history: &OrderedById<GroupHistory>,
    diagnostics: &dyn Log,
) -> Vec<JournalEntry> {
    let mut changed = Vec::new();
    for (id, (group_id, members)) in history.keys().zip(history.values()) {
        let repaired = catch_unwind(AssertUnwindSafe(|| {
            repair_one(journal, latest, id, group_id, members, diagnostics)
        }));
        match repaired {
            Ok(Some(outcome)) => changed.push(outcome),
            Ok(None) => {}
            Err(payload) => diagnostics.warn(&format!(
                "Journal reconcile: skipped group repair of {id}: {}",
                panic_message(payload.as_ref())
            )),
        }
    }
    changed
}

/// C# local `RepairOne(id)`. Returns the appended outcome when its state differs from the restored line's.
fn repair_one(
    journal: &dyn ReconcileJournal,
    latest: &mut OrderedById<JournalEntry>,
    id: &str,
    group_id: &Option<String>,
    members: &[JournalGroupMember],
    diagnostics: &dyn Log,
) -> Option<JournalEntry> {
    let current = latest.get(id)?;
    if current.group_members.as_ref().is_some_and(|m| !m.is_empty()) || current.state == JournalState::Dismissed {
        return None;
    }
    let current = current.clone();
    let mut restored = current.clone();
    restored.group_id = group_id.clone();
    restored.group_members = Some(members.to_vec());
    if restored.state == JournalState::Prepared {
        // Judged by the main loop like any group line; its outcome line carries the members.
        latest.set(id, restored);
        return None;
    }
    if journal.live_operations().is_live(id) {
        return None;
    }
    let mut outcome = restored.clone();
    let completed = if restored.state == JournalState::Committed {
        // Repair of a line an older build committed never asks the bin: the user may have emptied it since.
        match all_group_members_completed(journal, &restored, members, false) {
            Ok(completed) => completed,
            Err(error) => {
                diagnostics.warn(&format!("Journal reconcile: skipped group repair of {id}: {error}"));
                return None;
            }
        }
    } else {
        true
    };
    if !completed {
        outcome.state = JournalState::Failed;
        outcome.timestamp_utc = JournalDateTime::utc(journal.clock().utc_now());
        outcome.error = Some(SETTLED_BY_OLDER_BUILD_TEXT.to_owned());
        outcome.error_code = None;
    }
    if !try_reconcile_append(|| append_if_latest_is(journal, &current, &outcome), id, diagnostics) {
        return None;
    }
    let state_changed = outcome.state != restored.state;
    latest.set(id, outcome.clone());
    state_changed.then_some(outcome)
}

/// C# `ReconcileOne`. Runs inside `catch_unwind` (caller); a panic logs `"Journal reconcile: skipped {id}: {message}"`.
/// Live -> nothing. Group (non-empty members): all members completed -> Committed, else Failed with
/// `SourceStillExistsAfterRecovery` (Recycle) / `PendingUnconfirmed` (Move, Copy). Single Recycle: `file_exists(source)`
/// -> Failed (`SourceStillExistsAfterRecovery`) else Committed. Single Move/Copy: `file_exists(source)` FIRST, then the
/// destination stat only when `destination` is `Some` (C# `is not null`; W1-14 `try_parse` already turned a blank or
/// whitespace-only entry-level `Destination` into `None`, so `Some` is always a usable path here); Move =
/// `!source_exists && recorded`, Copy = `recorded`; failure code `PendingUnconfirmed`. Each verdict goes through
/// `try_reconcile_append(append_if_still_pending)`; `true` -> `Some(outcome)` (the caller appends it to its result).
fn reconcile_one(
    journal: &dyn ReconcileJournal,
    pending: &JournalEntry,
    diagnostics: &dyn Log,
) -> Option<JournalEntry> {
    // Q-R27: skip before any (possibly slow) file check.
    if journal.live_operations().is_live(&pending.id) {
        return None;
    }
    let fs = journal.file_system();
    let outcome = match pending.group_members.as_deref() {
        Some(members) if !members.is_empty() => {
            // C# #546: a Prepared group Recycle is judged like a single one (P-331), so the bin is asked.
            let all_completed = match all_group_members_completed(journal, pending, members, true) {
                Ok(completed) => completed,
                Err(error) => {
                    diagnostics.warn(&format!("Journal reconcile: skipped {}: {error}", pending.id));
                    return None;
                }
            };
            // A Recycle group that failed only because a member is gone but not in the bin is "unconfirmed".
            let recycle_source_remains = pending.op_type == FileOperationType::Recycle
                && (pending.undo == Some(true) || members.iter().any(|m| fs.file_exists(Path::new(&m.source))));
            let code = if recycle_source_remains {
                SOURCE_STILL_EXISTS_AFTER_RECOVERY
            } else {
                PENDING_UNCONFIRMED
            };
            with_outcome(journal, pending, verdict(all_completed), code)
        }
        _ => match pending.op_type {
            FileOperationType::Recycle => {
                let source_exists = fs.file_exists(Path::new(&pending.source));
                if source_exists {
                    with_outcome(
                        journal,
                        pending,
                        JournalState::Failed,
                        SOURCE_STILL_EXISTS_AFTER_RECOVERY,
                    )
                } else {
                    // P-331 (C# #540): the source being gone is not proof of a recycle (it can be deleted for good or
                    // moved away), so the bin is asked too. Only an answer is a verdict; an error leaves the entry
                    // Prepared (INV-5). C# #542: a Permanent entry (Q-R8: drive without a Recycle Bin) was deleted
                    // for good on purpose and is never in the bin, so "source gone" is its completed outcome.
                    let answer = if pending.permanent == Some(true) {
                        Ok(None)
                    } else {
                        recycled_item_in_bin(journal, &pending.source, pending.size, pending.last_write_utc.value)
                    };
                    match answer {
                        Ok(Some(true)) | Ok(None) => with_outcome(
                            journal,
                            pending,
                            JournalState::Committed,
                            SOURCE_STILL_EXISTS_AFTER_RECOVERY,
                        ),
                        Ok(Some(false)) => with_outcome(journal, pending, JournalState::Failed, PENDING_UNCONFIRMED),
                        Err(error) => {
                            diagnostics.warn(&format!("Journal reconcile: skipped {}: {error}", pending.id));
                            return None;
                        }
                    }
                }
            }
            FileOperationType::Move | FileOperationType::Copy => {
                let source_exists = match CaseOnlyRename::exists_as(fs, &pending.source, pending.destination.as_deref())
                {
                    Ok(exists) => exists,
                    Err(error) => {
                        diagnostics.warn(&format!("Journal reconcile: skipped {}: {error}", pending.id));
                        return None;
                    }
                };
                let destination_stat = match pending.destination.as_deref() {
                    Some(destination) => match CaseOnlyRename::stat_as(fs, destination, Some(&pending.source)) {
                        Ok(stat) => stat,
                        Err(error) => {
                            diagnostics.warn(&format!("Journal reconcile: skipped {}: {error}", pending.id));
                            return None;
                        }
                    },
                    None => None,
                };
                let destination_matches =
                    is_recorded_destination(destination_stat, pending.size, pending.last_write_utc.value);
                // Move must have removed the source to count as done; Copy is expected to leave it in place.
                let done = if pending.op_type == FileOperationType::Move {
                    !source_exists && destination_matches
                } else {
                    destination_matches
                };
                with_outcome(journal, pending, verdict(done), PENDING_UNCONFIRMED)
            }
        },
    };
    try_reconcile_append(|| append_if_still_pending(journal, &outcome), &outcome.id, diagnostics).then_some(outcome)
}

/// P-331: asks the wired Recycle Bin whether the recorded file is in it. `Ok(None)` = no bin is wired (the
/// caller trusts "source gone", C# R15 as is); `Ok(Some(found))` = the bin answered; `Err` = it could not be asked.
fn recycled_item_in_bin(
    journal: &dyn ReconcileJournal,
    source: &str,
    size: i64,
    last_write_utc: DateTimeUtc,
) -> io::Result<Option<bool>> {
    let Some(bin) = journal.recycle_bin() else {
        return Ok(None);
    };
    let Ok(size) = u64::try_from(size) else {
        return Ok(Some(false)); // a negative size matches no bin item
    };
    bin.contains_recycled_item(Path::new(source), size, last_write_utc)
        .map(Some)
}

/// `Committed` when the operation is complete, else `Failed`.
fn verdict(done: bool) -> JournalState {
    if done {
        JournalState::Committed
    } else {
        JournalState::Failed
    }
}

/// C# `TryReconcileAppend`: `Ok(b)` -> `b`; `Err(e)` -> warn `"Journal reconcile: could not append outcome for {id}: {e}"`
/// and `false`.
fn try_reconcile_append(append: impl FnOnce() -> io::Result<bool>, id: &str, diagnostics: &dyn Log) -> bool {
    match append() {
        Ok(appended) => appended,
        Err(err) => {
            diagnostics.warn(&format!("Journal reconcile: could not append outcome for {id}: {err}"));
            false
        }
    }
}

/// C# `AppendIfStillPending` (FA-01 + Q-R27): through [`ReconcileJournal::append_if`], append `outcome` only when the RAW
/// last line of its Id (no FA-01 skipping here) is `Prepared` and, checked after that read, the Id is not live.
fn append_if_still_pending(journal: &dyn ReconcileJournal, outcome: &JournalEntry) -> io::Result<bool> {
    journal.append_if(&outcome.id, &mut |lines: &[JournalEntry]| {
        let last = lines.last()?;
        if last.state != JournalState::Prepared {
            return None;
        }
        // Q-R27: re-checked after the re-read (a retry that re-prepared this Id meanwhile is live already).
        if journal.live_operations().is_live(&outcome.id) {
            return None;
        }
        Some(outcome.clone())
    })
}

/// The effective latest line of ONE Id's lines (file order) under FA-01: the same fold as [`compute_latest_entries`]
/// and C# `AppendIfLatestIs` (`current` advances unless the line is a stale reconcile verdict after `current`).
fn effective_latest(lines: &[JournalEntry]) -> Option<&JournalEntry> {
    lines.iter().fold(None, |current, entry| {
        if is_stale_reconcile_after_committed(entry, current) {
            current
        } else {
            Some(entry)
        }
    })
}

/// C# `AppendIfLatestIs`: append `outcome` only when [`effective_latest`] of `expected.id`'s lines equals `expected`
/// (value equality, `JournalEntry: PartialEq`: timestamps compare by ticks only). No live check (the caller did it).
fn append_if_latest_is(
    journal: &dyn ReconcileJournal,
    expected: &JournalEntry,
    outcome: &JournalEntry,
) -> io::Result<bool> {
    journal.append_if(&expected.id, &mut |lines: &[JournalEntry]| {
        (effective_latest(lines) == Some(expected)).then(|| outcome.clone())
    })
}

/// C# `IsRecordedDestination` (R01c): `destination` is `Some` and `types::matches_moved_destination(stat, size,
/// last_write_utc)` (exact size, write time within the 2 s FAT tolerance, inclusive).
fn is_recorded_destination(destination: Option<FileStat>, size: i64, last_write_utc: DateTimeUtc) -> bool {
    destination.is_some_and(|stat| matches_moved_destination(&stat, size, last_write_utc))
}

/// C# `IsGroupMemberCompleted`. Recycle: not undo (`group.undo != Some(true)`) -> `!file_exists(member.source)` and,
/// when `ask_recycle_bin` (#546) and neither the member nor the group is permanent, the wired bin holds it; undo ->
/// `get_file_stat(member.source)` has EXACTLY `member.size` and `member.last_write_utc` ticks (no tolerance, R15).
/// Move/Copy: destination stat only when `member.destination` is not null/empty/whitespace (C# `IsNullOrWhiteSpace`),
/// THEN `file_exists(member.source)`; Move = `!source_exists && recorded`, Copy = `recorded`.
fn all_group_members_completed(
    journal: &dyn ReconcileJournal,
    group: &JournalEntry,
    members: &[JournalGroupMember],
    ask_recycle_bin: bool,
) -> io::Result<bool> {
    for member in members {
        if !is_group_member_completed(journal, group, member, ask_recycle_bin)? {
            return Ok(false);
        }
    }
    Ok(true)
}

fn is_group_member_completed(
    journal: &dyn ReconcileJournal,
    group: &JournalEntry,
    member: &JournalGroupMember,
    ask_recycle_bin: bool,
) -> io::Result<bool> {
    let fs = journal.file_system();
    let source = Path::new(&member.source);
    if group.op_type == FileOperationType::Recycle {
        if group.undo != Some(true) {
            if fs.file_exists(source) {
                return Ok(false);
            }
            if !ask_recycle_bin || member.permanent || group.permanent == Some(true) {
                return Ok(true);
            }
            let found = recycled_item_in_bin(journal, &member.source, member.size, member.last_write_utc.value)?;
            return Ok(found.unwrap_or(true));
        }
        // R15: the recycled file ITSELF is back (exact size and write time), not merely some file at that path.
        return Ok(fs.get_file_stat(source).is_some_and(|back| {
            matches!(i64::try_from(back.length), Ok(length) if length == member.size)
                && back.last_write_utc == member.last_write_utc.value
        }));
    }
    // An undo group is journaled already in undo direction: no swap here.
    let destination = member
        .destination
        .as_deref()
        .filter(|destination| !destination.chars().all(char::is_whitespace))
        .map(|destination| CaseOnlyRename::stat_as(fs, destination, Some(&member.source)))
        .transpose()?
        .flatten();
    let destination_matches = is_recorded_destination(destination, member.size, member.last_write_utc.value);
    let source_exists = CaseOnlyRename::exists_as(fs, &member.source, member.destination.as_deref())?;
    Ok(match group.op_type {
        FileOperationType::Move => !source_exists && destination_matches,
        FileOperationType::Copy => destination_matches,
        FileOperationType::Recycle => false,
    })
}

/// C# `WithOutcome`: a copy of `pending` with `state`, `timestamp_utc = JournalDateTime::utc(journal.clock().utc_now())`,
/// and, only when `state == Failed`, `error = Some(journal.english_text(failure_code))`, `error_code =
/// Some(failure_code)`; otherwise both `None`. Every other field (members, group id, permanent, undo) is kept.
fn with_outcome(
    journal: &dyn ReconcileJournal,
    pending: &JournalEntry,
    state: JournalState,
    failure_code: &str,
) -> JournalEntry {
    let failed = state == JournalState::Failed;
    let mut outcome = pending.clone();
    outcome.state = state;
    outcome.timestamp_utc = JournalDateTime::utc(journal.clock().utc_now());
    outcome.error = failed.then(|| journal.english_text(failure_code));
    outcome.error_code = failed.then(|| failure_code.to_owned());
    outcome
}
