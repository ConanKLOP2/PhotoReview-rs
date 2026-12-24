# Plan: Lightroom-style workspace next to the Classic layout

**Status 2026-12-24: W1 to W17 are done; the owner has not checked the result.** What was built differently and what was measured is in the [layout](adr/ADR-D-2026-12-24-workspace-layout.md) and [panels](adr/ADR-D-2026-12-24-workspace-panels.md) ADRs. The plan was written by reading `master` f59786f5. Paths omit `crates/` and `src/`. "Lightroom" may appear in docs, never in UI text.

## 0. Facts that shape the design (checked in the code)

| Fact | Consequence |
|---|---|
| `update_fit_size` and `on_dpi_changed` (`pr-platform-win/host/main_window/lifecycle.rs`) call `update_target_decode_box(None)`, which reads `viewport.viewport_size()`. The box is part of the preview cache key. | The `None` branch must read the **real** client. Otherwise each panel toggle decodes and preloads again. |
| Message handlers are removed by pointer identity (`ShellWindow::remove_message_handler`, used by the scroll bars). | Handlers are never wrapped. Coordinates are shifted by one new method on `ShellWindowApi`. |
| `present_frame` gives every feature the same draw context. | Features need a flag: image space or window space. |
| Grid is drawn where the photo is. Pan, wheel, scroll bars and the right-click menu are still attached to the hidden photo. | In Grid and while cropping, the workspace owns all mouse input in the centre. |
| Ctrl+Z is resolved before the edit keys and also works in edit mode. | In Develop it would undo the last Move. The workspace must take it over. |
| Default keys: Enter = Move to Group-2, PageUp/PageDown = previous/next folder, `Y` = copy to folder, `R` = refresh, F5 = Backup copy. Esc closes the app, also from Compare. | See the key table in 1.7. |
| `change_edit` starts a background delay job per change. Live renders already run one at a time, latest wins. | Slider drags need a path that does not restart the save timer. |
| `MetadataIndex::is_busy()` blocks every filter, sort and view restore. Its worker waits for the whole preload before each job. | Badge reads need their own lane, not counted as busy. |
| `library_menu_state()` and `collection_menu_state()` walk and allocate for the whole folder. | Panels cache them by revision and never recompute on Next. |
| File commands act on `catalog.current()` (`action_source`), not on the presented photo. | In Grid the selected cell is the target as soon as it is selected. |
| `toggle_edit_mode` refuses in Compare and Survey, and needs a presented photo. | "Go to Develop" is a remembered intent, not one call. |
| Export takes `presenter.window_look`. | Before/After and crop need a separate display-only look. |
| `CropRecipe` stores size in 1/1000 and offsets in 1/1000 of half the free space. | A mouse frame cannot be stored to the pixel. |
| The EXIF thumbnail reader handles JPEG only. | RAW thumbnails take the small-box decode. |
| PR #929 (JPEG ratings) is open and touches `state.rs`, `library.rs`, `rating.rs`, `metadata_index.rs`, `presenter/*`, `tools_menu.rs`, `overlay/input.rs`, `overlay_vm.rs` and `feature_texts.rs`. | W1 to W3 do not wait for it. Merge it before W4 if the owner has confirmed it, else merge `master` into it later. |

## 1. Decisions

### 1.1 State: one owner, mostly derived

`WorkspaceState` lives in `MainViewModel`: `settings` (persisted), `grid`, `compare_by_survey`, `return_view`, `want_develop`.

| Value | Rule |
|---|---|
| Module | `Develop` when `is_edit_mode()`, else `Library` |
| View | survey open: `Survey` (`Compare` if `compare_by_survey`); compare visible: `Compare`; `grid`: `Grid`; else `Loupe` |

- `show_view(Grid or Loupe)` first closes Compare or Survey and leaves edit mode, which flushes the edit.
- `open_edit_session` clears `grid`, so the right-click "Quick edit" entry follows the same rule.
- **Develop from any view:** close Compare or Survey, keep the selected photo, set `want_develop`. Edit mode opens when that photo is presented. Any other view change drops the intent. The button is disabled only without a photo or without edits connected.
- **Compare without a RAW+JPEG or numbered pair:** open a survey with two cells, taken from the marked photos, else the current photo and the next one. It has no Select/Candidate roles.
- A new process starts in Library + Loupe, so the first-image path stays as it is.
- Switching to Classic clears `grid` and `want_develop`. Photo, zoom, filter, Compare, Survey and edit session stay.

### 1.2 Layout geometry (DIP; every edge snapped to a device pixel)

| Part | Size | Shown when |
|---|---|---|
| Top bar | 36 high; an 8-high strip when collapsed | always |
| Side strips (click to open or close) | 12 wide each | client width >= 634 |
| Left and right panel | 250 wide each | user flag, and it fits |
| Toolbar under the centre | 36 high | centre stays >= 200 high |
| Filmstrip (20 header + 92 cells) | 112 high | user flag, and centre stays >= 200 high |
| Centre (image area) | the rest | minimum 360 x 200 with a side panel open |

