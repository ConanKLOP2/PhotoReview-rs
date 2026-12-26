# ADR-D-2026-12-24-workspace-panels: the panel framework of the workspace layout (step W6)

- **Status:** Proposed, acted on (2026-12-24, standing instruction; no user confirmation yet)
- **Sources:** `docs/LIGHTROOM-PLAN.md`, [ADR-D-2026-12-22](ADR-D-2026-12-22-lightroom-features.md), `docs/WORKSPACE-PLAN.md` (W6). Rust only; C# has no twin.

## Decision
- Every panel and toolbar segment is registered once (`pr_app::workspace::panels`). A panel without content adds no items, so no empty header is shown. Folder-wide snapshots are cached by the revisions they depend on; a closed panel is not read.
- The view model is read in a posted refresh only. Painting and hit testing use the snapshots.
- New worker data is counted per panel, so it does not read another panel's folder-wide snapshot again.
- Closed sections are kept in `workspace.json`; scroll offsets last for the window's session only (see "Polish" below). A scroll offset survives content that is shorter for a moment (the details of a photo still loading).
- A panel's `action` also gets the rectangle of the item, and a click carries the release position, so a slider or the navigator can turn a pointer position into a value.
- The overlay's edit panel is hidden only while the Develop panel is on screen, open and every value row is wholly inside the visible part of its column. With the right panel closed (F8, narrow window), the section collapsed or a row cut off or scrolled away (low window) it stays, so the values being changed are always visible. The plan said "the step that adds that panel hides it".
- The photo details show the nine values of the photo, whatever the setting of the information line says.

## Filmstrip, thumbnails and badges (step W7)
- The shell tells the view model which cells are on screen after each change; without cells (Classic, full screen, panel closed) no loader is made and nothing is queued. The loader is paused until the current photo is presented or has failed (Compare and Survey count as presented).
- A transient thumbnail failure is asked again after 500 ms, at most 3 times for one list of cells. A still window therefore has no permanently empty cell from a short failure and no polling loop. After the third failure the next scroll or selection asks again.
- Badges use a second lane of the metadata index (not counted as busy, one 100 ms gate slice per photo) once the cells have rested for 150 ms; with rating off nothing is read.
- The strip scrolls to the current photo when the photo, the list or the width changes; a scroll by the user stays until then.
- A right click selects the photo and opens the photo's menu at the pointer as soon as that photo is the target of the commands. Any other pointer input cancels a menu that still waits, and so does the end of the parked keys it waited for.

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

## Grid (step W8)
- The cells are drawn between the photo area and the overlay, so the status line and the centre message stay readable over them. The zoom indicator, badges and edit panel of the overlay are hidden in the grid.
- The photo is not drawn while the grid is open, but such a frame counts as showing it when there is one: the first-image wait and the thumbnail loader go on after a folder is opened in the grid. A crossfade and a glide end when the grid opens.
- Every mouse message in the image area belongs to the grid, also between the cells and between the buttons of the filter bar. The open filter bar takes 32 DIP above the cells.
- The grid scrolls to the current photo when the photo, the list, the area or the cell size changes, and when the grid is entered. A selection made with the pointer does not scroll, so a cell that is only partly visible stays under the second click of a double click.
- A command on the selected photo runs only when the middle of its cell is on screen; otherwise the key only scrolls to it.
- A step of more than one photo (row or page) starts its preload after the selection rested for 150 ms; a step to the next photo and every step outside the grid preload at once.
- The cell size slider stands in the place of the zoom buttons. The grid's cells and the filmstrip share the uploads of a frame and one list for the loader, the grid's first.

## Navigator and zoom buttons (step W14)
- The navigator paints the picture the photo area already holds, from the window's GPU cache: no decode, no file read. It therefore follows EXIF rotation and the stored crop, and shows the old photo until the next one arrives. The panel snapshot is read after the new photo is first painted, so the picture keeps its own shape inside the old drag area and the frame is left out until the two match.
- The navigator scales with Linear filtering, although the reduction is large and fine detail can alias. It is redrawn with every frame of the window, and a cubic reduction of a 24 MP photo costs 27 to 45 ms of GPU time (`viewing::scaling_policy`), which photo switching and panning cannot spend on a thumbnail.
- The frame marks the visible part; there is none when the whole photo is on screen (within 0.5 DIP). A click or a drag then does nothing; otherwise it centres the view on the pointer, kept inside the photo.
- Compare, Survey and Grid have no navigator. The zoom buttons (out, Fit, 100 %, in) stay in Compare and Survey with neither Fit nor 100 % marked, and are hidden in Grid. While a survey is open (also the two-photo one that stands in for Compare) they are disabled, because its cells do not zoom.
- A zoom button runs the command of the matching key, so anchor, synced zoom and Fit behave as on the keyboard.

## After the review of the first version
- When only one side panel fits, the one opened last stays, for this window and the module it was opened in; before any choice it is the left one in the Library and the right one in Develop. A panel key or strip whose panel is open but left out brings it in instead of closing it.
- "Go to Develop" waits until the photo is painted; when the photo cannot be read the wish is dropped and the error stays on the status line.
- Survey after the two-photo view shows every marked photo again, not only those two.
- A photo renamed to the name of a gone photo starts with an empty edit history.
- A row of the folder list is known by its path: a press is never released on another folder that took its place.
- A collapsed section starts no worker.
- A press of the right button that the frame took also ends there, so the photo's menu does not open.
- The right-click menu of the workspace ends with "Switch to classic layout", the way back without a mouse. The menu of Classic is unchanged.

