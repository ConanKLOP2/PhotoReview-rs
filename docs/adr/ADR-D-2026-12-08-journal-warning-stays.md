# ADR-D-2026-12-08: the "journal not saved" warning stays on the status line (UI finding 101)

Status: Proposed, acted on (2026-12-08, owner asked to fix the overwritten journal warning; no separate confirmation of the dismissal rule).

## Context

A file operation can succeed while its journal line cannot be written. C# (and Rust until now) shows `status.actionJournalNotSaved` once and the next status text replaces it, so the user never learns that Undo and Recovery may not see the action. Undo, rename and duplicate cleanup did not show it at all.

## Decision

Difference from C#: `D-journal-notice-stays`.

1. A success without its journal line latches a warning (`IFileActionSink` / `IDuplicateCleanupSink::note_journal_not_saved`): Move, Copy, Move to, Copy to, Recycle, permanent delete through the same path, single and group rename, undo of each kind (`UndoResult::journal_error`, new), and a duplicate cleanup recycle.
2. While latched, the status line is the normal line followed by `status.actionJournalNotSaved` (alone when there is no line, never twice), in the error look; it also shows with "file info" off and on an empty window.
3. Only the user's own navigation dismisses it; a folder open, another file action or an undo does not.
4. The error is logged for each case that had no log line.

No catalog text, journal format or setting changes. Not changed: a failed result whose Failed or Dismissed line cannot be written shows no warning (the Prepared line stays and start-up reconcile reports it); `resolve_partial_undo` and `settle_failed_delete_line` still drop their append error (an old Failed line stays in Recovery); closing the window while an action runs only logs.

## Consequences

The status line can be two rows long until the next navigation, and keeps showing after later successful actions. Proof: the tests named in the PARITY row; nobody tried a journal that really cannot be written. Undo: revert the commit.
