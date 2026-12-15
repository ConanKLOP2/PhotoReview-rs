# ADR-D-2026-12-08: list dialog selection, status room under Compare, drop hint (UI review leftovers)

Status: Proposed, acted on (2026-12-08, owner asked to fix the review defects, also those identical in C#; no separate confirmation).

## Context

Three findings of the UI review of 2026-12-07 were still open, all C# behaviour:

- 9: the selected row of the list dialogs (default editor, skipped files, batch review) is the system blue rectangle (`ListDialog.cs`).
- 78: a status panel of two rows or more still covers the bottom of the Compare cells (`ADR-D-2026-12-07-main-overlay-divergences.md` left 40 DIP, one row).
- 81: the empty window does not say that a folder or photo can be dropped on it.

## Decision

1. `D-ui-list-dialog-selection`: the `ListDialog` list is owner-drawn (`LBS_OWNERDRAWFIXED | LBS_HASSTRINGS`) with the same selection look as the other owner-drawn lists (iOS: rounded pill and accent focus outline; classic: `Dark.Selection` across the row). Rows are never ellipsized and are as wide as the horizontal extent. Batch review cells sit on the column stops. Strings stay in the list box (type-ahead, `LB_GETTEXT`, accessibility). In high contrast the selected text takes `COLOR_HIGHLIGHTTEXT`. Rows are 2 dialog units higher than the font.
2. `D-ui-compare-status-room` (extended): before each Compare frame the room below the status panel is 8 DIP without a panel, 40 DIP for one row, down to the top edge of a taller panel, at most half of the client height. Clicks and scroll bars use the same value. The panel is anchored to the client area, so there is no feedback; nothing extra runs outside Compare.
3. `D-ui-empty-drop-hint`: the centred empty-state message has a second line "or drop a folder or photo on the window" (Vietnamese for `vi`). Catalogs are synced from C# and have no key, so the text is in code (`pr_app::overlay::center_message::drop_hint`) until C# adds one.

## Consequences

Compare cells change height when a status panel row appears or goes; the first frame after such a change can use the previous overlay model. A panel taller than half the window still covers the cells. In the empty state the two lines are left-aligned inside the centred card. Proof: the tests named in the PARITY rows (off-screen captures; no high-contrast theme tried). Undo: revert the commit; no format changes.
