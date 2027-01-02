//! The main-window feature of the workspace frame: keeps the image area, the overlay and the canvas colour in step with
//! the view model, draws the frame (in Classic only the switch button) and runs what its items are clicked for.
//! Registered after the overlay, so it draws on top, and its mouse handler is inserted first.
//!
//! The panels (W6) are read from the view model in a refresh only (posted; a drag step runs it in its own job);
//! painting and hit testing use the snapshots, so a modal dialog that holds the view model is safe.

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::time::Instant;

use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::services::render::{DrawContext, TextRenderer};
use pr_app::viewmodels::main::{ChangeSet, MainViewModel};
use pr_app::workspace::builder::{GROUP_FILM, GROUP_GRID, GROUP_LEFT, GROUP_RIGHT, HEADER_INDEX, PanelUi};
use pr_app::workspace::frame::{self, FrameAction, FrameInfo, SWITCH_GAP, SWITCH_WIDTH};
use pr_app::workspace::interact::Outcome;
use pr_app::workspace::layout::{Chrome, WorkspaceLayout, WorkspaceModule, WorkspaceView, compute};
use pr_app::workspace::palette::WorkspacePalette;
use pr_app::workspace::panels::filmstrip::Followed;
use pr_app::workspace::panels::{
    self, PanelAction, PanelKind, PanelSnapshot, ShellSnapshot, crop, curve, develop, effects, filmstrip, filter_bar,
    grid, look_rows, mask_overlay, navigator, people, retouch, tool_strip, upright_guides,
};
use pr_app::workspace::scene::{GroupId, ItemKind, Scene, WidgetId};
use pr_app::workspace::snapshot::{PanelCache, compose, develop_values_visible, film_area, grid_area};
use pr_app::workspace::strip::GridKey;
use pr_app::workspace::toolbar::zoom as tool_zoom;
use pr_core::abstractions::UiPriority;
use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};
use pr_core::text::dotnet_path::get_file_name;
use pr_l10n::keys::{MAIN_TOOLBAR_OPEN_FOLDER_TOOL_TIP, MAIN_TOOLBAR_SETTINGS_TOOL_TIP, MAIN_TOOLBAR_TOOLS_TOOL_TIP};
use pr_l10n::localizer::Localizer;

use super::input::{WorkspaceHost, WorkspaceInput};
use super::pace::{DragPacer, Refresh, RefreshNeed, Ticker, step_then_refresh};
use super::paint::{
    PROGRESS_PERIOD_MS, PROGRESS_STILL_PHASE, paint, paint_crop, paint_grid, paint_guides, paint_marks, paint_mask,
    paint_navigator, paint_straighten_grid,
};
use super::thumbs::{self, ThumbnailUploads};
use crate::host::contracts::{ShellWindowApi, WindowMessageHandler};
use crate::host::main_window::MainWindow;
use crate::host::main_window::core::{MainWindowFeature, MainWindowInner, WindowImageCache};
use crate::host::main_window::image_area::ImageAreaFn;
use crate::host::shell_window::ShellWindow;
use crate::shell_input::main_window::MainWindowInputFeature;
use crate::shell_input::native::cursor_screen_pixel;
use crate::shell_menus::main_window::MainWindowMenuFeature;
use crate::shell_overlay::main_window::MainWindowOverlay;
use crate::shell_overlay::overlay::state::OverlayButton;
use crate::shell_overlay::tooltips::{
    DeferredTooltips, LocalPoster, NativeTooltipHost, OverlayTooltip, OverlayTooltips, TooltipFactory,
};
use crate::win32::structs::{Lparam, Wparam};

/// The least time between two redraws for a moving progress bar.
const PROGRESS_FRAME_MS: f64 = 33.0;

/// What [`MainWindow::register_workspace`] needs besides the window.
pub struct WorkspaceDeps {
    pub text: Rc<dyn TextRenderer>,
    pub poster: Rc<dyn LocalPoster>,
    /// `None` = the system tooltip control.
    pub tooltip_factory: Option<TooltipFactory>,
}

impl std::fmt::Debug for WorkspaceDeps {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceDeps").finish_non_exhaustive()
    }
}

/// The Classic toolbar as the switch button follows it.
#[derive(Clone, Copy)]
struct Toolbar {
    bounds: RectD,
    opacity: f32,
    clickable: bool,
}

/// What a composed scene was made from.
struct ComposeKey {
    client: SizeD,
    scale: f64,
    info: FrameInfo,
    toolbar: Option<RectD>,
    generation: u64,
    ui: u64,
}

/// What a scene would be composed from now, borrowed: a [`ComposeKey`] is only built when the stored one differs.
#[derive(Clone, Copy)]
struct ComposeInputs<'a> {
    client: SizeD,
    scale: f64,
    info: &'a FrameInfo,
    toolbar: Option<RectD>,
    generation: u64,
    ui: u64,
}

impl ComposeKey {
    fn new(now: ComposeInputs<'_>) -> Self {
        Self {
            client: now.client,
            scale: now.scale,
            info: now.info.clone(),
            toolbar: now.toolbar,
            generation: now.generation,
            ui: now.ui,
        }
    }

    fn matches(&self, now: ComposeInputs<'_>) -> bool {
        self.client == now.client
            && self.scale == now.scale
            && self.info == *now.info
            && self.toolbar == now.toolbar
            && self.generation == now.generation
            && self.ui == now.ui
    }
}

/// What the registered tooltips were built from.
struct TooltipKey {
    /// Held, so that no later scene can get its address.
    scene: Rc<Scene>,
    /// The hovered item, only if it is a thumbnail: no other one changes the list.
    hovered: Option<WidgetId>,
    live: bool,
    scale: f64,
}

impl TooltipKey {
    fn new(scene: &Rc<Scene>, hovered: Option<WidgetId>, live: bool, scale: f64) -> Self {
        let hovered = hovered.filter(|&id| {
            scene
                .items()
                .any(|(item, _)| item.id == id && matches!(item.kind, ItemKind::Thumbnail { .. }))
        });
        Self {
            scene: Rc::clone(scene),
            hovered,
            live,
            scale,
        }
    }

    fn matches(&self, other: &Self) -> bool {
        Rc::ptr_eq(&self.scene, &other.scene)
            && self.hovered == other.hovered
            && self.live == other.live
            && self.scale == other.scale
    }
}

/// The scene on screen and its hover texts.
#[derive(Clone, Default)]
struct OnScreen {
    scene: Rc<Scene>,
    tips: Rc<HashMap<WidgetId, String>>,
    marks: Rc<Vec<RectD>>,
}

