//! Port of `PhotoReview.Shell.Win32/Startup/ShellStartup.cs` lines 567-594 (`RecoverJournalAsync`, baseline `d92d6aae`): the start-up recovery prompt (C-27, W-11). Unit W8-17e.
//! Contract: `contracts/W8-17e.md`.
//!
//! INV-6 / ADR 0003: pending journal operations are reconciled AFTER the instance lock and AFTER the window is shown, on a worker, so the first image is not slowed.
//! Entries that reconcile had to mark Failed are reported ONCE, with an offer to open the Recovery window (W-04). Nothing is replayed or deleted here. The reconcile itself is
//! `pr_core::file_actions::startup_recovery::spawn` (W3-03, merged); the thread hop and the window are `pr_shell::startup::recovery`.

use pr_core::abstractions::DialogService;
use pr_core::file_actions::journal_line::JournalEntry;
use pr_l10n::localizer::Localizer;
use pr_l10n::template::LocArg;

/// What the prompt did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecoveryPromptOutcome {
    /// Nothing was Failed: no box.
    NothingFailed,
    /// The box was shown and answered No.
    Declined,
    /// The box was shown, answered Yes, and the Recovery window was requested.
    OpenedRecovery,
}

/// `(title, message)` of the confirmation: `Tr.DialogStartupRecoveryFailedTitle` = `localizer.get("dialog.startupRecoveryFailed.title")` and
/// `Tr.DialogStartupRecoveryFailedMessage(count)` = `localizer.format_plural("dialog.startupRecoveryFailed.message", count as i64, &[LocArg::new("count", count)])` (keys `.one` / `.other`).
pub fn recovery_prompt_texts(localizer: &Localizer, failed_count: usize) -> (String, String) {
    (
        localizer.get("dialog.startupRecoveryFailed.title"),
        localizer.format_plural(
            "dialog.startupRecoveryFailed.message",
            i64::try_from(failed_count).unwrap_or(i64::MAX),
            &[LocArg::new("count", i64::try_from(failed_count).unwrap_or(i64::MAX))],
        ),
    )
}

/// C# lines 579-588 after the reconcile finished: `failed` empty -> `NothingFailed` (return); else `dialogs.show_confirmation(title, message)` ONCE; `true` -> `show_recovery()` then
/// `OpenedRecovery`; `false` -> `Declined`. UI thread. A panic of `dialogs` is the caller's (the C# `catch (Exception) -> AppLog.Error("Startup journal recovery failed", ex)` is
/// `pr_shell::startup::recovery`, which wraps this call).
pub fn prompt_for_failed_entries(
    failed: &[JournalEntry],
    localizer: &Localizer,
    dialogs: &dyn DialogService,
    show_recovery: &mut dyn FnMut(),
) -> RecoveryPromptOutcome {
    if failed.is_empty() {
        return RecoveryPromptOutcome::NothingFailed;
    }
    let (title, message) = recovery_prompt_texts(localizer, failed.len());
    if dialogs.show_confirmation(&title, &message) {
        show_recovery();
        RecoveryPromptOutcome::OpenedRecovery
    } else {
        RecoveryPromptOutcome::Declined
    }
}

/// Rust-only (P-XX, UI finding 42; C# stays silent): the startup reconcile itself failed (journal locked or unreadable), so no entry
/// could be inspected. Shows ONE error box with the existing texts `dialog.startupRecoveryFailed.title` and `recovery.readFailed`
/// (`{reason}`: "The Recovery list could not be read from the operation journal: ..."). The journal entries stay Prepared, so the next
/// start (or the Recovery window, which reads the journal itself) tries again; nothing is replayed or deleted here. UI thread.
pub fn notify_reconcile_failed(reason: &str, localizer: &Localizer, dialogs: &dyn DialogService) {
    let title = localizer.get("dialog.startupRecoveryFailed.title");
    let message = localizer.format("recovery.readFailed", &[LocArg::new("reason", reason)]);
    dialogs.show_error(&title, &message);
}
