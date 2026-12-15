# ADR-D-2026-12-08: rounded edit boxes in the iOS themes

Status: Proposed, acted on (2026-12-08, owner asked to fix the review defects; no separate confirmation).

## Context

The UI review of 2026-12-07 found square edit boxes beside rounded combo boxes and buttons in the iOS themes (findings 47, 37, 16; P-494). Every `EDIT` uses `WS_EX_CLIENTEDGE`: a 1 to 2 px non-client frame around a rectangular client area.

## Decision

1. Only the non-client area is drawn by the app; styles, layout, text and scroll bars stay with Windows.
2. A single-line box takes the button radius; its side frame is widened (`WM_NCCALCSIZE` of the centring subclass) so the client area does not cut the outline, only when the chrome painter is attached. A single-line box without a widened frame, and a multi-line box (client area unchanged), get a corner of at most 4 px.
3. Outline, first match wins: error (warning colour, two layers, also on a disabled box), disabled (plain border), focus (accent ring), else the field border. The frame is repainted on focus and enable changes.
4. Classic Dark is unchanged.

## Consequences

The text area of a single-line box in iOS themes is a few px narrower per side, so a long value scrolls a little earlier. High contrast was not tried. Proof: the tests named in PARITY row `D-ui-edit-rounded-border` (off-screen prints only). Undo: revert the commit; no format changes.
