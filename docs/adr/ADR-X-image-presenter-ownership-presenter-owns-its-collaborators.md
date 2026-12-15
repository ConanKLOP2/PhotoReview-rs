# ADR-X-image-presenter-ownership: ImagePresenter owns sink, compare view model and zoom loader; completions are pumped

- **Status:** Proposed (draft by DOC-ADR-DRAFTS, 2026-10-23; not accepted by the lead)
- **PARITY row:** `X-image-presenter-ownership` in `docs/PARITY.md` ("Different")

## Context
C# `ImagePresenter` receives collaborators by constructor and resumes `Task` continuations. The Rust presenter (`state::{ImagePresenter, PresenterEnv, PresenterChanges}`) owns its sink, compare view model and zoom loader, borrows catalog, settings, session and format context per call (`PresenterEnv`) and pumps completions (`pump`). The re-entrant `ZoomModeChanged -> SetViewerZoom` becomes a pull (`take_viewer_zoom_change`) after the sink call (D-W8-1, D-W8-2).

## Decision
Keep the ownership and pump model: it follows R0003 (no async on the UI thread) and avoids `Rc<RefCell>` cycles between presenter, view model and sink.

## Consequences
Call sites pass a `PresenterEnv`; the composition root (W8-09b) wires `PresentationBridge`. Re-entrancy is an explicit pull. Shared `Rc<RefCell<..>>` collaborators were not chosen (borrow panics; D-W8B4M-2 forbids holding a borrow across a re-entering call).
