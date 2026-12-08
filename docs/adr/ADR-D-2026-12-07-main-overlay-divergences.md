# ADR-D-2026-12-07: main window overlay and Compare (UI review)

Status: Proposed, acted on (2026-12-08, owner asked to fix the review defects, also those identical in C#; no separate confirmation).

## Context

The [UI review of 2026-12-07](../reviews/UI-REVIEW-2026-12-07.md) confirmed defects of the main window that the C# app has too (`StatusPanel.cs`,
`CompareLayer.cs`, `MainViewModel.cs`): an empty status pill, the same sentence in the centre and in the status line, an error that looks like information,
a reason cut by an ellipsis, and the status line drawn over the Compare cell borders.

## Decision

Differences from C#, one PARITY row each:

1. `D-ui-main-status-panel`: the status panel is hidden when it has no content (status line, EXIF line, skipped row). The status line is hidden while the centred
   message (Rust only) shows the same sentence.
2. `D-ui-main-error-state`: an image error and a folder that cannot be opened (also a launch path that does not exist, which is now kept until the next open like
   a failed load) are drawn on `Dark.ErrorBackground`, in the status panel and in the centred message, and wrap. The panel is tinted only while it shows the error
   line: when the sentence is in the centre (or "file info" is off) a panel that holds just the EXIF line or the skipped row keeps the normal colour. An event status text wraps, and is tinted when it reports a failure (updated 2026-12-08). The code that writes the
   sentence says so (`set_failure_status`), it is not guessed from the text. Failure: the requested work or part of it (the journal write included) was not done,
   or its result cannot be trusted. Information: success, progress, a cancel by the user, nothing to do, a transient busy rejection. Every other status line keeps one line with an ellipsis, as in C#. The centred message always wraps. No icon and
   no catalog key are added.
3. `D-ui-compare-status-room`: the Compare panel leaves 40 DIP below it (C#: 8), so a one-line status pill does not cover the cell borders. Extended on
   2026-12-08: the room follows the height of the status panel ([ADR](ADR-D-2026-12-08-ui-review-leftovers.md)), which replaces the two Compare consequences below.

Not changed: the toolbar at the 320x240 minimum size (finding 79). The overlay is laid out in DIP, so 150 % and 200 % have the same proportions as 100 %; all four
buttons are visible, nothing overlaps, and with auto-hide on the toolbar leaves when idle. A compact toolbar would need padding that depends on the client width,
too much for what it gives. C# uses the same minimum size.

## Consequences

A wrapped message grows upwards and can cover the bottom of the photo or of the Compare cells; at 320x240 a long centred path reaches the toolbar. A status panel
taller than one line (EXIF, skipped row, large font, wrapped message) can still reach the Compare borders. With the overlay hidden or "file info" off, Compare
keeps an empty strip below the panel.

Proof: the tests named in the PARITY rows. The evidence is images read back from the render surface of a window parked off screen; nobody looked at the live app.

## Undo

Revert the commit; no data or setting format changes.
