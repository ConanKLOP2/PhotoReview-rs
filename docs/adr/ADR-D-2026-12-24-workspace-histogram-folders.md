# ADR-D-2026-12-24: histogram and folder list of the workspace layout

Status: Proposed, acted on (2026-12-24, standing instruction; no user confirmation yet). Steps W12 and W13 of [`WORKSPACE-PLAN.md`](../WORKSPACE-PLAN.md), wired to their panels; not visually verified.

## Context

Both sections belong to the workspace layout of [`ADR-D-2026-12-24-workspace-layout.md`](ADR-D-2026-12-24-workspace-layout.md). The C# app has neither.

## Decision

- Each section has one worker job at a time; the latest request wins, and hiding the section cancels it. Nothing runs unless the section asks.
- Histogram: red, green, blue and Rec. 709 luminance of the displayed preview, 256 bins each, from an evenly spaced grid of at most 1,000,000 pixels. A premultiplied pixel is counted with its straight colour, a fully transparent one not at all; transparency is not composed over the canvas. A new picture of the same photo (an edit, Before/After, the full-resolution image) keeps the previous curves until the new ones are ready; a failed image is not tried again.
- The histogram is of the one photo on screen. Another photo clears the curves at once, and until its picture is drawn the area stays empty. Compare, Survey, the grid, Classic and a closed panel have no histogram and start no job. The curves are scaled to the highest bin of the four channels.
- Folders: the current folder among its siblings (one listing of the parent, no sibling opened or counted). A root, or a parent that cannot be read, shows the current folder alone. A folder change drops the old list at once. A click on another folder opens it with `open_folder`; the current one carries a check mark. A list that failed shows no section.

## Consequences

- An even grid can alias with a periodic pattern.
- A collapsed section still computes and lists: only the window knows that it is collapsed.
- A new sibling folder appears after the folder changes or the panel is closed and opened again.
- A listing that hangs (a dead network share) holds the one folder job until the system answers.
- A running histogram job keeps its picture in memory until it ends.