## Mouse crop (step W15)
- While the crop frame is open the recipe already holds the crop: each drag is an ordinary edit (one history step, saved after the same delay). The screen shows the whole photo with its tone through the display-only look. Another photo, an export or a file command therefore needs no "apply" and always has the crop on screen.
- R or the "Crop" button of Develop opens the frame at Fit; R, Enter or the button closes it and keeps the crop. Esc closes it and gives the crop from before back, as one step. Esc in mid-drag ends only that drag. Enter never reaches the Move action.
- The recipe has no new fields. A rectangle is stored as ratio, size and offset in thousandths, so an edge can move by up to a thousandth of the side when it is stored; the frame shows the stored crop already while it is dragged.
- "Keep ratio" is on at first and stays as set while the window is open. A photo without a crop has its own ratio. Without the lock a drag writes the new shape as the ratio; moving the frame never does.
- Edges and corners can be grabbed 12 DIP across, corners 24. A side cannot get shorter than 2 % of the photo's shorter side with the mouse.
- The image area belongs to the frame while it is open: no pan, no wheel zoom, no photo menu. The zoom keys still work.
- The frame is hidden until the whole photo is on screen. Before/After closes it.

## Better thumbnails (step W16)
- An embedded thumbnail shorter than 320 px is replaced once by the preview of the photo when the preload has put that into RAM. The loader looks when the preload is idle, once per change of the current photo, and only for cells on screen. No file is opened for it.
- A known edit is drawn into the thumbnail on a worker, and its cell has a mark. Known means: made in this window, or read when the photo was shown. An edit stored earlier and not read yet is not shown, because the lookup hashes the file.
- While a slider or the crop frame is held the thumbnail keeps its last picture; the end of the drag draws the new one.
- The file name is the hover text of the cell under the pointer. Only that cell is registered with the tooltip control: the control is filled anew on each change, and a grid would add hundreds of entries at every scroll step.

## Finish (step W17)
- While the crop frame is open the read-only values of the overlay are hidden, also when a row of the Develop panel is off screen: they covered the frame in a low window.
- "Photo details" shows the size after the crop, like the title bar and the photo information. The status line shows the size and length of the file.

Timing on one PC: 30 generated JPEG of 24 MP, window 1500x900, 100 %, release build, medians. "Before" is `master` 17fd5407, the last commit without the workspace. Empty cache: 4 starts and 80 photo changes 150 ms apart; filled cache: 6 starts and up to 90 changes 500 ms apart. Every change found its preview in RAM.

| | Before | Classic now | Workspace |
|---|---|---|---|
| First image, empty cache | 140 ms | 142 ms | 143 ms |
| First image, filled cache | 144 ms | 137 ms | 138 ms |
| Photo change to the presented frame, median (95 %), empty cache | 20 ms (31) | 21 ms (31) | 10 ms (19) |
| The same, filled cache | 21 ms (32) | 21 ms (31) | 10 ms (23) |

Exposure slider dragged for 3 s on one generated 45 MP JPEG at Fit: about 100 frames per second, 9 ms between frames (95 %: 16 ms).

Not measured: RAW files, slow or network drives, 4K screens, scrolling a grid of thousands of photos.

Seen on screen by the author with generated photos: Library and Develop, grid, compare, crop frame, sliders, en and vi, windows from 1000x640 to 1900x1100, Classic, all at 100 %. Checklist for the owner:
- 150 % and 200 %, a second monitor, full screen;
- the four themes in Classic, and Classic after switching back;
- real camera files, a folder of thousands of photos, survey, hover texts;
- file actions from the grid (a copy of a folder first).

## Polish (2026-12-27)

Decided without the owner (rows P-569 and P-570).

- **Tool strip.** A strip pinned at the top of the right column of Develop: Crop, Spot, Remove, Masks, Neutral, Noise. One
  click opens the tool and scrolls to its section, also when the tool is opened by key. A click in a section does not move
  it under the pointer. Library and Classic are unchanged.
- **Buttons.** Buttons of the side columns have a background and rounded corners, react to hover and press, and an active
  one is brighter; one primary style marks the main action. Wrapped hint lines sit 16 DIP apart, long hints are tooltips,
  and the three "delete" actions have their own labels.
- **Retouch panel.** The spot tool has its own Develop panel above Masks; `Q` opens and closes it unless the user bound `Q`.
- **Remembered sections.** Closed sections are stored in `workspace.json` (`"closed"`, `version` stays 1; a file without
  the key is rewritten unchanged until a section is toggled). A new install, or a file without the key, starts with Curve,
  Colour mix, Colour grading, Lens corrections, Geometry, Perspective and AI models closed (before, everything was open).
  Ctrl+click on a header closes the other sections of its column, also those only the other module shows. A closed
  Histogram, Folders or AI models section keeps its header without running its worker. Library and Develop keep their own
  column scroll offsets.
- **Gliding columns.** A wheel notch over a side column moves 96 DIP in a 120 ms glide (the grid and filmstrip stay at 48
  DIP, at once); touchpad deltas and "Save CPU and RAM" move at once. A column taller than its view shows a 3 DIP mark that
  cannot be clicked. While gliding no panel is read and no tooltip rebuilt.
- **Progress bars.** AI jobs and model downloads have a bar (a share when the count is known, else a moving one, at most
  30 redraws a second; still with "Save CPU and RAM"), and Cancel stays in one place. After noise reduction the RAW panel
  says "Rebuilding the picture" until the denoised picture is on screen.
- **Drags.** While a slider, brush stroke, crop frame or navigator is dragged, the panels are read in the step itself
  instead of a later background job, so they do not lag a frame (the gain follows from the message loop, not measured).

Not seen on screen: Vietnamese, 125 % to 200 %, small windows.
