# ADR-X-viewer-state-notify: Viewer state notifications become change sets and return values

- **Status:** Proposed (draft by DOC-ADR-DRAFTS, 2026-10-23; not accepted by the lead)
- **PARITY row:** `X-viewer-state-notify` in `docs/PARITY.md` ("Different")

## Context
C# `ViewerState` raises `PropertyChanged`, `ZoomModeChanged` and `SourceSizeSwapping`. Rust `pr_app::viewmodels::viewer_state` returns `ViewerChanges` and `ViewerUpdate` values (D-W8-1, D-06a-2).

## Decision
Keep the return-value model. Subscribers are replaced by one fan-out, `MainWindow::apply_changes(&ChangeSet)`, with a fixed order (D-W8B4M-2).

## Consequences
No event re-entrancy; the fan-out order is testable. Any new subscriber must be added to the fan-out. Porting the three events as callbacks was not chosen.
