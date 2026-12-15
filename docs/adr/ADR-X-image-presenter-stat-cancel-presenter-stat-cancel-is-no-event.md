# ADR-X-image-presenter-stat-cancel: A stat cancelled before it ran is "no event"; the `ShowImage superseded during stat` log line has no Rust twin

- **Status:** Proposed (draft by DOC-ADR-DRAFTS, 2026-10-23; not accepted by the lead)
- **PARITY row:** `X-image-presenter-stat-cancel` in `docs/PARITY.md` ("Different")

## Context
C# `StatOffUiThreadAsync` throws `OperationCanceledException` when a stat is cancelled before it runs and the presenter logs `ShowImage superseded during stat`. Rust `ImagePresenter::submit_stat` has no async task: a stale worker result is dropped by token and phase.

## Decision
Treat a cancelled-before-run stat as "no event"; do not port the log line. Coverage: `presenter_present_a.rs` (`present_token_superseded_*`, `present_superseded_navigation_with_a_later_preview_failure_changes_nothing`).

## Consequences
One diagnostic log line is missing; UI behaviour is unchanged (R0003 maps cancellation to tokens). Emitting the line on a failed token check would need a distinct "cancelled before run" path and was not chosen.