- One panel needs width 634, both need 884. The strips use the same 634 limit, so an open panel can always be closed.
- With the top bar open, the toolbar needs height 272 and the filmstrip 384.
- When both panels do not fit, Library drops the right one and Develop drops the left one. Automatic collapse never changes the saved flags.
- Examples: 320x240 gives a 320x204 centre; 1024x720 gives 500x536; 960x500 (a 1080p screen at 200 %) gives 436x316.
- Panels scroll by wheel when their content is higher than the panel. Section headers collapse their section.
- Grid has an optional 32-high filter bar at the top of the centre. It belongs to the Grid view and does not change the image area.
- Full screen (F11): Loupe, Compare and Survey hide all panels. Grid and Develop keep them.
- Top bar at 320 wide: Library, Develop, switch, open folder, settings, tools. Labels shorten to icons before anything is dropped; the switch button is dropped last.
- The window minimum stays 320x240.

### 1.3 Classic stays unchanged

One pure function gives the image area. In Classic it returns exactly `(0, 0, client)`, unrounded.

1. **Window adapter.** `ImageAreaWindow` implements `ShellWindowApi` and `OverlayWindowPort` over `ShellWindow`:
   - `client_size_dip` is the area size; `screen_to_client_dip` subtracts the origin; `add/insert_message_handler` pass the same `Rc` through.
   - New trait method with a default body: `client_pixel_to_dip(x, y)`. It replaces the three manual conversions (`shell_input/dispatch.rs` `client_dip`, `shell_overlay/messages.rs` `client_point`, `scrollbars/layout.rs` `to_dip`). The adapter subtracts the origin there.
   - Viewport, scroll bars, input, menus and overlay receive the adapter.
2. **Drawing.** `OffsetDrawContext` adds the origin to rects, text, clips and `as_oriented`, and clips to the area; `clear` is not shifted. `MainWindowFeature` gains `draws_in_window_space()` (default `false`). Order: photo and scroll bars, then features in registration order, each in its own space. Without an area the raw context is used.
3. **Real client stays in use** for surface, swap chain, startup prediction, `open_initial`, and now `update_target_decode_box(None)`. Classic gets the same number as today.
4. **Outgoing coordinates.** Tooltips are relayed in real coordinates; tool rectangles and the popup anchor add the origin.

Allowed Classic differences: the switch button and one Tools menu entry. `ToolbarPanel::buttons()`, `TOOLBAR_ORDER`, `tools_menu::build` and all goldens stay. Classic starts no thumbnail, badge, histogram or folder-list job; a test asserts it.

### 1.4 The switch button

- Classic: a 34x32 button just right of the toolbar (which ends at about 219 DIP), drawn by the workspace feature with the toolbar's current opacity. The toolbar's hot zone grows to cover it only when the button is connected. Hidden in full screen.
- Workspace: the same button at the right end of the top bar.
- Own icon made of rectangles (frame, two side bars, bottom strip). Tooltip "Switch to workspace layout" / "Switch to classic layout", in en and vi.
- A Tools popup entry with the same action, appended like the rating entry, so it works by keyboard.

### 1.5 Drawing: a pure scene

- Panels are data. Each builds items (label, button, check, slider, star row, thumbnail, histogram, header) with rectangles and ids. One painter, one hit test, one pointer state machine. Everything but painting is testable without a window.
- `WorkspacePalette`: canvas `#2B2B2B`, panels `#383838`, text `#D0D0D0`, one neutral accent. `Theme` is neither read for these nor changed.
- The scene is rebuilt in a posted refresh, never in paint. Paint uses the last snapshot, so a modal dialog that holds the view model is safe.
- Snapshots are cached by `Revisions` (folder, visible list, index, collections, edit, rating, language). Next does not recompute filter or collection counts. A closed panel is not read.
- Filmstrip and Grid snapshots hold only visible cells.
- Text layouts: cache of 512, dropped on DPI or language change. No file access in paint. Finished thumbnails are merged into one repaint per frame.
- All texts are in one new table, `localization/workspace_texts.rs`, beside `feature_texts.rs`, so parallel lanes do not share a file with #929. The ADR records it.

### 1.6 Input ownership

- The workspace handler is inserted first, after the overlay attaches, and sees real client coordinates.
- Outside the image area it swallows press, release, wheel, double click, middle and right button. Before swallowing a press it calls `stop_kinetic`.
- **In Grid and while cropping it owns the centre too.** The photo and its scroll bars are neither drawn nor hit, and zoom and pan commands do nothing in Grid.
- During its own drag it holds the capture and swallows moves. If someone else holds it (image pan, scroll bar), every mouse message passes through.
- `WM_CAPTURECHANGED` cancels its drag, with a `releasing` flag like the overlay's. No borrow is held across a window call. Commands that may open a dialog are posted.
- Double clicks are counted with its own `ClickCounter`.
- **Right click on a cell** selects it (path and folder epoch) and opens the existing menu once `action_source()` is that photo. Any other input cancels the pending menu. Empty space opens nothing.
- **File keys in Grid** act only when the selected cell is visible. Otherwise the key scrolls to the cell and does nothing else.
- **Ctrl+click and Shift+click on a cell** select several photos, Ctrl+A all shown ([multi-select plan](MULTISELECT-PLAN.md)); the survey mark is key `S`.
- In the workspace the overlay hides toolbar and folder info, and gives up Tab. The read-only edit panel stays until the Develop panel shows the values (W6); the step that adds that panel hides it. Status, errors, zoom indicator and badges stay in the centre; Grid keeps only status and the centre message.
- All commands keep their gate, journal, undo and refusal rules.

