# ADR-D-2026-12-07: Settings window layout and texts (UI review)

Status: Proposed, acted on (2026-12-07, owner asked to fix the review defects, also those identical in C#; no separate confirmation).

## Context

The UI review of 2026-12-07 confirmed Settings window defects that C# has too (`SettingsDialog.cs`, `SettingsPageBuilder.cs`, page classes). Declarations, settings values, catalogs and layout goldens stay as in C#; only what is shown changes.

## Decision

Differences from C#, one PARITY row each:

1. `D-ui-settings-captions`: a group box whose caption repeats the page title (General, Display, Performance, Diagnostics) shows no caption. The `Mouse & zoom` group of the Mouse page keeps its caption: it separates that group from the `Zoom` group above it.
2. `D-ui-settings-shortcut-hint`: the hint line of the Shortcuts page starts with a capital (the catalog string stays lower case).
3. `D-ui-settings-row-alignment`: a closed combo box is centred on its row by its real height; a trackbar is moved down so its thumb is level with the label and value.
4. `D-ui-settings-check-grid`: the check boxes of the title bar and EXIF flows stand in equal columns (C# uses a `WrapPanel`).
5. `D-ui-settings-zoom-key-names`, `D-ui-settings-key-box-names`: the zoom shortcut list, the Shortcuts key boxes and the duplicate-key message name keys by what a person reads (`pr_app::menus::builder::shortcut_box_label`: `D2` reads `2`, `Add` reads `+`). `OemPlus` and `OemMinus` read `Main +` and `Main -`. Only the shown text changes; the box keeps the stored name for Save, import and export.
6. `D-ui-settings-long-text`: text that cannot wrap is cut with an ellipsis: the duplicate-key warning (40 characters per word, 300 in all), the editor name in the "declared editors" line (40) and the version under the page list (24). Stored values are unchanged.
7. `D-ui-settings-ram-slider`: a RAM cache range of one value (90 % to 90 %) disables the slider.
8. `D-ui-settings-minimum-width`: the window cannot be narrower than 460 dialog units (about 805 px at 96 DPI; C#: 360), capped at the monitor work-area width (never below the C# minimum). Preferred width (540 units) is unchanged.
9. `D-ui-action-profiles-key-names` (UI finding 102): the Action profiles dialog shows the same readable key names in the row badge, shortcut box and duplicate warning. Its plain text box is mapped back to the stored name on save (`pr_app::menus::builder::shortcut_from_box_text`, case and outer spaces ignored; other text passes unchanged). Rust therefore accepts typed text that C# rejects (`1`, `+`, `-`, `,`, `.`, `PgDn`, `Num 1`, `Main +`, `Backspace`); a hand-edited stored value of that shape is turned into the key it reads as when its row is opened and saved. Stored formats do not change.

## Consequences

A screen reader no longer hears a group name on the four pages; the General group is now an unnamed card. Menus show `+` for both `Add` and `OemPlus`, Settings says `Main +` for the second. A very long warning does not list every conflicting action; check box pages can be a few rows taller; on a small screen at high scale the RAW combo boxes can be cut again. Proof: the tests named in the PARITY rows (off-screen prints only). Undo: revert the commit; each item is independent.