pub(crate) struct WorkspaceFeature {
    inner: Weak<MainWindowInner>,
    window: Rc<ShellWindow>,
    /// What the image area function answers with; it must not borrow the view model.
    chrome: Rc<Cell<Chrome>>,
    info: RefCell<Option<FrameInfo>>,
    cache: RefCell<PanelCache>,
    ui: RefCell<PanelUi>,
    composed: RefCell<Option<(ComposeKey, OnScreen)>>,
    /// The panel generation and thumbnail cache of the last `retain`.
    retained_for: RefCell<Option<(u64, Weak<WindowImageCache>)>>,
    /// `None` = the tooltips are built by the next frame.
    tooltips_for: RefCell<Option<TooltipKey>>,
    refresh_pending: Cell<bool>,
    /// Whether the pending refresh may leave out all but the navigator, the crop and the mask on the photo.
    need: RefCell<RefreshNeed>,
    /// A refresh found the view model busy (a modal command): the next change set does it, also an empty one.
    refresh_missed: Cell<bool>,
    /// Client size and scale of the last refresh: which panels fit depends on them.
    refreshed_for: Cell<(SizeD, f64)>,
    /// Pan, wheel and scroll bars make no change set; the navigator follows the viewport's layout.
    layout_subscription: Cell<Option<u64>>,
    /// What the filmstrip last scrolled to its current photo for.
    followed: Cell<Option<Followed>>,
    /// The same for the grid; `None` while it is not shown, so that showing it again reveals the photo.
    grid_followed: Cell<Option<grid::Followed>>,
    /// The tool that was open at the last full refresh or panel command: a tool opened some other way (a key) gets its
    /// section scrolled into view.
    tool_followed: Cell<Option<tool_strip::Tool>>,
    /// Thumbnail uploads left in the running frame (grid, filmstrip and the People tiles share them).
    uploads_left: Cell<usize>,
    /// The People tiles on screen without a face picture, with the panel generation they were seen in.
    faces_wanted: RefCell<Option<(u64, Vec<u32>)>>,
    /// A cell was right-clicked: its menu opens once the photo is the target of the commands.
    pending_menu: RefCell<Option<(String, i64)>>,
    /// The drag positions not handled yet; taken once per frame. Only the newest one, but all of a painting brush.
    drag: DragPacer<Vec<(Outcome, Option<RectD>)>>,
    /// Thumbnails arrived since the last full refresh: one refresh per frame for them.
    thumbs: DragPacer<()>,
    /// On the clock while a progress bar without a share is on screen.
    ticker: Ticker,
    /// Zero of the times given to the glide and the progress bar.
    epoch: Instant,
    /// When the ticker last redrew for the progress bar.
    bar_drawn: Cell<f64>,
    input: Rc<WorkspaceInput>,
    text: Rc<dyn TextRenderer>,
    poster: Rc<dyn LocalPoster>,
    tooltips: DeferredTooltips,
    weak_self: Weak<WorkspaceFeature>,
}

impl MainWindow {
    /// Adds the workspace frame and the layout switch button. Call once, after the overlay is attached (this draws on top
    /// of it and takes the mouse before it); it applies the stored layout at once.
    pub fn register_workspace(&self, deps: WorkspaceDeps) {
        let window = Rc::clone(self.window());
        let WorkspaceDeps {
            text,
            poster,
            tooltip_factory,
        } = deps;
        let factory: TooltipFactory = tooltip_factory.unwrap_or_else(|| {
            let hwnd = window.hwnd();
            Box::new(move || NativeTooltipHost::new(hwnd).map(|host| Rc::new(host) as Rc<dyn OverlayTooltips>))
        });
        let tooltips = DeferredTooltips::new(factory, poster.as_ref());
        let clock = Rc::clone(self.inner().frame_clock());
        let feature = Rc::new_cyclic(|weak: &Weak<WorkspaceFeature>| {
            let host: Weak<dyn WorkspaceHost> = weak.clone();
            let paced = weak.clone();
            let on_frame: Rc<dyn Fn()> = Rc::new(move || {
                if let Some(feature) = paced.upgrade() {
                    feature.drag_frame();
                }
            });
            let paced = weak.clone();
            let on_thumbnail_frame: Rc<dyn Fn()> = Rc::new(move || {
                if let Some(feature) = paced.upgrade() {
                    feature.thumbnail_frame();
                }
            });
            let paced = weak.clone();
            let on_animation: Rc<dyn Fn() -> bool> =
                Rc::new(move || paced.upgrade().is_some_and(|feature| feature.progress_frame()));
            WorkspaceFeature {
                inner: Rc::downgrade(self.inner()),
                window: Rc::clone(&window),
                chrome: Rc::new(Cell::new(Chrome {
                    settings: WorkspaceSettings::default(),
                    module: WorkspaceModule::Library,
                    view: WorkspaceView::Loupe,
                    fullscreen: false,
                    wanted_side: None,
                })),
                info: RefCell::new(None),
                cache: RefCell::default(),
                ui: RefCell::default(),
                composed: RefCell::new(None),
                retained_for: RefCell::new(None),
                tooltips_for: RefCell::new(None),
                refresh_pending: Cell::new(false),
                need: RefCell::default(),
                refresh_missed: Cell::new(false),
                refreshed_for: Cell::new((SizeD::default(), 0.0)),
                layout_subscription: Cell::new(None),
                followed: Cell::new(None),
                grid_followed: Cell::new(None),
                tool_followed: Cell::new(None),
                uploads_left: Cell::new(0),
                faces_wanted: RefCell::new(None),
                pending_menu: RefCell::new(None),
                drag: DragPacer::new(Rc::clone(&clock), on_frame),
                thumbs: DragPacer::new(Rc::clone(&clock), on_thumbnail_frame),
                ticker: Ticker::new(clock, on_animation),
                epoch: Instant::now(),
                bar_drawn: Cell::new(f64::NEG_INFINITY),
                input: Rc::new(WorkspaceInput::new(Rc::clone(&window) as Rc<dyn ShellWindowApi>, host)),
                text,
                poster,
                tooltips,
                weak_self: weak.clone(),
            }
        });
        self.add_feature(Rc::clone(&feature) as Rc<dyn MainWindowFeature>);
        window.insert_message_handler_first(Rc::clone(&feature.input) as Rc<dyn WindowMessageHandler>);
        let weak = Rc::downgrade(&feature);
        let id = self.viewport().subscribe_layout_updated(Rc::new(move || {
            if let Some(feature) = weak.upgrade()
                && feature.chrome.get().settings.layout == LayoutChoice::Workspace
            {
                feature.schedule_layout_refresh();
            }
        }));
        feature.layout_subscription.set(Some(id));
        // Before the first refresh: the workers of a closed section are not wanted.
        if let Ok(view_model) = self.view_model().try_borrow() {
            feature.ui.borrow_mut().set_closed(view_model.closed_sections());
        }
        feature.sync();
        if feature.chrome.get().settings.layout == LayoutChoice::Workspace {
            feature.schedule_refresh();
        }
    }
}

impl WorkspaceFeature {
    fn toolbar(&self) -> Option<Toolbar> {
        self.inner
            .upgrade()?
            .with_feature::<MainWindowOverlay, _>(|overlay| {
                let overlay = overlay.overlay();
                Some(Toolbar {
                    bounds: overlay.toolbar_bounds()?,
                    opacity: overlay.toolbar_opacity(),
                    clickable: overlay.toolbar_hit_test_visible(),
                })
            })
            .flatten()
    }

    /// The scene of `info` and the panel snapshots. Reads no view model.
    fn composed(&self, info: &FrameInfo, toolbar: Option<Toolbar>) -> OnScreen {
        let (client, scale) = (self.window.client_size_dip(), self.window.dpi_scale());
        let now = ComposeInputs {
            client,
            scale,
            info,
            toolbar: toolbar.map(|toolbar| toolbar.bounds),
            generation: self.cache.borrow().generation(),
            ui: self.ui.borrow().version(),
        };
        if let Some((old, on_screen)) = self.composed.borrow().as_ref()
            && old.matches(now)
        {
            return on_screen.clone();
        }
        let key = ComposeKey::new(now);
        let composed = compose(
            info,
            &self.cache.borrow(),
            &mut self.ui.borrow_mut(),
            client,
            scale,
            key.toolbar,
        );
        let on_screen = OnScreen {
            scene: Rc::new(composed.scene),
            tips: Rc::new(composed.tips.into_iter().collect()),
            marks: Rc::new(composed.marks),
        };
        *self.composed.borrow_mut() = Some((key, on_screen.clone()));
        on_screen
    }

    /// Reads the panels again, later.
    fn schedule_refresh(&self) {
        self.need.borrow_mut().request_full();
        self.post_refresh();
    }

    /// After a viewport layout: a pan reads only the panels that show the scroll position.
    fn schedule_layout_refresh(&self) {
        if let Some(inner) = self.inner.upgrade() {
            let viewport = inner.viewport();
            let photo = viewport.photo_rect();
            self.need.borrow_mut().request_layout(
                SizeD {
                    width: viewport.viewport_width(),
                    height: viewport.viewport_height(),
                },
                SizeD {
                    width: photo.width,
                    height: photo.height,
                },
            );
        }
        self.post_refresh();
    }

