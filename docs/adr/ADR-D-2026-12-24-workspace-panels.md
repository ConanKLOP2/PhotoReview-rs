# ADR-D-2026-12-24-workspace-panels: the panel framework of the workspace layout (step W6)

- **Status:** Proposed, acted on (2026-12-24, standing instruction; no user confirmation yet)
- **Sources:** `docs/LIGHTROOM-PLAN.md`, [ADR-D-2026-12-22](ADR-D-2026-12-22-lightroom-features.md), `docs/WORKSPACE-PLAN.md` (W6). Rust only; C# has no twin.

## Decision
- Every panel and toolbar segment is registered once (`pr_app::workspace::panels`). A panel without content adds no items, so no empty header is shown. Folder-wide snapshots are cached by the revisions they depend on; a closed panel is not read.
- The view model is read in a posted refresh only. Painting and hit testing use the snapshots.
- New worker data is counted per panel, so it does not read another panel's folder-wide snapshot again.
- Collapsed sections and scroll offsets last for the window's session only; `workspace.json` does not change. A scroll offset survives content that is shorter for a moment (the details of a photo still loading).
- A panel's `action` also gets the rectangle of the item, and a click carries the release position, so a slider or the navigator can turn a pointer position into a value.
- The overlay's edit panel is hidden only while the Develop panel is on screen, open and every value row is wholly inside the visible part of its column. With the right panel closed (F8, narrow window), the section collapsed or a row cut off or scrolled away (low window) it stays, so the values being changed are always visible. The plan said "the step that adds that panel hides it".
- The photo details show the nine values of the photo, whatever the setting of the information line says.

## Panels over the menu commands (step W9)
- The panels add no command: they call those of the right-click menu (`apply_metadata_from_menu`, `apply_collection_action`, `apply_edit_action`, export). A click names the photo and the folder load its items were read for; with another photo on screen the command is refused with the "not run" status, after another folder load it does nothing. Prompts and questions are the existing ones and open from the posted click.
- A click on the stars, flag or label that is set takes it off.
- With rating off the rating panel has one "Turn on ratings" button and the toolbar segment is empty. Nothing else turns rating on.
- The Quick Collection check of the photo is in the rating panel: the collections panel is cached by revisions and not read again for another photo. A click on a collection row shows only that collection, a second one every photo. Adding the photo to a named collection stays in the right-click menu.

## Filter and sort (step W11)
- The filter panel is the "Filter and sort" submenu of the right-click menu flattened into rows, so counts, rating gating, ticked values no photo has, the cap of 100 values per group and the texts are the menu's. An item's id is a hash of what it does, so a press on one value never releases as another while values arrive.
- Nothing is read until a filter, a sort or "Read photo details" asks. While reading, the panel is read again after every 64 photos and at the end, not after each one: every read walks the folder.
- A filter that matches no photo is dropped as before (L2); the panel says "No photo matches" until the next request, "Clear filters" or a folder load.
- The toolbar segment cycles through the sort keys (rating only with rating on) and has a button for the direction. A key that needs EXIF or sidecar values reads them for the folder, also when it is only passed on the way to another one.
- The filter bar of the grid has the exact star values, the pick and reject flags and "Clear filters". `\` opens it in the grid only; this is kept for the window's session, not in `workspace.json`.
