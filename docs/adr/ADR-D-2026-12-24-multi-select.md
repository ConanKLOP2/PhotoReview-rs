# ADR-D-2026-12-24: select several photos and act on them

Status: Proposed (2026-12-24; the goal was asked for by the owner, the choices below are not confirmed; implemented, S1 to S13).

## Context

P-505 and P-516 excluded batch actions. On 2026-12-24 the owner lifted that. The facts, types and steps are in [`MULTISELECT-PLAN.md`](../MULTISELECT-PLAN.md). Builds on [`ADR-D-2026-12-24-workspace-layout.md`](ADR-D-2026-12-24-workspace-layout.md).

## Decision

- Only in the workspace layout, in Grid and Loupe. Classic is unchanged.
- The selection is its own set, always with the current photo and never of size one. The survey mark keeps the key `S`; Ctrl+click now selects.
- With a selection, a photo command acts on all of it or is refused with a sentence. It never acts on one photo silently.
- Every batch asks once. The question names photos, files, target, exclusions and whether Ctrl+Z works. Targets, sizes and times are fixed before it; a photo that changed since is skipped and named.
- One journaled action per photo through the existing service; never a permanent delete; the batch stops at a journal fault, a lost source, an incomplete rollback, Esc or close.
- One Ctrl+Z takes back a whole batch, file by file. It is still one level, and ends with the session.

### Built differently from the plan

- Ctrl+Z has one rule for file actions, collection batches, pastes and ratings (`newest_undo` in `viewmodels/main/batch_collection.rs`): the newest one. A later single collection toggle or single edit ends the undo of a collection batch and of a paste.
- `update_many` answers with the changed photos and the failed ones; an ambiguous or unreadable photo is reported and left alone.
- Two JPEG files with one base name (`a.jpg`, `a.jpeg`) are both rated. Closing the window writes the rest of a rating batch first; only Esc drops it.
- While a folder is still being scanned nothing can be selected: the list shown is that of the folder being left.
- After a batch that left nothing to undo (nothing changed, everything failed, a copy, an export) the next Ctrl+Z only says so; the one after it takes the older action. Without this it would silently undo something else than the batch the user just ran.
- A batch that ends after the user moved on keeps the photo and the selection the user has then.
- An export of a selection stops when another folder is opened; a fault of one photo does not stop it.

### Not verified

A batch against the real Recycle Bin, a network share and folders of thousands of photos were not tried. The question of a batch delete was seen on screen in English and answered with No.

## Consequences

A batch rating with "ratings inside JPEG files" on rewrites original files; the question gives their number. Copy and export have no undo. Undo: revert the plan PRs; journal format and settings are unchanged.