    fn post_refresh(&self) {
        if self.refresh_pending.replace(true) {
            return;
        }
        let weak = self.weak_self.clone();
        self.poster.post(
            UiPriority::Background,
            Box::new(move || {
                if let Some(feature) = weak.upgrade() {
                    feature.posted_refresh();
                }
            }),
        );
    }

    /// The posted job: a drag step may have read the panels already.
    fn posted_refresh(&self) {
        if self.need.borrow().is_idle() {
            self.refresh_pending.set(false);
            return;
        }
        self.refresh();
    }

    fn shell_snapshot(&self, info: &FrameInfo, layout: &WorkspaceLayout) -> ShellSnapshot {
        let ui = self.ui.borrow();
        let inner = self.inner.upgrade();
        let cells = inner
            .as_ref()
            .filter(|_| info.chrome.view == WorkspaceView::Grid)
            .and_then(|inner| {
                let view_model = inner.view_model().try_borrow().ok()?;
                Some(grid_area(layout, filter_bar::is_open(&view_model)))
            })
            .unwrap_or_default();
        let viewport = inner.as_ref().map(|inner| inner.viewport());
        ShellSnapshot {
            viewport_offset: viewport.map_or_else(PointD::default, |viewport| PointD {
                x: viewport.horizontal_offset(),
                y: viewport.vertical_offset(),
            }),
            viewport_extent: viewport.map_or_else(SizeD::default, |viewport| SizeD {
                width: viewport.viewport_width(),
                height: viewport.viewport_height(),
            }),
            photo: viewport.map_or_else(RectD::default, |viewport| viewport.photo_rect()),
            film_area: film_area(layout).unwrap_or_default(),
            film_scroll: ui.scroll(GROUP_FILM),
            grid_area: cells,
            grid_scroll: ui.scroll(GROUP_GRID),
            ..ShellSnapshot::default()
        }
    }

    /// The light refresh of a pan. False when a full one is due instead: another window size, or a busy view model.
    fn refresh_viewport(&self, inner: &MainWindowInner, info: &FrameInfo) -> bool {
        let (client, scale) = (self.window.client_size_dip(), self.window.dpi_scale());
        if self.refreshed_for.get() != (client, scale) {
            return false;
        }
        let shell = self.shell_snapshot(info, &compute(client, scale, &info.chrome));
        let changed = {
            let Ok(view_model) = inner.view_model().try_borrow() else {
                return false;
            };
            self.cache.borrow_mut().refresh_only(
                &view_model,
                &shell,
                &[
                    PanelKind::Navigator,
                    PanelKind::Crop,
                    PanelKind::MaskOverlay,
                    PanelKind::NeutralPick,
                    PanelKind::UprightGuides,
                    // Its blemish search looks at the part on screen.
                    PanelKind::Retouch,
                ],
            )
        };
        if changed {
            self.window.invalidate();
        }
        self.open_pending_menu();
        true
    }

    /// Tells the view model which panels are on screen and takes their snapshots. While the view model is busy (a modal
    /// command) nothing happens: the change set of that command schedules the next refresh.
    fn refresh(&self) {
        self.refresh_pending.set(false);
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        if inner.is_disposed() {
            return;
        }
        let Some(info) = self.info.borrow().clone() else {
            return;
        };
        if self.need.borrow_mut().take() == Refresh::ViewportOnly {
            if self.refresh_viewport(&inner, &info) {
                return;
            }
            self.need.borrow_mut().begin_full();
        }
        // This refresh covers the thumbnails that wait for a frame.
        let _ = self.thumbs.flush();
        let (client, scale) = (self.window.client_size_dip(), self.window.dpi_scale());
        let layout =
            (info.chrome.settings.layout == LayoutChoice::Workspace).then(|| compute(client, scale, &info.chrome));
        let visible = layout
            .as_ref()
            .map(|layout| panels::visible(&info.chrome, layout))
            .unwrap_or_default();
        if visible.contains(&PanelKind::Filmstrip)
            && let Some(cells) = layout.as_ref().and_then(film_area)
            && let Ok(view_model) = inner.view_model().try_borrow()
        {
            let mut followed = self.followed.get();
            filmstrip::follow(&mut followed, &mut self.ui.borrow_mut(), &view_model, cells);
            self.followed.set(followed);
        }
        if visible.contains(&PanelKind::Grid) {
            if let Some(layout) = layout.as_ref()
                && let Ok(view_model) = inner.view_model().try_borrow()
            {
                let mut followed = self.grid_followed.get();
                let area = grid_area(layout, filter_bar::is_open(&view_model));
                grid::follow(&mut followed, &mut self.ui.borrow_mut(), &view_model, area);
                self.grid_followed.set(followed);
            }
        } else {
            self.grid_followed.set(None);
        }
        let shell = layout
            .as_ref()
            .map(|layout| self.shell_snapshot(&info, layout))
            .unwrap_or_default();
        let changes = {
            let Ok(mut view_model) = inner.view_model().try_borrow_mut() else {
                self.refresh_missed.set(true);
                return;
            };
            let side = |place: fn(&WorkspaceLayout) -> bool| layout.as_ref().is_some_and(place);
            view_model.note_sides_shown(
                side(|layout| layout.left.is_some()),
                side(|layout| layout.right.is_some()),
            );
            view_model.want_panels(&self.ui.borrow().open_panels(&visible))
        };
        self.refreshed_for.set((client, scale));
        if !changes.is_empty() {
            // This refresh reads the new data below: no other one for it.
            self.refresh_pending.set(true);
            inner.apply_changes(&changes);
            self.refresh_pending.set(false);
            if self.info.borrow().as_ref() != Some(&info) {
                // They changed the frame itself: this refresh is for the old one.
                self.schedule_refresh();
            }
        }
        let (changed, tool) = {
            let Ok(view_model) = inner.view_model().try_borrow() else {
                return;
            };
            (
                self.cache.borrow_mut().refresh(&view_model, &shell, &visible),
                tool_strip::open_tool(&view_model),
            )
        };
        if self.tool_followed.replace(tool) != tool
            && let Some(section) = tool.and_then(tool_strip::section)
        {
            self.ui.borrow_mut().show_section(section, false);
            self.window.invalidate();
        }
        let values_shown = layout
            .as_ref()
            .is_some_and(|layout| develop_values_visible(&info, layout));
        inner.with_feature::<MainWindowOverlay, _>(|overlay| {
            overlay.overlay().set_workspace_values_shown(values_shown);
        });
        self.want_thumbnails(&inner);
        self.want_face_pictures(&inner);
        if changed {
            self.window.invalidate();
        }
        // Before the menu, which runs its own message loop.
        self.need.borrow_mut().full_done(
            shell.viewport_extent,
            SizeD {
                width: shell.photo.width,
                height: shell.photo.height,
            },
        );
        self.open_pending_menu();
    }

    /// Tells the loader which cells are on screen; with no cells (Classic too) it drops what it queued.
    fn want_thumbnails(&self, inner: &MainWindowInner) {
        let (visible, ahead) = {
            let cache = self.cache.borrow();
            let cells = match cache.get(PanelKind::Grid) {
                Some(PanelSnapshot::Grid(snapshot)) => snapshot.requests(),
                _ => Default::default(),
            };
            let film = match cache.get(PanelKind::Filmstrip) {
                Some(PanelSnapshot::Filmstrip(snapshot)) => snapshot.requests(),
                _ => Default::default(),
            };
            grid::merge_requests(cells, film)
        };
        if let Ok(mut view_model) = inner.view_model().try_borrow_mut() {
            view_model.want_thumbnails(visible, ahead);
        }
    }

    /// Asks for the face pictures of the People tiles seen without one.
    fn want_face_pictures(&self, inner: &MainWindowInner) {
        let Some((_, people)) = self.faces_wanted.borrow().clone() else {
            return;
        };
        if let Ok(mut view_model) = inner.view_model().try_borrow_mut() {
            view_model.want_face_crops(&people);
        }
    }