### 1.7 Keys (workspace only)

Handled by `ShortcutRouter` through `RouteState.workspace`. Two rules:

- **Free:** acts only if no command or action uses the key (`is_free`).
- **Over default:** also wins over the listed binding while that binding still has its default value, as the rating keys already do. A changed binding wins.

| Key | Action | Rule |
|---|---|---|
| `G` / `E` / `D` | Grid / Loupe / Develop from any view; checked before `edit_command` | free |
| `C` | the user's Compare binding; without a pair, the two-photo view | user binding |
| `N` | Survey, as today | free |
| Tab / Shift+Tab | both side panels / all panels | free |
| F6, F7, F8 | filmstrip, left, right | free |
| F5 | top bar only if free; by default it stays Backup | free |
| `Z` without Ctrl | Fit or 100 % at the pointer. The default undo binding on `Z` does not block it, because undo needs Ctrl | over default |
| Arrows in Grid | left, right, one row up or down | fixed, before arrow panning |
| PageUp / PageDown in Grid | scroll and select one page | over default |
| Enter in Grid | open Loupe | over default |
| `+` / `-`, Ctrl+wheel in Grid | thumbnail size | over default |
| `\` | Library: filter bar. Develop: Before/After | free |
| `R` in Develop | crop frame | over default |
| `Y` in Develop | nothing, so it does not open the copy dialog | over default |
| Ctrl+Shift+C / V in Develop | copy / paste edits | fixed |
| Ctrl+Shift+E | same as Ctrl+E (export) | fixed |
| Ctrl+Z in Develop | undo the last slider, preset, paste or crop change of this photo; with nothing left, a status line. **Never a file action** | over default |
| Rating, flag, label and `B` keys | also work in Develop | existing rules |
| Esc | cancels a drag or crop; leaves full screen; Develop to Loupe; Compare and Survey to the previous view; Loupe to Grid; Grid: nothing. **Never closes the app.** Sets `escape_used` | fixed |

Enter in Loupe keeps its Move action. In Classic `RouteState.workspace` is `Off` and the router's answers do not change.

Mouse in Loupe and Develop: a click toggles Fit and 100 % at the pointer, a drag pans, whatever the Classic setting `ClickToZoomEnabled` says. That setting is not written.

### 1.8 Thumbnails, badges and memory

One new `ThumbnailLoader`. The existing `ThumbnailCache` stays as it is; it starts one thread per miss, so it is unsuitable here.

- At most 2 jobs drain a replaceable queue: visible cells, then one screen ahead. Never the whole folder. Scrolling replaces the queue; a folder change drops it.
- **Nothing runs until the current photo is presented or has failed.** Read-ahead also waits for `PreloadGate`, so on a large folder it starts late. That is accepted.
- `want` takes paths. The worker makes the key (path, length, modified time) and stats only when the catalog entry lacks them.
- Source order:
  1. a preview already in RAM (key from `get_current_cache_key_for_entry`, no stat), scaled down, only if it has at most 16 MP;
  2. the embedded EXIF thumbnail (JPEG), black bars cropped;
  3. a 320 px box decode for a visible cell without one (RAW, PNG, TIFF), at most 1 at a time. If the bytes cannot be shared with the preload without changing the service, it waits until that photo is preloaded, so the file is not read twice.
- Files are opened with `open_read_shared`. The handle is closed before the result is posted.
- RAM: at most 320 px on the long side (about 273 KB each). LRU of min(256 MB, 1/64 of RAM), at least 64 MB.
- GPU: a second `D2dGpuImageCache::with_options` of 96 MB with a scheduler that does nothing, because thumbnails are uploaded whole. It is attached to the surface for device loss, cleared and released with the main cache, and limited to 12 uploads per frame. The main cache's budget and retain list do not change.
- **Badges** come from `MetadataIndex` through a second lane, `request_badges`. It is not counted by `is_busy()`, a view request for the same photo takes over, only visible cells ask, 150 ms after scrolling rests. It waits at most one 100 ms gate slice per photo. With rating off nothing is read.

### 1.9 Persistence

- `workspace.json` next to `config.json`, following `settings/appearance.rs`: `{"version":1,"layout":"classic","panels":{"top":true,"left":true,"right":true,"film":true},"cell":180}`.
- Any damage gives the defaults: Classic, all panels open, 180 DIP cells. A newer version is read as defaults and never overwritten.
- Atomic write on a worker, one at a time; closing waits for it. With several windows the last one wins.
- Read before the window exists, beside `appearance::load_and_apply`, behind its own startup option so tests never read real user data. `config.json` is not touched.

### 1.10 Changing the image area

Switch, panel toggle and view change call `MainWindow::image_area_changed()`: cancel crossfade, `update_fit_size()`, invalidate layout, mark the overlay dirty, invalidate the window. The decode box stays the same, so nothing is decoded again.

## 2. Shared types

```rust
// pr-core/settings/workspace_settings.rs (W1)
pub enum LayoutChoice { Classic, Workspace }
pub struct PanelFlags { pub top: bool, pub left: bool, pub right: bool, pub film: bool }
pub struct WorkspaceSettings { pub layout: LayoutChoice, pub panels: PanelFlags, pub cell_dip: u16 } // 120..=280
pub fn load(fs: &dyn FileSystem, path: &Path) -> WorkspaceSettings;
pub fn save(fs: &dyn FileSystem, path: &Path, value: &WorkspaceSettings) -> io::Result<()>;

