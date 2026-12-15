# ADR-D-2026-12-07: main window overlay and Compare (UI review)

Status: Proposed, acted on (2026-12-08, owner asked to fix the review defects, also those identical in C#; no separate confirmation).

## Context

The UI review of 2026-12-07 confirmed main-window defects that C# has too (`StatusPanel.cs`, `CompareLayer.cs`, `MainViewModel.cs`): an empty status pill, the same sentence in the centre and in the status line, an error that looks like information, a reason cut by an ellipsis, and the status line over the Compare cell borders.

## Decision

Differences from C#, one PARITY row each:

1. `D-ui-main-status-panel`: the status panel is hidden when it has no content (status line, EXIF line, skipped row). The status line is hidden while the centred message (Rust only) shows the same sentence.
2. `D-ui-main-error-state`: an image error and a folder that cannot be opened (also a launch path that does not exist, kept until the next open like a failed load) are drawn on `Dark.ErrorBackground`, in the status panel and the centred message, and wrap. The panel is tinted only while it shows the error line. An event status text wraps and is tinted when it reports a failure; the code says so (`set_failure_status`), it is not guessed from the text. Failure: the requested work or part of it (the journal write included) was not done, or its result cannot be trusted. Information: success, progress, a user cancel, nothing to do, a transient busy rejection. Other status lines keep one line with an ellipsis, as in C#. The centred message always wraps. No icon or catalog key is added.
3. `D-ui-compare-status-room`: the Compare panel leaves 40 DIP below it (C#: 8). Extended 2026-12-08: the room follows the height of the status panel ([ADR](ADR-D-2026-12-08-ui-review-leftovers.md)).

Not changed: the toolbar at the 320x240 minimum size (finding 79); the overlay is laid out in DIP, all four buttons are visible and nothing overlaps. C# uses the same minimum size.

## Consequences

A wrapped message grows upwards and can cover the bottom of the photo or Compare cells; at 320x240 a long centred path reaches the toolbar. A status panel taller than one line can still reach the Compare borders. With the overlay hidden or "file info" off, Compare keeps an empty strip below the panel. Proof: the tests named in the PARITY rows (off-screen render images; nobody looked at the live app). Undo: revert the commit; no format changes.