    /// Notes the People tiles on screen that have no face picture; a refresh asks for them.
    fn note_missing_faces(&self, scene: &Scene, snapshot: &people::Snapshot) {
        let owner = PanelKind::People.owner();
        let missing: Vec<u32> = scene
            .items()
            .filter(|&(item, clip)| {
                item.id.owner == owner
                    && matches!(item.kind, ItemKind::Thumbnail { .. })
                    && visible_part(item.rect, clip).is_some()
            })
            .filter_map(|(item, _)| snapshot.without_picture(item.id.index))
            .collect();
        if missing.is_empty() {
            return;
        }
        let seen = Some((self.cache.borrow().generation(), missing));
        if *self.faces_wanted.borrow() != seen {
            *self.faces_wanted.borrow_mut() = seen;
            self.schedule_refresh();
        }
    }

    /// Opens the menu of the right-clicked cell once its photo is the target. A wait ends with the keys that were in
    /// front of it.
    fn open_pending_menu(&self) {
        let Some((path, folder)) = self.pending_menu.borrow().clone() else {
            return;
        };
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let (ready, parked) = {
            let Ok(view_model) = inner.view_model().try_borrow() else {
                return;
            };
            (view_model.is_action_target(&path, folder), view_model.has_parked_keys())
        };
        if !ready {
            if !parked {
                self.pending_menu.borrow_mut().take();
            }
            return;
        }
        self.pending_menu.borrow_mut().take();
        let menu = inner.with_feature::<MainWindowMenuFeature, _>(|f| Rc::clone(f.menus().context_menu()));
        if let (Some(menu), Some(pointer)) = (menu, cursor_screen_pixel()) {
            let scale = self.window.dpi_scale();
            let scale = if scale > 0.0 { scale } else { 1.0 };
            menu.show(PointD {
                x: pointer.x / scale,
                y: pointer.y / scale,
            });
        }
    }

    /// A pointer outcome on a panel or a scroll group; runs from a posted job.
    fn handle(&self, outcome: Outcome, item: Option<RectD>, anchor: PointD) {
        // Any other input cancels a menu that still waits.
        self.pending_menu.borrow_mut().take();
        let id = match outcome {
            Outcome::Scroll { group, delta } => {
                self.wheel_scroll(group, delta);
                return;
            }
            Outcome::Resize { group, .. } => {
                self.resize(group, outcome);
                return;
            }
            Outcome::Click { id, .. }
            | Outcome::Context { id, .. }
            | Outcome::Drag { id, .. }
            | Outcome::DragEnd { id, .. }
            | Outcome::BrushSize { id, .. } => id,
            Outcome::DoubleClick(id) | Outcome::DragCancel(id) => id,
            Outcome::None | Outcome::Pressed(_) => return,
        };
        if let Some(action) = frame::action(id) {
            if matches!(outcome, Outcome::Click { .. }) {
                self.run(action, anchor);
            }
            return;
        }
        let Some(kind) = PanelKind::from_owner(id.owner) else {
            return;
        };
        if kind.settles_right_scroll() {
            self.ui.borrow_mut().settle_scroll(GROUP_RIGHT);
        }
        if id.index == HEADER_INDEX {
            if let Outcome::Click { ctrl, .. } = outcome {
                {
                    let mut ui = self.ui.borrow_mut();
                    if ctrl {
                        ui.only(kind);
                        ui.show_section(kind, true);
                    } else {
                        ui.toggle(kind);
                    }
                }
                self.window.invalidate();
                self.schedule_refresh();
                self.store_closed_sections();
            }
            return;
        }
        self.run_panel(kind, outcome, item);
    }

    /// A column glides without a panel being read; every other scroll moves at once and reads the panels again.
    fn wheel_scroll(&self, group: GroupId, delta: f64) {
        let (changed, gliding) = {
            let mut ui = self.ui.borrow_mut();
            let changed = ui.glide_by(group, delta, self.now_ms());
            (changed, ui.is_gliding(group))
        };
        if gliding {
            // The frame that draws it moves it (`draw_underlay`).
            self.window.invalidate();
        } else if changed {
            self.window.invalidate();
            self.schedule_refresh();
        }
    }

    fn now_ms(&self) -> f64 {
        self.epoch.elapsed().as_secs_f64() * 1000.0
    }

    fn column_gliding(&self) -> bool {
        let ui = self.ui.borrow();
        ui.is_gliding(GROUP_LEFT) || ui.is_gliding(GROUP_RIGHT)
    }

    /// A progress bar without a share is on screen and may move.
    fn bar_moves(&self) -> bool {
        // Minimised: nothing is composed again, so the last scene may show a bar that is gone.
        let client = self.window.client_size_dip();
        client.width > 0.0
            && client.height > 0.0
            && !self.chrome.get().settings.save_cpu_and_ram
            && self
                .composed
                .borrow()
                .as_ref()
                .is_some_and(|(_, on_screen)| has_unknown_progress(&on_screen.scene))
    }

    /// A clock tick for the progress bar; false when none moves any more. Reads no view model.
    fn progress_frame(&self) -> bool {
        let bar = self.bar_moves();
        let now = self.now_ms();
        if bar && now - self.bar_drawn.get() >= PROGRESS_FRAME_MS {
            self.bar_drawn.set(now);
            self.window.invalidate();
        }
        bar
    }

    fn store_closed_sections(&self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        let closed = self.ui.borrow().closed();
        inner.update_view_model(|vm| vm.set_closed_sections(closed));
    }

    /// Ctrl+wheel: only the grid has a size to change.
    fn resize(&self, group: GroupId, outcome: Outcome) {
        if group == GROUP_GRID {
            self.run_panel(PanelKind::Grid, outcome, None);
        }
    }

    fn run_panel(&self, kind: PanelKind, outcome: Outcome, item: Option<RectD>) {
        let action = self
            .cache
            .borrow()
            .get(kind)
            .and_then(|snapshot| panels::action(&outcome, item, snapshot));
        let (Some(action), Some(inner)) = (action, self.inner.upgrade()) else {
            return;
        };
        // Scrolling and zooming belong to the window: the same path as the mouse and the keys.
        match &action {
            PanelAction::Navigator(navigator::Action::Scroll(to)) => inner.viewport().scroll_to(to.x, to.y),
            PanelAction::ToolZoom(tool_zoom::Action(command)) => {
                inner.with_feature::<MainWindowInputFeature, _>(|feature| feature.input().input().execute(*command));
                // A zoom that leaves the layout as it is (a small photo) still changes which button is marked.
                self.schedule_refresh();
            }
            PanelAction::Grid(grid::Action::Show { .. } | grid::Action::Select { .. }) => {
                inner.update_view_model(|vm| panels::apply(vm, &action));
                self.keep_grid_scroll(&inner);
            }
            PanelAction::Filmstrip(filmstrip::Action::Menu { path, folder })
            | PanelAction::Grid(grid::Action::Menu { path, folder }) => {
                inner.update_view_model(|vm| panels::apply(vm, &action));
                if matches!(action, PanelAction::Grid(_)) {
                    self.keep_grid_scroll(&inner);
                }
                *self.pending_menu.borrow_mut() = Some((path.clone(), *folder));
                self.open_pending_menu();
            }
            PanelAction::Curve(_) => {
                inner.update_view_model(|vm| panels::apply(vm, &action));
                curve::keep_scroll(&mut self.ui.borrow_mut());
            }
            PanelAction::Develop(pressed)
            | PanelAction::ColourMix(pressed)
            | PanelAction::Sharpness(pressed)
            | PanelAction::Lens(pressed)
            | PanelAction::Geometry(pressed) => {
                inner.update_view_model(|vm| panels::apply(vm, &action));
                if let Ok(view_model) = inner.view_model().try_borrow() {
                    develop::keep_scroll(&mut self.ui.borrow_mut(), &view_model, pressed);
                }
            }
            PanelAction::Effects(pressed) => {
                inner.update_view_model(|vm| panels::apply(vm, &action));
                if let Ok(view_model) = inner.view_model().try_borrow() {
                    effects::keep_scroll(&mut self.ui.borrow_mut(), &view_model, pressed);
                }
            }
            PanelAction::Grading(_) | PanelAction::Perspective(_) | PanelAction::Calibration(_) => {
                inner.update_view_model(|vm| panels::apply(vm, &action));
                if let Ok(view_model) = inner.view_model().try_borrow() {
                    look_rows::keep_scroll(&mut self.ui.borrow_mut(), &view_model);
                }
            }
            PanelAction::ToolStrip(pressed) => {
                let tool = pressed.tool;
                let section = tool_strip::section(tool);
                let folded = section.filter(|&kind| self.ui.borrow().is_collapsed(kind));
                if let Some(kind) = folded {
                    self.ui.borrow_mut().toggle(kind);
                }
                inner.update_view_model(|vm| panels::apply(vm, &action));
                // Now, not posted: the column can only go to a section that was read. Noise makes no change at all.
                self.need.borrow_mut().request_full();
                self.refresh();
                let show = inner.view_model().try_borrow().is_ok_and(|view_model| {
                    tool_strip::open_tool(&view_model) == Some(tool)
                        || tool == tool_strip::Tool::Noise
                        || (tool == tool_strip::Tool::Masks && view_model.masks().is_empty())
                });
                if let Some(kind) = section.filter(|_| show) {
                    self.ui.borrow_mut().show_section(kind, true);
                }
                if folded.is_some() {
                    self.store_closed_sections();
                }
                self.window.invalidate();
            }
            PanelAction::Retouch(retouch::Action {
                command: retouch::Command::Portrait(_),
                ..
            }) => {
                inner.update_view_model(|vm| panels::apply(vm, &action));
                self.open_masks_section(&inner);
            }
            _ => inner.update_view_model(|vm| panels::apply(vm, &action)),
        }
        // A click inside a section never moves that section under the pointer.
        if kind != PanelKind::ToolStrip
            && let Ok(view_model) = inner.view_model().try_borrow()
        {
            self.tool_followed.set(tool_strip::open_tool(&view_model));
        }
    }

