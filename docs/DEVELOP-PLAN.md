# Plan: stronger Develop and a History panel

**Status 2026-12-24: D1 to D16 are done** (#954, #960 to #965, #970, #972, #973, #976 to #978, #980, fixes #982); the defaults in section 5 are proposals, acted on until the owner changes them. What was built differently is in the [ADR](adr/ADR-D-2026-12-24-develop-controls.md) and the PARITY rows `D-dev-*`. The final check of this plan found faults; section 6 corrects them and **wins over the steps above it**.

Paths start at `crates/`. Code read at `656bfbe7` (`origin/master`). No build, test or app was run; a script checked the tone formulas.

## 0. Facts on current master

**Recipe and store**
- `EditRecipe`: 4 sliders and `Option<CropRecipe>`, integers, `Copy + Eq` (`pr-core/src/edit/recipe.rs:205`).
- `JsonStore::update` loads and writes back the whole root object, so unknown top-level keys survive (`pr-core/src/library/json_store.rs:107`). `EditStore::change` compares only the `edits` array (`store.rs:693-701`).
- `fill` keeps unknown keys of an entry but drops the `crop` object when there is no crop (`store.rs:506`). `adopt` copies the whole source object, unknown keys included, and replaces a `gone` entry completely (`:636`, `:685`).
- An old build loses unknown keys in two cases: `save` removes an entry whose known values are neutral (`:601-615`), and `adopt` replaces one (`:685`).
- `find` stops at the photo's own entry, else it clones from another path with the same picture (`:275`). Two tables matched separately could mix the edits of two copies.
- `Damaged` or `Newer` becomes an empty book (`pr-app/src/coordinators/develop.rs:231-236`), so an export silently drops every edit (`coordinators/export.rs:112`). `open` refuses correctly (`develop.rs:292`).
- A preset is `Unchanged` when its 4 values are equal (`preset.rs:232`). An old build that replaces it keeps unknown keys (`:171`).

**Rendering**
- One 256-entry table per channel, two clips, contrast last (`pr-imaging/src/develop/lut.rs:70-81`). `render_edit` crops and tones in one pass into one buffer (`render.rs:37`).
- `ExportRenderer` takes `(tone, crop)` only (`pr-shell/src/composition/exporter.rs:37`, call at `:233`), so a new stage could be left out of the export without a compile error.
- `EditLook` is `{tone, crop}` (`coordinators/develop.rs:54`). Live rendering: one job per photo, the latest look wins (`:1005-1071`). Display-look jobs do not wait for each other (`:781`). In Original loading mode the "preview" is the full image (`:44-47`).

**Screen**
- `uncropped_size` is the upright size (`develop.rs:734`). `crop_frame` shows the frame only when the shown size equals it (`viewmodels/main/edit.rs:481-491`). Esc restores the crop saved when the frame opened (`:535`).
- Thumbnails already draw known edits with the same renderer (`viewmodels/main/thumbnails.rs:185-242`), and cells use the pixel size of the picture (`pr-platform-win/src/shell_workspace/thumbs.rs:47`). Compare and Survey show no edits.
- Item codes: sliders 0-7, labels from 8, buttons 16-19 (`workspace/panels/develop.rs:21-25`): a ninth slider would collide.
- `develop_values_visible` needs every row on screen and answers yes while cropping (`workspace/snapshot.rs:196`). `want` ends a drag when the Develop panel is not visible (`panels/mod.rs:88`).
- The overlay has exactly 8 rows (`overlay/model.rs:16`, `overlay/edit_panel.rs:21`).
- `EditHistory` is keyed by path only, without redo or list (`viewmodels/edit.rs:253-312`).
- `Y` is a default binding, so `is_free(Y)` is false; use `over_default` (`input/shortcut_router.rs:546`).
- Measured (#952): Exposure drag, 45 MP JPEG at Fit, 9 ms between frames (95 %: 16 ms). Nothing else.
- P-506 (confirmed) and P-516 (the last row) limit Develop to today's values.

## 1. Decisions

| # | Decision | Alternative, why not |
|---|---|---|
| 1 | New values live inside the entry, in one object `develop`. A copy of that object is kept in the top-level array `develop_backup`. Version stays 1. One file, one lock, one atomic write. | Separate array or `develop.json`: both need separate matching, and two files are not atomic. Entry only: an old build deletes it on a reset. |
| 2 | Matching runs once, on whole recipes. A path with its own entry never takes values from another path. | Two independent matches: mixed recipes. |
| 3 | `process` in the object: absent = 1. A higher value or a wrong type makes that photo `Unreadable`: shown as is, no edit mode, no export. | Ignore it: wrong pixels. |
| 4 | Order: EXIF upright, straighten, crop, quarter turn, tone tables, colour. | Crop after the turn: a stored crop would mean another region in an old build, and Esc or history could restore a crop of the wrong frame. |
| 5 | So `edits[].crop` keeps its meaning and a turn never changes it. Straighten keeps the photo's ratio, so an old build shows nearly the same framing. | Turned crop in the new object only: two crops to keep in step. |
| 6 | Highlights, shadows, whites and blacks are global tone curves inside the existing tables. | Local (blurred mask): slower, and preview and export would differ with resolution. |
| 7 | Highlights below 0 also bring back what positive Exposure pushed over white, before the first clip. | After the clip: nothing to recover. |
| 8 | Up and down use exact inverses of one function. Equal strength, always monotonic. | Symmetric polynomial: at most about 21 of 255 levels, too weak. |
| 9 | Tone curve: 3 sliders (25, 50, 75 %) and a read-only graph. | Free points: a new widget; a later field can add it. |
| 10 | Straighten ±15.00°, in 0.01°. The empty corners are cut off. Cubic (Catmull-Rom) sampling, same for preview and export. | Bilinear: visibly softer at 100 %. ±45°: too coarse for a slider. |
| 11 | "Export is identical to the preview" means one function and one `Look`: equal input pixels give equal bytes. | Bit equality after different decodes, resize and JPEG is not possible. |
| 12 | Before/After keeps the frame (quarter turn, straighten, perspective, crop); tone, colour, detail, lens correction and local changes go. | Both pictures line up spot by spot. (Until 2027-01 only the quarter turn was kept.) |
| 13 | Presets and paste set all tone and colour values. Old presets set the new ones to 0. Crop, turn and straighten never change. | Keep the photo's new values: hidden mix. |
| 14 | History is for the session, keyed by path **and** fingerprint, 100 steps per photo. | On disk: the file grows. |
| 15 | While dragging, an image above 4 MP is rendered from a reduced copy; at rest it is rendered in full. | Full 45 MP at each move. |

## 2. Shared types

```rust
// pr-core/src/edit/recipe.rs
pub const STRAIGHTEN_LIMIT: i32 = 1500;               // hundredths of a degree
// every new struct derives Debug, Clone, Copy, PartialEq, Eq, Default
pub struct DevelopTone {                              // every value -100..=100
    pub highlights: i32, pub shadows: i32, pub whites: i32, pub blacks: i32,
    pub vibrance: i32, pub saturation: i32,
    pub curve: [i32; 3],                              // at 25, 50, 75 %
}
pub struct Geometry { pub turns: i32 /* 0..=3 clockwise */, pub straighten: i32 /* positive = clockwise */ }
// both: pub fn clamped(self) -> Self; pub fn is_neutral(&self) -> bool; turns use rem_euclid(4)
pub struct EditRecipe { /* the 5 fields of today */ pub develop: DevelopTone, pub geometry: Geometry }
impl CropRecipe { pub fn turned(self, turns: i32) -> Self; }   // one clockwise turn: swap ratio, (x, y) -> (-y, x)
impl CropRect   { pub fn turned(self, width: i32, height: i32, turns: i32) -> Self; }

// pr-imaging/src/develop/mod.rs
pub struct Look { pub tone: ToneRecipe, pub develop: DevelopTone, pub geometry: Geometry, pub crop: Option<CropRecipe> }
impl Look {
    pub fn of(recipe: &EditRecipe) -> Self;           // full destructuring, no `..`
    pub fn is_neutral(&self) -> bool;
    pub fn reshapes(&self) -> bool;                   // crop, turn or straighten
    pub fn size(&self, width: i32, height: i32) -> (i32, i32);  // unknown (<= 0) stays unknown
}
// render.rs
pub fn render_look(src: &PixelBuffer, look: &Look) -> Result<Option<PixelBuffer>, PixelBufferError>;
// lut.rs
impl ToneLut { pub fn from_look(tone: &ToneRecipe, develop: &DevelopTone) -> Self; }
pub fn curve_points(curve: [i32; 3]) -> [f32; 256];   // used by the tables and by the graph
// color.rs
pub struct ColorTable { factor: [i32; 256] }
impl ColorTable { pub fn of(develop: &DevelopTone) -> Option<Self>; pub fn apply(&self, bgr: [u8; 3]) -> [u8; 3]; }
// geometry.rs
pub fn straightened_size(width: i32, height: i32, hundredths: i32) -> (i32, i32);

// pr-app
pub use pr_imaging::develop::Look as EditLook;        // coordinators/develop.rs
// pr-shell: ExportRenderer = Box<dyn Fn(&PixelBuffer, &Look) -> Result<Option<PixelBuffer>, PixelBufferError> + Send + Sync>
```

**File format**
```json
{"version": 1,
 "edits": [{"path": "..", "hash": "..", "length": 1, "exposure": 0, "crop": {},
   "develop": {"highlights": -40, "curve": [0, 0, 10], "turns": 1, "straighten": 120}}],
 "develop_backup": [{"path": "..", "hash": "..", "length": 1, "develop": {}}]}
```
Rules, all inside `EditStore::load` and `change`:
1. *Heal* after reading. A backup without an entry of the same path and fingerprint makes an entry with neutral old values, put before the others. A backup whose entry has no `develop` key gives it back.
2. Run the present logic on the healed list. "Before" is the healed list, so healing alone writes nothing.
3. *Mirror* before writing: `develop_backup` is rebuilt from every non-empty `develop` object. Without one, the key is absent.
4. Once an entry has `develop`, a neutral value is written as `{}`, so an older backup cannot come back. A photo that never used the new values gets no new key.
5. Unknown keys inside `develop` stay. An entry that has any is never removed: a reset sets the known keys to 0. `adopt` does not replace a `gone` entry with unknown keys; it adds one beside it, and a later reset keeps a live neutral entry.
6. `EditEntry` gets `pub readable: bool`; `Match` gets `Unreadable`. A pool with an unreadable entry answers `Unreadable`. `save` over an unreadable entry returns an error and writes nothing.

Accepted limit (into the ADR): an old build shows and exports without the new values, and a reset there does not reset them.

**Tone.** `s` = encoded value after exposure and white balance, not yet clipped; `t` = |value| / 100; `D(s,t) = s - 2t·s³(1-s)`; `W(s,t) = s + t·s⁴/4`; `⁻¹` = inverse by bisection. A zero value skips its step. In this order:
1. Highlights < 0: `T = max(1, encode(2^(exposure/100)))`, `c = 2 - 1/(T - 0.5)`; for `s > 0.5`, `u = s - 0.5`: `s = 0.5 + u / (1 + c·t·u)`. Then clip to 0..1.
2. Shadows: + `1 - D(1-s)`, − `1 - D⁻¹(1-s)`.
3. Highlights: − `D(s)`, + `D⁻¹(s)`.
4. Blacks: − `1 - W(1-s)`, + `1 - W⁻¹(1-s)`; clip.
5. Whites: + `W(s)`, − `W⁻¹(s)`; clip.
6. Contrast exactly as today; clip.
7. Curve: monotonic cubic Hermite (harmonic-mean slopes) through 0, `x + 0.12·v/100` at the three points, and 1; clip, round.

No decreasing table in 2916 extreme combinations. Anchors, one slider at ±100: Shadows + 51→103, − 51→20; Highlights − 204→152, + 204→235; Blacks + 0→35, − 51→25; Whites + 204→230, − 255→220; +1 EV with Highlights −: 191→175 (alone 255).

**Colour**, after the tables, on un-premultiplied values: `Y = (54R + 183G + 19B + 128) >> 8`; `d = max - min`; `factor[d] = round(max(0, (100+S)·255 + V·(255-d)) · 65536 / 25500)`; `c' = clamp(Y + (((c - Y)·factor[d] + 32768) >> 16))`. S = V = 0: `ColorTable::of` returns `None`.

**Geometry.** One inverse map, only over the kept part, one new buffer. Angle 0 is an exact copy of pixels. Size factor `min(w/(w·cos|a| + h·sin|a|), h/(w·sin|a| + h·cos|a|))`, `floor`, at least 1. Positions are computed from the index, so the thread count cannot change a byte. For `Pbgra32` the sampled colour is limited to the alpha.

## 3. Pull requests

All: branch from `master`, no stacking, checks on GitHub CI. `docs/PARITY.md`, the ADR and `PROPOSED-DECISIONS.md` are shared files: a parallel lane puts its row in the PR body and the lead adds it just before that merge. UI PRs say "chưa kiểm chứng bằng mắt"; owner checklist after D10 and D15.

**D1. One render entry point, golden pixels, ADR.** Depends: none. Alone.
- Files: `pr-imaging/src/develop/{mod,render}.rs`, `pr-app/src/coordinators/develop.rs`, `pr-shell/src/composition/exporter.rs` and its test; new `pr-imaging/tests/it/develop_golden.rs`; new `docs/adr/ADR-D-2026-12-24-develop-controls.md`; P-rows (next free number after a fetch) that replace P-506 and P-516 in part, with the owner's answer.
- First commit: hashes of the **unchanged** `render_edit` for old recipes (both layouts, odd alpha, crop, one image above 1 MP). Then `Look {tone, crop}`, `render_look`, the alias, `ExportRenderer`.
- Accept: hashes and existing expected values unchanged; a crop that keeps every pixel is still an answer.
- Tests: preview renderer and exporter: equal bytes for the same buffer and `Look`.

**D2. An unreadable edits file is not "no edits".** Depends: D1. Alone.
- Files: `coordinators/develop.rs`, `localization/feature_texts.rs` (the sentence names `edits.json`), `pr-app/tests/it/{develop_source,viewmodels_main_export}.rs`.
- Goal: keep `Damaged | Newer` as a remembered failure; `lookup` answers `Unreadable`.
- Accept: photos shown as today; every export refused with the reason; the file unchanged and read once per folder; `reset` tries again. Tested with a damaged file and `version: 2`, each with lookup, export, open, number of reads. The test at `develop_source.rs:105` changes on purpose.

**D3. Types and wired empty stages.** Depends: D2. Alone.
- Files: `recipe.rs`, `preset.rs` and `store.rs` (literals only), `pr-imaging/src/develop/{mod,render,lut}.rs`, new `color.rs`, `geometry.rs`, literals in tests; test modules `develop_regions`, `develop_curve`, `develop_color`, `develop_geometry` registered with `tools/dev/merge-tests.py`.
- Accept: the new stages change nothing yet; golden unchanged; a neutral stage is skipped.
- Tests: clamp at `i32::MIN/MAX`; `turned` four times is the identity; the turned rectangle keeps the same pixels.

**Wave A: D4 to D9, parallel, separate files, all after D3**

**D4. Store.** Lane store: `pr-core/src/edit/store.rs`, `pr-core/tests/it/edit_store.rs`, new test fixture holding the store and recipe code of `656bfbe7` as the real old reader; the `Match::Unreadable` arms in `coordinators/develop.rs`.
- Goal: rules 1 to 6. Two reviews (user data), time-boxed mutants on heal, mirror, `save`, `adopt`.
- Tests: old reader saves, resets, removes the crop, adopts and renames, and the new values are still found; copy B with only old sliders never gets the values of copy A; photo with only new values is found by path, rename and copy; a change of only new values is written; reset in the new build leaves nothing to come back; unknown keys survive reset and adopt; `process: 2`, wrong type, curve with 2 values affect that photo only; no new values means no new key; a rating written into the JPEG keeps the edit.

**D5. Light and curve tables.** Lane tone: `lut.rs`, `tests/it/{develop_regions,develop_curve}.rs`.
- Accept: anchors above; old anchor test untouched; every table non-decreasing in all extreme combinations with contrast ±100; Shadows +100 changes input 204 by at most 4 levels; no jump between 0 and ±1; the curve passes its points.

**D6. Colour.** Lane colour: `color.rs`, `tests/it/develop_color.rs`.
- Accept: grey unchanged; saturation −100 is grey; alpha 0, 1, 128, 254, 255 correct and colour never above alpha; pale colours change more with vibrance than strong ones; one and several threads give equal bytes; saturation alone gives an image.

**D7. Geometry.** Lane geometry: `geometry.rs`, `tests/it/develop_geometry.rs`.
- Accept: four turns give the original bytes; `Look::size` equals the buffer size for every angle, turn and crop; no sample outside the source (one colour stays one colour); 1x1, 1xN and very large sizes do not panic; at 1° a one-pixel white line keeps at least 55 % of its contrast everywhere (bilinear falls to 50 %); a turned column read works in blocks.

**D8. Presets and clipboard.** Lane preset: `preset.rs`, `pr-core/tests/edit_preset.rs`.
- `PresetValues` gets `pub develop: DevelopTone`. In the file: object `develop` with the values and a copy of the 4 old values as a stamp. A wrong stamp (an old build replaced the preset) means the new values are 0; nothing is deleted.
- Accept: same name with other new values asks before replacing; an old preset sets new values to 0; crop, turn, straighten unchanged; unknown keys stay.

**D9. History model.** Lane history: new `viewmodels/edit_history.rs` (moved out of `viewmodels/edit.rs`), calls in `viewmodels/main/edit.rs`, new `pr-app/tests/it/edit_history.rs`.
```rust
pub fn push(&mut self, photo: &str, of: Fingerprint, before: EditRecipe, after: EditRecipe);
pub fn undo(&mut self, photo: &str, of: Fingerprint, current: &EditRecipe) -> Option<EditRecipe>;
pub fn redo(&mut self, photo: &str, of: Fingerprint, current: &EditRecipe) -> Option<EditRecipe>;
/// `expected` is the recipe the row showed; another one at `state` is refused.
pub fn jump(&mut self, photo: &str, of: Fingerprint, current: &EditRecipe, state: usize, expected: &EditRecipe) -> Option<EditRecipe>;
pub fn view(&self, photo: &str, of: Fingerprint, current: &EditRecipe) -> Option<(&[EditRecipe], usize)>;
```
- Accept: a change after undo removes the redo part; a foreign recipe or another picture at the path ends that history; `view` then answers `None`; limit 100; renames follow; Ctrl+Z tests unchanged.

**D10. Sliders for light and colour. First useful version; work may stop here.** Depends: D4, D5, D6, D8. Alone.
- Files: `viewmodels/{edit,main/edit}.rs`, `overlay/{model,edit_panel}.rs`, `workspace/{snapshot,panels/mod,panels/develop}.rs`, new `workspace/panels/edit_rows.rs`, `localization/{feature_texts,workspace_texts}.rs`, `input/{review_command,shortcut_router}.rs`, their tests.
- `EditParam`: the first 4 stay, then Highlights, Shadows, Whites, Blacks, Vibrance, Saturation, then crop. New codes: sliders 0-63 (index in `ALL`), labels 64+, buttons 128+ (Reset, Before, Crop, Keep ratio and later ones).
- `edit_rows.rs`: shared rows, `value_at`, `pub fn panel_of(param: EditParam) -> PanelKind`. `want` and `develop_values_visible` use the panel of the **chosen** parameter; only the chosen row must be on screen; the crop case stays. The column scrolls to the chosen row.
- Overlay: `rows: Vec<String>`, a window of 8 rows around the chosen one, so it is not taller than today. Shift+Up/Down go to the previous or next group.
- Accept: unique item ids; one drag is one step; stale photo, folder or gesture refused; an unsaved new value reaches the export; the thumbnail follows; 320x240, 960x500, 1024x720, en and vi; no Adobe names.

**D11. Speed while dragging.** Depends: D7, D10. May run beside D12.
- Files: `coordinators/develop.rs`, new `pr-imaging/src/develop/proxy.rs`, `develop_present.rs`, `pr-imaging/tests/develop_tone_perf.rs`.
```rust
pub const LIVE_PIXELS: i64 = 4_000_000;
pub fn shrink(src: &PixelBuffer, max_pixels: i64) -> Result<Option<PixelBuffer>, PixelBufferError>; // whole-number box average
```
- A live render of a larger base uses one reduced copy, kept for the photo on screen. Its result is never remembered as the edit of the full base, so `settle_full` still renders that. Display-look renders also follow "one runs, latest next".
- Accept (fake renderer that notes sizes): small during a drag, full after it; size and 100 % zoom unchanged; the export never sees the copy; leaving the photo frees it.
- Measure by hand in release, all stages with straighten: goal 16 ms or less at 4 MP. If missed, lower `LIVE_PIXELS` to 2 MP. Record the numbers in the ADR.

**D12. History panel and redo.** Depends: D9, D10.
- Files: new `workspace/panels/history.rs`, `panels/mod.rs`, `main/{edit,workspace}.rs`, router, `review_command.rs`, `shell_input/main_window.rs`, `workspace_texts.rs`.
- `pub fn edit_redo(&mut self) -> ChangeSet`; `pub fn edit_jump(&mut self, photo: &str, folder_epoch: i64, state: usize, expected: EditRecipe) -> ChangeSet`.
- Slot Right, last, Develop only (in a narrow window the left panel goes first). Newest step on top, current one marked. Labels come from the difference of two recipes at display time. Ctrl+Y = redo through `over_default`. Ctrl+Shift+Z stays undo.
- Accept: a jump adds no step, ends an open drag, works with the crop frame open; an old row is refused; never the file undo.

**D13. Tone curve panel.** Depends: D5, D12.
- Files: new `panels/curve.rs`, `panels/mod.rs`, `edit_rows.rs`, `viewmodels/edit.rs`, `workspace/scene.rs` (`ItemKind::Curve { points: Arc<[f32; 256]> }`, not interactive), `shell_workspace/paint.rs` (columns, like the histogram), both text files.
- Accept: the graph is `curve_points` itself; the sliders behave like all others.

**D14. Rotate by 90 degrees.** Depends: D7, D11, D13.
- Files: `coordinators/develop.rs`, `presenter/{state,photo_info,zoom,present_a}.rs`, `main/edit.rs`, `viewmodels/edit.rs`, new `panels/geometry.rs` (crop rows and crop buttons move here), `panels/{mod,develop}.rs`, `menus/edit.rs`, router, `review_command.rs`, `shell_input/main_window.rs`, texts.
- `pub fn edit_turn(&mut self, photo: &str, folder_epoch: i64, turns: i32) -> ChangeSet`; `EditAction::Turn(i32)` in the "Quick edit" menu, so Classic has it. Keys Ctrl+`[` and Ctrl+`]` when free.
- `shown_crop` becomes `shown_look: Option<EditLook>`; `PhotoInfo::cropped` becomes `reshaped(&EditLook)`; a reshaped photo asks for the original as a cropped one does.
- Crop frame: compare the screen with `EditLook { crop: None, ..look }.size(upright)`. Turn the stored rectangle for display, turn the dragged one back before `from_rect`. `EditParam` crop values read and write through `CropRecipe::turned`, so left and right mean the screen.
- `is_before_shown` = not cropping and a display look is set.
- Accept: frame visible and draggable at 0, 90, 180, 270; turn while cropping then Esc gives the old crop and keeps the turn; width and height swap in info, 100 % zoom, export and thumbnail; EXIF orientation is not applied twice; Before keeps the turn and the crop; Reset all sets it to 0.

**D15. Straighten.** Depends: D14.
- Files: `viewmodels/edit.rs`, `panels/geometry.rs`, `edit_rows.rs`, `workspace/crop.rs`, `shell_workspace/{feature,paint}.rs`, texts.
- `EditParam::Straighten`, key step 0.10°, large 1.00°, text `+1.20°`. While its slider is held a grid lies over the photo: `pub fn grid_lines(photo: RectD, cells: u32) -> Vec<RectD>`.
- Accept: 0 does not resample; crop frame works on the straightened photo; grid gone on release, cancel and photo change; the grid is never exported.

**D16. RAW: screen and export from the same source.** Depends: D15.
- Files: `presenter/{zoom,state}.rs`, `main/edit.rs`, `viewmodels_main_edit.rs`.
- In Develop only, an edited RAW asks for the full decode at Fit when `is_raw_full_decode_request` is true.
- Accept: unedited RAW, the Library and the switch off behave as today.

**Order**
```
D1 -> D2 -> D3 -> { D4 | D5 | D6 | D7 | D8 | D9 } -> D10 -> { D11 | D12 } -> D13 -> D14 -> D15 -> D16
```
D11 and D12 share no source file. The other UI steps share `main/edit.rs`, `panels/mod.rs` and the texts, so they run in sequence. The multi-select plan touches the same files: not beside D9, D10 or D12 to D16. The last PR also updates `README.md`, `WORKSPACE-PLAN.md`, `LIGHTROOM-PLAN.md`, `task_on_progress.md`.

## 4. Risks

| Risk | Answer |
|---|---|
| Lost or mixed recipes | One match on whole recipes; tests against the real old store code (D4) |
| Constants need tuning | Before the first release; afterwards `process: 2`, and the code of 1 stays |
| Strong lifts shift hue and saturation (tables per channel); 8-bit sources show noise and steps | Stated in the ADR |
| Speed of colour and cubic sampling unknown | D11 measures and limits the work |
| A turned photo opened by a jump can flash unturned | As edits today; neighbours are prepared ahead |
| A damaged `edits.json` stops every export, also of unedited photos (D2) | Better than a silent export without edits; the message names the file |

## 5. Defaults the owner should know

1. This replaces part of the confirmed P-506.
2. Highlights and Shadows work on the whole photo, not locally. They bring back what Exposure clipped, not what the camera clipped.
3. An older build of this app ignores the new values, on screen and in exports, without a warning. It does not lose them.
4. History ends when the window closes. Redo is Ctrl+Y.
5. Straighten is limited to ±15° and cuts the corners; the angle is set by slider and keys only.
6. The curve has 3 fixed points for all channels together.
7. Presets and paste carry tone, colour and curve, never crop, turn or straighten. Before/After keeps the turn, straighten, perspective and crop.
8. In Original loading mode a very large photo is softer while a slider moves, until it rests (about half a second).
9. An edited RAW costs one full decode in Develop when full decode is on.
10. No clipping warning and no skin-tone protection in vibrance; the histogram shows clipping.
11. Compare and Survey still show unedited photos, also unturned.
12. Vietnamese labels: Vùng sáng, Vùng tối, Điểm trắng, Điểm đen, Độ rực, Độ bão hoà.
13. Out of scope: brush, mask, healing, lens profiles.

## 6. Corrections after the check (these win)

1. **D3, shared JSON helper.** D3 also adds `pr-core/src/edit/develop_json.rs` (`pub(super)`): read and write of the known keys of the `develop` object (all `DevelopTone` fields, `curve` with exactly 3 numbers, `turns`, `straighten`, `process`), and "unreadable" for a wrong type or a higher `process`. D4 and D8 only call it.
2. **D4, what a backup may be given to.** A backup record also stores `gone` (as the entry has it) and `stamp`, a copy of the old values (4 sliders and the crop) at the time it was written.
   - Heal case 1 (an entry of the same path, fingerprint and `gone` state, without a `develop` key): give the object back. The stamp is not compared here, because an old build may have changed the old sliders of that photo.
   - Heal never gives a record of a `gone` entry to a live entry, or the reverse.
   - Heal case 2 (no entry of that path and fingerprint in any state): make a neutral entry with the same `gone` state.
   - An `adopt` in the new build always writes a `develop` key, `{}` when the source has none.
   - An old build's `adopt` over a gone entry makes a live entry without `develop`; its record is `gone`, so nothing is given back.
   - Tests with the real old reader: both adopt cases, and a live entry beside a gone one with the same key.
3. **D9, files.** Add `viewmodels/mod.rs` and `pr-app/tests/it/workspace_state.rs`; its two history tests move to the new API with the same assertions.
4. **D11, reduced renders.** A job and its result carry `reduced: bool`.
   - The reduced copy is used only while the view model says a drag is running: `adjust(.., dragging: bool)`. Opening edit mode or showing a stored look always renders in full.
   - `settle_full` does not count a reduced job as covering its base. A reduced result is never remembered for a base. When a drag ends, a full render is always queued, also while a reduced one still runs; a reduced result that arrives after it is dropped.
   - Display-look renders (crop frame open) follow the same rule: reduced copy while dragging, a result for an older look of the **same photo and display session** is shown, then the latest look starts; the drag end renders in full.
   - `crop_frame` keeps the last frame while the shown size lags one straighten change behind.
   - Tests: settle while a reduced render runs; edit mode opened on a base above the limit; a slider drag with the frame open. All end at full size.
5. **D14 and D15, frame size.** D14 replaces `uncropped_size()` in `crop_frame` and `crop_drag` by one function, `Look { crop: None, ..look }.size(upright)`, so D15 needs no second change there. D15 lists `viewmodels/main/edit.rs`. Test: a drag at 7° against the pixels `render_look` keeps.
