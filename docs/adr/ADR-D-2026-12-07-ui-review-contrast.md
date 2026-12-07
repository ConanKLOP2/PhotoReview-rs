# ADR-D-2026-12-07: readable list rows and iOS light contrast (UI review)

Status: Proposed, acted on (2026-12-07, owner asked to fix the review defects, also those identical in C#; no separate confirmation of the values).

## Context

The [UI review of 2026-12-07](../reviews/UI-REVIEW-2026-12-07.md) confirmed weak contrast in the Rust-only iOS look (P-494) and two defects of the owner-drawn list row
that C# (`NativeControls.cs` `DrawItem`) has too (P-493): the badge pill is the text width plus ONE `padX`, and the muted subtitle stays `Dark.TextMuted` on a selected row
(2.5:1 on the classic selection `#3A5A80`).

## Decision

Differences from C#, in every theme:

1. `row_layout`: `badge_width = text width + 2 * pad_x`.
2. The subtitle of a selected row is drawn in `Dark.TextSoft` (`basic::subtitle_color_key`).

Rust-only, iOS themes (no C# counterpart; `ClassicDark` palette and draw ops unchanged):

- light secondary text `#636366`, warning text `#9A4600`, error text `#D70015`, overlay panel `#E6F2F2F7`, light "good" tone `#1E7B34`;
- new iOS-only keys `Dark.TextDisabled` and `Dark.FieldBorder` (edit boxes and idle combo boxes, not blended into a hairline);
- a badge on a selected row is a `Dark.Input` pill;
- a disabled check box, radio button or combo label is `Dark.TextDisabled`, like a disabled button (an iOS group box caption keeps its fainter
  `Dark.TextFaint` as before);
- the toolbar's folder and settings icons come from the Windows icon font `Segoe MDL2 Assets` (Windows 10 and 11), `FolderOpen` U+E838 and
  `Settings` U+E713, so they take the text colour (classic keeps the colour emoji, as C#). `Segoe UI Symbol` was tried first and dropped: its U+2699
  looks like a crosshair, not a gear. Tooltips and accessibility names are separate localised texts and do not change;
- both icons are 16 DIP with padding `(8, 2)` (classic and C#: the gear is 12 and `(8, 4)`).

Not changed: disabled `EDIT` text in dark (drawn by Windows; WCAG exempts inactive controls) and square edit box corners (the border is a 1-2 px non-client frame around a
rectangular client). The bright Settings scroll bar belongs to the scroll bar work, not to this record.

## Consequences

A row with a badge gives the title `pad_x` pixels less (it already ellipsizes). Light iOS secondary text is darker than Apple's system grey. Proof: the contrast tests in
`dialogs::native::painter::look`, `dialogs_native_controls_basic::row_layout_with_badge`, `overlay_theme_look`, and the native pixel tests `dialogs_native_contrast_paint`.

## Undo

Restore `badge_width = extent.x + pad_x`, return `Dark.TextMuted` from `subtitle_color_key`, and the former values in `theme::tables`.