    /// The sliders of a portrait brush are in the Masks section: a closed one opens, and the column does not scroll.
    fn open_masks_section(&self, inner: &MainWindowInner) {
        let masking = inner
            .view_model()
            .try_borrow()
            .is_ok_and(|view_model| tool_strip::open_tool(&view_model) == Some(tool_strip::Tool::Masks));
        if !masking || !self.ui.borrow().is_collapsed(PanelKind::Masks) {
            return;
        }
        self.ui.borrow_mut().toggle(PanelKind::Masks);
        self.window.invalidate();
        self.schedule_refresh();
        self.store_closed_sections();
    }

    /// The place of the grid as the view model has it now; `None` outside the Grid view.
    fn grid_place(&self, view_model: &MainViewModel) -> Option<RectD> {
        let chrome = view_model.workspace_chrome();
        let shown = chrome.settings.layout == LayoutChoice::Workspace && chrome.view == WorkspaceView::Grid;
        shown.then(|| {
            let layout = compute(self.window.client_size_dip(), self.window.dpi_scale(), &chrome);
            grid_area(&layout, filter_bar::is_open(view_model))
        })
    }

    /// A selection made with the pointer does not scroll: a partly visible cell must stay under the second click of a
    /// double click.
    fn keep_grid_scroll(&self, inner: &MainWindowInner) {
        let Ok(view_model) = inner.view_model().try_borrow() else {
            return;
        };
        if let Some(area) = self.grid_place(&view_model) {
            self.grid_followed.set(Some(grid::followed(&view_model, area)));
        }
    }

    /// How many photos `key` moves the selection; `None` outside the Grid view.
    pub(crate) fn grid_step(&self, key: GridKey) -> Option<i32> {
        let inner = self.inner.upgrade()?;
        let view_model = inner.view_model().try_borrow().ok()?;
        let area = self.grid_place(&view_model)?;
        let current = usize::try_from(view_model.catalog().current_index()).ok()?;
        let cell = view_model.workspace_chrome().settings.cell_dip;
        Some(grid::geometry(area, view_model.catalog().count(), cell).step(current, key))
    }

    /// The selected cell is on screen; true outside the Grid view. While the view model is busy the answer is no, so
    /// that no file action runs on a photo that may not be seen.
    pub(crate) fn grid_selection_visible(&self) -> bool {
        let Some(inner) = self.inner.upgrade() else {
            return true;
        };
        let Ok(view_model) = inner.view_model().try_borrow() else {
            return false;
        };
        let Some(area) = self.grid_place(&view_model) else {
            return true;
        };
        let Ok(current) = usize::try_from(view_model.catalog().current_index()) else {
            return true;
        };
        let cell = view_model.workspace_chrome().settings.cell_dip;
        let geometry = grid::geometry(area, view_model.catalog().count(), cell);
        let scroll = self.ui.borrow().scroll(GROUP_GRID).clamp(0.0, geometry.max_scroll());
        geometry.shows(current, scroll)
    }

