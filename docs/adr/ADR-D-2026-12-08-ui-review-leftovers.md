# ADR-D-2026-12-08: list dialog selection, status room under Compare, drop hint (UI review leftovers)

Status: Proposed, acted on (2026-12-08, owner asked to fix the review defects, also those identical in C#; no separate confirmation).

## Context

Three findings of the [UI review of 2026-12-07](../reviews/UI-REVIEW-2026-12-07.md) were still open after the earlier fixes, all of them C# behaviour:

- 9: the selected row of the list dialogs (default editor, skipped files, batch review) is the system blue rectangle (`ListDialog.cs`, a system-drawn list box).
- 78: a status panel of two rows or more still covers the bottom of the Compare cells (`ADR-D-2026-12-07-main-overlay-divergences.md` left 40 DIP, one row).
- 81: the empty window does not say that a folder or photo can be dropped on it, although it can.

## Decision

1. `D-ui-list-dialog-selection`: the list of `ListDialog` is owner-drawn (`LBS_OWNERDRAWFIXED | LBS_HASSTRINGS`) with the same selection look as the other
   owner-drawn lists (iOS: rounded pill and accent focus outline; classic: `Dark.Selection` across the row). Rows are never cut with an ellipsis; the row is as
   wide as the horizontal extent, so the selection scrolls with the text. The batch review cells are placed on the column stops. The strings stay in the list
   box (type-ahead, `LB_GETTEXT`, accessibility). In a high-contrast theme the selected text takes `COLOR_HIGHLIGHTTEXT`. Rows are 2 dialog units higher than
   the font.
2. `D-ui-compare-status-room` (extended): before each Compare frame the overlay is laid out and the room below the panel follows the status panel: 8 DIP
   without a panel, 40 DIP for one row, down to the top edge of a taller panel, at most half of the client height. Clicks and scroll bars use the same value.
   The status panel is anchored to the client area and does not depend on the Compare layout, so there is no feedback. Nothing extra runs outside Compare.
3. `D-ui-empty-drop-hint`: the centred empty-state message has a second line "or drop a folder or photo on the window" (Vietnamese for `vi`). The catalogs are
   synced from C# and have no key, so the text is in code (`pr_app::overlay::center_message::drop_hint`), the way `pr_app::theme::texts` and
   `D-ui-benchmark-empty-state` do it. It goes away when C# adds a key.

## Consequences

The Compare cells change height when a row of the status panel appears or goes. The first Compare frame after such a change can use the previous overlay model
for one frame. A panel taller than half of the window (very large font, a long wrapped message in a small window) still covers the cells. In the empty state the
two lines are left-aligned inside the centred card.

Proof: the tests named in the PARITY rows. The visual evidence is off-screen captures; nobody looked at the live app, and no high-contrast theme was tried.

## Undo

Revert the commit; no data or setting format changes.
