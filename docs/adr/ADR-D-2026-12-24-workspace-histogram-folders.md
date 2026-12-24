# ADR-D-2026-12-24: histogram and folder list of the workspace layout

Status: Proposed (2026-12-24; steps W12 and W13 of [`WORKSPACE-PLAN.md`](../WORKSPACE-PLAN.md), computing halves only; not wired to a panel, nothing seen on screen).

## Context

Both sections belong to the workspace layout of [`ADR-D-2026-12-24-workspace-layout.md`](ADR-D-2026-12-24-workspace-layout.md). The C# app has neither.

## Decision

- Each section has one worker job at a time; the latest request wins, and hiding the section cancels it. Nothing runs unless the section asks.
- Histogram: red, green, blue and Rec. 709 luminance of the displayed preview, 256 bins each, from an evenly spaced grid of at most 1,000,000 pixels. A premultiplied pixel is counted with its straight colour, a fully transparent one not at all; transparency is not composed over the canvas. The previous histogram stays until the new one is ready, and a failed image is not tried again.
- Folders: the current folder among its siblings (one listing of the parent, no sibling opened or counted). A root, or a parent that cannot be read, shows the current folder alone. A folder change drops the old list at once.

## Consequences

- An even grid can alias with a periodic pattern.
- A listing that hangs (a dead network share) holds the one folder job until the system answers.
- A running histogram job keeps its picture in memory until it ends.