    /// Scrolls the grid to the selected cell.
    pub(crate) fn reveal_grid_selection(&self) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        {
            let Ok(view_model) = inner.view_model().try_borrow() else {
                return;
            };
            let Some(area) = self.grid_place(&view_model) else {
                return;
            };
            let Ok(current) = usize::try_from(view_model.catalog().current_index()) else {
                return;
            };
            let cell = view_model.workspace_chrome().settings.cell_dip;
            let geometry = grid::geometry(area, view_model.catalog().count(), cell);
            self.ui
                .borrow_mut()
                .scroll_to(GROUP_GRID, geometry.content_height(), area.height, |scroll| {
                    geometry.reveal(current, scroll)
                });
        }
        self.window.invalidate();
        self.schedule_refresh();
    }

    fn post(&self, job: impl FnOnce(&WorkspaceFeature) + 'static) {
        let weak = self.weak_self.clone();
        self.poster.post(
            UiPriority::Normal,
            Box::new(move || {
                if let Some(feature) = weak.upgrade() {
                    job(&feature);
                }
            }),
        );
    }

    /// A frame while something is dragged: what arrived since the last one, if anything did.
    fn drag_frame(&self) {
        if let Some(moves) = self.drag.frame() {
            self.post(move |feature| feature.handle_moves(moves));
        }
    }

    /// The positions of one frame, and the panels they changed for the same frame.
    fn handle_moves(&self, moves: Vec<(Outcome, Option<RectD>)>) {
        step_then_refresh(
            || self.apply_moves(moves),
            || self.refresh_pending.get(),
            || self.refresh(),
        );
    }

    /// Several positions only of a painting brush, which makes one change of them.
    fn apply_moves(&self, moves: Vec<(Outcome, Option<RectD>)>) {
        if let [(outcome, item)] = moves[..] {
            self.handle(outcome, item, PointD::default());
            return;
        }
        // Any other input cancels a menu that still waits.
        self.pending_menu.borrow_mut().take();
        let all = self
            .cache
            .borrow()
            .get(PanelKind::MaskOverlay)
            .and_then(|snapshot| panels::frame_action(&moves, snapshot));
        if let (Some(action), Some(inner)) = (all, self.inner.upgrade()) {
            self.ui.borrow_mut().settle_scroll(GROUP_RIGHT);
            inner.update_view_model(|vm| panels::apply(vm, &action));
        }
    }

    /// A frame after thumbnails arrived.
    fn thumbnail_frame(&self) {
        if self.thumbs.frame().is_some() && !self.refresh_thumbnail_cells() {
            self.schedule_refresh();
        }
    }

    /// Reads the panels with thumbnail cells only, and asks the loader again so that stored edits are drawn into the new
    /// pictures. False when a full refresh is due instead: one that is asked for or running (the grid may not have
    /// followed its photo yet), another window size, or a busy view model.
    fn refresh_thumbnail_cells(&self) -> bool {
        let Some(inner) = self.inner.upgrade() else {
            return true;
        };
        let Some(info) = self.info.borrow().clone() else {
            return true;
        };
        let (client, scale) = (self.window.client_size_dip(), self.window.dpi_scale());
        if inner.is_disposed() || !self.need.borrow().is_idle() || self.refreshed_for.get() != (client, scale) {
            return false;
        }
        let shell = self.shell_snapshot(&info, &compute(client, scale, &info.chrome));
        let changed = {
            let Ok(view_model) = inner.view_model().try_borrow() else {
                return false;
            };
            self.cache.borrow_mut().refresh_thumbnails(&view_model, &shell)
        };
        self.want_thumbnails(&inner);
        if changed {
            self.window.invalidate();
        }
        true
    }

    /// Follows the view model: area, overlay and canvas. Does nothing and answers false when nothing the frame shows
    /// changed.
    fn sync(&self) -> bool {
        let Some(inner) = self.inner.upgrade() else {
            return false;
        };
        if inner.is_disposed() {
            return false;
        }
        let next = {
            // Busy with a modal command: its own change set follows.
            let Ok(view_model) = inner.view_model().try_borrow() else {
                return false;
            };
            view_model.workspace_frame_info()
        };
        if self.info.borrow().as_ref() == Some(&next) {
            return false;
        }
        let (client, scale) = (self.window.client_size_dip(), self.window.dpi_scale());
        let area = |chrome: &Chrome| {
            (chrome.settings.layout == LayoutChoice::Workspace).then(|| compute(client, scale, chrome).image_area)
        };
        let old = self.chrome.get();
        let moved = area(&old) != area(&next.chrome);
        let grid_shown =
            |chrome: &Chrome| chrome.settings.layout == LayoutChoice::Workspace && chrome.view == WorkspaceView::Grid;
        let hidden = grid_shown(&next.chrome);
        let hides = hidden != grid_shown(&old);
        if moved || hides {
            // While the old area still answers.
            if moved {
                self.input.cancel();
            }
            inner.image_area_changing();
        }
        let tool_opens = tool_open(&next) && !self.info.borrow().as_ref().is_some_and(tool_open);
        if hides || tool_opens {
            // A glide must not move a photo nobody sees, nor the one a tool is about to work on.
            inner.with_feature::<MainWindowInputFeature, _>(|feature| {
                feature.input().input().stop_kinetic();
            });
        }
        inner.set_photo_hidden(hidden);
        self.chrome.set(next.chrome);
        let workspace = next.chrome.settings.layout == LayoutChoice::Workspace;
        let switch_available = next.switch_available;
        let fullscreen = next.chrome.fullscreen;
        let cropping = next.cropping;
        *self.info.borrow_mut() = Some(next);
        // A pan must not be read against another frame.
        self.need.borrow_mut().request_full();

        if workspace != (old.settings.layout == LayoutChoice::Workspace) {
            let function: Option<ImageAreaFn> = workspace.then(|| {
                let chrome = Rc::clone(&self.chrome);
                Rc::new(move |client: SizeD, scale: f64| compute(client, scale, &chrome.get()).image_area)
                    as ImageAreaFn
            });
            inner.image_window().set_area(function);
            inner.set_canvas_override(workspace.then(|| WorkspacePalette::default().canvas));
        }
        inner.with_feature::<MainWindowOverlay, _>(|overlay| {
            let overlay = overlay.overlay();
            overlay.set_workspace(workspace);
            overlay.set_workspace_grid(hidden);
            overlay.set_toolbar_hot_zone_extra(if !workspace && switch_available && !fullscreen {
                SWITCH_WIDTH + SWITCH_GAP
            } else {
                0.0
            });
        });
        if !cropping {
            self.input.leave_crop();
        }
        if moved {
            inner.image_area_changed();
        } else {
            self.window.invalidate();
        }
        true
    }

    fn run(&self, action: FrameAction, anchor: PointD) {
        let Some(inner) = self.inner.upgrade() else {
            return;
        };
        match action {
            FrameAction::SwitchLayout => inner.update_view_model(MainViewModel::switch_layout),
            FrameAction::Module(module) => inner.update_view_model(|vm| vm.show_module(module)),
            FrameAction::View(view) => inner.update_view_model(|vm| vm.show_view(view)),
            FrameAction::Panel(panel) => inner.update_view_model(|vm| vm.toggle_panels(panel)),
            FrameAction::OpenFolder => {
                inner.with_feature::<MainWindowOverlay, _>(|o| o.overlay().invoke(OverlayButton::OpenFolder));
            }
            FrameAction::Settings => {
                inner.with_feature::<MainWindowOverlay, _>(|o| o.overlay().invoke(OverlayButton::Settings));
            }
            FrameAction::Tools => {
                inner.with_feature::<MainWindowOverlay, _>(|o| o.show_tools_menu_at_window_point(anchor));
            }
        }
    }
}

impl WorkspaceFeature {
    /// Keeps the pictures of the cells on screen uploaded. One call for all panels, since `retain` replaces the set and
    /// the filmstrip is drawn later than the grid.
    fn retain_thumbnails(&self) {
        let Some(cache) = self.inner.upgrade().and_then(|inner| inner.thumbnail_cache()) else {
            return;
        };
        let ids = {
            let panels = self.cache.borrow();
            let generation = panels.generation();
            let done = self.retained_for.borrow().as_ref().is_some_and(|(old, kept)| {
                *old == generation && kept.upgrade().is_some_and(|kept| Rc::ptr_eq(&kept, &cache))
            });
            if done {
                return;
            }
            *self.retained_for.borrow_mut() = Some((generation, Rc::downgrade(&cache)));
            let grid = match panels.get(PanelKind::Grid) {
                Some(PanelSnapshot::Grid(snapshot)) => snapshot.cells.as_slice(),
                _ => &[],
            };
            let film = match panels.get(PanelKind::Filmstrip) {
                Some(PanelSnapshot::Filmstrip(snapshot)) => snapshot.cells.as_slice(),
                _ => &[],
            };
            let faces = match panels.get(PanelKind::People) {
                Some(PanelSnapshot::People(snapshot)) => snapshot.cells.as_slice(),
                _ => &[],
            };
            let mut ids = thumbs::visible_pixel_ids(grid, film);
            ids.extend(thumbs::visible_pixel_ids(faces, &[]));
            ids
        };
        cache.retain(&ids);
    }

    /// The pictures of the cells of `panel`, within the uploads left in this frame.
    fn draw_thumbnails(
        &self,
        context: &mut dyn DrawContext,
        scene: &Scene,
        panel: PanelKind,
        cells: &[filmstrip::Cell],
    ) {
        let Some(cache) = self.inner.upgrade().and_then(|inner| inner.thumbnail_cache()) else {
            return;
        };
        let mut budget = self.uploads_left.get();
        let waiting = thumbs::paint(
            context,
            scene,
            panel.owner(),
            cells,
            cache.as_ref(),
            self.text.as_ref(),
            &mut budget,
        );
        self.uploads_left.set(budget);
        if waiting {
            // The rest is uploaded by the next frame.
            self.window.invalidate();
        }
    }
}

/// A tool works on the photo: the centre takes every press.
fn tool_open(info: &FrameInfo) -> bool {
    info.cropping || info.masking || info.picking || info.guiding
}

/// The part of `rect` inside `clip`; `None` when nothing of it is.
fn visible_part(rect: RectD, clip: Option<RectD>) -> Option<RectD> {
    let Some(clip) = clip else {
        return Some(rect);
    };
    let x = rect.x.max(clip.x);
    let y = rect.y.max(clip.y);
    let width = rect.right().min(clip.right()) - x;
    let height = rect.bottom().min(clip.bottom()) - y;
    (width > 0.0 && height > 0.0).then_some(RectD { x, y, width, height })
}

/// Some progress bar without a share shows inside its clip.
fn has_unknown_progress(scene: &Scene) -> bool {
    scene.items().any(|(item, clip)| {
        matches!(item.kind, ItemKind::Progress { fraction: None }) && visible_part(item.rect, clip).is_some()
    })
}

