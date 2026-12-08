# ADR-D-2026-12-08: rounded edit boxes in the iOS themes

Status: Proposed, acted on (2026-12-08, owner asked to fix the review defects; no separate confirmation).

## Context

The [UI review of 2026-12-07](../reviews/UI-REVIEW-2026-12-07.md) found square edit boxes beside rounded combo boxes and buttons in the iOS themes
(findings 47, 37, 16; P-494). Every `EDIT` uses `WS_EX_CLIENTEDGE`, so its border is a non-client frame of 1 to 2 px around a rectangular client area.

## Decision

1. Only the non-client area is drawn by the app. Window styles, layout, text and scroll bars stay with Windows.
2. A single-line box takes the button radius. Its side frame is widened (`WM_NCCALCSIZE` of the centring subclass) so the rectangular client area does not cut
   the outline. The widening happens only when the chrome painter is attached, because nothing else would draw the corners.
3. A multi-line box keeps a corner of at most 4 px and its client area is not changed. A single-line box without a widened frame gets the same small corner.
4. Outline, first match wins: error (warning colour, two layers, also on a disabled box), then disabled (plain border), then focus (accent ring), else the
   field border. The frame is repainted on focus and enable changes.
5. Classic Dark is unchanged.

## Consequences

The text area of a single-line box in the iOS themes is a few px narrower on each side, so a long value scrolls a little earlier. A theme change recalculates
the frames. High contrast was not tried.

Proof: the tests named in PARITY row `D-ui-edit-rounded-border`; off-screen window prints only, nobody looked at the live app or moved a window between monitors.

## Undo

Revert the commit; no data or setting format changes.
