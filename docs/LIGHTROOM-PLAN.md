# Plan: Lightroom-style features

Rating, filtering, multi-photo compare and quick edits, built as Rust-only additions to the port. Written 2026-12-22 on
`master` 4aa71a8f from a code read; **status 2026-12-24: every step is merged**, R7 (ratings inside a JPEG, #929) last, after the owner approved it. Open choices are rows P-495 to P-508 of
[`PROPOSED-DECISIONS.md`](PROPOSED-DECISIONS.md). A [second round](#second-round) followed on 2026-12-25 and 2026-12-26, and a [third round](#third-round) on 2026-12-26.

Order: foundation (F) -> rating (R) -> library (L) -> compare (C) -> edit (E). Source paths below omit `crates/<crate>/src/`
where the crate is named.

## Rules for every PR

- These features have no C# counterpart. Each PR adds its `Different` rows to [`PARITY.md`](PARITY.md); F1 supplies the shared ADR.
  Config, journal, session and preview-cache formats and all goldens stay unchanged.
- With the features off, or their keys unused, behaviour is the same as today. The one planned exception is carrying sidecars (R4c).
- One PR at a time: the next opens after the previous one merges. Nearly all touch the same files (`shortcut_router.rs`,
  `review_command.rs`, `viewmodels/main/*`, `shell_input/*`, `menus/builder.rs`, `composition/*`, PARITY). Only the pure units
  R1, L1, C1, E1 and E2 may be developed in parallel, and their registry and doc edits still land one after another.
- `ReviewCommandType` ends at 31: append the next free value after a fetch, never reserve one here. The same goes for P-nn and ADR names.
- UI text comes from one shared Rust-only en/vi table (created in R5a, modelled on `pr-app` `theme/texts.rs`), not from `assets/languages`.
- Tests sit at core and view-model level with `TempRoot` and fakes. No new GUI test binaries. A PR that paints says
  "chưa kiểm chứng bằng mắt" unless someone looked at it at 100/150/200 % in en and vi.
- `cargo-mutants` runs on changed file-action, patcher and geometry functions only, time-boxed as in `AGENTS.md`.
- New `unsafe` only in `pr-platform-win`.
- Sources: lightcraft and lightphotos (MIT OR Apache-2.0) may be adapted with attribution. RapidRAW (AGPL), RawStride (GPL) and
  rawblow (proprietary) are for ideas only; never copy their code.

## Shared design

### Keys and modes

All keys are fixed and Rust-only; `ShortcutMappings` and `config.json` do not change. A shortcut or action the user bound always wins.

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

- Rating keys work only when rating is enabled. They then win over `D1`-`D4` zoom only where that zoom key still has its default value.
- Leaving a survey keeps the selected cell as the current photo, so "choose the winner" needs no key of its own.
- The router resolves Esc to Close, and arrow panning runs before the router (`shell_input/dispatch.rs`). Survey and edit mode must be checked before both.
- Every new command ignores auto-repeat, except `[` and `]`.

### One filter, one metadata index

- `ReviewCatalog.entries` stays the visible list; filtered-out photos move to a `hidden` store in the catalog. Preload, counters,
  navigation and file actions keep working on `entries`. There is no second, predicate-based filter; rating is one more facet.
- One lazy index holds EXIF and XMP values, with one worker, one cancel token and a folder generation. A folder open reads nothing extra:
  only the shown photo's sidecar is read, after the photo is on screen. The rest is read when a filter or sort first needs it, after
  preload and from bytes already in RAM where possible.

### XMP and Lightroom Classic (LrC)

None of this was checked on a real LrC. Do not claim support before the manual check (section "Owner check").

| Data | Read | Write | Confidence |
|---|---|---|---|
| `xmp:Rating` 0..5 | yes; any other value (such as Bridge's -1) is kept in the file and shown as unrated | 0..5, never -1 | good |
| `xmp:Label` | matched to the configured names; other text is kept as a custom label | the configured name; clearing removes the property | the name must match the LrC label set (unverified) |
| `xmpDM:pick` | -1, 0, 1; absent means unknown, not "no flag" | same values | community reports, LrC 13.2 or later |
| `xmpDM:good` | ignored | `true` with pick 1, `false` with -1, removed with 0 | mapping unverified |

- Proprietary RAW uses `base.xmp`. JPEG needs embedded XMP (R7). DNG, TIFF, PNG and HEIC are read-only in this plan.
- A photo already imported in LrC needs Metadata > Read Metadata from File. LrC auto-write can overwrite the app's value.
- LrC collections live in its catalog; the app's collections are not exchanged with LrC (unverified, assumed).

### Ownership of `base.xmp`

- The RAW owns it. Rating a JPEG that has a same-name RAW on disk writes the RAW's sidecar, also when RAW support is off, and both badges change.
- A JPEG moved on its own never carries the RAW's sidecar.
- Two RAWs with one base name share the sidecar. Moving or recycling one leaves the sidecar and says so.

### Rust-only JSON stores

`collections.json` and `edits.json` can be open in several processes, one per folder. Every change takes a lock file (`share_mode(0)`, since `File::lock` needs Rust 1.89),
reloads the file, applies that one change and writes it with `FileSystem::write_all_text_atomic(.., durable = true)`. A damaged file or a newer
version is read-only and never overwritten. Unknown fields are kept.

## PR list

### F: foundation

**F1. Umbrella ADR.** Record the sections above as decisions.
- Files: `docs/adr/`, `docs/adr/README.md`, `docs/PARITY.md`.
- Accept: key table, single filter, single index, `base.xmp` ownership, store rule and default states are all stated; `doc-links.py` passes.
- Tests: none. Depends on: this plan.

### R: rating

**R1. XMP model, reader and byte patcher (pure).** Rating, flag and label as types; change one field without re-serialising the document.
- Files: `pr-core` `metadata/{mod,model,xmp_read,xmp_patch}.rs`, `Cargo.toml`, `Cargo.lock`. New crate `roxmltree`, or `quick-xml` if its licence or byte ranges do not fit.
- Accept: only the target properties and an already present `xmp:MetadataDate` change, every other byte is identical (`crs:`, history, padding, BOM, CRLF).
  Attribute and element forms, several `rdf:Description` and unusual prefixes work. DTD, non-UTF-8, malformed, oversized (over 4 MiB) and contradictory input is refused.
- Tests: fixture table, patching twice changes nothing more, input cut at every position never panics, `cargo deny check`. Depends on: F1.

**R2. Safe sidecar writer and settings.** Write or create a sidecar without ever losing the old one.
- Files: `pr-core` `metadata/{sidecar,writer}.rs`, `settings/metadata_settings.rs`, a replace trait in `abstractions/`; `pr-platform-win` implementation with `ReplaceFileW`.
- Accept: the field change is applied to the bytes on disk now, so LrC edits to other fields survive; if the bytes change before the replace, retry once, then fail.
  Temp file in the same folder, flushed. ACL, creation time and alternate streams are kept. Read-only files are refused. Never create a sidecar unless its image still exists.
  A backup is kept per edited content hash under `PhotoReviewRs\xmp-backup` (default cap 200 MB, oldest removed first); the ADR states how to restore one.
  The remaining race window is documented.
- Tests: a failure injected at each step leaves the original intact and no temp file; external change; native test for the kept NTFS metadata. Depends on: R1.

**R3. Companion lookup and request type (pure).** Find `.xmp` and `.acr` beside one photo and describe "one photo plus companions".
- Files: `pr-core` `file_actions/{companions,types}.rs`.
- Accept: the disk is probed when the action runs, not from the catalog. Ownership rules above hold. This is not a `CaptureGroup` and triggers no group prompt.
- Tests: table over RAW, pair, lone JPEG, shared base, letter case, `.acr` only. Depends on: F1.

**R4a. Move and Copy carry companions, with undo.** Switch stays off.
- Files: `pr-core` `file_actions/{service,undo}.rs`; `pr-app` `coordinators/file_actions/{actions,move_copy,undo}.rs`.
- Accept: photo and companions go together or not at all. An identical sidecar at the destination is skipped and the source one stays; a different one stops
  the action with a clear message. Undo Move returns the photo even if its sidecar was edited since, and returns the edited sidecar too; if its old place is
  taken, the photo returns and the sidecar is reported. Undo Copy never deletes a changed sidecar.
- Tests: each case above on `TempRoot`; a failure in mid-group is rolled back; switch off gives identical journal goldens; mutants on changed functions. Depends on: R3.

**R4b. Recycle, recovery and reconcile.** Switch stays off.
- Files: `pr-core` `file_actions/{service,undo,recovery_check,recovery_retry,reconcile}.rs`; `pr-app` `coordinators/file_actions/recycle.rs`, `presenters/recovery_*.rs`.
- Accept: a sidecar that cannot be recycled never blocks the photo; it stays and is reported. The Recovery window and reconcile read a one-photo `GroupMembers` line correctly.
- Tests: fake recycle bin only; crash points between members; journal round trip. Depends on: R4a.

**R4c. Rename, duplicate cleanup and switch on.** Independent setting, on by default.
- Files: `pr-core` `file_actions/rename.rs`, `catalog/rename.rs`; `pr-app` `coordinators/duplicate_cleanup.rs`, rename view model, setting; ADR.
- Accept: rename keeps photo and companions together; duplicate cleanup carries them; turning the setting off restores today's behaviour. Useful without rating.
- Tests: rename collision, shared base, cleanup, setting off. Depends on: R4b.

**R5a. Rating commands without paint.** Keys, coordinator and write queue.
- Files: `pr-app` `input/{review_command,shortcut_router}.rs`, `coordinators/metadata.rs`, `viewmodels/main/{commands,state,navigation,session}.rs`, shared text table.
- Accept: the target path is fixed at key press and the view advances before any I/O. Writes go through their own queue, not `FileActionGate`: one pending value per
  path and field, last one wins. A file action first flushes writes of its photos; a queued write follows finished renames, moves and undos. A folder change
  never drops an accepted write; closing waits for the queue. A failure restores the badge value and tells the user. A lone JPEG is refused with a reason.
- Tests: ten fast keys, rate then move, move then rate, close with pending writes, failure, disabled feature leaves the router unchanged, user bindings win. Depends on: R2, R4c.

**R5b. Badge, menu and shell wiring.** The feature becomes visible, off by default.
- Files: `pr-app` `overlay/{model,metadata_badge}.rs`, `menus/builder.rs` caller; `pr-platform-win` `shell_input/main_window.rs`, `shell_overlay/`; `pr-shell` `composition/{graph,texts}.rs`.
- Accept: badge, menu entries and on/off switch in en and vi; the C# menu golden is unchanged; no badge when off.
- Tests: overlay model and layout, menu model. Depends on: R5a.

**R6. Undo of rating changes.** Ctrl+Z or the undo key reverts the newest operation, file or metadata.
- Files: `pr-app` `coordinators/metadata.rs`, `viewmodels/main/commands.rs`.
- Accept: one level, session memory only, not in the journal. A pending write is flushed first, so undo is not refused as busy. Nothing is reverted if the value on disk is no longer the app's.
- Tests: both orders of rate and move, undo right after the key, external change. Depends on: R5b.

**R7. Embedded XMP for JPEG (opt-in).** Merge only after the owner check of R5b and R6 passes; L1 does not wait for it.
- Files: `pr-core` `metadata/{jpeg_xmp,writer}.rs`; `pr-app` `coordinators/metadata.rs`, setting.
- Accept: only the XMP APP1 segment changes. Damaged files, ExtendedXMP, segments over 65,502 bytes and signed images (C2PA in APP11) are refused. Backup and
  NTFS metadata as in R2. The pixel cache never shows stale data, and undo of an earlier move still works or says why not. A RAW+JPEG pair writes both files only with this setting on.
- Tests: byte comparison of all other segments and scan data, MPF and ICC samples, every refusal, undo after rating. Depends on: R6, owner check.

### L: library

**L1. Filter and sort planner (pure).** Order and visibility from entries, metadata and a filter.
- Files: `pr-core` `library/{mod,meta,view}.rs`.
- Accept: AND between groups, OR inside one. Facets: camera, lens, ISO, capture date, missing EXIF, rating, flag, label. Missing values sort last both ways; ties use the natural name.
  Capture dates stay camera wall-clock time, never converted to UTC. Unread values are "pending", not "no match".
- Tests: tables, stable sort, facet counts, extreme numbers. Depends on: F1.

**L2. View inside `ReviewCatalog`.** `hidden`, `base_order`, `apply_view`, `clear_view`.
- Files: `pr-core` `catalog/{review_catalog,rename}.rs`, undo context of `file_actions/`.
- Accept: no view means no change. The visible list is never empty while photos are hidden: the filter drops and says so. Undo restores to the stored place in the base order,
  not to a visible index. Restored entries get size and time. `replace_order` is refused while a view is active.
- Tests: seeded random operation sequences check visible + hidden = all files, no duplicates; mutants. Depends on: L1.

**L3. Metadata readers.** Header-only EXIF without a decode.
- Files: `pr-imaging` `metadata_reader.rs`; `pr-imaging-raw` `decoder.rs`; `pr-platform-win` `wic/exif_reader.rs`.
- Accept: same values as the decode path; bounded reads (256 KiB for a JPEG header); a bad header gives "failed", never a panic.
- Tests: synthetic JPEG and RAW, truncated and without EXIF. Depends on: F1.

**L4. Metadata index.** The single background index for EXIF and XMP.
- Files: `pr-app` `coordinators/metadata_index.rs`; `pr-shell` `composition/{registry,graph}.rs`.
- Accept: zero reads until asked; at most one extra open per file, none when the decode or cached bytes already have the data; yields to preload; results of an old folder are dropped; a scan never overwrites a newer rating.
- Tests: fake reader with read counts, cancel, stale result, revision order. Depends on: L3, R5a.

**L5. Apply and clear views in the view model.**
- Files: `pr-app` `viewmodels/main/{library,state,session,commands}.rs`.
- Accept: the view is applied once, when the index is ready, and only when no file action or folder load runs. The current photo stays if it matches, else the next match. File commands queued before the view changed
  or dropped are discarded. A photo re-rated out of the filter stays until the filter is applied again. Clearing a filter does not re-read files still in RAM. Not saved between sessions; reload clears it.
- Tests: recycle the last visible photo, delete right after apply, undo under a filter, no match, folder change while indexing, read count after clear. Depends on: L2, L4.

**L6. Filter and sort menu.**
- Files: `pr-app` `menus/` (separate builder), shared text table; `pr-platform-win` `shell_menus/`, `shell_input/`; `pr-shell` wiring.
- Accept: facets with counts, active marks, clear entry, "34/500 shown" and scan progress; the C# menu golden is unchanged; duplicate cleanup acts on visible photos only and says so.
- Tests: menu model with many values in en and vi; cleanup under a filter. Depends on: L5.

**L7. Collection store.**
- Files: `pr-core` `library/collections.rs`, shared locked JSON store, `app_paths.rs`; `pr-app` hooks for move, rename and undo.
- Accept: store rule above. Move and rename update paths, undo reverts them, a failed action changes nothing, recycled or missing members are kept.
- Tests: two instances writing in turn lose nothing; damaged file; newer version; failed write. Depends on: L5.

**L8. Collections and Quick Collection UI.**
- Files: `pr-app` menus, `viewmodels/main/library.rs`, `input/{review_command,shortcut_router}.rs`, badge.
- Accept: `B` toggles; create, rename and delete (with a question); a collection filters the open folder only.
- Tests: router and view model. Depends on: L6, L7.

### C: compare

**C1. Synced view geometry (pure).** Shared zoom relative to fit plus a normalised centre.
- Files: `pr-app` `viewport/{mod,sync_view}.rs`.
- Accept: zoom keeps the point under the cursor, pan clamps, 100 % uses the selected cell, NaN and empty cells are safe.
- Tests: tables and properties, photos of different aspect. Depends on: F1.

**C2. One accessor for "several photos shown" (refactor).**
- Files: every direct reader of `compare().is_visible()` and `compare().selected_path()` in `pr-app`, `pr-platform-win`.
- Accept: `multi_view_visible()` and `multi_selected_path()` are the only readers; no behaviour change.
- Tests: existing suites. Depends on: L8.

**C3. Synced zoom and pan in Compare.**
- Files: `pr-app` `viewmodels/compare_view.rs`; `pr-platform-win` `shell_viewing/{compare,composer}.rs`, `shell_input/{dispatch,main_window}.rs`, `host/main_window/viewing.rs`; ADR.
- Accept: wheel, drag and all zoom commands change both cells and never the hidden single view. A click without a drag still selects. A new pair starts at Fit unless keep-zoom is on. Fit draws the same rectangles as today.
- Tests: view model, fake draw context. Depends on: C1, C2.

**C4. Full-resolution cells.** Compare is complete and useful at this point.
- Files: `pr-app` `coordinators/multi_detail.rs`, `coordinators/presenter/{state,present_b}.rs`; `pr-platform-win` `host/main_window/viewing.rs`.
- Accept: decode only when zoom exceeds the preview, selected cell first, cancelled on exit. The status says when only a preview is available. GPU use stays inside the policy with four retained originals.
- Tests: order, cancel, failure keeps the preview, budget policy with N images. Depends on: C3.

**C5. Layout for 2 to 4 cells.** 1x2, 1x3, 2x2.
- Files: `pr-platform-win` `shell_viewing/{compare,composer}.rs`, `shell_input/dispatch.rs`, `host/main_window/viewing.rs`.
- Accept: two cells keep today's rectangles exactly; hit-testing is right for 3 and 4; an offscreen scene covers 3 and 4 cells.
- Tests: pure layout at small and large sizes. Depends on: C4.

**C6. Survey view model.** No keys yet.
- Files: `pr-app` `viewmodels/survey.rs`, `coordinators/presenter/survey.rs`, `viewmodels/main/{navigation,state}.rs`.
- Accept: mark up to four, or take the current photo and the next ones; select, drop, leave on the selected photo; fewer than two cells ends it; late loads are ignored.
- Tests: presenter tests with queued runners. Depends on: C5.

**C7. File actions and lifetime in survey.** The risky one.
- Files: `pr-app` `viewmodels/main/{commands,session}.rs`, `coordinators/file_actions/{actions,move_copy,recycle}.rs`, `coordinators/presenter/{rename,missing}.rs`; ADR.
- Accept: the selected path is fixed at key press; if that cell is gone the command is refused and never falls back to the current photo. Capture groups still ask. The survey shows its remaining cells before I/O.
  Folder change, rename and reload end it. Compare keeps its C# behaviour.
- Tests: queued delete then drop, group prompt, undo, folder change; mutants. Depends on: C6.

**C8. Survey keys, rating and text.**
- Files: `pr-app` `input/`, text table; `pr-platform-win` `shell_input/`; `README.md`.
- Accept: the survey column of the key table works; Esc never closes the app; rating keys write to the selected cell; user bindings win.
- Tests: router per mode, rating in survey. Depends on: C7, R6.

### E: quick edit and export

Quick adjustments of an 8-bit sRGB image, stored by the app only. LrC does not see them, and `crs:` data is never written.

**E1. Recipe model and store.**
- Files: `pr-core` `edit/{mod,recipe,store}.rs`, `app_paths.rs`; ADR.
- Accept: exposure ±2 EV, temperature, tint and contrast -100..100, optional crop, all integers clamped on load. A photo is identified by a hash of its image data (JPEG: from the first DQT or SOF marker, 64 KiB), so a rating
  written into the file does not lose the edit. Other formats hash the first 64 KiB; a change there is reported and the recipe is kept. When the old path is missing or its volume is offline, the recipe is cloned, not moved. Several candidates: no match.
- Tests: rename, copy, rated JPEG, offline volume, burst files, two instances, damaged file. Depends on: L7.

**E2. Tone renderer (pure).** Per-channel lookup tables on the CPU.
- Files: `pr-imaging` `develop/{mod,lut,render}.rs`.
- Accept: no adjustment returns identical bytes; the input is never changed; alpha stays valid; time for a preview and a 45 MP image is recorded in the PR.
- Tests: monotonic exposure, clamping, extreme recipes. Depends on: E1.

**E3. Show edited photos.**
- Files: `pr-app` `coordinators/develop.rs`, presenter; `pr-shell` `composition/`.
- Accept: rendering runs on a worker with a generation token, never on the UI thread. The unedited photo appears at once, then the edited one replaces it; the next photo's edit is prepared ahead. Photos without edits cost nothing.
  Fit and full-resolution zoom both show the edit. Edited pixels never enter the preload or disk cache.
- Tests: pass-through is the same object, stale render dropped, preview then original. Depends on: E2.

**E4. Edit mode without paint.**
- Files: `pr-app` `viewmodels/edit.rs`, `input/{review_command,shortcut_router}.rs`, `viewmodels/main/state.rs`; `pr-platform-win` `shell_input/dispatch.rs`.
- Accept: the edit column of the key table works, also when zoomed in; adjusting renders at preview size; saves are delayed and flushed on photo change and on close; not available in Compare or survey.
- Tests: router per mode, Up/Down while zoomed, Esc, flush on close. Depends on: E3, C8.

**E5. Edit panel, menu and presets.**
- Files: `pr-app` `overlay/`, `menus/`, `pr-core` `edit/preset.rs`; `pr-platform-win` `shell_overlay/`.
- Accept: the panel shows values in en and vi; presets can be saved and applied; copy and paste between photos; a preset never changes the crop; replacing a name asks.
- Tests: overlay layout, preset rules. Depends on: E4.

**E6. JPEG export with EXIF.**
- Files: `pr-core` `edit/export_name.rs`; `pr-app` `coordinators/export.rs`; `pr-platform-win` `wic/`; `pr-shell` wiring.
- Accept: encodes to memory (`encode_jpeg` hides stream errors), writes a temp file in the destination, checks it, then publishes without overwriting, adding ` (n)`. Never the source path. Capture date and camera data are copied,
  orientation is 1, GPS is left out. Quality and longest side are options; the output size is shown. One export at a time, cancellable. The `Export` folder is not loaded with its parent.
- Tests: source bytes and time unchanged, existing target, disk failure, cancel, damaged EXIF. Depends on: E5.

**E7. Crop.** Keyboard only: ratio, size, offset.
- Files: `pr-imaging` `develop/render.rs`; `pr-app` `coordinators/presenter/state.rs`, `viewmodels/edit.rs`.
- Accept: crop is applied before `update_current_image`, so 100 % zoom, zoom detail and photo info use the cropped size; export matches the screen.
- Tests: orientation, one-pixel and out-of-range crops, zoom after crop. Depends on: E6.

## Owner check (by hand, not in CI)

After R6, on a real LrC with test photos: import RAW + `.xmp`; Read Metadata on an imported photo; rating, label, pick and reject in both directions; clearing each; a `.acr` file.
Before R7 merges: JPEG with embedded XMP, and a RAW+JPEG pair under both LrC import options. Results go into the ADR; exported XMP that may be published becomes R1 fixtures. If flags fail, keep them app-to-file only and say so in the UI text.

## Second round

Written 2026-12-26. "On `master`" means merged with that PR number. Decisions: the ADRs of 2026-12-26 and P-528 onwards.

| Feature | Step | State |
|---|---|---|
| Foundations | F1 recipe frame, F2 source positions, F3 wide tone | on `master` (#1042, #1043, #1050) |
| | F4 split of the slider list | done inside LN4 (#1072) |
| [Saved filters](adr/ADR-D-2026-12-26-library.md) | SF1, SF2, SF3 | on `master` (#1022, #1030, #1056) |
| [Local contrast](adr/ADR-D-2026-12-26-presence-and-lens.md) | C1, C2 and C3 | on `master` (#1028, #1057) |
| Haze removal and surface detail | DH1, T1 | on `master` (#1064, speed #1074); patent check open |
| Lens corrections | LN1 to LN3 and LN5, LN4 | on `master` (#1066, #1072) |
| [Masks](adr/ADR-D-2026-12-26-local-adjustments.md) | M1, M2, M3, M4 and M5 | on `master` (#1034, #1058, #1066, #1073) |
| | M6 speed and wording | on `master` (#1074); numbers in the ADR |
| Spots | SP1, SP2, SP3 | on `master` (#1023, #1071, #1076) |
| Brush | B1, B2 | on `master` (#1058, #1075) |
| | B3 tool | on `master` (#1082) |
| Sharpness, noise and local contrast in masks | MD1 | on `master` (#1081) |
| [Versions](adr/ADR-D-2026-12-26-versions.md) | V1, V2, V3 | on `master` (#1051, #1059, #1068; masks in versions #1080) |
| Collections across folders | CV1, CV2 and CV3, CV4 and CV5 | on `master` (#1035, #1062, #1069) |
| Library index | LI1, LI2, LI5, LI3 with LI6 and LI7, LI4 | on `master` (#1026, #1044, #1053, #1063, #1067) |
| | LI8 clean-up and measurement | done; numbers in the ADR |
| [RAW from sensor data](adr/ADR-D-2026-12-26-raw-sensor-develop.md) | R0, R1, R2, R5 | on `master` (#1070, #1025, #1045, #1077) |
| | R3, R4 stored values and panel | on `master` (#1079) |
| [Exposure blend](adr/ADR-D-2026-12-26-blend-and-panorama.md) | H1 to H7 | on `master` (#1024, #1031, #1027, #1029, #1052, #1060, #1036) |
| Panorama | P1, P2, P3 | on `master` (#1037, #1046, #1065); numbers in the ADR |
| Lens profile of DNG files | DP1 | built in the [third round](#third-round) |
| Develop settings written to XMP | SX1, SX2 | built in the [third round](#third-round) |

## Third round

Written 2026-12-26. "On `master`" means merged with that PR number. Decisions: the ADRs of 2026-12-26 named below and P-543 to P-555.

| Feature | Step | State |
|---|---|---|
| [Lens profiles](adr/ADR-D-2026-12-26-lens-profiles.md) | Lens profile inside a DNG (DP1) | on `master` (#1091) |
| | Lensfun database: shipped, read, matched | on `master` (#1093) |
| | Automatic correction from the database | on `master` (#1102) |
| [Settings to XMP](adr/ADR-D-2026-12-26-settings-to-xmp.md) | SX1, SX2 | on `master` (#1092) |
| Groundwork | S1 | on `master` (#1094) |
| [Range masks](adr/ADR-D-2026-12-26-range-masks.md) | R1 stored form | on `master` (#1095) |
| | R2 renderer | on `master` (#1099) |
| | R3 brightness in the panel | on `master` (#1105) |
| | R4 colour, picked on the photo | on `master` (#1109) |
| [Curve, grading, grain](adr/ADR-D-2026-12-26-curves-grading-grain.md) | C1 curve core | on `master` (#1098) |
| | C2 curve editor | on `master` (#1103) |
| | C3 grading core | on `master` (#1104) |
| | C4 grain core | on `master` (#1108) |
| | C5 grading and grain sliders | on `master` (#1111) |
| [Perspective](adr/ADR-D-2026-12-26-perspective.md) | P1 core | on `master` (#1112) |
| | P2 panel | on `master` (#1115) |
| | P3 guided solver | on `master` (#1116) |
| | P4 guided tool | on `master` (#1119) |
| [Export](adr/ADR-D-2026-12-26-export-formats.md) | E1 publishing from a content | on `master` (#1096) |
| | E2 TIFF | on `master` (#1100) |
| | E3 PNG | on `master` (#1106) |
| | E4 `export.json` and presets | on `master` (#1110) |
| | E5 watermark | on `master` (#1114) |
| | E6 options dialog | on `master` (#1118) |
| | E7 entry points | on `master` (#1120) |
| | E8 true 16 bit for a RAW from sensor data | on `master` (#1122) |
| Audit | Defects between the features | fixed on `master` (#1123, #1124) |
| [Photo information](adr/ADR-D-2026-12-26-photo-text-metadata.md) | I1 XMP text | on `master` (#1097) |
| | I2 writer, undo, batches | on `master` (#1101) |
| | I3 Info panel | on `master` (#1107) |
| | I4 template | on `master` (#1113) |
| | I5 texts in exports | on `master` (#1117) |
| Workspace | Overlay and long panel texts | on `master` (#1121) |

## Not planned

Batch "keep one, reject the rest", a 16-bit RAW editing pipeline (the sensor data is turned into an 8-bit base; E8 is only an export case).

GPS filtering ("Only photos with a place") and watching the open folder for new photos were on this list; the round of 2026-12-28 has them, with stacks, second screen, slideshow, print, book, gallery, import, backup, video, people, upscale and colour (rows `D-*` at the end of [`PARITY.md`](PARITY.md), P-605..P-622).

Left out of that round:

- Tethered shooting over USB, import from a device without a drive letter (MTP/PTP), two-way cloud sync.
- A map drawn in the app, place names, writing GPS into photos.
- An HDR view, floating-point or mosaic DNG, JPEG XL, AVIF or HEIF HDR, ISO 21496-1.
- App-managed colour in print, CMYK, a drag-and-drop book layout, selectable PDF text, PDF/X.
- A Survey view or own 100 % zoom in the second window; keeping the locked photo over a restart.
- Bundled Adobe profiles; video codecs, editing or trimming; video in library search or MCP.
- Writing person names into photos or XMP, background face scans; slideshow export to video, music.

Left out of the third round:

- Automatic upright without drawn lines and the one-button modes (line detection; the usual code is AGPL); empty corners after a perspective correction; stored guide lines; perspective in presets, copy and paste or batches; a key for the guide tool.
- Keyboard steps for perspective, grading and grain; colour wheels; grading and grain per mask; parametric curve regions; ready-made curves; moving a curve point by key or by number; double click on the curve graph.
- Writing grading, grain, channel curves and perspective to XMP (reported as left out).
- Range masks by depth or by AI selection (the picture masks of subject and sky are not ranges), a sampling rectangle, edge-aware refinement, several shapes in one mask, ranges in presets, XMP or Classic. Highlight recovery is not undone for a range.
- A second 16-bit renderer; keeping the 16 bits of PNG and TIFF sources; colour spaces other than sRGB; TIFF compression; transparency; an ICC profile in JPEG.
- Export file name patterns, another target folder, output sharpening, keywords and rating in exports, a preview; watermark rotation, tiling, font choice or several watermarks; formats, texts and watermark for blends and panoramas.
- Search and filters by title, caption or creator; city and country in exports; IPTC-IIM; XMP inside DNG, RAW or TIFF; several templates; a template on import; multi-line fields; shared values of a selection.

Local AI tools, Auto and portraits ([AI](adr/ADR-D-2026-12-26-local-ai.md), [Auto and portraits](adr/ADR-D-2026-12-27-portrait-and-auto.md)) are on `master`. Left out of them:

- Selecting people or parts of a person, click to select, taking lips or hair out of a selected subject, removing from a selection.
- AI noise reduction of JPEG, "try on this area", AI masks or removals in presets, copy and paste, batches or XMP.
- An automatic skin selection, a wide softening filter, copying spots to other photos, anything that reshapes a face or body.

Accepted limits: an older build shows and exports without curve points, grading and grain and says nothing; a text removed from a sidecar stays inside the photo's own JPEG.

Checks that need a person: Lightroom Classic for the XMP texts and settings, real photos for the strength of grading, grain and range tolerance (freeze the constants before the first release), and a look at every new panel, tool and dialog.

Smart collections, collections across folders and saved filters were on this list; the second round has them.
Grid, filmstrip, sliders, mouse crop and histogram were on this list; the [workspace layout](WORKSPACE-PLAN.md) has them.
Batch commands and rotation were on this list too; see [`MULTISELECT-PLAN.md`](MULTISELECT-PLAN.md) and [`DEVELOP-PLAN.md`](DEVELOP-PLAN.md). `rawler` (LGPL-2.1) would need an owner decision and is not used.

## Open decisions

Each default is acted on until the owner reverses it.

| Decision | Default | Row |
|---|---|---|
| Key set and who wins | Fixed keys as in the table; user bindings win | P-495 |
| Rating on or off at first start | Off | P-496 |
| Carry `.xmp` and `.acr` with file actions | On after R4c, own setting | P-497 |
| Who owns `base.xmp` | The RAW; a shared sidecar stays | P-498 |
| Sidecar already at the destination | Identical: skip; different: stop | P-499 |
| Undo when a sidecar changed | Return the photo and the changed sidecar | P-500 |
| Label names and LrC version | English names, LrC 13.2 or later | P-501 |
| Write XMP into JPEG | Opt-in, after the owner check | P-502 |
| How filters work | Hidden photos inside the catalog, session only | P-503 |
| Collections | App-only, filter the open folder | P-504 |
| File action target in survey | Fixed at key press; no batch reject | P-505 |
| Scope of edit | Last; ±2 EV quick adjust; `crs:` only by the command of the third round | P-506 |
| Export | `<folder>\Export`, EXIF kept, GPS removed | P-507 |
| XML crate | `roxmltree`, else `quick-xml` | P-508 |
