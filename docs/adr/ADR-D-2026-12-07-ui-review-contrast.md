# ADR-D-2026-12-07: readable list rows and iOS light contrast (UI review)

Status: Proposed, acted on (2026-12-07, owner asked to fix the review defects, also those identical in C#; no separate confirmation of the values).

## Context

The UI review of 2026-12-07 confirmed weak contrast in the Rust-only iOS look (P-494) and two defects of the owner-drawn list row that C# (`NativeControls.cs` `DrawItem`) has too (P-493): the badge pill is the text width plus ONE `padX`, and the muted subtitle stays `Dark.TextMuted` on a selected row (2.5:1 on `#3A5A80`).

## Decision

In every theme (differs from C#): `row_layout` uses `badge_width = text width + 2 * pad_x`; the subtitle of a selected row is `Dark.TextSoft` (`basic::subtitle_color_key`).

Rust-only, iOS themes (`ClassicDark` unchanged):

- light secondary text `#636366`, warning `#9A4600`, error `#D70015`, overlay panel `#E6F2F2F7`, light "good" tone `#1E7B34`;
- new iOS-only keys `Dark.TextDisabled` and `Dark.FieldBorder`;
- a badge on a selected row is a `Dark.Input` pill;
- a disabled check box, radio button or combo label is `Dark.TextDisabled` (an iOS group box caption keeps `Dark.TextFaint`);
- the toolbar folder and settings icons use `Segoe MDL2 Assets` (`FolderOpen` U+E838, `Settings` U+E713) so they take the text colour (classic keeps the colour emoji, as C#); `Segoe UI Symbol` was dropped because its U+2699 looks like a crosshair;
- both icons are 16 DIP with padding `(8, 2)` (classic and C#: gear 12, `(8, 4)`).

Not changed: disabled `EDIT` text in dark (drawn by Windows) and square edit box corners. The bright Settings scroll bar belongs to the scroll bar ADR.

## Consequences

A row with a badge gives the title `pad_x` pixels less. Light iOS secondary text is darker than Apple's system grey. Proof: contrast tests in `dialogs::native::painter::look`, `dialogs_native_controls_basic::row_layout_with_badge`, `overlay_theme_look`, native `dialogs_native_contrast_paint`. Undo: restore `badge_width = extent.x + pad_x`, return `Dark.TextMuted` from `subtitle_color_key`, and the former values in `theme::tables`.