// pr-app/workspace/layout.rs (W1)
pub enum WorkspaceModule { Library, Develop }
pub enum WorkspaceView { Loupe, Grid, Compare, Survey }
pub struct Chrome { pub settings: WorkspaceSettings, pub module: WorkspaceModule,
                    pub view: WorkspaceView, pub fullscreen: bool }
pub struct WorkspaceLayout { pub image_area: RectD, pub top_bar: Option<RectD>, pub left: Option<RectD>,
    pub right: Option<RectD>, pub tool_bar: Option<RectD>, pub filmstrip: Option<RectD>,
    pub left_strip: Option<RectD>, pub right_strip: Option<RectD> }
pub fn compute(client: SizeD, dpi_scale: f64, chrome: &Chrome) -> WorkspaceLayout;

// pr-app/workspace/{scene,interact}.rs (W1)
pub struct SceneItem { pub id: WidgetId, pub rect: RectD, pub kind: ItemKind, pub enabled: bool }
pub struct Scene { /* items, clip groups with scroll offsets */ }
impl Scene { pub fn hit(&self, p: PointD) -> Option<&SceneItem>; pub fn scroll_group_at(&self, p: PointD) -> Option<GroupId>; }
pub enum PointerEvent { Down { button: PointerButton, clicks: u32, ctrl: bool }, Move, Up, Cancel, Wheel { delta: i32, ctrl: bool } }
pub enum Outcome { None, Pressed(WidgetId), Drag { id: WidgetId, from: PointD, at: PointD }, DragEnd { id: WidgetId, at: PointD },
    DragCancel(WidgetId), Click { id: WidgetId, at: PointD, ctrl: bool }, DoubleClick(WidgetId), Context { id: WidgetId, at: PointD },
    Scroll { group: GroupId, delta: f64 }, Resize { group: GroupId, steps: i32 } }
impl PointerMachine { pub fn handle(&mut self, scene: &Scene, event: PointerEvent, at: PointD) -> Outcome; }

// pr-app/workspace/strip.rs (W1); StripGeometry is the same for one row
impl GridGeometry { pub fn new(area: SizeD, count: usize, cell: f64) -> Self; pub fn columns(&self) -> usize;
    pub fn cell(&self, i: usize, scroll: f64) -> RectD; pub fn visible(&self, scroll: f64) -> Range<usize>;
    pub fn hit(&self, p: PointD, scroll: f64) -> Option<usize>; pub fn reveal(&self, i: usize, scroll: f64) -> f64;
    pub fn step(&self, i: usize, key: GridKey) -> i32; }          // relative step, clamped

// pr-app/coordinators/thumbnail_loader.rs (W2)
pub struct ThumbRequest { pub path: String, pub stat: Option<FileStat> }
pub trait ThumbnailSource: Send + Sync {
    fn load(&self, request: &ThumbRequest, effort: Effort, cancel: &CancelToken) -> Option<Thumb>; }
impl ThumbnailLoader { pub fn want(&mut self, visible: &[ThumbRequest], ahead: &[ThumbRequest]);
    pub fn set_paused(&mut self, paused: bool); pub fn get(&self, path: &str) -> Option<Arc<PixelBuffer>>;
    pub fn complete(&mut self, event: ThumbEvent) -> bool; pub fn forget(&mut self, path: &str); pub fn reset(&mut self); }

// pr-platform-win (W3)
trait ShellWindowApi { fn client_pixel_to_dip(&self, x: i32, y: i32) -> PointD { /* x and y over dpi_scale */ } }
pub type ImageAreaFn = Rc<dyn Fn(SizeD, f64) -> RectD>;           // None = whole client
impl MainWindow { pub fn image_window(&self) -> Rc<ImageAreaWindow>; pub fn set_image_area(&self, area: Option<ImageAreaFn>);
    pub fn set_photo_hidden(&self, hidden: bool); pub fn image_area_changed(&self); }
trait MainWindowFeature { fn draws_in_window_space(&self) -> bool { false } }

