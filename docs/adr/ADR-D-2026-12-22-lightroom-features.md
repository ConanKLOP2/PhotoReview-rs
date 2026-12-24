# ADR-D-2026-12-22: Lightroom-style features (rating, filtering, multi-photo compare, quick edit)

Status: Proposed (2026-12-22, standing "run end to end" instruction; no user confirmation of the defaults of P-495..P-508 yet; sidecar carrying (plan PRs R3 to R4c) is implemented and on by default, nothing was checked on Lightroom Classic).

## Context

These are Rust-only additions with no C# counterpart. This is the shared decision record of the PRs of the Lightroom plan (`LIGHTROOM-PLAN.md`, stages F, R, L, C, E), written from a code read. The open choices are rows P-495..P-508 of [`PROPOSED-DECISIONS.md`](../PROPOSED-DECISIONS.md); each default below is acted on until the owner reverses it. A PR that changes behaviour adds its own `Different` rows to [`PARITY.md`](../PARITY.md) and, where it decides something not covered here, extends this record.

## Decision

### Compatibility

- `config.json` (including `ShortcutMappings`), journal, session and preview-cache formats and all goldens stay unchanged.
- The new settings (rating on or off, sidecar carrying, JPEG XMP, label names, backup cap) are in their own file and add no key to `config.json` (see "Settings and sidecar writer").
- With the features off, or their keys unused, behaviour is the same as today. The one planned exception is carrying sidecars with file actions (plan PR R4c).

### Default states

| Setting | Default |
|---|---|
| Rating (keys, badge, menu) | Off (P-496) |
| Carry `.xmp` and `.acr` with file actions | On since plan PR R4c (P-497); its own setting `carrySidecars`, independent of rating |
| Write XMP into JPEG files | Off, opt-in, merged only after the owner check (P-502) |
| Label names | English: Red, Yellow, Green, Blue, Purple; changeable (P-501) |
| Filter and sort | None; lasts for the session only, not saved; reload clears it (P-503) |
| Photo without an edit recipe | Shown and exported as today, at no extra cost |
| Export | New JPEG files in `<folder>\Export`, EXIF kept, GPS removed, never overwrites (P-507) |

### Key table

All keys are fixed and Rust-only (P-495). A shortcut or action the user bound always wins.

| Key | Normal view | Survey | Edit mode |
|---|---|---|---|
| `0`-`5`, `6`-`9` | rating; red, yellow, green, blue | same, on the selected cell | inactive |
| `P`, `X`, `U` | pick, reject, clear flag | same, on the selected cell | inactive |
| Shift + a key above | assign, then next photo | assign, then next cell | inactive |
| `B` | toggle Quick Collection | same, on the selected cell | inactive |
| `S` | mark for survey | inactive | inactive |
| `N` | open survey | close survey | inactive |
| Left, Right | previous, next photo | select cell | previous, next photo |
| Backspace | nothing | drop the cell from the survey (no disk change) | reset the parameter (Shift: all) |
| `E` | open edit mode | inactive | close edit mode |
| Up, Down, `[`, `]` | as today | inactive | choose a parameter, change it (Shift: large step) |
| Ctrl+E | export the current photo | inactive | same |
| Esc | as today | close survey | close edit mode |

- Rating keys work only when rating is enabled. They then win over the `D1`-`D4` zoom keys only where that zoom key still has its default value.
- Leaving a survey keeps the selected cell as the current photo, so choosing the winner needs no key of its own.
- The router resolves Esc to Close (or exit full screen), and arrow panning runs before the router (`shell_input/dispatch.rs`). Survey and edit mode are checked before both.
- Every new command ignores auto-repeat, except `[` and `]`.

### One filter

`ReviewCatalog.entries` stays the visible list; filtered-out photos move to a `hidden` store inside the catalog, so preload, counters, navigation and file actions keep working on `entries`. There is no second, predicate-based filter: rating, flag, label and collections are facets of the same filter (P-503, P-504). Alternative rejected: a navigation predicate, which touches every index user.

### One metadata index

One lazy index holds the EXIF and XMP values, with one worker, one cancel token and a folder generation. A folder open reads nothing extra: only the shown photo's sidecar is read, after the photo is on screen. The rest is read when a filter or sort first needs it, after preload, and from bytes already in RAM where possible. A scan never overwrites a newer rating.

### XMP and Lightroom Classic

Nothing in this table was checked on a real Lightroom Classic (LrC); do not claim support before the owner check below.

| Data | Read | Write | Confidence |
|---|---|---|---|
| `xmp:Rating` 0..5 | yes; any other value (such as -1 from Bridge) is kept in the file and shown as unrated | 0..5, never -1 | good |
| `xmp:Label` | matched to the configured names; other text is kept as a custom label | the configured name; clearing removes the property | the name must match the LrC label set (unverified) |
| `xmpDM:pick` | -1, 0, 1; absent means unknown, not "no flag" | same values | community reports, LrC 13.2 or later |
| `xmpDM:good` | ignored | `true` with pick 1, `false` with -1, removed with 0 | mapping unverified |

- Proprietary RAW uses `base.xmp`. JPEG needs embedded XMP (opt-in, plan PR R7); until then rating a lone JPEG is refused with a reason. DNG, TIFF, PNG and HEIC are read-only.
- A photo already imported in LrC needs Metadata > Read Metadata from File. LrC auto-write can overwrite the app's value.
- LrC collections live in its catalog; the app's collections are not exchanged with LrC (assumed, unverified).
- A sidecar is changed by patching the one property in the bytes on disk, never by re-serialising the document. Before a write the old bytes are backed up per edited content hash under `PhotoReviewRs\xmp-backup` (default cap 200 MB, oldest removed first). Naming and restore steps are below.

### Settings and sidecar writer (plan PR R2)

