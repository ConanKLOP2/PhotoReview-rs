# ADR-D-2026-12-24: select several photos and act on them

Status: Proposed (2026-12-24; the goal was asked for by the owner, the choices below are not confirmed; nothing is built yet).

## Context

P-505 and P-516 excluded batch actions. On 2026-12-24 the owner lifted that. The facts, types and steps are in [`MULTISELECT-PLAN.md`](../MULTISELECT-PLAN.md). Builds on [`ADR-D-2026-12-24-workspace-layout.md`](ADR-D-2026-12-24-workspace-layout.md).

## Decision

- Only in the workspace layout, in Grid and Loupe. Classic is unchanged.
- The selection is its own set, always with the current photo and never of size one. The survey mark keeps the key `S`; Ctrl+click now selects.
- With a selection, a photo command acts on all of it or is refused with a sentence. It never acts on one photo silently.
- Every batch asks once. The question names photos, files, target, exclusions and whether Ctrl+Z works. Targets, sizes and times are fixed before it; a photo that changed since is skipped and named.
- One journaled action per photo through the existing service; never a permanent delete; the batch stops at a journal fault, a lost source, an incomplete rollback, Esc or close.
- One Ctrl+Z takes back a whole batch, file by file. It is still one level, and ends with the session.

## Consequences

A batch rating with "ratings inside JPEG files" on rewrites original files; the question gives their number. Copy and export have no undo. Undo: revert the plan PRs; journal format and settings are unchanged.