// pr-app/viewmodels/main/workspace.rs (W4)
pub trait WorkspaceStore: Send + Sync { fn save(&self, value: &WorkspaceSettings) -> io::Result<()>; } // file-backed impl in pr-shell
impl MainViewModel {
  pub fn set_workspace_store(&mut self, store: Arc<dyn WorkspaceStore>, initial: WorkspaceSettings);
  pub fn workspace_chrome(&self) -> Chrome;            pub fn workspace_revisions(&self) -> Revisions;
  pub fn switch_layout(&mut self) -> ChangeSet;        pub fn show_view(&mut self, view: WorkspaceView) -> ChangeSet;
  pub fn show_module(&mut self, module: WorkspaceModule) -> ChangeSet;
  pub fn toggle_panels(&mut self, which: PanelToggle) -> ChangeSet;  pub fn set_cell_size(&mut self, dip: u16) -> ChangeSet;
  pub fn show_photo(&mut self, path: &str, folder_epoch: i64) -> ChangeSet;   // Deferred::Show { path }
  pub fn step_by(&mut self, delta: i32) -> ChangeSet;                         // Deferred::StepBy(i32)
  pub fn toggle_survey_mark_of(&mut self, path: &str, folder_epoch: i64) -> ChangeSet;
}
// ChangeSet gains `workspace: bool`. MainEvent gains one variant: Workspace(WorkspaceEvent).
// RouteState gains `workspace: WorkspaceKeys { Off, Loupe, Grid, Compare, Survey, Develop, Crop }`.
// ShellInputHost gains, with defaults that mean "Classic": workspace_keys(), grid_step(GridKey) -> Option<i32>,
//   grid_selection_visible() -> bool, reveal_grid_selection().
```

**Panel contract (W6).** One file per panel in `pr-app/workspace/panels/`:

```rust
pub fn read(vm: &MainViewModel, shell: &ShellSnapshot) -> Snapshot;  // ShellSnapshot: viewport offset, extent, zoom, thumbnails ready
pub fn build(s: &Snapshot, out: &mut PanelBuilder<'_>);
pub fn action(outcome: &Outcome, s: &Snapshot) -> Option<Action>;
pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet;
```

W6 creates **all** panel files, toolbar segments, `WorkspaceEvent` variants, coordinator stubs and texts, already registered. Later PRs fill their own files; that is what makes them parallel.

## 3. PRs

Rules for each PR:

- Branch from `master`, never stacked. PR body in Vietnamese; painted parts say "chưa kiểm chứng bằng mắt" unless someone looked.
- One `PARITY.md` row, added last after merging `master`. New `ReviewCommandType` numbers and P-nn (from P-513) are taken after a fetch.
- Lanes only write code in parallel; the lead alone merges, one at a time. `tests/it/main.rs` is regenerated with `tools/dev/merge-tests.py`.
- Tests are at view-model or pure level: no GUI or screenshot tests.

### Milestone A: first usable version

**W1. Geometry, scene and settings (pure).** Depends on nothing.
- Goal: 1.2, scene, pointer machine, grid and strip geometry, `workspace.json`. No wiring.
- Files: `pr-core/settings/{workspace_settings,mod}.rs`, `pr-core/app_paths.rs`; `pr-app/workspace/{mod,layout,scene,interact,strip,palette}.rs`, `pr-app/lib.rs`; the ADR and `docs/adr/README.md`; P-nn rows for section 5.
- Accept: Classic returns the exact client. Parts cover the client and never overlap at any legal size. An open side panel always has its strip.
- Tests: 320x240, widths 633/634 and 883/884, heights 271/272 and 383/384, 960x500, 1024x720, 3840x2160 at 100/125/150/200 %. NaN and zero sizes. Grid with 0, 1 and 5000 photos. Drag, cancel, double click, wheel over nested groups. Damaged and newer settings files. Time-boxed mutants on `layout` and `strip`.

**W2. Thumbnail loader.** Depends on nothing.
- Goal: 1.8 without painting and without badges.
- Files: `pr-app/coordinators/{thumbnail_loader,mod}.rs`; `pr-shell/composition/{workspace_thumbnails,mod}.rs`. Reuse the decoder factory and its COM setup. Do not change `image_service`.
- Accept: at most 2 jobs and 1 full decode; an off-screen request is dropped before its file is opened; results of an old folder are ignored; bytes stay in budget; nothing runs while paused.
- Tests: counting fake source with 5000 photos and 30 visible, fast scroll, folder change, failure not retried in a loop, source order for JPEG, RAW, PNG and an oversized RAM preview. Rename, move and delete succeed while a job holds the file.

**W3. Image area in the window (no visible change).** Depends on nothing. Highest regression risk: review it on its own.
- Goal: 1.3 and 1.10, with no area set.
- Files: `pr-platform-win/host/contracts.rs`, `host/main_window/{image_area,mod,core,frame,lifecycle,viewing,scrollbars}.rs`, `shell_input/{dispatch,main_window}.rs`, `shell_menus/main_window.rs`, `shell_overlay/{main_window,messages,tooltips}.rs`, `shell_viewing/scrollbars/layout.rs`, `pr-shell/startup/window.rs`.
- Accept: without an area, draw calls, coordinates and handler identity are the same as before. With one, Fit, pan, wheel zoom, Compare, Survey, scroll bars, popup anchor, tooltips and keyboard menu position follow it. The PR lists every use of `client_size_dip`, `client_size_pixels` and `dpi_scale` with its decision.
- Tests: fake window and recording `DrawContext`. Changing the area leaves `target_decode_box()` unchanged through `update_fit_size`, a layout pass and a DPI change. Negative drag coordinates; 150 %. Scroll-bar handler removed on close. Existing goldens untouched.
- Measurement: shell perf marks (first image, photo switch, decode box match) before W1 and after W3, read with `pr-perf`. `bench-compare.ps1` does not run the shell, so it cannot show this. It needs an attended run; if none happens, the PR says so.

**W4. View-model state, keys and "show this photo".** Depends on W1.
- Goal: 1.1 and 1.7 without paint.
- Files: `pr-app/viewmodels/main/{workspace,mod,state,navigation,edit}.rs`, `pr-app/input/{review_command,shortcut_router}.rs`, `pr-app/input/pointer/pan.rs` (click zoom in the workspace); `pr-platform-win/shell_input/{dispatch,main_window}.rs`; `pr-shell/startup/{run,options}.rs`, `pr-shell/composition/{main_view_model,graph}.rs`. Shares `shell_input` with W3: develop in parallel, merge after W3.
- Accept: `show_photo` waits behind a pending Explorer order and finds the photo by path when it runs. A stale epoch or missing path does nothing. In Survey it selects the cell if the photo is one, else closes the survey. The edit history (100 steps per photo, session only) makes Ctrl+Z in Develop safe from the first version.
- Tests: `MainEnv` table of every module and view transition, including Develop and Grid from Compare and Survey. Changed bindings win for every key. **Ctrl+Z in Develop never reaches the file undo, also with an empty history.** Esc never closes in the workspace and holding it does not close either. F5 runs Backup. A file command after `show_photo` acts on that photo. Closing waits for the settings save. Classic router answers are unchanged for every key and state.

**W5. Switch button and workspace frame (first visible).** Depends on W3, W4.
- Goal: the button works both ways; the workspace shows its top bar, strips, panel backgrounds, toolbar and an empty filmstrip in the final proportions and colours.
- Files: `pr-platform-win/shell_workspace/{mod,feature,input,paint,tooltips}.rs`, `shell_overlay/overlay/{state,input,hit_test,autohide}.rs`, `shell_overlay/main_window.rs`; `pr-app/overlay/tools_menu.rs`; `pr-shell/startup/{window,overlay_vm,workspace}.rs`.
- Accept: the switch keeps photo and zoom mode and survives a restart. Library/Develop, Loupe, Compare and Survey buttons work; Grid is hidden until W8. All of 1.6 holds except cells. The workspace has its own tooltip host.
- Tests: the Classic button lies inside a 320-wide client and over no other element. Handler over a fake window: an image pan passes through a panel, a panel press never reaches the image, capture loss cancels, the glide stops. Classic queues no job.

**W6. Panel framework.** Depends on W5.
- Goal: the panel contract, snapshot cache, scrolling, collapsible sections, all stubs, all texts, plus the first real panels: photo details and Develop values as text.
- Files: `pr-app/workspace/{snapshot,builder}.rs`, `pr-app/workspace/panels/*`, `pr-app/workspace/toolbar/{views,rating,sort,zoom}.rs`, `pr-app/localization/{workspace_texts,mod}.rs`, `pr-app/coordinators/{folder_list,histogram,mod}.rs` (stubs), `viewmodels/main/state.rs` (event routing), `pr-platform-win/shell_workspace/{feature,paint}.rs`.
- Accept: details show name, size, date, camera, lens, ISO, focal length, aperture and shutter from `PhotoInfo`. A section without content yet is not shown, so no build has empty headers.
- Tests: scenes at 320x240, 960x500, 1024x720 and 2560x1400, en and vi, with a 200-character name: every item inside its panel or scroll group, none overlapping. Next recomputes no folder-wide snapshot.

**After W6: send the owner a build to judge colours, proportions and positions.**

Next come three lanes in parallel: **W7 then W8**, **W9**, **W10**.

**W7. Filmstrip, thumbnails on screen, badge lane.** Depends on W2, W6.
- Files: `panels/filmstrip.rs`, `pr-platform-win/shell_workspace/{thumbs,feature,paint}.rs`, `host/main_window/{core,lifecycle}.rs` (second GPU cache: create, clear, release), `pr-app/coordinators/metadata_index.rs`, `viewmodels/main/library.rs`, `pr-shell/startup/workspace.rs`.
- Goal: thumbnails with badges (stars, flag, label, quick collection, survey mark), click, Ctrl+click, right click, wheel. Header line with folder, "34/500" and file name. The current photo stays in view.
- Accept: only visible cells load, and nothing before the first photo is presented. With a preload that never becomes idle, a filter that needs no metadata still applies at once and badges still arrive.
- Tests: that preload case; filter, sort, recycle, undo and rename leave no stale cell; a right click on B never opens the menu for A; stale epoch; no badge read with rating off.

**W8. Grid.** Depends on W7.
- Files: `panels/grid.rs`, `pr-platform-win/shell_workspace/{feature,input}.rs`, `host/main_window/{frame,viewing,scrollbars}.rs` (`set_photo_hidden`), `shell_input/main_window.rs`.
- Goal: select, double click or Enter to Loupe, row and page keys, cell size slider (remembered), the input ownership of 1.6.
- Accept: Grid never draws the large photo or its scroll bars. Leaving Grid shows the current photo at once. Check who uses `note_frame_presented(false)`, so that opening a folder in Grid does not stall anything.
- Tests: wheel, press, double click and right click in Grid never reach the pan, zoom or menu code of the hidden photo. Delete and Enter with the selected cell scrolled away run no file command. Reveal after next, previous and `show_photo`. Row steps on a partial last row.
- Measure on 5000 photos whether row steps start needless preloads. If so, delay the preload kick until the selection rests; no second selection.

**W9. Panels over existing menu commands.** Depends on W6.
- Files: `panels/{rating,collections,presets,export}.rs`, `workspace/toolbar/rating.rs`.
- Goal: stars, flags and labels in the right panel and toolbar (`apply_metadata_from_menu`); quick collection and collections with counts, show, create, rename, delete (`apply_collection_action`); presets, copy, paste (`apply_edit_action`); Export button at the foot of the left panel.
- Accept: with rating off, one "Turn on ratings" button calls `toggle_rating`; nothing turns it on by itself. Existing prompts and questions are reused and run from a posted call.
- Tests: rating on and off, in Develop, on a Survey cell, stale photo, click then move the file; the collection snapshot is computed once per revision.

**W10. Develop sliders and Before/After.** Depends on W6.
- Files: `panels/develop.rs`, `pr-app/viewmodels/main/edit.rs`, `pr-app/viewmodels/edit.rs`, `pr-app/coordinators/develop.rs`, `presenter/state.rs`.
- Goal: exposure, temperature, tint, contrast, crop ratio, size and offsets. Double click resets one; a button resets all. `\` and a button show the unedited photo.
- New API: `edit_drag(photo, epoch, EditParam, value)`, `edit_drag_end()`, `edit_set(..)`, `edit_clear(..)`, all through `change_edit`; `set_display_look(Option<EditLook>)`, kept apart from `window_look`.
- Accept: a drag cancels a running save timer, starts none until it ends, and adds one history step. At most one change per frame. A photo change, close or capture loss in mid-drag saves the last value to the photo the drag began on. Slider latency on a 45 MP photo is measured and stated in the PR.
- Tests: 100 moves start one save job; navigation in mid-drag; recipe still loading; paste keeps the crop; export during "Before" still contains the edit.

**After W8, W9 and W10: this is the first usable version. Send it to the owner and record the feedback before the rest.** If W9 or W10 is late, send the build after W8 alone.

### Milestone B: complete panels (parallel, disjoint files, each depends on W6)

**W11. Filter and sort.** Also depends on W8 for the filter bar.
- Files: `panels/filters.rs`, `workspace/toolbar/sort.rs`, `panels/filter_bar.rs`.
- Goal: stars, flag, label, camera, lens, ISO; sort key and direction; clear. Full list in the left panel, the most used filters in the bar above Grid (`\`), stars and flags in the filmstrip header. Uses `library_menu_state` and `apply_library_action`.
- Accept: values not read yet show "Read photo details" (`LibraryAction::Read`). Opening a folder still reads nothing.
- Tests: hundreds of lens names, stale epoch, no match, counts computed once per revision.

**W12. Folders.**
- Files: `panels/folders.rs`, `coordinators/folder_list.rs`.
- Goal: the current folder among its siblings (`get_sorted_siblings` on a worker); a click uses `open_folder`.
- Accept: lists only while the section is visible; never counts photos in other folders.
- Tests: folder change during listing, drive root, unreadable parent, 500 siblings.

**W13. Histogram.**
- Files: `pr-imaging/{histogram,lib}.rs`, `coordinators/histogram.rs`, `panels/histogram.rs`.
- Goal: RGB and luminance of the image on screen, edit included, 256 bins drawn as rectangles. The label says it shows the displayed preview.
- Accept: on a worker, at most about 1 million sampled pixels, one job, latest wins; none in Classic or with the panel closed.
- Tests: known images, each pixel layout, stride, cancel, disposed buffer.

**W14. Navigator and zoom buttons.**
- Files: `panels/navigator.rs`, `workspace/toolbar/zoom.rs`, `pr-platform-win/shell_viewing/viewport_controller.rs`, `shell_workspace/feature.rs` (fills `ShellSnapshot`).
- Goal: small image with the visible part framed; click or drag moves the view; Fit, 100 % and step buttons.
- Accept: works in Loupe and Develop and follows the stored crop; no frame at Fit.
- Tests: mapping both ways, clamping, photo smaller than the centre.

### Milestone C: refinements, one after another

**W15. Crop with the mouse.** Depends on W10, W14.
- Files: `pr-core/edit/recipe.rs`, `pr-app/workspace/crop.rs`, `viewmodels/main/{edit,navigation,commands,export}.rs`, `input/shortcut_router.rs`; `pr-platform-win/shell_input/dispatch.rs`, `shell_workspace/{input,paint}.rs`, `host/contracts.rs` (resize cursors).
- Goal: frame with 8 handles, move inside, ratio lock, thirds lines. Enter or Done applies, Esc restores.
- New: `CropRecipe::from_rect(rect, width, height)`. The uncropped view uses `set_display_look`.
- Accept: navigation, export and file actions first end cropping with the draft applied. Enter never reaches the Move action while cropping. The stored crop matches the frame to within 0.1 % of the image side, the resolution of the format; after release the frame snaps to the stored crop.
- Tests: rect to recipe and back for many ratios, 1x1 photo, all orientations, export during cropping, Esc, and every file command while the frame is open.

**W16. Thumbnail quality and tooltips.** Depends on W8, W10.
- Files: `coordinators/thumbnail_loader.rs`, `shell_workspace/{thumbs,tooltips}.rs`.
- Goal: a soft EXIF thumbnail is replaced once by the RAM preview when preload has it. Photos edited in this window show their edit in the thumbnail, plus an "edited" mark. Full names on hover.
- Accept: no extra file read. Edits stored earlier and not yet read are not shown; the docs say so.
- Tests: replaced once, no read counted, a changed recipe updates one cell.

**W17. Finish.** Depends on all.
- Files: `README.md`, `docs/{LIGHTROOM-PLAN,PROPOSED-DECISIONS,PARITY}.md`, `task_on_progress.md`, the ADR; fixes from the owner's check.
- Goal: take "Grid or filmstrip", "sliders and mouse crop" and "histogram" off "Not planned". Publish the checklist: small, middle and large window, 100/150/200 %, en and vi, all four themes in Classic, full screen, each view, tooltips.
- Accept: the shell perf marks of W3 are repeated for Classic, and first image and photo switch are recorded for the workspace. A difference is reported, not hidden.

### Order

```
W1 --> W4 --+                 +--> W7 --> W8 --> W11
W3 ---------+--> W5 --> W6 ---+--> W9
W2 ------------(joins W7)     +--> W10
                              +--> W12 | W13 | W14
W10 + W14 --> W15 --> W16 (needs W8, W10) --> W17
```

- W1, W2 and W3 run in parallel on disjoint files.
- After W6, up to three lanes. W7 to W10 have priority; W12 to W14 fill free lanes.
- `shell_workspace/feature.rs` is shared by W7, W8 and W14, so W14 merges after W8.

## 4. Risks

| Risk | Guard |
|---|---|
| Classic changes by accident (W3) | No area means the old path; goldens; recording tests; own review; shell perf marks |
| Something still uses the real client and is off by a panel's width | W3 lists every use with a decision |
| Panels cause new decoding | Decode box fixed to the real client, with a test |
| A click or key acts on the wrong or an unseen photo | Path and epoch on every action; right click selects first; hidden selection blocks file keys |
| Ctrl+Z or Enter changes files while the user means the edit or "open" | Develop owns Ctrl+Z; Enter opens Loupe in Grid; crop owns Enter |
| Enter in Loupe still moves the file, unlike Lightroom | Kept as the user's own action; shown to the owner at the first build |
| Badge reads delay a filter | Own lane outside `is_busy()`, tested with a preload that never ends |
| Thumbnails slow the first photo or photo switching | Paused until the photo is on screen; 2 jobs, 1 full decode; own budgets; one repaint per frame |
| Arrow keys become slow in large folders | Snapshots cached by revision; tests count recomputation |
| Slider drag feels slow | One change per frame, existing latest-wins render, measured in W10. Not known today |
| Before/After or crop view leaks into an export | Separate display look with its own test |
| #929 merges in the middle | W1 to W3 do not touch its files; later PRs merge `master` first |
| Parallel lanes collide | W6 creates all shared places; the lead merges one at a time |
| Tooltip control behaves differently with moved rectangles | Reasoned from code only; on the owner's checklist |
| Panels are invisible to screen readers and not reachable by keyboard | Keys and menus still cover the commands; known limit in the ADR |
| Nobody has seen the result | Owner builds after W6 and after W8 to W10; no "done" claim for the look before that |

## 5. Defaults taken for open questions

Recorded as P-nn rows in W1 and followed until the owner decides otherwise.

**The owner should be told these limits now, not at the end:**

1. Develop has only exposure, temperature, tint, contrast and crop. Highlights, shadows, saturation, straighten and curves need a new renderer (P-506). There is no history panel. *Lifted by the owner on 2026-12-24 and done: [`DEVELOP-PLAN.md`](DEVELOP-PLAN.md).*
2. No multi-select and no batch actions, so no "delete all rejected" (P-505). *Lifted by the owner on 2026-12-24 and done: [`MULTISELECT-PLAN.md`](MULTISELECT-PLAN.md).*
3. A JPEG without a RAW can be rated only with the "ratings inside JPEG files" switch (#929, off by default).
4. Compare of two ordinary photos has no Select/Candidate roles.
5. Collections filter the open folder only (P-504).

**Other defaults:**

6. The first start stays Classic. Shown names: "Workspace layout" and "Classic layout"; Vietnamese "Bố cục không gian làm việc" and "Bố cục cổ điển".
7. A new window opens in Library + Loupe.
8. F5 stays Backup; the top bar has a clickable strip.
9. Only in the workspace: Enter opens Loupe in Grid, PageUp and PageDown scroll Grid, `R` crops and `Y` does nothing in Develop, unless the user changed those bindings. Enter in Loupe still moves the file. Space stays Skip.
10. Esc never closes the app in the workspace.
11. A click zooms in the workspace whatever the Classic setting says.
12. Ctrl+Z in Develop undoes only edits. A rating given in Develop is undone from Library.
13. Rating keys work in Develop in the workspace; in Classic edit mode they stay off (P-510).
14. Ratings stay off until the user turns them on (P-496); the workspace shows a button for it.
15. F11 hides all panels in Loupe, Compare and Survey and keeps them in Grid and Develop.
16. The workspace is always dark grey; the Appearance setting keeps controlling Classic and the dialogs.
17. The Folders section lists the current folder and its siblings, not a full disk tree.
18. Panel widths are fixed; the thumbnail size is remembered.
