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

## Navigator and zoom buttons (step W14)
- The navigator paints the picture the photo area already holds, from the window's GPU cache: no decode, no file read. It therefore follows EXIF rotation and the stored crop, and shows the old photo until the next one arrives.
- The frame marks the visible part; there is none when the whole photo is on screen (within 0.5 DIP). A click or a drag then does nothing; otherwise it centres the view on the pointer, kept inside the photo.
- Compare, Survey and Grid have no navigator. The zoom buttons (out, Fit, 100 %, in) stay in Compare and Survey with neither Fit nor 100 % marked, and are hidden in Grid.
- A zoom button runs the command of the matching key, so anchor, synced zoom and Fit behave as on the keyboard.
