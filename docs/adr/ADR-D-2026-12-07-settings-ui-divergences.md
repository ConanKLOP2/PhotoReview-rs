# ADR-D-2026-12-07: Settings window layout and texts (UI review)

Status: Proposed, acted on (2026-12-07, owner asked to fix the review defects, also those identical in C#; no separate confirmation).

## Context

The [UI review of 2026-12-07](../reviews/UI-REVIEW-2026-12-07.md) confirmed defects of the Settings window that the C# app has too (`SettingsDialog.cs`,
`SettingsPageBuilder.cs` and the page classes). The declarations, the settings values, the catalogs and the layout goldens stay as in C#; only what is shown
changes.

## Decision

Differences from C#, one PARITY row each:

1. `D-ui-settings-captions`: a group box whose caption repeats the page title (General, Display, Performance, Diagnostics) shows no caption, and its content
   starts just below the frame line. The `Mouse & zoom` group of the Mouse page keeps its caption although it equals the page title: it is the second
   group of that page and the caption is what separates it from the `Zoom` group above it.
2. `D-ui-settings-shortcut-hint`: the hint line of the Shortcuts page starts with a capital. The catalog string is the second half of the C# group header and is
   lower case on purpose; it is not edited.
3. `D-ui-settings-row-alignment`: a closed combo box is centred on its row by its real height, and a trackbar is moved down so that its thumb is level with the
   label and the value.
4. `D-ui-settings-check-grid`: the check boxes of the title bar and EXIF flows stand in equal columns (as wide as the widest box). C# uses a `WrapPanel`.
5. `D-ui-settings-zoom-key-names`: the zoom shortcut list of the Mouse page names keys as the menus do (`2`, `+`), extending UI/UX finding #24
   (`pr_app::menus::builder::display_key_name`). The Shortcuts page boxes keep the stored names, because their text is what is saved.
6. `D-ui-settings-long-text`: text that cannot wrap is cut with an ellipsis: the duplicate-key warning (40 characters per word, 300 in all, cut after a whole
   name), the editor name in the "declared editors" line (40; the sentence then has no full stop after the ellipsis) and the version under the page list (24).
   The stored values are unchanged.
7. `D-ui-settings-ram-slider`: a RAM cache range of one value (90 % to 90 %) disables the slider. The "Allowed: 90% to 90%" sentence is from the catalog and stays.
8. `D-ui-settings-minimum-width`: the window cannot be narrower than 460 dialog units (about 805 px at 96 DPI; C#: 360). 450 units still cut the Vietnamese RAW
   combo box at 192 DPI. The raise stops at the width of the monitor's work area (never below the C# minimum), so a small screen at a high scale cannot push the
   buttons off it. The preferred width (540 units) is unchanged.

## Consequences

A screen reader no longer hears a group name on the four pages whose group repeated the title. In the real app the General group follows the Language group and is
now an unnamed card. The Mouse and Shortcuts pages call the same key by two names (`2` and `D2`), and `Add` and `OemPlus` both read `+`, as in the menus. Not every
conflicting action is listed in a very long warning (the boxes are still marked); a cut editor name is whole in "Manage editors". The check box pages can be a few
rows taller. On a small screen at a high scale the minimum is the work area width and the RAW combo boxes can be cut again.
Proof: the tests named in the PARITY rows. The evidence is off-screen window prints; nobody looked at the live app or a real high-DPI monitor.

## Undo

Revert the commit; each item is independent.
