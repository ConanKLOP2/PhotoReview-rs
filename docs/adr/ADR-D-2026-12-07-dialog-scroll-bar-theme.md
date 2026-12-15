# ADR-D-2026-12-07: dialog scroll bars follow the theme (UI review)

Status: Proposed, acted on (2026-12-07, owner asked to fix the review defects, also those identical in C#; no separate confirmation).

## Context

The UI review of 2026-12-07 confirmed a light, bevelled classic scroll bar inside the dark dialogs (lists, list views, Settings page, Recovery details box). C# does the same on purpose: every control gets `SetWindowTheme("", "")`, and `NativeDialogChromePainter.cs` records that the `DarkMode_*` themes and undocumented uxtheme ordinals worked only half on a real desktop (build 26300). The Recovery details box (`RecoveryDialog.cs`) is created with `WS_VSCROLL`, so a disabled bar shows even when the text fits.

## Decision

Differences from C#:

1. Controls with a scroll bar (`ListBox`, `ListView`, `ScrollBar`, multi-line or `WS_VSCROLL` / `WS_HSCROLL` `Edit`) and the combo drop-down list get `SetWindowTheme(name, NULL)`: `DarkMode_Explorer` for `ClassicDark` and `IosDark`, `Explorer` for `IosLight`. High contrast keeps the classic call (`chrome::{scroll_theme_for, wants_scroll_theme}`). A list view first gets the classic call, then ignores later `WM_THEMECHANGED` (`ChromeOs::keep_list_view_body`), then gets the scroll theme, so only its non-client scroll bars change (otherwise the theme restyles its body on comctl32 v6). The dialog answers `WM_CTLCOLORSCROLLBAR` with a brush of the track colour (`#171717` dark, `#F0F0F0` iOS light).
2. A theme change while a dialog is open re-applies the scroll theme (`NativeDialogChrome::retheme_scroll_bars`).
3. The Recovery details box shows its vertical scroll bar only while the text overflows (`recovery::path_panel::update_details_scroll_bar`).

This narrow use avoids the C# objection: bodies are still coloured by `WM_CTLCOLOR*`, owner draw or `LVM_SETBKCOLOR`; if a theme fails, only the bar stays light. No uxtheme ordinal is used.

## Consequences

`DarkMode_Explorer` is undocumented; a Windows without it draws a light bar. In iOS themes the bar is the flat Windows 11 bar. Toggling high contrast while a dialog is open does not re-theme it; a list view with the scroll theme no longer hears system theme changes. Proof: `dialogs_native_chrome`, native `dialogs_scrollbar_theme_native` and `dialogs_recovery_window_e2e`, `dialogs_recovery_details` (off-screen window prints; nobody looked at the live app). Undo: make `Win32ChromeOs::scroll_theme` return `None` and drop the `update_details_scroll_bar` call in `RecoveryContent::layout_controls`.
