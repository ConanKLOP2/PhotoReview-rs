# ADR-D-2026-12-24: switchable workspace layout

Status: Proposed (2026-12-24; layout switch requested by the owner, names and defaults not confirmed; nothing seen on screen).

## Context

The owner asked for a switch to a layout like a photo workspace: side panels, grid and filmstrip. The C# app has only the layout where the photo fills the window. The choices and their alternatives are rows P-513..P-516 of [`PROPOSED-DECISIONS.md`](../PROPOSED-DECISIONS.md); the facts read from the code, the geometry, the input rules and the PR list are in [`WORKSPACE-PLAN.md`](../WORKSPACE-PLAN.md). It builds on [`ADR-D-2026-12-22-lightroom-features.md`](ADR-D-2026-12-22-lightroom-features.md) and takes "Grid or filmstrip", "sliders and mouse crop" and "histogram" from "Not planned" in [`LIGHTROOM-PLAN.md`](../LIGHTROOM-PLAN.md) into scope.

## Decision

### Two layouts

- A second layout, "Workspace layout", sits next to today's "Classic layout". Classic stays the default and unchanged: its image area is exactly the client area.
- `config.json` is not touched.

### Geometry (DIP, inner edges snapped to device pixels)

- Top bar 36 (8 when collapsed), side strips 12, side panels 250, toolbar 36, filmstrip 112.
- Side strips appear from a client width of 634, both panels from 884; below that Library drops the right panel and Develop the left one. An automatic collapse never changes the saved flags.
- The toolbar and then the filmstrip appear only while the centre stays at least 200 high. A side panel needs the same height below the top bar.
- The filmstrip spans the whole width; side panels end above it.
- Full screen hides every part, the top bar too, in Loupe, Compare and Survey; Grid and Develop keep them.

### Drawing

- Panels are data: a scene of items with rectangles, ids and scrolled clip groups; one painter, one hit test and one pointer state machine. Everything but painting is testable without a window.
- A fixed dark grey palette of its own (canvas `#2B2B2B`, panels `#383838`, text `#D0D0D0`, neutral accent `#8A8A8A`). The Appearance setting keeps controlling Classic and the dialogs.
- New UI texts go into their own table, `localization/workspace_texts.rs`, beside `feature_texts.rs`, so parallel work does not share one file.

### Settings file

- `workspace.json` next to `config.json`: `{"version":1,"layout":"classic","panels":{"top":true,"left":true,"right":true,"film":true},"cell":180}`; the cell size is clamped to 120..280.
- A missing field takes its default and an unknown one is ignored. Any damage (not a JSON object, a known field of the wrong type or with an unknown value) or a newer version gives all defaults.
- A newer file, or one that cannot be read, is never overwritten. Writes are atomic; with several windows the last one wins.

### Keys and mouse

Sections 1.6 and 1.7 of the plan: the workspace owns the mouse outside the image area (in Grid and while cropping also inside it), its keys never take over a binding the user changed, Develop's Ctrl+Z never reaches the file undo, and Esc never closes the app there.

## Consequences

- Known limits of the first version: panels are not readable by screen readers and not reachable by keyboard (keys and menus still cover the commands); no multi-select or batch actions; comparing two ordinary photos has no Select and Candidate roles; Develop has only the parameters of the current recipe.
- The first step (geometry, scene, pointer machine, grid and filmstrip geometry, settings file) is pure code and is not wired to anything.