/// The hover texts of the items on screen. Of the thumbnails only the `hovered` one has its file name: a grid of them
/// would register hundreds of tools at every scroll step.
fn tooltips(
    on_screen: &OnScreen,
    info: &FrameInfo,
    hovered: Option<WidgetId>,
    keys: &[(WidgetId, String)],
) -> Vec<OverlayTooltip> {
    on_screen
        .scene
        .items()
        .filter_map(|(item, clip)| {
            // First, because a long list of folders is mostly scrolled away.
            let bounds = visible_part(item.rect, clip)?;
            let file_name = match &item.kind {
                ItemKind::Thumbnail { .. } if hovered != Some(item.id) => return None,
                // A People tile has its own text.
                ItemKind::Thumbnail { path, .. } => {
                    (item.id.owner != PanelKind::People.owner()).then(|| get_file_name(path).to_owned())
                }
                _ => None,
            };
            let text = file_name
                // Rust-only: the frame items that name their key.
                .or_else(|| keys.iter().find(|(id, _)| *id == item.id).map(|(_, text)| text.clone()))
                .or_else(|| frame::tooltip(item.id, info))
                .or_else(|| {
                    let key = match frame::action(item.id)? {
                        FrameAction::OpenFolder => MAIN_TOOLBAR_OPEN_FOLDER_TOOL_TIP,
                        FrameAction::Settings => MAIN_TOOLBAR_SETTINGS_TOOL_TIP,
                        FrameAction::Tools => MAIN_TOOLBAR_TOOLS_TOOL_TIP,
                        _ => return None,
                    };
                    Some(Localizer::current().get(key))
                })
                .or_else(|| on_screen.tips.get(&item.id).cloned())?;
            Some(OverlayTooltip {
                id: format!("workspace.{}.{}", item.id.owner, item.id.index),
                bounds,
                text,
            })
        })
        .collect()
}

impl WorkspaceHost for WorkspaceFeature {
    fn scene(&self) -> Rc<Scene> {
        // Borrowed, not cloned: every mouse move comes here. Only `sync` writes, and nothing below reaches it.
        let info = self.info.borrow();
        let Some(info) = info.as_ref() else {
            return Rc::default();
        };
        let classic = info.chrome.settings.layout == LayoutChoice::Classic;
        // A faded-out toolbar takes its switch button with it.
        let toolbar = classic
            .then(|| self.toolbar())
            .flatten()
            .filter(|toolbar| toolbar.clickable);
        self.composed(info, toolbar).scene
    }

    fn image_area(&self) -> Option<RectD> {
        let chrome = self.chrome.get();
        (chrome.settings.layout == LayoutChoice::Workspace)
            .then(|| compute(self.window.client_size_dip(), self.window.dpi_scale(), &chrome).image_area)
    }

    fn owns_centre(&self) -> bool {
        let chrome = self.chrome.get();
        let tool = self.info.borrow().as_ref().is_some_and(tool_open);
        chrome.settings.layout == LayoutChoice::Workspace && (chrome.view == WorkspaceView::Grid || tool)
    }

    fn stop_glide(&self) {
        self.pending_menu.borrow_mut().take();
        if let Some(inner) = self.inner.upgrade() {
            inner.with_feature::<MainWindowInputFeature, _>(|feature| {
                feature.input().input().pointer_press_tunnel();
            });
        }
    }

    fn outcome(&self, outcome: Outcome, item: Option<RectD>, anchor: PointD) {
        if let Outcome::Drag { id, .. } = outcome {
            // Moves arrive faster than frames: one change per frame, of a brush one with all of them.
            self.drag.hold((outcome, item), self.scene().paints(id));
            return;
        }
        // The last move comes before whatever ends the drag: posted jobs keep their order.
        if let Some(moves) = self.drag.flush() {
            self.post(move |feature| feature.handle_moves(moves));
        }
        self.post(move |feature| feature.handle(outcome, item, anchor));
    }

    fn press_began(&self) {
        if self.column_gliding() {
            self.ui.borrow_mut().stop_glides();
            // The tooltips were left alone during the glide: the next frame builds them.
            self.window.invalidate();
        }
    }

    fn hover_changed(&self) {
        self.window.invalidate();
    }

    fn relay_mouse(&self, message: u32, wparam: Wparam, lparam: Lparam) {
        self.tooltips.relay_mouse(message, wparam, lparam);
    }

    fn foreign_loop_entered(&self) {
        // No frame may tick until the loop ends.
        let moved = self.ui.borrow_mut().finish_glides();
        self.ticker.stop();
        if moved {
            self.window.invalidate();
        }
        // The waiting thumbnails would get no tick: a posted refresh still runs in such a loop.
        if self.thumbs.flush().is_some() {
            self.schedule_refresh();
        }
    }
}

