# ADR-D-2026-12-07: lists, prompts and the benchmark grid (UI review)

Status: Proposed, acted on (2026-12-07, owner asked to fix the review defects, also those identical in C#; no separate confirmation).

## Context

The UI review of 2026-12-07 confirmed defects in lists, prompts and the benchmark window that C# has too (`TextPromptDialog.cs`, `RenamePromptDialog.cs`, `ListDialog.cs`, `BenchmarkDialog.cs`, `ZoomPromptDialog.cs`, `ExternalEditorsDialog.cs`, `RecoveryDialog.cs`).

## Decision

Differences from C#, one PARITY row each:

1. `D-ui-prompt-text-start`: the text and rename prompts lay out their controls before setting the text (C# sets it while the box is 0x0, so a longer text stays scrolled to its end).
2. `D-ui-batch-review-columns`: the batch review list shows name, size and path as columns (`LBS_USETABSTOPS`); the four spaces of the catalog text become tabs, catalogs unchanged.
3. `D-ui-benchmark-columns`: the "Samples" column is 40 dialog units instead of 32. A grid too narrow for the normal columns uses narrower fixed columns so "Status" stays visible (C# overflows).
4. `D-ui-benchmark-empty-state`: before a run the status line says there are no results yet (Rust-only EN / VI text, like `pr_app::theme::texts`), and "Open latest report" is disabled while there is no report (C#: enabled, does nothing).
5. `D-ui-zoom-error-border`: a refused click zoom value also paints the box border in `Dark.Warning` until the text is edited; the error line stays and Apply stays enabled.
6. `D-ui-external-editor-row-tip`: each row of the external editors list has its full name as a tooltip.
7. `D-ui-recovery-path-box`: the Recovery source and destination boxes are as high as the lines the EDIT control makes (at most six, fewer when the window is short so the details box keeps its minimum). When both do not fit, the gap under each group shrinks from 8 to 4 units; a box still too low is sized to the lines that fit with a vertical scroll bar. C# measures with `DT_WORDBREAK`, which cannot break a path.

## Consequences

A very long file name in the batch review pushes the other columns right (horizontal scroll bar). In the compact benchmark grid long names end in an ellipsis (label tooltips exist). A path past the six lines is scrolled; "Copy path" gives the whole value. Under high contrast the zoom box has no coloured border. The row tooltip also appears over short names; it is proven by its native test only. Proof: the tests named in the PARITY rows (off-screen prints; nobody looked at the live app). Undo: revert the commit; each item is independent.
