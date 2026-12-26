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

- `workspace.json` next to `config.json`: `{"version":1,"layout":"classic","panels":{"top":true,"left":true,"right":true,"film":true},"cell":180}`; the cell size is clamped to 120..280. Later keys, written only when set: `saveCpuAndRam` and `closed` (the closed panel sections, see [the panels ADR](ADR-D-2026-12-24-workspace-panels.md)).
- A missing field takes its default and an unknown one is ignored. Any damage (not a JSON object, a known field of the wrong type or with an unknown value) or a newer version gives all defaults.
- A newer file, or one that cannot be read, is never overwritten. Writes are atomic; with several windows the last one wins.

### Keys and mouse

Sections 1.6 and 1.7 of the plan: the workspace owns the mouse outside the image area (in Grid and while cropping also inside it), its keys never take over a binding the user changed, Develop's Ctrl+Z never reaches the file undo, and Esc never closes the app there.

## Consequences

- Known limits of the first version: panels are not readable by screen readers and not reachable by keyboard (keys and menus still cover the commands); no multi-select or batch actions; comparing two ordinary photos has no Select and Candidate roles; Develop has only the parameters of the current recipe.
- The first step (geometry, scene, pointer machine, grid and filmstrip geometry, settings file) is pure code and is not wired to anything.

### State and keys (step W4)

- Module and view are derived: Develop while edit mode is open; view = open survey (Compare when it stands in for two photos), else Compare, else the grid flag, else Loupe. There is no separate "return view": the grid flag stays set under Compare and Survey, so closing them returns to it. This replaces `return_view` of the plan's section 1.1.
- "Go to Develop" is a wish for one photo, dropped by any other view or photo. The router treats the wish as Develop, so Ctrl+Z cannot reach the file undo while the photo is on its way.
- The edit history (100 steps per photo, this session only) keeps the recipe before and after each change. A recipe that did not come from the last step (another window, a replaced picture) ends the history of that photo instead of being overwritten by an older one.
- In the grid a command that changes, marks or sends away the selected photo runs only while its cell is on screen; otherwise the key scrolls to it. Zoom and pan commands do nothing there.
- A failed write of `workspace.json` is logged and does not hold a window close.


### Frame and layout switch (step W5)

- Until the grid is painted (step W8) no key, button or Esc enters it (`GRID_AVAILABLE`), and it has no button.
- The frame is built when it is drawn or hit, from a small `FrameInfo` read after each change, not by a posted refresh: it has a dozen items and no file-wide data. Panel snapshots (step W6) follow the plan.
- A panel swallows presses, the wheel and the other buttons outside the image area; a release passes unless the frame took the press, so an image pan that ends over a panel ends normally. A pan or compare drag that is active when the area changes is ended first.
- With the top bar collapsed, and in full screen Loupe, Compare and Survey, there is no switch button; the 8-high strip or F11 brings it back.
- The "Quick edit" menu entry names the key of the layout in use (`E` in Classic; `D` to open Develop and `E` to leave it in the workspace).

### Develop sliders and Before/After (step W10, view-model half)

- A drag is one history step and one save: no save delay runs until it ends. It also ends with another slider, a key or button, Ctrl+Z (which then takes the drag back) and when the photo, the folder or the window is left; the last value is saved to the photo the drag began on. While a window close waits, moves are saved like key presses.
- A slider command names its photo and folder load and is ignored for any other, while the recipe is read and while keys wait to move on.
- Before/After is a display look in the presenter, apart from the look of the window: the recipe, its save and an export keep the edit. Every change of the recipe, another photo, leaving Develop and switching to the Classic layout turn it off.
- Not done here: the slider panel (next section).

### Develop panel (step W10, panel half)

- One value text and one mouse slider per parameter, then Reset all and Before/After. A click sets the value under the pointer as one step; a double click resets the value, so it leaves two steps (the click, then the reset). The offset sliders are disabled without a crop.
- A drag changes the recipe at most once per frame: the newest pointer position is taken on the window's frame clock. Release and capture loss end the drag; so does a panel that leaves the screen.
- Esc during a drag restores the value from before it, adds no history step and is used up, also in full screen. The button still held does nothing more. A press is likewise dropped when the photo changes under it.
- The sliders take the mouse only. The slider latency on a 45 MP photo is not measured.

### Look after the first trial build

- The bars and strips are `#1E1E1E`, darker than the panels (`#383838`), so that the parts stand apart. The folder and the gear use the glyphs of the Windows icon font instead of the colour emoji. In Classic the switch button has round corners like the toolbar beside it.