impl MainWindowFeature for WorkspaceFeature {
    fn name(&self) -> &'static str {
        "workspace"
    }

    fn dispose(&self) {
        let handler = Rc::clone(&self.input) as Rc<dyn WindowMessageHandler>;
        self.window.remove_message_handler(&handler);
        if let Some(id) = self.layout_subscription.take()
            && let Some(inner) = self.inner.upgrade()
        {
            inner.viewport().unsubscribe_layout_updated(id);
        }
        // Leaves the frame clock.
        let _ = self.drag.flush();
        let _ = self.thumbs.flush();
        self.ui.borrow_mut().finish_glides();
        self.ticker.stop();
        self.tooltips_for.borrow_mut().take();
        self.tooltips.dispose();
    }

    /// The grid lies under the overlay, so that the status line and the centre message stay on top of it.
    fn draw_underlay(&self, context: &mut dyn DrawContext) {
        // A column moves only in the frame that draws it, so that a press meets what is on screen. The window has
        // cleared its request by now: this one asks for the next tick.
        let gliding = self.ui.borrow_mut().advance(self.now_ms());
        if gliding {
            self.window.invalidate();
        }
        self.uploads_left.set(thumbs::MAX_UPLOADS_PER_FRAME);
        // Before the return below: the filmstrip of the other views has pictures too.
        self.retain_thumbnails();
        let Some(info) = self.info.borrow().clone() else {
            return;
        };
        if info.chrome.settings.layout != LayoutChoice::Workspace || info.chrome.view != WorkspaceView::Grid {
            return;
        }
        let on_screen = self.composed(&info, None);
        paint_grid(
            context,
            &on_screen.scene,
            self.input.hovered(),
            self.input.pressed(),
            self.text.as_ref(),
        );
        if let Some(PanelSnapshot::Grid(snapshot)) = self.cache.borrow().get(PanelKind::Grid) {
            self.draw_thumbnails(context, &on_screen.scene, PanelKind::Grid, &snapshot.cells);
        }
    }

    fn draw_overlay(&self, context: &mut dyn DrawContext) {
        let Some(info) = self.info.borrow().clone() else {
            return;
        };
        let classic = info.chrome.settings.layout == LayoutChoice::Classic;
        let toolbar = classic.then(|| self.toolbar()).flatten();
        if !classic && self.refreshed_for.get() != (self.window.client_size_dip(), self.window.dpi_scale()) {
            self.schedule_refresh();
        }
        let on_screen = self.composed(&info, toolbar);
        let scale = self.window.dpi_scale();
        let layout = (!classic).then(|| compute(self.window.client_size_dip(), scale, &info.chrome));
        // The Classic button fades with the toolbar.
        let opacity = if classic {
            toolbar.map_or(0.0, |toolbar| toolbar.opacity)
        } else {
            1.0
        };
        if opacity > 0.0 {
            context.push_opacity(opacity);
            let phase = if info.chrome.settings.save_cpu_and_ram {
                PROGRESS_STILL_PHASE
            } else {
                self.now_ms() % PROGRESS_PERIOD_MS / PROGRESS_PERIOD_MS
            };
            paint(
                context,
                layout.as_ref(),
                &on_screen.scene,
                self.input.hovered(),
                self.input.pressed(),
                self.text.as_ref(),
                phase,
            );
            paint_marks(context, &on_screen.marks);
            if !classic && let Some((pixels, cache)) = self.inner.upgrade().and_then(|inner| inner.shown_picture()) {
                paint_navigator(context, &on_screen.scene, cache.as_ref(), &pixels);
            }
            if let Some(layout) = layout.as_ref()
                && let Some(PanelSnapshot::Crop(crop::Snapshot { grid: Some(photo), .. })) =
                    self.cache.borrow().get(PanelKind::Crop)
            {
                paint_straighten_grid(context, layout.image_area, *photo);
            }
            if info.cropping
                && let Some(layout) = layout.as_ref()
                && let Some(PanelSnapshot::Crop(crop::Snapshot { frame: Some(frame), .. })) =
                    self.cache.borrow().get(PanelKind::Crop)
            {
                paint_crop(context, layout.image_area, frame);
            }
            if info.masking
                && let Some(layout) = layout.as_ref()
                && let Some(PanelSnapshot::MaskOverlay(mask_overlay::Snapshot { frame: Some(frame) })) =
                    self.cache.borrow().get(PanelKind::MaskOverlay)
            {
                let uploads = self.inner.upgrade().and_then(|inner| inner.thumbnail_cache());
                let uploads = uploads.as_deref().map(|cache| cache as &dyn ThumbnailUploads);
                paint_mask(context, layout.image_area, frame, uploads, self.input.brush_pointer());
            }
            if info.guiding
                && let Some(layout) = layout.as_ref()
                && let Some(PanelSnapshot::UprightGuides(upright_guides::Snapshot { frame: Some(frame), .. })) =
                    self.cache.borrow().get(PanelKind::UprightGuides)
            {
                paint_guides(context, layout.image_area, frame);
            }
            if let Some(PanelSnapshot::People(snapshot)) = self.cache.borrow().get(PanelKind::People) {
                self.draw_thumbnails(context, &on_screen.scene, PanelKind::People, &snapshot.cells);
                self.note_missing_faces(&on_screen.scene, snapshot);
            }
            if let Some(PanelSnapshot::Filmstrip(snapshot)) = self.cache.borrow().get(PanelKind::Filmstrip) {
                self.draw_thumbnails(context, &on_screen.scene, PanelKind::Filmstrip, &snapshot.cells);
            }
            // Pushed above; a failure would only surface at `EndDraw`, which reports it.
            let _ = context.pop_opacity();
        }
        if self.bar_moves() {
            self.ticker.start();
        }
        // Not rebuilt at every step of a glide: the frame that ends it does.
        if self.column_gliding() {
            return;
        }
        let live = !classic || toolbar.is_some_and(|toolbar| toolbar.clickable);
        let key = TooltipKey::new(&on_screen.scene, self.input.hovered(), live, scale);
        let unchanged = self.tooltips_for.borrow().as_ref().is_some_and(|old| old.matches(&key));
        if !unchanged {
            let regions = if live {
                let mut keys = Vec::new();
                if let Some(inner) = self.inner.upgrade()
                    && let Ok(view_model) = inner.view_model().try_borrow()
                {
                    keys = view_model.frame_key_tips();
                }
                tooltips(&on_screen, &info, key.hovered, &keys)
            } else {
                Vec::new()
            };
            *self.tooltips_for.borrow_mut() = Some(key);
            self.tooltips.sync(&regions, scale);
        }
    }

    fn on_changes(&self, changes: &ChangeSet) {
        let was_workspace = self.chrome.get().settings.layout == LayoutChoice::Workspace;
        // Full screen arrives as a viewer change and edit mode as a main one, so every change set is looked at.
        let frame_changed = self.sync();
        let missed = self.refresh_missed.take();
        // Once more after leaving the workspace, so that its panels drop what they hold.
        let workspace = self.chrome.get().settings.layout == LayoutChoice::Workspace;
        if changes.is_only_thumbnails() && !frame_changed && !missed && workspace && !self.input.in_foreign_loop() {
            // A screenful arrives one by one: one refresh per frame.
            self.thumbs.push(());
            return;
        }
        if (frame_changed || missed || !changes.is_empty()) && (workspace || was_workspace) {
            self.schedule_refresh();
        }
    }

    fn on_image_area_changed(&self) {
        self.schedule_refresh();
    }

    fn draws_in_window_space(&self) -> bool {
        true
    }

    fn as_any(&self) -> &dyn Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use pr_app::workspace::scene::SceneItem;

    use super::*;

    fn info() -> FrameInfo {
        FrameInfo {
            chrome: Chrome {
                settings: WorkspaceSettings::default(),
                module: WorkspaceModule::Library,
                view: WorkspaceView::Loupe,
                fullscreen: false,
                wanted_side: None,
            },
            switch_available: true,
            has_images: true,
            develop_available: false,
            cropping: false,
            masking: false,
            picking: false,
            guiding: false,
            edit_param: None,
            edit_photo: None,
            value_unnamed: false,
            language: "en".to_owned(),
        }
    }

    #[test]
    fn every_tool_over_the_photo_takes_the_centre() {
        assert!(!tool_open(&info()));
        for open in [
            FrameInfo {
                cropping: true,
                ..info()
            },
            FrameInfo {
                masking: true,
                ..info()
            },
            FrameInfo {
                picking: true,
                ..info()
            },
            FrameInfo {
                guiding: true,
                ..info()
            },
        ] {
            assert!(tool_open(&open), "{open:?}");
        }
    }

    #[test]
    fn a_composed_scene_is_reused_only_while_every_input_is_the_same() {
        let (info, mut other) = (info(), info());
        other.language = "vi".to_owned();
        let now = ComposeInputs {
            client: SizeD {
                width: 800.0,
                height: 600.0,
            },
            scale: 1.0,
            info: &info,
            toolbar: None,
            generation: 3,
            ui: 4,
        };
        let key = ComposeKey::new(now);

        assert!(key.matches(now));
        let changed = [
            ComposeInputs {
                client: SizeD {
                    width: 801.0,
                    height: 600.0,
                },
                ..now
            },
            ComposeInputs { scale: 1.5, ..now },
            ComposeInputs { info: &other, ..now },
            ComposeInputs {
                toolbar: Some(RectD::default()),
                ..now
            },
            ComposeInputs { generation: 4, ..now },
            ComposeInputs { ui: 5, ..now },
        ];
        for (field, inputs) in changed.into_iter().enumerate() {
            assert!(!key.matches(inputs), "field {field}");
        }
    }

    #[test]
    fn the_tooltips_are_rebuilt_when_what_they_show_can_differ() {
        let thumbnail = WidgetId { owner: 1, index: 0 };
        let label = WidgetId { owner: 1, index: 1 };
        let mut scene = Scene::default();
        scene.push(SceneItem {
            id: thumbnail,
            rect: RectD::default(),
            kind: ItemKind::Thumbnail {
                path: String::new(),
                selected: false,
                current: false,
                marked: false,
            },
            enabled: true,
        });
        scene.push(SceneItem {
            id: label,
            rect: RectD::default(),
            kind: ItemKind::Label { text: String::new() },
            enabled: true,
        });
        let scene = Rc::new(scene);
        let key = TooltipKey::new(&scene, None, true, 1.0);

        assert!(key.matches(&TooltipKey::new(&scene, None, true, 1.0)));
        // Only a hovered thumbnail has an entry of its own.
        assert!(key.matches(&TooltipKey::new(&scene, Some(label), true, 1.0)));
        assert!(!key.matches(&TooltipKey::new(&scene, Some(thumbnail), true, 1.0)));
        assert!(!key.matches(&TooltipKey::new(&scene, None, false, 1.0)));
        assert!(!key.matches(&TooltipKey::new(&scene, None, true, 1.5)));
        let same_content = Rc::new(Scene::clone(&scene));
        assert!(!key.matches(&TooltipKey::new(&same_content, None, true, 1.0)));
    }
}
