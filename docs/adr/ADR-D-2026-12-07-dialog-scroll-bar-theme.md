# ADR-D-2026-12-07: dialog scroll bars follow the theme (UI review)

Status: Proposed, acted on (2026-12-07, owner asked to fix the review defects, also those identical in C#; no separate confirmation).

## Context

The [UI review of 2026-12-07](../reviews/UI-REVIEW-2026-12-07.md) confirmed a light, bevelled classic scroll bar inside the dark dialogs (and a classic bar beside the
rounded iOS controls): lists, list views, the Settings page scroll bar and the Recovery details box. C# does the same on purpose: every control gets
`SetWindowTheme("", "")`, and `NativeDialogChromePainter.cs` (about lines 30 to 42) records that the `DarkMode_*` themes and the undocumented uxtheme ordinals worked
only half on a real desktop (build 26300), so the scroll bars keep the classic look. The Recovery details box (`RecoveryDialog.cs`) is created with `WS_VSCROLL`, so a
disabled bar is shown even when the text fits.

## Decision

Differences from C#:

1. Controls with a scroll bar (`ListBox`, `ListView`, `ScrollBar`, and a multi-line or `WS_VSCROLL` / `WS_HSCROLL` `Edit`) and the drop-down list of a combo box get
   `SetWindowTheme(name, NULL)` instead of the classic call: `DarkMode_Explorer` for `ClassicDark` and `IosDark`, `Explorer` for `IosLight`. High contrast keeps the
   classic call. All other controls and the list view header are unchanged (`chrome::{scroll_theme_for, wants_scroll_theme}`).
   A list view first gets the classic call, then ignores later `WM_THEMECHANGED` (`ChromeOs::keep_list_view_body`, a window subclass), then gets the scroll theme:
   without that, the theme also restyles its body (column divider lines over the empty area, its own selection box instead of the `Dark.Selection` fill), measured on
   comctl32 v6. With the guard the body pixels are identical to the classic list view and only the non-client scroll bars change.
   The dialog answers `WM_CTLCOLORSCROLLBAR` with a brush of the track colour (`#171717` dark, `#F0F0F0` iOS light), because the themed scroll bar control fills
   (part of) its track with that brush; with the window brush the Settings bar looked broken into pieces in the iOS themes.
2. A theme change while a dialog is open re-applies the scroll theme (`NativeDialogChrome::retheme_scroll_bars`).
3. The Recovery details box shows its vertical scroll bar only while the text overflows (`recovery::path_panel::update_details_scroll_bar`).

Why the C# objection does not apply to this narrow use: the control bodies are still coloured by `WM_CTLCOLOR*`, owner draw or `LVM_SETBKCOLOR` and the flat border
is still painted by the chrome; if a theme fails to apply, only the scroll bar stays light, which is the old state. No uxtheme ordinal is used
(`SetPreferredAppMode` is not called for this).

## Consequences

`DarkMode_Explorer` is not documented; a Windows without it draws a light bar. In the iOS themes the bar is the flat Windows 11 bar, not a hand-drawn pill, and the
thumb is a thin strip until hovered. Turning high contrast on or off while a dialog is open does not re-theme it. A list view that was given the scroll theme no
longer hears of system theme changes (its colours are set by message; its body has no theme data). Proof: `dialogs_native_chrome`, native `dialogs_scrollbar_theme_native` and `dialogs_recovery_window_e2e`,
`dialogs_recovery_details`. The evidence is off-screen window prints; nobody looked at the live app yet.

## Undo

Make `Win32ChromeOs::scroll_theme` return `None` and drop the `update_details_scroll_bar` call in `RecoveryContent::layout_controls`.