Settings file: `metadata-settings.json` next to `window-placement.json` (normally `%LOCALAPPDATA%\PhotoReviewRs\`; it moves with the data root only when the config is isolated). Fields: `version` (1), `ratingEnabled` (false), `carrySidecars` (true since plan PR R4c), `jpegXmp` (false), `labelNames` (`red`, `yellow`, `green`, `blue`), `backupCapBytes` (200 MB, at least 4 MB). A missing file means the defaults. A damaged file or a newer version also means the defaults and is never overwritten; unknown fields are kept. One exception: a file that is there but cannot be understood (unreadable, not a JSON object, a newer version, or a `carrySidecars` that is not `true` or `false`) may hold "off", so `carrySidecars` then reads as false and file actions touch only what C# would (R4c). Alternative rejected: keys in `config.json`, which would change a format shared with C#.

Writing (`pr-core` `metadata/writer.rs`):

- The change is patched into the bytes on disk now. Before the swap the file is read again; if it changed, the write starts over once and then fails.
- A new flushed temp file in the same folder is swapped in with `ReplaceFileW` (no ignore flags), which keeps ACL, creation time, attributes and alternate data streams. Where the file system cannot do that, the write fails and the old file stays. A link to a sidecar is followed, so the link itself stays. The letter case of the existing name is kept.
- A read-only sidecar, a sidecar whose photo is gone and a document the parser refuses are not written. A change that only clears (rating 0, unflagged, no label) does not create a sidecar.
- Remaining race: a save by another program between the last read and the swap is swapped out. The writer checks the swapped-out file, backs it up, puts it back and starts over; the other program can see the app's version for that moment. A save that lands while the older one is put back is newer and goes back the same way; after three rounds the write fails and the error names the file that holds the newest content. A content over 4 MiB is moved back but not copied to the backup folder. A process that dies exactly there leaves the other content in `<name>.xmp.<32 hex>.old` next to the sidecar; one that dies earlier can leave a `<name>.xmp.<32 hex>.tmp`, with the sidecar untouched. If `ReplaceFileW` fails half way and the old name cannot be restored, the error names the file that holds the content.

Backups: before a sidecar is changed its bytes are copied to `PhotoReviewRs\xmp-backup\<32 hex of their SHA-256>-<sidecar name, at most 80 characters>.xmp`, and the same name with `.path` lists the full paths that had this content. No backup, no write. A backup of the same content is written again by swapping the files, so the existing copy is never deleted first. Above the cap the oldest files (by last write) are removed, never the one just made.

Restore a backup by hand:

1. Close Lightroom Classic's auto-write for that photo and close this app.
2. In `%LOCALAPPDATA%\PhotoReviewRs\xmp-backup`, search the `.path` files for the sidecar's full path; of the matching `.xmp` files take the one with the wanted date modified.
3. Copy it over the sidecar (keep the sidecar's own name, for example `IMG_0001.xmp`). In LrC then use Metadata > Read Metadata from File.

### Carrying sidecars with file actions (plan PRs R4a to R4c)

The switch is read from the settings file at every use (no restart needed). Turned off, file actions, their journal lines and Recovery texts are the ones from before; the two exceptions are the Recovery safety rules at the end. There is no UI for the switch yet: it is edited in the file.

- Move, Copy, Delete and Rename take the photo and its sidecars as ONE journal line (a `GroupMembers` manifest, photo first, format unchanged) with the group's compensation; a photo without sidecars writes the same line as C#.
- Duplicate cleanup deletes each file through the same path, so its sidecars go to the Recycle Bin with it. What stayed, or is gone unconfirmed, is named in the batch status; a sidecar shared by two recycled files leaves with the second and is not reported.
- Rename: `<base>.xmp` and `<base>.acr` take the new base name, `<file>.<ext>.xmp` the new file name. A base-named file stays (and is reported) when the old name shares it, or when the new name would not be the photo's alone: another RAW has it, another image has it (for a photo that is not a RAW), or the new base name is itself an image file. The status line says which of the two it was: shared under the old name, or not free under the new one. A different file under a sidecar's new name refuses the whole rename before anything; an identical one is skipped and reported (P-499). A case-only rename respells the sidecars.
- Rename of a capture group: the files the group lists (JPEG, RAW and its one XMP) follow the C# rules unchanged, including refusal for any existing target; only the sidecars the group does not list follow the rules above.
- Recovery, whatever the switch says at retry time (a journal line does not record it): a sidecar of a Delete only goes when its photo is still waiting in the same retry or is confirmed in the Recycle Bin, and only while a photo of the line still owns it. The window then says so instead of the C# "source still exists" sentence. For a line C# would write too (a capture group with its listed XMP) this differs from C# only when a photo left without the Recycle Bin, or another photo owns the sidecar by now: the sidecar is held. With the switch off the other lenient rules (a sidecar that changed or cannot go does not hold the photo back) do not apply, so such a retry is refused instead.

### Ownership of `base.xmp` (P-498)

- The RAW owns it. Rating a JPEG that has a same-name RAW on disk writes the RAW's sidecar, also when RAW support is off, and both badges change.
- A JPEG moved on its own never carries the RAW's sidecar.
- A RAW the app cannot open (`.pef`, `.nrw`, `.srw`, `.x3f`, `.3fr`, `.iiq` and the rest of `OTHER_RAW_EXTENSIONS` in `file_actions::companions`) owns the sidecar too, for Move, Copy, Delete, Rename and Recovery. When no RAW of that name can be opened, the action on the JPEG leaves the sidecar and says so. A format missing from that list is not seen as an owner.
- A sidecar that a capture group lists but that a RAW outside the group owns too (or whose name is ambiguous) stays behind on Move, Copy and Delete and is reported, as for a single photo. It is not a member of the journal line. Rename of a group is unchanged (the listed files follow the C# rules).
- Move and Copy never refuse because of who owns the base name at the destination: moving a RAW next to its JPEG is a normal way to pair them, and a photo without a sidecar stays movable. The status line says when the arriving photo will share or take over a `.xmp`/`.acr` already there, and when a RAW there will share the photo's own sidecar. A destination that cannot be listed gives no note.
- Two RAWs with one base name share the sidecar. Moving or recycling one leaves the sidecar and says so. Exception: `<base>.ori` beside `<base>.orf` (Olympus high-res shot) is the source frame of the ORF, not a second owner; a `.ori` without its `.orf` owns the sidecar like any other RAW.
- Companions are looked up on disk when the action runs; "one photo plus companions" is not a `CaptureGroup` and raises no group prompt.
- A sidecar already at the destination is skipped when identical (the source one stays) and stops the whole action when different (P-499). Undo of Move returns the photo even if its sidecar changed, and returns the changed sidecar; undo of Copy never deletes a changed sidecar (P-500).

### Rating commands and the write queue (plan PR R5a)

The keys and the queue are in `pr-app`; plan PR R5b connects the writer to the window.

- A rating key assigns, it does not toggle: pressing `6` on a red photo keeps it red. No key removes a colour label.
- A key that any command or action of the user is bound to is never a rating key, with or without Shift, also when that command cannot run right now.
- The target is the photo on screen (the selected cell in Compare) at the key press. A JPEG that is refused (no same-name RAW) is refused by the worker, so Shift has already moved on; the status line names the file.
- Queued file commands still act on the live selection, as C#. Shift therefore does not move on while a file command of this folder waits for that selection: the value is written, the view stays and the status line says so. A running command and a command pressed in the survey already have their photo and do not hold it. A name typed in the rename prompt is applied only to the photo the prompt was opened for; if its turn finds another photo, the rename and the keys behind it are refused (C# renames the photo selected then). Keys pressed after a new folder load started are never dropped for a command of the folder that was left.
- Writes have their own queue: one waiting value per photo and field, the last key wins, one worker. A folder change drops nothing and a window close waits.
- A file action first waits for the writes of files with its photo's base name, then holds later writes of that base name until it is over; after a rename they go to the new name. Undo and duplicate cleanup wait for every write and hold all of them.
- A key pressed while commands wait for the Explorer order waits behind them and changes the photo they lead to; a window close waits for it too.
- A duplicate cleanup that still waits for writes is dropped when another folder is opened, and Esc or a window close cancels it. An Undo that waited still restores the files, but does not reopen its folder over one the user opened meanwhile.
- A write that waits follows the files an Undo puts back. A write that fails while the window waits to close is also shown in a dialog, then the window closes.
- If another photo is on screen when the wait ends, the file action is not run and the status line says so. Alternative rejected: acting on the photo then shown, which could delete or move a photo the key was not pressed on.
- Undo: revert plan PR R5a; with rating off (the default) nothing is queued and file actions never wait.

### Badge, menus and the on/off switch (plan PR R5b)

- The switch is the entry "Rating, flags and labels" of the Tools menu, after the C# items. It is the one thing visible with rating off; keys, the right-click menu, the badge and every file stay as they were. It is saved as `ratingEnabled`; a settings file that is damaged or newer is left alone and the status line says so. The file is read and written on a worker only. A switch on that cannot be saved leaves rating off in that window.
- The settings file is read again before every sidecar write. Nothing is written when it cannot be understood (its label names and backup cap are unknown), or when it says rating is off because another window switched it off; that window then turns rating off too. Changes accepted before a switch off in the same window are still written.
- A choice in the right-click menu applies to the photo the menu was opened on; if another photo is on screen by then, nothing is changed.
- With rating on, the right-click menu gets a "Rating" submenu after the C# items (stars, flag, colour label, and their removal), and a badge at the top right shows the stars, flag and label of the photo on screen (the selected cell in Compare). It fades with the other overlay panels.
- The badge shows what the sidecar already says (for example from Lightroom): the sidecar of the photo on screen only is read by the write worker, once per photo and folder load. A value still waiting to be written stays on top of what was read. A photo without a sidecar, a lone JPEG, a read-only format and a sidecar the parser refuses show no badge; XMP inside DNG files is not read; XMP inside a JPEG only with the JPEG switch on (R7b).

### Undo of rating changes (plan PR R6)

- One level, in memory only, never in the journal. It holds the newest write that changed a file; a key that changed nothing leaves it.
- Ctrl+Z, the undo key and the menu entry take the newer of this change and the undoable file action, by key press order. The other one stays for the next Undo.
- Undo waits for accepted writes. If one of them fails, the Undo is dropped, so it never reverts something older than what was asked for. While a rating key still waits for the Explorer order, Undo says another operation is running.
- The undo is an ordinary queued write that is made only if the property still holds the text the app wrote, checked against the bytes that are patched; else the file is left as it is and read again. A label is compared and restored by its exact text, so renaming the labels in the settings does not stop the Undo.
- A failed Undo is always told in the status line. It is over when a retry cannot cure it: the value was changed since, the photo is gone or gets no sidecar, the parser refuses the sidecar (also as too large), or the settings file is not understood. Any other failure (read-only, being written, I/O, backup) keeps the change for one more Undo; when that one fails too, the next Undo takes the older file action. Alternative rejected: keeping it until it succeeds, which blocks the older file Undo for good.
- An absent rating or flag comes back as `0`; a sidecar the app created stays. An old value the app never writes (such as rating -1) is not replaced by another one: Undo says so.

### Applying and clearing a view (plan PR L5)

- A requested view waits until the index has every value it needs and no folder load, Explorer order or file action runs; it is applied once. A change of values afterwards (a new rating, a failed write) does not apply it again.
- Opening or reloading a folder, also after a settings change, drops the request, the applied view and the values read.
- A reload also forgets the ratings and flags this window noted and has written, so the file decides again (another program may have changed it). A value whose write still waits is kept: a scan never overwrites it. Labels were already read back from the file after each write.
- A file action removes the photo before it does its file work. When that empties the view and the action then fails, the filter, sort and collection are applied again, standing on that photo, and the status line keeps the failure. A view chosen, cleared or replaced by a folder load meanwhile wins. Commands and keys discarded with the view stay discarded.
- A photo an Undo brings back into a sorted view that never ordered it (removed before the view, or before the sort changed) moves to its sorted place once its values are read; the other photos do not move and the view is not filtered again. Alternative rejected: applying the whole view again, which would drop photos re-rated since.
- Clearing a view, or a removal that leaves no visible photo, discards the file commands and keys that still wait; the action that already runs goes on. Alternative rejected: running them on the photo then shown.
- The control is the submenu "Filter and sort" at the end of the right-click menu (plan PR L6), present whenever a photo is shown. Undo: revert plan PR L6.

### The "Filter and sort" menu (plan PR L6)

- Opening the menu reads nothing. It lists the values read so far, with counts over the whole folder (not narrowed by the filter); "Read photo information", or applying a filter or sort, reads the rest, and the menu opened again shows the progress. Alternative rejected: reading every photo when the menu opens, which costs one open per file on every first right-click.
- The rating, flag and label facets and the rating sort are offered only with rating on (a ticked one stays listed, so it can be unticked).
- A facet lists at most 100 values and says how many it left out; ticked values are always listed. A choice made in a menu of a folder that was replaced meanwhile does nothing.
- Duplicate cleanup under a filter checks and recycles shown photos only; its status lines say how many of the folder's photos were checked.

### Synced zoom and pan in Compare (plan PR C3)

- Both cells share one zoom relative to each cell's own Fit and one normalised centre. At Fit the rectangles are the C# ones.
- Wheel (when the wheel mode zooms, or with Ctrl), touchpad pan, drag and every zoom command (keys, menu levels, Fit) change that shared view only. The single view's zoom is not touched. Under C# the wheel does nothing in Compare and the zoom commands change the hidden view.
- The wheel works through the cell under the cursor; commands and 100 % work through the selected cell. A wheel that would navigate stays ignored in Compare.
- A left click selects the cell, as before. There is no click-to-zoom or double-click Fit on a cell. A drag pans only when the photo is larger than its cell.
- Another pair starts at Fit unless keep-zoom is on; the same pair keeps its view.
- The info overlay and the "set current zoom as click level" menu item still read the single view.

### Full-resolution cells in Compare (plan PR C4)

- A cell loads its original only when it is zoomed in past Fit and shows more device pixels than its preview has. One decode at a time, the selected cell first; a running decode is not interrupted by a selection change.
- A cell back under that limit is drawn from its preview again; the decoded original stays held. A new navigation, another pair or leaving Compare cancels the decode that has not started and releases every original.
- The GPU cache retains the image each cell is drawn from, so a replaced preview can be evicted; at most four originals are held.
- The status line adds "Preview only: <files>" when a zoomed cell cannot get more pixels (a RAW without the full decoder, a full decode that fell back to the embedded JPEG, or a failed decode). A failure is not retried until the pair is presented again.
- "Past the preview" is measured on the cell sizes of the last zoom or pan: resizing the window re-evaluates at the next gesture.
- Undo: revert plan PR C4; Compare then draws previews only.

### Layout for 2 to 4 cells (plan PR C5)

- The cell count alone picks the layout, whatever the window shape: 2 is 1x2 (the Compare rectangles, unchanged), 3 is 1x3, 4 is 2x2, in reading order. Any other count draws nothing.
- Every cell is inset by 4 DIP, so neighbours are 8 DIP apart on both axes; a click in a gap selects nothing.
- Compare still shows two cells; only the survey draws three or four (plan PR C8).
- Undo: revert plan PR C5.

### Survey view model (plan PR C6)

- The survey shows the marked photos in folder order when two or more marks are in the catalog, else the current photo and the ones after it, two to four in all. At most four photos can be marked; marks outlive a survey and are forgotten when a folder is opened or reloaded.
- Previews load one at a time, the selected cell first: the disk is read in sequence and leaving the survey means the other files are not read. A preview that fails keeps its cell and is not tried again. Opening the survey stops the preload; leaving it starts it again.
- Selecting a cell makes it the current photo, so leaving the survey stays on it. Anything that presents a photo (navigation, a filter, a settings change, a folder open) ends the survey; a settings change does not turn it into Compare.
- Dropping a cell removes its mark and changes no file; with one cell left the survey closes on it. A cell whose file leaves the catalog is removed the same way; if it was the selected one the survey ends on the current photo. Marks follow a rename.
- The survey does not open while the Explorer order, a held key or a file action is pending.
- Keys, drawing and texts: plan PR C8; file actions on a cell: plan PR C7.
- Undo: revert plan PR C6.
### Crop geometry (plan PR E7a)

- The crop is five integers on the upright image (orientation applied first): ratio width and height `0..=10000` (either 0 = the image's own ratio), size `1..=1000` (thousandths of the largest rectangle of that ratio that fits), offsets `-1000..=1000` (position in the free space, 0 centred). Out-of-range values are clamped, never an error. The result is at least 1x1.
- Values are relative, so preview, full size and export keep the same part, to within a pixel of rounding. Alternative rejected: pixel rectangles, which depend on the resolution they were set at.
- Crop comes before tone, in one pass with one new buffer. A crop that keeps the whole image with a neutral tone makes no buffer.
- E7a is the renderer only (`pr-imaging` `develop`); the window crops since E7b (below).

### File actions in the survey (plan PR C7)

- A Move, Copy, Recycle, Move/Copy to folder or rename is for the cell selected at the key press. When its turn comes it runs on that cell only while the same survey still shows it and the catalog lists it; otherwise it is refused ("action not run", held keys dropped), never run on another photo.
- A Move or Recycle takes the cell away before the file operation (INV-3): the remaining cells stay, the selection moves to the cell in its place, and with one cell left the survey closes on it. A Copy changes nothing on screen. The action does not wait for previews.
- A failed action restores the file to the list (INV-5) but not to the survey; the failure is shown as usual.
- A rename (also one that fails on disk) and Undo (also with nothing to undo) end the survey; a name that is refused before any file work does not.
- A capture group asks before a Move or Recycle as it does in Compare. Compare is unchanged.
- Undo: revert plan PR C7.

### Survey keys (plan PR C8)

- The keys are those of the key table: `S` marks (status line: how many of the four), `N` opens and closes, Left and Right select a cell, Backspace drops it, Esc closes. `N` and `S` also work in Compare; `S` marks its selected cell. Where `N` cannot open a survey the status line says why: fewer than two photos, or a file action still runs. While the Explorer order or a held key is pending it does nothing.
- `S`, `N`, Backspace, Left and Right lose to any command or action the user bound to them. In a survey the Next and Previous keys, rebound or not (and Ctrl+Right), select a cell too; a Next or Previous that does not come from a key still leaves the survey.
- A rating key with Shift assigns to the selected cell and selects the next one; on the last cell it stays there and the survey stays open.
- Esc closes the survey also in full screen, and the repeats of that held Esc are swallowed, so it never reaches Close.
- A left click selects a cell. The cells are always drawn at Fit: zoom, wheel and pan do nothing.
- `C`, Skip, Home, End, a folder change and Undo leave the survey (the C6 and C7 rules). Undo of a rating given in a survey therefore leaves it too.
- A marked photo has no sign on screen, only the status line.
- Undo: revert plan PR C8.

### Embedded XMP for JPEG (plan PR R7a)

`pr_core::metadata::patch_jpeg` turns JPEG bytes and one change into new JPEG bytes. It does no I/O.

- Only the XMP APP1 segment changes. The packet is patched by the same code as a sidecar, and its padding (`<?xpacket end="w"`) grows or shrinks so that the segment keeps its length. A packet without enough padding, or read-only, grows.
- A file without XMP gets a new segment after the leading APP0 and Exif segments, with 2 KiB of padding. A change that only clears creates nothing.
- Refused: not a JPEG; a broken segment structure or no end of image; an extension segment or `HasExtendedXMP`; more than one XMP segment; XMP after image data; any APP11 JUMBF segment (counted as signed, so some unsigned files are refused too); an XMP packet with `dcterms:provenance` (the link to a C2PA manifest stored outside the file, also counted as signed); an old or new packet over 65,502 bytes; a packet the XMP parser refuses.
- A file with a multi-picture index (APP2 `MPF`) is written only when its length stays the same, because the index holds file offsets. So a camera JPEG with MPF and no XMP is refused. Alternative rejected for now: rewriting the MPF offsets, which changes a second segment.
- Bytes after the end of image are copied unread. An Exif or Windows rating is not updated.

### Writing XMP inside a JPEG (plan PR R7, first half)

`SidecarWriter::write_jpeg_replacing` (`pr-core` `metadata/jpeg_writer.rs`).

- Same result types and the same swap, put-back and recovery code as for sidecars ("Settings and sidecar writer"): expected-value check for undo, previous value, unchanged without touching the file, read-only refusal, temp file beside the photo, `ReplaceFileW`, one retry. A file without XMP gets a segment, so the outcome is never "created". Files above 256 MiB, before or after the patch, are refused (the whole file is held in memory).
- Before the swap the new bytes are checked: apart from the XMP segment they equal the original (`verify_jpeg_patch`), the field reads as written, and the temp file reads back as those bytes.
- Backup: only the old XMP packet (at most 65,502 bytes) goes to `xmp-backup`, listed with the path of the JPEG; a file without XMP gets none. Copies of whole photos would not fit the cap (200 MB); the rest of the file is protected by the checks before the swap and by the displaced `.old`, which is deleted only after it compared equal to the bytes that were patched. Restoring the packet by hand restores the metadata, not the exact file. Alternative rejected: a full copy per write.
- A JPEG another program saves in the swap window is put back and never copied; any file of another program is never deleted. When the displaced `.old` cannot be read back after the swap, the JPEG write fails and names it (a sidecar write still succeeds and leaves it). Where the sidecar writer would delete a backed-up older save, the write fails and names the file that keeps it. A process that dies can leave `<name>.jpg.<32 hex>.tmp` (photo untouched) or `.old` (the whole old photo); nothing removes them.
- Multi-picture index (MPF). This replaces "written only when its length stays the same" above, and is the single exception to "only the XMP segment changes": when the XMP segment changes length, the size of the first picture in the index is updated. Offsets count from the MP header, so they stay right when the header and the other pictures both lie after the XMP segment. Allowed only when that is provable: one index, before the image data, behind the XMP segment (or the place of a new one), well formed, first picture at offset 0 with a size that reaches its end of image and no further than the next picture, every other picture behind the first and starting with a JPEG start marker. Every other case is refused. The layout was taken from memory of CIPA DC-007 and not checked on real camera files.
- Camera data: when the XMP segment changes length and bytes follow the end of image, every Exif block must be proven to point only inside itself (IFD0, IFD1, the Exif, GPS, interoperability and sub directories, their values and thumbnails). A maker note or DNG private data cannot be checked (Sony's preview pointer, tag 0x2001, counts from the TIFF header and points behind the image, per ExifTool's documentation; not tried on a Sony file), so it refuses the write, as does anything not understood. The cost: most camera JPEGs with a preview or MPF behind the image are refused unless their XMP has enough padding. Alternative rejected: rewriting vendor offsets.
- Not detectable: a vendor trailer that holds absolute file offsets goes stale when the length changes. Check this and real MPF files in the owner check.
- Target (`metadata_target`): embedding happens only when the caller asks. A JPEG then gets its own bytes written, and also its RAW's sidecar when it has one. `sidecar_target` and its answers are unchanged.
- Reading (`read_jpeg_xmp`) reads the head of the file up to the first XMP segment or the image data.
- Undo of the feature: revert the PR.

### Thumbnail loader (workspace plan W2)

- A new `ThumbnailLoader` serves the workspace layout; `ThumbnailCache` stays as it is (it starts one thread per miss). At most 2 worker jobs and 1 box decode; each `want` replaces the queue (visible cells, then read-ahead); the loader starts paused.
- Sources in order: a preview already in RAM of at most 16 MP (looked up by cache key without a stat; the lookup counts as a use of that preview), the embedded EXIF thumbnail (JPEG only, black bars cut by the photo's aspect), a 320 px box decode for a visible cell.
- "Wait until that photo is preloaded" is applied as "wait until the preload is idle": the box decode and the read-ahead start only then. A photo outside the preload window would otherwise never get a thumbnail. Cached source bytes are used when present.
- A photo that every source fails on is not retried until its cell has left the two lists and come back.
- RAM only: at most 320 px on the long side, LRU of 1/64 of physical memory between 64 and 256 MB. Nothing is written to disk.

### Rust-only JSON stores

`collections.json`, `edits.json` and `presets.json` can be open in several processes, one per folder. Every change takes a lock file (opened with `OpenOptionsExt::share_mode(0)`, retried for a bounded time on a sharing violation; closing the handle or ending the process releases it), reloads the file, applies that one change and writes it with `FileSystem::write_all_text_atomic(.., durable = true)`. A damaged file or a file of a newer version is read-only and never overwritten. Unknown fields are kept. Alternative rejected: `std::fs::File::lock`, stable only from Rust 1.89, above the declared `rust-version` 1.86.

### Collection store (plan PR L7)

- `collections.json` sits next to `metadata-settings.json`: `{"version": 1, "collections": [{"name": "...", "members": ["<full path>"]}]}`. The lock file is `collections.json.lock`; reading takes it too. The wait is 2 s. A file over 16 MiB, one that is not strict UTF-8 JSON, has no number as `version` or has another shape counts as damaged.
- Members follow what a Move, a Rename and their Undo really moved, in the file-action job after the files. A failed or rolled-back action changes nothing; Copy and Delete change nothing; a missing member is kept. A move onto the path of a missing member merges the two, and the Undo then takes that one entry back.
- Nothing is created while there is no file. A store that cannot be written is logged, told to the user (L8) and the file action still succeeds; that membership then stays at the old path.
- Not followed: a Recovery retry, startup recovery, and moves made by other programs.

### Collections and Quick Collection UI (plan PR L8)

- `B` (bare, not rebound to a command or action) puts the photo on screen into the "Quick Collection" or takes it out; a capture pair counts as one photo and both image files are members. The badge shows `◆` and the name, also with rating off.
- The submenu "Collections" after "Filter and sort" adds or removes the photo, shows only one collection, and makes, renames and deletes collections. The Quick Collection keeps its name in the file, is shown in the UI language and cannot be renamed or deleted. Deleting asks first and never touches a photo.
- "Show only" is one more condition of the library view, combined with the filter and sort; it is applied, dropped and cleared like them.
- Writes run one at a time on a worker and none starts while the file-action gate is held; a file action or Undo waits for a toggle that is already running, and a waiting toggle follows a move, a rename and their Undo. A window close waits for them.
- Every failed write, the follow of a file action included, goes to the status line, and also to a dialog during a deferred close. A failed read is only logged.
- The list on screen is read when a folder opens, after a file action and with each change; another window's change shows then. A toggle is decided by the file, not by that list, and makes no collection but the Quick Collection: one another window deleted or renamed stays gone and the user is told.
- Ctrl+Z does not undo collection changes. Undo of the feature: revert plan PR L8.
### Edit recipes (plan PR E1)

- `edits.json` sits next to `collections.json` and follows the store rules above: `{"version": 1, "edits": [{"path", "hash", "length", "exposure", "temperature", "tint", "contrast", "crop": {"ratio_width", "ratio_height", "size", "offset_x", "offset_y"}, "gone"}]}`. `exposure` is in hundredths of an EV (-200..200), the three others -100..100, all integers, clamped on load. A crop is the five integers of "Crop geometry" (E7b); the image's own ratio at size 1000 is none. A missing value means no change.
- A photo is its path (OrdinalIgnoreCase) plus the SHA-256 of the first 64 KiB of its image data and, beyond the plan, the length of the image data to the end of the file, so burst frames that start alike stay apart. A JPEG's image data starts at its first DQT or SOF marker; anything else, a broken JPEG included, starts at byte 0. BMP and TIFF are hashed whole, not only their first 64 KiB: uncompressed, pictures of one size share their length and can start alike. A JPEG with more than 64 KiB of fill bytes counts as broken.
- Lookup: the live entry of the same path and picture; else, for a `gone` entry there (the picture is back), the live entries of the picture whose file is missing (moved back; if they disagree, no edit), else the `gone` entry itself; else the entries of other paths with the same picture, where live entries win over `gone` ones and candidates with equal recipes count as one (different recipes: those whose file is missing count, so a renamed photo keeps its recipe beside a copy with another one; if they disagree too, or none is missing, no edit); else, for a format other than JPEG, the live entry of the same path, reported as changed. An unrelated photo is not hashed: no entry at its path and none of its length.
- A recipe found on another path is copied to the new one, never moved, so an offline volume keeps its edit. The old entry, and every other one of this picture with the same recipe, is marked `gone` when its file is not there, which lets a later rename follow the newer entry.
- A save or a copy never drops the entry of another picture that was at the same path; it is marked `gone`. A reset removes the entry, except while the same picture is edited elsewhere: then a neutral entry stays, or the next lookup would copy the other recipe back.
- A write that would pass 16 MiB fails and leaves the file (for `collections.json` too); entries are never pruned.
- Not followed: the file-action hooks collections use; the fingerprint covers renames and copies.

### Showing edited photos (plan PR E3)

- The single view shows a photo that has an edit with its tone and crop (E7b) applied; the Compare view is not edited, and thumbnails show an edit the window knows ([workspace ADR](ADR-D-2026-12-24-workspace-panels.md), step W16). Without any edit the only cost is one job per folder that finds no `edits.json`.
- The lookup and the render run on a worker. The photo shows unedited first and the edited image swaps in as the same source (no fade, zoom and pan kept), except for the neighbour in the direction of travel, whose edit is prepared ahead. At another size of a photo already shown edited (zoom to 100 %), the edited image on screen stays until the new one is ready, so unedited pixels do not flash in.
- At most four edited previews and one edited full-resolution image are held, outside the RAM cache budget; edited images never enter the preview or disk cache. Leaving a photo releases its full-resolution edit.
- File actions do not wait for an edit being rendered.
- `edits.json` is read once per folder load; an edit written by another window shows after a reload. A damaged or newer file shows no edits. A photo whose content changed since it was edited keeps the recipe, and this is only logged.
- Undo: revert plan PR E3; `edits.json` is not changed by showing, apart from the copy of a recipe to a renamed or copied photo (see "Edit recipes").

### Tone presets and copy/paste (plan PR E5, core part)

- A preset and a copy hold the four sliders only and have no crop field, so neither applying nor pasting changes a crop (the plan says this for presets; copy and paste follow it). Applying sets all four values, it does not add to them; an all-zero preset resets the tone.
- The copy is kept in memory by the window, not on the Windows clipboard and not in a file.
- Presets are in `presets.json` next to `edits.json`, under the store rules above: `{"version": 1, "presets": [{"name", "exposure", "temperature", "tint", "contrast"}]}`. A name is trimmed, 1 to 64 characters without control characters, and compared OrdinalIgnoreCase; of two entries of one name the first counts.
- Replacing a name needs a question, asked by the caller: the first save returns the stored preset and writes nothing; the second names that preset and is refused again if it changed meanwhile. No lock is held while the question is open. Saving identical name and values writes nothing.
- Not in this step: deleting or renaming a preset, and any UI (see the UI section below). Undo: revert the PR; `presets.json` is then ignored.

### Edit mode (plan PR E4)

- Edit mode belongs to the view model and follows the photo on screen: Left and Right stay in it and read the next recipe. `E`, Esc, Compare, survey, a folder load, an empty list and closing the window leave it. It does not open in Compare or survey.
- Feedback is the status line ("Edit: Exposure +0.50") and, since E5, the panel. Edit mode keeps the info overlay from hiding while editing. A key that would rate does nothing in edit mode, it does not fall back to a zoom; `[`, `]`, `E` and Backspace give way to a user binding.
- The recipe and fingerprint of a photo are read when the mode reaches it, fresh from `edits.json`; a damaged, newer, locked or unreadable file refuses the mode, so nothing is overwritten. Until it is read the value keys do nothing. The value keys change the four tone values and, since E7b, the crop.
- Steps (Shift): exposure 0.10 EV (0.50), the others 5 (20). Up and Down stop at the first and last parameter.
- A recipe is saved 500 ms after the last change, and at once when the photo, the folder or the mode is left. Saves run one at a time, latest value per photo; a save never reads the photo, so file actions need no hook (a renamed photo is found by its fingerprint). A window close waits for them, and a failure during that wait is shown in a dialog. A failed save gives the stored edit back on screen.
- While adjusting, the cached preview is rendered, one render at a time, the latest tone winning; a full-resolution image on screen is rendered again after the save delay. The tone set in a window wins there over what was read, until the next folder load after it was saved. A recipe that edit mode only read does not: it is looked up again after the next save, like a looked-up one.
- An export takes the values on screen: a recipe that is not stored yet, or whose save failed, wins over the stored one, and so does a recipe the window read or set for the photo, which the book read at folder load may not have. The survey and collection keys (`S`, `N`, `B`) do nothing in edit mode.
- The screen follows the store: the recipe read when the mode reaches a photo is shown (unless this window holds a newer one), and after a save the other photos are looked up again, the one on screen at once, so a copy of the edited picture does not stay unedited while an export applies the edit.
- Opening the survey or clearing the view counts as leaving the photo: its edit jobs and full-resolution edit are dropped. A cancelled export resizes nothing after tone and crop.
- Not guarded: an edit of the same photo saved by another window between reading and saving is overwritten; a close that skips the window's closing (end of the Windows session, a killed process) can lose the last 500 ms.
- Undo: revert plan PR E4; recipes written meanwhile stay valid E1 entries.

### Edit panel, menu and presets (plan PR E5, UI)

- The panel is read-only: the values (four, eight since E7b) at the right edge, the chosen one marked. It takes no mouse input and is hidden outside edit mode and while a recipe is read. The info overlay does not fade while editing.
- Presets and copy/paste are reached only from a Rust-only "Quick edit" submenu after the other right-click items; no new keys, so the key table stays. Outside edit mode the submenu only opens the mode. A choice made after another photo or folder came on screen does nothing.
- Copy on one photo, move with Left or Right (edit mode follows), paste on the next. Paste and apply change the recipe like a key does, so they are shown and saved the same way. A preset is applied with the values the menu showed.
- The preset list is read on a worker each time edit mode opens and after a save, never when the menu opens. Saving a taken name asks; a window close waits for a preset save, and then reports a taken name instead of asking.
- Undo: revert the PR; `presets.json` is then ignored.

### Scope

- Quick edit works on an 8-bit sRGB image (exposure ±2 EV, white balance, contrast, crop), is stored by the app only and never writes `crs:` data; LrC does not see it (P-506).
- A file action in survey targets the cell selected at key press and is refused if that cell is gone; no batch reject (P-505). Compare keeps its C# behaviour.
- Not planned: grid or filmstrip, smart or cross-folder collections, saved filters, batch reject, GPS or keyword filters, sliders and mouse crop, rotation, histogram, 16-bit RAW editing, `crs:` or batch export, file watching.
- New `unsafe` only in `pr-platform-win`. Code may be adapted, with attribution, from MIT OR Apache-2.0 sources only; AGPL, GPL and proprietary projects are for ideas only.
- XMP is read with `roxmltree`, or `quick-xml` if its licence or byte ranges do not fit (P-508, licences not checked yet).
- UI text of these features comes from one shared Rust-only en/vi table, not from `assets/languages`.

### JPEG export core (plan PR E6, core part)

- Names: `<folder>\Export\<stem>.jpg`, then `<stem> (2).jpg` and so on; the stem is cut so the name fits 255 UTF-16 units. A file or folder with a name is never replaced.
- Publishing: temp file in `Export`, flushed to disk, read back and compared, then renamed without overwrite. A failure or cancel removes the temp file and an `Export` folder this export created. A process that dies mid-export can leave a `.export-*.tmp` there.
- EXIF is built from a whitelist (camera, lens, exposure, capture date and time zone), not copied: GPS, maker note, thumbnail, serial numbers, author and copyright text do not get through. Orientation is 1, colour space sRGB. Only JPEG and TIFF-structured sources (TIFF and TIFF-based RAW) give camera tags; PNG, RAF, CR3 and HEIC export without them. No ICC profile is embedded: the pixels handed in must already be sRGB.

### JPEG export command (plan PR E6)

- Ctrl+E or the "Export" submenu of the right-click menu exports the current photo (in Compare the selected one; of a RAW+JPEG capture the member on screen) with its saved edit. A shortcut of the user that keeps Ctrl (fit, zoom in, zoom out, undo, open folder, full screen) still wins. A photo whose edit cannot be read is not exported without it.
- One export at a time, on its own worker; a second request is refused with a message. Esc cancels it, before it leaves full screen or closes. The repeats of that held Esc are swallowed (the same for a duplicate check), like those of an Esc that left edit mode or the survey. File commands do not wait for it. A window close cancels it and waits until the worker has removed its temp file; a decode that cannot be interrupted is waited for.
- Quality (100, 92, 85, 75; default 92) and longest side (original, 4096, 2560, 2048, 1600; never enlarged) are chosen in the menu and last for the session only: `config.json` keeps the C# format. Alternative rejected: an options dialog before every export.
- Pixels come from the `WicDirect` backend whatever backend shows the photo, because it converts an ICC profile or EXIF colour space to sRGB. A RAW uses the full decode when that setting is on, else its embedded preview; the status line shows the size written and, for a preview, says that it is not the full picture. A degraded stand-in is refused.
- The `Export` folder needs no special handling when a folder is opened: listing is not recursive.
- The export applies the crop on screen (E7b): an export takes the same tone and crop as the view, and the longest side is measured after the crop. Undo: revert the PR; exported files stay.

### Crop by keyboard (plan PR E7b)

- The crop is four more parameters of edit mode after contrast, changed with the same keys; no new key. Ratio walks `original, 1:1, 5:4, 4:5, 4:3, 3:4, 3:2, 2:3, 16:9, 9:16` (another ratio, only possible by editing the file, shows as "Custom"). Size steps 1 % (Shift 10 %); `]` makes the frame larger. The offsets step 50 (Shift 250); `]` moves right and down, and an offset of an uncropped photo does nothing. Alternative rejected: a separate crop mode with its own keys.
- Backspace resets the chosen parameter; Shift+Backspace resets all of them, the crop included (before E7b it kept a stored crop, which no key could set). Paste and presets still never change the crop.
- One representation: `pr_core::edit::recipe::CropRecipe` is what `edits.json` stores and what the renderer takes. The `left, top, width, height` form of E1 (no release wrote one) is read as the photo's own ratio when the rectangle is as wide as it is high in its units; any other cannot be converted without the image size, crops nothing and stays in the file until a crop is set. The file version stays 1: an older build reads the new form as no crop instead of calling the file damaged.
- The crop is applied before `update_current_image`: the viewer, 100 % zoom, fit and the photo information get the cropped size. The loader, the caches and zoom detail keep working on uncropped images. An explicit zoom is relative to the original, so its "preview is enough" test holds for a crop too; Fit does not, because it magnifies the kept part, so a photo shown cropped loads the full-resolution image at every zoom (the loader does not know the viewport; rejected: estimating it, which risks a blurry picture). The cost is one full decode per cropped photo viewed. A RAW without the full decoder loads its whole embedded JPEG instead, only when cropped, and keeps the sensor size for geometry and zoom (rejected: the screen-sized preview, soft when cropped, while the export uses the whole JPEG). Displayed size and rendered pixels can differ by a pixel of rounding.
- Until the edited image is ready, and after a failed render, the photo shows uncropped at its own size.
- Undo: revert plan PR E7b; a crop in the new form is then read as none.

### Key names in menus and sentences, badge rows (fix)

- A right-click entry or a status sentence names a key only where the shortcut router, asked with the state of the window (`MainViewModel::route_state`), still gives that key the named command: the zoom entries on `2` and `4` with rating on, the rating keys and `B` in edit mode, `Ctrl+E` in the survey or with `E` bound to fit, zoom, undo or open folder, and `S` in the "needs two photos" sentence. The entry stays usable. With rating off the C# menu is unchanged.
- The rating badge moves below the zoom indicator or the capture-pair badge only when their boxes overlap. Alternative rejected: a fixed second row, which would move it in wide windows too.

### JPEG XMP switch in the app (plan PR R7, second half)

- Setting `jpegXmp`, off by default, a Tools menu entry under the rating one, usable only while rating is on. Off: no photo file is written or read for XMP, and a lone JPEG is refused with a sentence that names the switch. What a window reads follows the switch that window shows, not one saved meanwhile by another window. The writer changes a photo only when the settings file, or a switch being saved in this window, says so.
- On: a change on a JPEG goes into the JPEG, and into its RAW's `.xmp` when it has one; a RAW shown as one photo with its JPEG writes both. The sidecar is written first and the JPEG is tried even when the sidecar failed. A RAW of a pair that gets no sidecar (DNG) is said: only the JPEG was saved. Each place succeeds or fails alone; the status line names the one that was saved. The shown value follows the sidecar when there is one. Ctrl+Z restores each place to its own old value; a place whose undo cannot be done is named with the reason, and only a place that may succeed later is offered once more. Pressing the same key again after half a failure makes one undo of both. After an undo the value shown and filtered is read from disk again. A write in Compare keeps the selected cell.
- Reading: the sidecar wins; a JPEG without one shows its own XMP, in the badge and in the filter index.
- After a write the file has another size and write time but the same pixels: the cached previews, the zoom target and the catalog entry move to the new stat, so nothing is decoded again; a decode that meets the change is asked again. Disk cache files are named by the stat and are not renamed: the next session decodes such a photo once, and the old file goes with the cache limit.
- Undo of a Move or Rename made before the write accepts the new stat, only for a file that held exactly the recorded stat when this app rewrote it (memory only). Anything else is refused as before. A pending Recovery entry of such a photo reports a changed source.
- A JPEG whose XMP lies inside its image data is refused: the edit store recognises a photo by that data.
- Byte-identical copies stop being identical once one of them is rated.
- The owner reported the check below as done on 2026-12-24 (P-502).

## Owner check (by hand, not in CI)

After plan PR R6, on a real LrC with test photos: import RAW + `.xmp`; Read Metadata on an imported photo; rating, label, pick and reject in both directions; clearing each; a `.acr` file. Before R7 merges: JPEG with embedded XMP, and a RAW+JPEG pair under both LrC import options. If flags fail, keep them app-to-file only and say so in the UI text.

Result: on 2026-12-24 the owner reported the check as done, with no fault named. The Lightroom version, the camera models and the cases covered were not given, so do not claim support for a specific one.

## Consequences

The plan PRs share one set of rules instead of restating them. Behaviour of the Rust app differs from C# where sidecar carrying (on by default), rating, filters, survey or edit are used; C# leaves the sidecar of a single RAW behind. Proof of the carrying: `file_actions_carry*`, `metadata_writer` (settings) and the registry composition test. Undo: set `carrySidecars` to false, or revert the plan PRs.
