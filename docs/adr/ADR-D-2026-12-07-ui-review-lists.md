# ADR-D-2026-12-07: lists, prompts and the benchmark grid (UI review)

Status: Proposed, acted on (2026-12-07, owner asked to fix the review defects, also those identical in C#; no separate confirmation).

## Context

The [UI review of 2026-12-07](../reviews/UI-REVIEW-2026-12-07.md) confirmed defects in lists, prompts and the benchmark window that the C# app has too (same code
paths in `TextPromptDialog.cs`, `RenamePromptDialog.cs`, `ListDialog.cs`, `BenchmarkDialog.cs`, `ZoomPromptDialog.cs`, `ExternalEditorsDialog.cs`,
`RecoveryDialog.cs`).

## Decision

Differences from C#, one PARITY row each:

1. `D-ui-prompt-text-start`: the text prompt and the rename prompt lay their controls out before they set the text. C# sets it while the box is 0x0, and a longer
   text stays scrolled to its end ("troom Classic").
2. `D-ui-batch-review-columns`: the batch review list shows name, size and path as columns (`LBS_USETABSTOPS`). The four spaces of the catalog text become tabs;
   the catalogs are not changed, and spaces inside a value stay. The other list dialogs are unchanged.
3. `D-ui-benchmark-columns`: the "Samples" column is 40 dialog units instead of 32 (the header was cut at 150 and 200 %). A grid too narrow for the normal
   columns (the minimum window) uses narrower fixed columns so that "Status" stays visible; C# overflows there.
4. `D-ui-benchmark-empty-state`: before a run the status line says that there are no results yet (a Rust-only English / Vietnamese text, like
   `pr_app::theme::texts`), and "Open latest report" is disabled while there is no report (C#: enabled, does nothing).
5. `D-ui-zoom-error-border`: a refused click zoom value also paints the box border in `Dark.Warning` until the text is edited. The error line stays, and Apply
   stays enabled (validated on submit, as in C#).
6. `D-ui-external-editor-row-tip`: each row of the external editors list has its full name as a tooltip.
7. `D-ui-recovery-path-box`: the Recovery source and destination boxes are as high as the lines the EDIT control makes (at most six, and less when the window is
   short, so that the details box keeps its minimum). A box that needs less than half of the free height leaves the rest to the other; when both do not fit, the
   gap under each group shrinks from 8 to 4 units; a box that is still too low is sized to the lines that fit and gets a vertical scroll bar. C# measures with
   `DT_WORDBREAK`, which cannot break a path, and shows one line and a half.

## Consequences

A very long file name in the batch review pushes the other columns to the right (the list has a horizontal scroll bar). In the compact benchmark grid long profile
names and the "Correctness" workload end in an ellipsis (the grid has label tooltips). A path past the six lines or the window height is scrolled to reach its file name; "Copy path" gives
the whole value.
Under high contrast the zoom box has no coloured border (no chrome painter), the text still reports the error. The row tooltip also appears over short names.
Proof: the tests named in the PARITY rows. The evidence is off-screen window prints; nobody looked at the live app. The row tooltip is a separate popup that a
window print does not include: it is proven by its native test only.

## Undo

Revert the commit; each item is independent.
