//! The second window as a feature of the main window: it follows `MainViewModel::second_screen_view`. Windows are made,
//! moved and destroyed only by posted jobs, never inside the message or the view-model change that asked for it.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::fmt;
use std::mem::discriminant;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use pr_app::coordinators::proof::{ColourTables, ColourWindow};
use pr_app::input::mouse_gestures::{WheelGestureInterpreter, WheelOutcomeKind};
use pr_app::input::primitives::{PointD, SizeD};
use pr_app::services::render::text::TextRenderer;
use pr_app::viewmodels::main::{ChangeSet, MainViewModel, SecondScreenContent, SecondScreenView, second_grid_hit};
use pr_app::windowing::monitor_layout::ScreenRect;
use pr_app::windowing::second_screen::{MonitorDesc, Placement, next_monitor, plan};
use pr_app::workspace::panels::grid;
use pr_core::abstractions::{UiDispatcher, UiPriority};
use pr_core::settings::second_screen::{SecondScreenMode, SecondScreenSettings};
use pr_imaging::decode_types::{DecodeBox, PlatformImage};
use pr_imaging::pixels::PixelBuffer;

use super::monitors::{MonitorSource, index_of, saved_monitor};
use super::window::{SecondWindow, SecondWindowDeps, SecondWindowEvents};
use super::{MainPictureSnapshot, SecondFrame, SecondFrameContent};
use crate::host::contracts::ShellWindowApi;
use crate::host::main_window::MainWindow;
use crate::host::main_window::core::{
    LocalPoster, MainWindowError, MainWindowFeature, MainWindowId, MainWindowInner, UiLocalPoster, with_window,
};
use crate::host::ui_dispatcher::Win32UiDispatcher;
use crate::render::device::RenderFault;
use crate::render::image_cache::policy::{StripeScheduler, StripeToken};
use crate::shell_input::main_window::MainWindowInputFeature;
use crate::shell_input::native::cursor_screen_pixel;
use crate::shell_menus::controller::PopupMenuHost;
use crate::shell_menus::popup_host::NativePopupMenuHost;
use crate::shell_viewing::video_feature::pixel_buffer;
use crate::win32::dialog_native::user32::is_window_enabled;

/// What the application gives the second window.
pub struct SecondScreenDeps {
    pub text: Rc<dyn TextRenderer>,
    pub title: String,
    /// The status text when the window cannot be opened.
    pub failed_text: String,
    /// The status text when the monitor of the window is not connected.
    pub monitor_gone_text: String,
    pub monitors: Rc<dyn MonitorSource>,
}

impl fmt::Debug for SecondScreenDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecondScreenDeps").finish_non_exhaustive()
    }
}

/// Where the second window is in its life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    #[default]
    Closed,
    CreatePosted,
    Creating,
    Open,
    DestroyPosted,
}

/// What a change of the view model asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Nothing,
    PostCreate,
    PostDestroy,
    Refresh,
}

/// The life of the second window, without the window.
#[derive(Debug, Default)]
pub struct Lifecycle {
    phase: Phase,
    /// The last creation failed; not tried again until the window was not wanted once.
    failed: bool,
    /// The application closes: nothing opens any more.
    exiting: bool,
}

impl Lifecycle {
    pub fn phase(&self) -> Phase {
        self.phase
    }

    /// `released`: the main window has shown its first picture, or has none to show.
    pub fn reconcile(&mut self, wanted: bool, released: bool) -> Step {
        if self.exiting {
            return Step::Nothing;
        }
        if !wanted {
            self.failed = false;
        }
        match (self.phase, wanted) {
            (Phase::Closed, true) if released && !self.failed => {
                self.phase = Phase::CreatePosted;
                Step::PostCreate
            }
            (Phase::Open, true) => Step::Refresh,
            (Phase::Open, false) => {
                self.phase = Phase::DestroyPosted;
                Step::PostDestroy
            }
            _ => Step::Nothing,
        }
    }

    /// The posted creation runs; false when there is nothing to create any more.
    pub fn begin_create(&mut self, wanted: bool) -> bool {
        if self.phase != Phase::CreatePosted {
            return false;
        }
        let go = wanted && !self.exiting;
        self.phase = if go { Phase::Creating } else { Phase::Closed };
        go
    }

    /// The posted creation could not read the settings; a later change asks again.
    pub fn abandon(&mut self) {
        if self.phase == Phase::CreatePosted {
            self.phase = Phase::Closed;
        }
    }

    /// The window exists now; false when it has to be torn down again (closed meanwhile).
    pub fn created(&mut self, wanted: bool) -> bool {
        if self.phase != Phase::Creating {
            return false;
        }
        let keep = wanted && !self.exiting;
        self.phase = if keep { Phase::Open } else { Phase::Closed };
        keep
    }

    pub fn failed(&mut self) {
        self.phase = Phase::Closed;
        self.failed = true;
    }

    /// The posted destruction runs; false when the window is wanted again and stays.
    pub fn destroy_due(&mut self, wanted: bool) -> bool {
        if self.phase != Phase::DestroyPosted {
            return false;
        }
        self.phase = if wanted { Phase::Open } else { Phase::Closed };
        !wanted
    }

    /// The application closes. The stored "open" is not touched.
    pub fn exit(&mut self) {
        self.exiting = true;
        self.phase = Phase::Closed;
    }
}

/// Input of the second window acts only while the main window takes input (no modal dialog) and no command runs.
pub const fn input_allowed(main_enabled: bool, view_model_free: bool) -> bool {
    main_enabled && view_model_free
}

/// Whether the grid is laid out again after a change. Never for a change set with nothing in it, unless a layout was
/// missed: laying it out asks the loader again, and after a failed thumbnail load that would run without end.
fn grid_due(changed: bool, missed: bool, grid_shown: bool) -> bool {
    (changed || missed) && grid_shown
}

/// The scale (device pixels per source pixel) at which the whole photo fills a client of `client` pixels; 0 when unknown.
pub fn fit_zoom_in(source: (i32, i32), client: (i32, i32)) -> f64 {
    if source.0 <= 0 || source.1 <= 0 || client.0 <= 0 || client.1 <= 0 {
        return 0.0;
    }
    (f64::from(client.0) / f64::from(source.0)).min(f64::from(client.1) / f64::from(source.1))
}

/// Whether the window needs sharper photos than before.
pub fn box_grew(before: Option<DecodeBox>, after: Option<DecodeBox>) -> bool {
    match (before, after) {
        (_, None) => false,
        (None, Some(_)) => true,
        (Some(before), Some(after)) => after.width > before.width || after.height > before.height,
    }
}

fn pixels(image: &PlatformImage) -> Option<Arc<PixelBuffer>> {
    image.as_pixels().cloned()
}

/// What the frame shows, and the locked photo the painter's picture has to be.
fn scene_content(content: &SecondScreenContent) -> (SecondFrameContent, Option<Arc<PixelBuffer>>) {
    match content {
        SecondScreenContent::Empty(text) => (SecondFrameContent::Empty(text.clone()), None),
        SecondScreenContent::Follow => (SecondFrameContent::Follow, None),
        SecondScreenContent::Locked { image, .. } => (SecondFrameContent::Locked, pixels(image)),
        SecondScreenContent::Pair { locked, .. } => (SecondFrameContent::Pair { locked: pixels(locked) }, None),
        SecondScreenContent::MainCells => (SecondFrameContent::MainCells, None),
        SecondScreenContent::Grid => (SecondFrameContent::Grid, None),
    }
}

fn same_content(a: &SecondFrameContent, b: &SecondFrameContent) -> bool {
    match (a, b) {
        (SecondFrameContent::Empty(a), SecondFrameContent::Empty(b)) => a == b,
        (SecondFrameContent::Pair { locked: a }, SecondFrameContent::Pair { locked: b }) => {
            a.as_ref().map(|buffer| buffer.id()) == b.as_ref().map(|buffer| buffer.id())
        }
        _ => discriminant(a) == discriminant(b),
    }
}

/// The part of a frame that comes from the view model, kept so that a frame can be drawn while it is busy.
struct Scene {
    content: SecondFrameContent,
    caption: Option<String>,
    follow_zoom: bool,
}

impl Default for Scene {
    fn default() -> Self {
        Self {
            content: SecondFrameContent::Empty(String::new()),
            caption: None,
            follow_zoom: false,
        }
    }
}

/// The stripe jobs of one second window; `generation` keeps a job of an earlier window away from the next one.
struct SecondStripes {
    dispatcher: Win32UiDispatcher,
    main: MainWindowId,
    generation: u64,
}

impl StripeScheduler for SecondStripes {
    fn schedule_stripe(&self, token: StripeToken) {
        let (main, generation) = (self.main, self.generation);
        self.dispatcher.post_with_priority(
            Box::new(move || {
                with_window(main, |main| {
                    main.with_feature::<SecondScreenFeature, _>(|second| second.run_stripe(generation, token))
                });
            }),
            UiPriority::Background,
        );
    }
}

/// The feature the main window holds, name `"second-screen"`.
pub struct SecondScreenFeature {
    main: Weak<MainWindowInner>,
    weak_self: Weak<SecondScreenFeature>,
    poster: UiLocalPoster,
    deps: SecondScreenDeps,
    lifecycle: RefCell<Lifecycle>,
    window: RefCell<Option<Rc<SecondWindow>>>,
    generation: Cell<u64>,
    released: Cell<bool>,
    scene: RefCell<Scene>,
    /// The id of the locked photo the painter holds instead of the main window's picture.
    locked_id: Cell<Option<i64>>,
    /// The sequence number of the video frame the painter has; `None` while it has a photo.
    video_shown: Cell<Option<u64>>,
    /// Pictures the hub reported, not yet given to the painter.
    pictures: RefCell<VecDeque<(Option<Arc<PixelBuffer>>, bool)>>,
    snapshot: Cell<Option<MainPictureSnapshot>>,
    wheel_notches: RefCell<WheelGestureInterpreter>,
    decode_box: Cell<Option<DecodeBox>>,
    /// The window is in Grid mode.
    grid_mode: Cell<bool>,
    /// The cells of the grid as the view model last gave them, and those of the last frame, which a press is for.
    grid: RefCell<Rc<grid::Snapshot>>,
    painted_grid: RefCell<Rc<grid::Snapshot>>,
    grid_posted: Cell<bool>,
    /// The view model was busy when the grid was to be laid out.
    grid_missed: Cell<bool>,
    /// The colour tables the window has.
    colour: RefCell<ColourTables>,
    /// The monitor the tables were last asked for.
    colour_monitor: Cell<Option<ScreenRect>>,
    /// The last press of the left button was on a cell: a double click there is not one of the window.
    pressed_cell: Cell<bool>,
    fell_back: Cell<bool>,
    /// The monitors changed while the window was minimised.
    replan_due: Cell<bool>,
    hub_subscription: Cell<Option<u64>>,
    layout_subscription: Cell<Option<u64>>,
}

impl fmt::Debug for SecondScreenFeature {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SecondScreenFeature")
            .field("phase", &self.lifecycle.borrow().phase())
            .finish_non_exhaustive()
    }
}

/// Adds the second screen to `main`. Nothing shows until the view model says the window is open.
pub fn register(main: &MainWindow, deps: SecondScreenDeps) {
    let inner = main.inner();
    let feature = Rc::new_cyclic(|weak| SecondScreenFeature {
        main: Rc::downgrade(inner),
        weak_self: weak.clone(),
        poster: inner.poster().clone(),
        deps,
        lifecycle: RefCell::new(Lifecycle::default()),
        window: RefCell::new(None),
        generation: Cell::new(0),
        released: Cell::new(main.first_image_presented()),
        scene: RefCell::new(Scene::default()),
        locked_id: Cell::new(None),
        video_shown: Cell::new(None),
        pictures: RefCell::new(VecDeque::new()),
        snapshot: Cell::new(None),
        wheel_notches: RefCell::new(WheelGestureInterpreter::new()),
        decode_box: Cell::new(None),
        grid_mode: Cell::new(false),
        grid: RefCell::default(),
        painted_grid: RefCell::default(),
        grid_posted: Cell::new(false),
        grid_missed: Cell::new(false),
        colour: RefCell::default(),
        colour_monitor: Cell::new(None),
        pressed_cell: Cell::new(false),
        fell_back: Cell::new(false),
        replan_due: Cell::new(false),
        hub_subscription: Cell::new(None),
        layout_subscription: Cell::new(None),
    });

    let weak = Rc::downgrade(&feature);
    let hub = inner
        .hub()
        .subscribe_image_changed(Rc::new(move |image, is_file_change| {
            if let Some(feature) = weak.upgrade() {
                feature.queue_picture(image, is_file_change);
            }
        }));
    feature.hub_subscription.set(Some(hub));
    let weak = Rc::downgrade(&feature);
    let layout = inner.subscribe_viewport_layout(Rc::new(move || {
        if let Some(feature) = weak.upgrade() {
            feature.on_main_layout();
        }
    }));
    feature.layout_subscription.set(Some(layout));
    let weak = Rc::downgrade(&feature);
    main.subscribe_first_image_presented(Box::new(move || {
        if let Some(feature) = weak.upgrade() {
            feature.released.set(true);
            // Inside the main window's frame: only post.
            feature.post(UiPriority::Background, SecondScreenFeature::reconcile);
        }
    }));
    main.add_feature(feature);
}

impl SecondScreenFeature {
    fn main(&self) -> Option<Rc<MainWindowInner>> {
        self.main.upgrade().filter(|main| !main.is_disposed())
    }

    fn window(&self) -> Option<Rc<SecondWindow>> {
        self.window.borrow().clone()
    }

    fn post(&self, priority: UiPriority, job: impl FnOnce(&SecondScreenFeature) + 'static) {
        let weak = self.weak_self.clone();
        self.poster.post(
            priority,
            Box::new(move || {
                if let Some(feature) = weak.upgrade() {
                    job(&feature);
                }
            }),
        );
    }

    /// The one gate of every input of the second window.
    fn gate(&self, main: &MainWindowInner) -> bool {
        input_allowed(
            is_window_enabled(main.image_window().hwnd()),
            main.view_model().try_borrow_mut().is_ok(),
        )
    }

    /// Runs a view-model command asked for in the second window, when the gate is open.
    fn command(&self, run: impl FnOnce(&mut MainViewModel) -> ChangeSet) {
        if let Some(main) = self.main() {
            if self.gate(&main) {
                main.update_view_model(run);
            }
        }
    }

    /// Compares what the view model wants with the window there is.
    fn reconcile(&self) {
        let Some(main) = self.main() else {
            return;
        };
        self.drain_pictures();
        let (wanted, view, nothing_to_show) = {
            let Ok(view_model) = main.view_model().try_borrow() else {
                return;
            };
            let wanted = view_model.second_screen_wanted();
            let view = (wanted && self.window().is_some()).then(|| view_model.second_screen_view());
            let nothing_to_show =
                wanted && !self.released.get() && view_model.current_image().is_none() && view_model.is_idle();
            (wanted, view, nothing_to_show)
        };
        if nothing_to_show {
            self.released.set(true);
        }
        let step = self.lifecycle.borrow_mut().reconcile(wanted, self.released.get());
        match step {
            Step::PostCreate => self.post(UiPriority::Background, SecondScreenFeature::create_window),
            Step::PostDestroy => self.post(UiPriority::Background, SecondScreenFeature::destroy_window),
            Step::Refresh => {
                if let Some(view) = view {
                    self.refresh(&main, &view);
                }
            }
            Step::Nothing => {}
        }
    }

    fn refresh(&self, main: &MainWindowInner, view: &SecondScreenView) {
        let Some(window) = self.window() else {
            return;
        };
        let next = main
            .view_model()
            .try_borrow_mut()
            .is_ok_and(|mut view_model| view_model.second_screen_take_next_monitor());
        let changed = self.apply_view(main, &window, view);
        if view.full_screen != window.is_full_screen() {
            self.post(UiPriority::Normal, SecondScreenFeature::apply_full_screen);
        }
        if next {
            self.post(UiPriority::Normal, SecondScreenFeature::move_to_next_monitor);
        }
        // The grid repaints when its cells change (`refresh_grid`).
        let live = matches!(view.content, SecondScreenContent::MainCells);
        if changed || live {
            window.invalidate();
        }
    }

    /// Keeps the scene of `view` and gives the painter the picture it needs; true when something shown changed.
    fn apply_view(&self, main: &MainWindowInner, window: &SecondWindow, view: &SecondScreenView) -> bool {
        let (content, locked) = scene_content(&view.content);
        let mut changed = false;
        match locked {
            Some(picture) => {
                let id = picture.id();
                if self.locked_id.replace(Some(id)) != Some(id) {
                    window.set_picture(Some(picture), true);
                    changed = true;
                }
            }
            None => {
                if self.locked_id.take().is_some() {
                    window.set_picture(main.hub().current_image().as_ref().and_then(pixels), true);
                    changed = true;
                }
            }
        }
        let caption = (!view.caption_text.is_empty()).then(|| view.caption_text.clone());
        let mut scene = self.scene.borrow_mut();
        changed |= !same_content(&scene.content, &content)
            || scene.caption != caption
            || scene.follow_zoom != view.follow_zoom;
        *scene = Scene {
            content,
            caption,
            follow_zoom: view.follow_zoom,
        };
        let grid_mode = view.mode == SecondScreenMode::Grid;
        if self.grid_mode.replace(grid_mode) != grid_mode {
            // The grid needs no sharp photo.
            self.post(UiPriority::Render, SecondScreenFeature::update_sharpness);
            self.schedule_grid();
        }
        changed
    }

    /// Posts one [`Self::refresh_grid`] however often it is asked for: thumbnails arrive one by one.
    fn schedule_grid(&self) {
        if !self.grid_posted.replace(true) {
            self.post(UiPriority::Render, SecondScreenFeature::refresh_grid);
        }
    }

    fn refresh_grid(&self) {
        self.grid_posted.set(false);
        let (Some(main), Some(window)) = (self.main(), self.window()) else {
            return;
        };
        let area = window.client_size_dip();
        let snapshot = main
            .view_model()
            .try_borrow_mut()
            .ok()
            .map(|mut view_model| view_model.second_grid_layout(area));
        // A busy view model: the next change set asks again, also an empty one.
        let Some(snapshot) = snapshot else {
            self.grid_missed.set(true);
            return;
        };
        if **self.grid.borrow() != snapshot {
            *self.grid.borrow_mut() = Rc::new(snapshot);
            window.invalidate();
        }
    }

    /// The hub calls this while the view model is borrowed: only queue.
    fn queue_picture(&self, image: Option<&PlatformImage>, is_file_change: bool) {
        if self.window().is_none() {
            return;
        }
        self.pictures
            .borrow_mut()
            .push_back((image.and_then(pixels), is_file_change));
        // Posted after the main window's own drain, so its frame is asked for first.
        self.post(UiPriority::Render, SecondScreenFeature::drain_pictures);
    }

    fn drain_pictures(&self) {
        let Some(window) = self.window() else {
            self.pictures.borrow_mut().clear();
            return;
        };
        let mut changed = false;
        loop {
            let next = self.pictures.borrow_mut().pop_front();
            let Some((picture, is_file_change)) = next else {
                break;
            };
            if self.locked_id.get().is_none() {
                window.set_picture(picture, is_file_change);
                changed = true;
            }
        }
        if changed {
            window.invalidate();
        }
    }

    fn on_main_layout(&self) {
        let shows_layout = {
            let scene = self.scene.borrow();
            scene.follow_zoom || matches!(scene.content, SecondFrameContent::MainCells)
        };
        if shows_layout {
            if let Some(window) = self.window() {
                window.invalidate();
            }
        }
    }

    /// The playing video in a window that follows the main one: the same picture the main window shows, looked at and
    /// not taken. A locked window and every other content are left alone.
    fn follow_video(&self) {
        let (Some(main), Some(window)) = (self.main(), self.window()) else {
            return;
        };
        let frame = {
            let Ok(view_model) = main.view_model().try_borrow() else {
                return;
            };
            if !matches!(view_model.second_screen_view().content, SecondScreenContent::Follow) {
                self.video_shown.set(None);
                return;
            }
            view_model.video_frame()
        };
        match frame {
            Some((sequence, frame)) => {
                if self.video_shown.replace(Some(sequence)) != Some(sequence)
                    && let Some(picture) = pixel_buffer(&frame)
                {
                    window.set_picture(Some(Arc::new(picture)), false);
                    window.invalidate();
                }
            }
            // The video ended or was left: back to the picture of the main window.
            None => {
                if self.video_shown.take().is_some() {
                    window.set_picture(main.hub().current_image().as_ref().and_then(pixels), true);
                    window.invalidate();
                }
            }
        }
    }

    /// The window a plan asks for and the rectangle it has while it is not on the full screen.
    fn placements(&self, main: &MainWindowInner, settings: &SecondScreenSettings) -> Option<(Placement, ScreenRect)> {
        let monitors = self.deps.monitors.monitors();
        let main_index = self.main_index(main, &monitors);
        let placement = plan(settings, &monitors, main_index)?;
        let windowed = SecondScreenSettings {
            full_screen: false,
            ..settings.clone()
        };
        let windowed = plan(&windowed, &monitors, main_index)?.rect;
        Some((placement, windowed))
    }

    fn main_index(&self, main: &MainWindowInner, monitors: &[MonitorDesc]) -> usize {
        index_of(monitors, self.deps.monitors.rect_of(main.image_window().hwnd()))
    }

    fn wanted(main: &MainWindowInner) -> bool {
        main.view_model()
            .try_borrow()
            .is_ok_and(|view_model| view_model.second_screen_wanted())
    }

    fn settings(main: &MainWindowInner) -> Option<SecondScreenSettings> {
        main.view_model()
            .try_borrow()
            .ok()
            .map(|view_model| view_model.second_screen_settings().clone())
    }

    fn build(
        &self,
        main: &MainWindowInner,
        settings: &SecondScreenSettings,
    ) -> Result<(Rc<SecondWindow>, Placement, ScreenRect), MainWindowError> {
        let (placement, windowed) =
            self.placements(main, settings)
                .ok_or(MainWindowError::Render(RenderFault::InvalidOperation {
                    message: "No monitor was found.",
                }))?;
        let generation = self.generation.get().wrapping_add(1);
        self.generation.set(generation);
        let events: Weak<dyn SecondWindowEvents> = self.weak_self.clone();
        let window = SecondWindow::create(
            SecondWindowDeps {
                title: self.deps.title.clone(),
                clock: Rc::clone(main.frame_clock()),
                poster: self.poster.clone(),
                text: Rc::clone(&self.deps.text),
                scheduler: Rc::new(SecondStripes {
                    dispatcher: main.dispatcher().clone(),
                    main: main.id(),
                    generation,
                }),
                keys: main.with_feature::<MainWindowInputFeature, _>(|input| input.input().key_port_for_second()),
                events,
                prefer_warp: main.options().prefer_warp,
                log: Arc::clone(main.log()),
            },
            windowed,
        )?;
        Ok((window, placement, windowed))
    }

    fn create_window(&self) {
        let Some(main) = self.main() else {
            return;
        };
        let Some(settings) = Self::settings(&main) else {
            self.lifecycle.borrow_mut().abandon();
            return;
        };
        if !self.lifecycle.borrow_mut().begin_create(Self::wanted(&main)) {
            return;
        }
        let built = self.build(&main, &settings);
        let (window, placement, windowed) = match built {
            Ok(built) => built,
            Err(error) => {
                self.lifecycle.borrow_mut().failed();
                main.log().error("The second screen could not be opened", Some(&error));
                main.update_view_model(|view_model| view_model.second_screen_failed(&self.deps.failed_text));
                return;
            }
        };
        // Making a window sends messages: the settings may have changed meanwhile.
        let view = main
            .view_model()
            .try_borrow()
            .ok()
            .map(|view_model| view_model.second_screen_view());
        let wanted = view.as_ref().is_some_and(|view| view.open);
        if !self.lifecycle.borrow_mut().created(wanted) {
            window.dispose();
            return;
        }
        let Some(view) = view else {
            return;
        };
        *self.window.borrow_mut() = Some(Rc::clone(&window));
        self.locked_id.set(None);
        self.video_shown.set(None);
        *self.scene.borrow_mut() = Scene::default();
        window.set_picture(main.hub().current_image().as_ref().and_then(pixels), true);
        self.apply_view(&main, &window, &view);
        window.place(windowed, placement.full_screen);
        window.show();
        self.report_placement(&main, placement);
        self.update_sharpness();
        window.invalidate();
        self.post(UiPriority::Background, SecondScreenFeature::refresh_colour);
    }

    /// Asks for the colour tables of the monitor the window is on now.
    fn refresh_colour(&self) {
        let (Some(main), Some(window)) = (self.main(), self.window()) else {
            return;
        };
        let hwnd = window.hwnd();
        self.colour_monitor.set(self.deps.monitors.rect_of(hwnd));
        main.update_view_model(|view_model| view_model.proof_window_shown(ColourWindow::Second, hwnd));
    }

    fn apply_colour(&self) {
        let (Some(main), Some(window)) = (self.main(), self.window()) else {
            return;
        };
        let Ok(tables) = main
            .view_model()
            .try_borrow()
            .map(|view_model| view_model.proof_tables(ColourWindow::Second))
        else {
            return;
        };
        if *self.colour.borrow() != tables && window.set_colour(&tables) {
            *self.colour.borrow_mut() = tables;
        }
    }

    /// Tells the view model how the plan was carried out.
    fn report_placement(&self, main: &MainWindowInner, placement: Placement) {
        let was_gone = self.fell_back.replace(placement.fell_back);
        main.update_view_model(|view_model| {
            let mut changes = view_model.second_screen_shown(placement.full_screen);
            if placement.fell_back && !was_gone {
                changes.merge(view_model.set_status_text(&self.deps.monitor_gone_text));
            }
            changes
        });
    }

    fn destroy_window(&self) {
        let Some(main) = self.main() else {
            return;
        };
        let wanted = Self::wanted(&main);
        if self.lifecycle.borrow_mut().destroy_due(wanted) {
            self.tear_down();
        } else {
            self.reconcile();
        }
    }

    fn tear_down(&self) {
        let window = self.window.borrow_mut().take();
        self.pictures.borrow_mut().clear();
        self.locked_id.set(None);
        self.video_shown.set(None);
        self.snapshot.set(None);
        *self.scene.borrow_mut() = Scene::default();
        self.fell_back.set(false);
        self.replan_due.set(false);
        self.decode_box.set(None);
        self.grid_mode.set(false);
        self.grid_missed.set(false);
        *self.grid.borrow_mut() = Rc::default();
        *self.painted_grid.borrow_mut() = Rc::default();
        self.pressed_cell.set(false);
        *self.colour.borrow_mut() = ColourTables::default();
        self.colour_monitor.set(None);
        if let Some(window) = window {
            window.dispose();
            if let Some(main) = self.main.upgrade() {
                main.refresh_decode_box();
                // Skipped while a modal command holds the view model: the next open names a new window anyway.
                if let Ok(mut view_model) = main.view_model().try_borrow_mut() {
                    view_model.proof_window_closed(ColourWindow::Second);
                }
            }
        }
    }

    /// The window cannot draw any more: it goes, as after a failed creation.
    fn window_lost(&self, generation: u64) {
        if generation != self.generation.get() || self.window().is_none() {
            return;
        }
        let Some(main) = self.main() else {
            return;
        };
        self.lifecycle.borrow_mut().failed();
        self.tear_down();
        main.update_view_model(|view_model| view_model.second_screen_failed(&self.deps.failed_text));
    }

    fn run_stripe(&self, generation: u64, token: StripeToken) {
        if generation != self.generation.get() {
            return;
        }
        if let Some(window) = self.window() {
            window.run_stripe(token);
        }
    }

    /// Covers the monitor again, publishes the decode box, and after a growth asks for the original of the photo shown
    /// when the preview is too small for this window.
    fn update_sharpness(&self) {
        let Some(main) = self.main() else {
            return;
        };
        let window = self.window();
        if let Some(window) = &window {
            // Before the refit, which would cover whatever monitor is nearest now.
            if self.replan_due.get() && !window.is_minimised() {
                self.replan();
                return;
            }
            window.refit();
        }
        let after = window
            .as_ref()
            .filter(|_| !self.grid_mode.get())
            .and_then(|window| window.decode_box());
        let before = self.decode_box.replace(after);
        if before == after {
            return;
        }
        main.refresh_decode_box();
        let Some(window) = window else {
            return;
        };
        if !box_grew(before, after) {
            return;
        }
        let source = main
            .viewer()
            .try_borrow()
            .map(|viewer| (viewer.source_pixel_width(), viewer.source_pixel_height()));
        let Some(source) = source else {
            return;
        };
        let zoom = fit_zoom_in(source, window.client_size_pixels());
        if zoom > 0.0 {
            main.update_view_model(|view_model| view_model.second_screen_wants_zoom(zoom));
        }
    }

    fn apply_full_screen(&self) {
        let (Some(main), Some(window)) = (self.main(), self.window()) else {
            return;
        };
        let full_screen = main
            .view_model()
            .try_borrow()
            .ok()
            .map(|view_model| view_model.second_screen_view().full_screen);
        if let Some(full_screen) = full_screen {
            window.set_full_screen(full_screen);
        }
    }

    fn move_to_next_monitor(&self) {
        let (Some(main), Some(window)) = (self.main(), self.window()) else {
            return;
        };
        let monitors = self.deps.monitors.monitors();
        let current = index_of(&monitors, self.deps.monitors.rect_of(window.hwnd()));
        let next = next_monitor(current, monitors.len());
        let Some(target) = monitors.get(next).filter(|_| next != current) else {
            return;
        };
        let chosen = saved_monitor(target);
        let settings = SecondScreenSettings {
            monitor: Some(chosen.clone()),
            full_screen: false,
            ..SecondScreenSettings::default()
        };
        let Some(placement) = plan(&settings, &monitors, self.main_index(&main, &monitors)) else {
            return;
        };
        let full_screen = window.is_full_screen();
        window.place(placement.rect, full_screen);
        self.fell_back.set(false);
        main.update_view_model(|view_model| view_model.second_screen_placed(chosen, placement.rect, full_screen));
        self.refresh_colour();
    }

    /// The end of a move by the user: stored.
    fn store_place(&self) {
        let (Some(main), Some(window)) = (self.main(), self.window()) else {
            return;
        };
        if window.is_minimised() || !self.gate(&main) {
            return;
        }
        let monitors = self.deps.monitors.monitors();
        let index = index_of(&monitors, self.deps.monitors.rect_of(window.hwnd()));
        let (Some(monitor), Some(rect)) = (monitors.get(index), window.rect()) else {
            return;
        };
        let (chosen, full_screen) = (saved_monitor(monitor), window.is_full_screen());
        self.fell_back.set(false);
        main.update_view_model(|view_model| view_model.second_screen_placed(chosen, rect, full_screen));
        self.refresh_colour();
    }

    /// The monitors changed: plan again.
    fn replan(&self) {
        let (Some(main), Some(window)) = (self.main(), self.window()) else {
            return;
        };
        if window.is_minimised() {
            self.replan_due.set(true);
            return;
        }
        let Some(settings) = Self::settings(&main) else {
            return;
        };
        let Some((placement, windowed)) = self.placements(&main, &settings) else {
            return;
        };
        self.replan_due.set(false);
        window.place(windowed, placement.full_screen);
        self.report_placement(&main, placement);
        self.update_sharpness();
        self.refresh_colour();
    }

    fn navigate(&self, delta: i32) {
        let Some(main) = self.main() else {
            return;
        };
        if !self.gate(&main) {
            return;
        }
        if matches!(self.scene.borrow().content, SecondFrameContent::Grid) {
            main.update_view_model(|view_model| view_model.second_grid_wheel(delta));
            return;
        }
        let Ok(mode) = main
            .view_model()
            .try_borrow()
            .map(|view_model| view_model.settings().mouse_wheel_action)
        else {
            return;
        };
        let outcome = self.wheel_notches.borrow_mut().handle(delta, false, mode);
        match outcome {
            WheelOutcomeKind::Next => main.update_view_model(MainViewModel::next),
            WheelOutcomeKind::Previous => main.update_view_model(MainViewModel::previous),
            WheelOutcomeKind::None | WheelOutcomeKind::Zoom => {}
        }
    }

    fn show_menu(&self) {
        let (Some(main), Some(window)) = (self.main(), self.window()) else {
            return;
        };
        if !self.gate(&main) {
            return;
        }
        let Ok(items) = main
            .view_model()
            .try_borrow()
            .map(|view_model| view_model.second_screen_window_menu())
        else {
            return;
        };
        let Some(pixel) = cursor_screen_pixel() else {
            return;
        };
        let scale = window.dpi_scale();
        let point = PointD {
            x: pixel.x / scale,
            y: pixel.y / scale,
        };
        let owner = window.hwnd();
        let host = NativePopupMenuHost::new(Box::new(move || owner)).with_log(Arc::clone(main.log()));
        // Modal: no borrow is held while the menu is open.
        match host.show(&items, point) {
            Ok(Some(id)) => self.command(|view_model| view_model.apply_feature(&id)),
            Ok(None) => {}
            Err(error) => main.log().error("The second screen menu failed", Some(error.as_ref())),
        }
    }
}

impl SecondWindowEvents for SecondScreenFeature {
    fn paint(&self) {
        let (Some(main), Some(window)) = (self.main(), self.window()) else {
            return;
        };
        let shown_grid = matches!(self.scene.borrow().content, SecondFrameContent::Grid)
            .then(|| Rc::clone(&self.grid.borrow()))
            .unwrap_or_default();
        *self.painted_grid.borrow_mut() = Rc::clone(&shown_grid);
        let scene_of = |client: SizeD, dpi: f64| {
            let scene = self.scene.borrow();
            // `None` tells the painter to fit the photo.
            let snapshot = scene
                .follow_zoom
                .then(|| main.main_picture_snapshot().or(self.snapshot.get()))
                .flatten();
            self.snapshot.set(snapshot);
            let cells = matches!(scene.content, SecondFrameContent::MainCells)
                .then(|| main.main_cells())
                .flatten();
            SecondFrame {
                client,
                dpi,
                view: scene.content.clone(),
                caption: scene.caption.clone(),
                main: snapshot,
                cells,
            }
        };
        let lost = window.present(scene_of, &shown_grid.cells);
        if window.take_table_failure() {
            self.post(UiPriority::Normal, |feature| {
                if let Some(main) = feature.main() {
                    main.update_view_model(MainViewModel::proof_effect_failed);
                }
            });
        }
        if lost {
            // Posted: the window is not torn down inside its own frame.
            let generation = self.generation.get();
            self.post(UiPriority::Normal, move |feature| feature.window_lost(generation));
        }
    }

    fn close_requested(&self) {
        self.post(UiPriority::Normal, |feature| {
            feature.command(MainViewModel::second_screen_closed_by_user);
        });
    }

    fn wheel(&self, delta: i32) {
        self.post(UiPriority::Normal, move |feature| feature.navigate(delta));
    }

    fn pressed(&self, x: i32, y: i32, ctrl: bool, shift: bool) {
        self.pressed_cell.set(false);
        let Some(window) = self.window().filter(|_| self.grid_mode.get()) else {
            return;
        };
        let scale = window.dpi_scale();
        let scale = if scale > 0.0 { scale } else { 1.0 };
        let at = PointD {
            x: f64::from(x) / scale,
            y: f64::from(y) / scale,
        };
        let painted = Rc::clone(&self.painted_grid.borrow());
        let Some(cell) = second_grid_hit(&painted, at) else {
            return;
        };
        self.pressed_cell.set(true);
        let (path, folder) = (cell.path.clone(), painted.folder);
        self.post(UiPriority::Normal, move |feature| {
            feature.command(|view_model| view_model.second_grid_click(&path, folder, ctrl, shift));
        });
    }

    fn double_click(&self) {
        if self.grid_mode.get() && self.pressed_cell.get() {
            return;
        }
        self.post(UiPriority::Normal, |feature| {
            feature.command(MainViewModel::second_screen_toggle_full_screen);
        });
    }

    fn menu_requested(&self) {
        self.post(UiPriority::Normal, SecondScreenFeature::show_menu);
    }

    fn moved(&self) {
        self.post(UiPriority::Normal, SecondScreenFeature::store_place);
    }

    fn position_changed(&self) {
        let Some(window) = self.window() else {
            return;
        };
        if self.deps.monitors.rect_of(window.hwnd()) != self.colour_monitor.get() {
            self.post(UiPriority::Background, SecondScreenFeature::refresh_colour);
        }
    }

    fn displays_changed(&self) {
        self.post(UiPriority::Render, SecondScreenFeature::replan);
    }

    fn size_changed(&self) {
        self.post(UiPriority::Render, SecondScreenFeature::update_sharpness);
        if self.grid_mode.get() {
            self.schedule_grid();
        }
    }
}

impl MainWindowFeature for SecondScreenFeature {
    fn name(&self) -> &'static str {
        "second-screen"
    }

    /// The main window closes: the second window goes, the stored "open" stays.
    fn release_renderer(&self) {
        self.lifecycle.borrow_mut().exit();
        self.tear_down();
    }

    fn dispose(&self) {
        if let Some(main) = self.main.upgrade() {
            if let Some(id) = self.hub_subscription.take() {
                main.hub().unsubscribe_image_changed(id);
            }
            if let Some(id) = self.layout_subscription.take() {
                main.unsubscribe_viewport_layout(id);
            }
        }
        self.release_renderer();
    }

    fn on_changes(&self, changes: &ChangeSet) {
        self.reconcile();
        self.follow_video();
        if changes.features {
            self.apply_colour();
        }
        let shown = self.grid_mode.get() || !self.grid.borrow().cells.is_empty();
        if grid_due(!changes.is_empty(), self.grid_missed.take(), shown) {
            self.schedule_grid();
        }
    }

    fn extra_decode_box(&self) -> Option<DecodeBox> {
        self.window()
            .filter(|_| !self.grid_mode.get())
            .and_then(|window| window.decode_box())
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn open() -> Lifecycle {
        let mut life = Lifecycle::default();
        assert_eq!(life.reconcile(true, true), Step::PostCreate);
        assert!(life.begin_create(true));
        assert!(life.created(true));
        life
    }

    #[test]
    fn the_window_is_created_once_after_the_main_window_released_it() {
        let mut life = Lifecycle::default();
        assert_eq!(life.reconcile(false, true), Step::Nothing);
        assert_eq!(life.reconcile(true, false), Step::Nothing);
        assert_eq!(life.reconcile(true, true), Step::PostCreate);
        assert_eq!(life.reconcile(true, true), Step::Nothing);
        assert!(life.begin_create(true));
        assert!(life.created(true));
        assert_eq!(life.reconcile(true, true), Step::Refresh);
    }

    #[test]
    fn a_failed_creation_is_not_tried_again_until_the_window_was_closed() {
        let mut life = Lifecycle::default();
        assert_eq!(life.reconcile(true, true), Step::PostCreate);
        assert!(life.begin_create(true));
        life.failed();
        assert_eq!(life.reconcile(true, true), Step::Nothing);
        assert_eq!(life.reconcile(false, true), Step::Nothing);
        assert_eq!(life.reconcile(true, true), Step::PostCreate);
    }

    #[test]
    fn a_window_lost_while_open_is_not_made_again_until_it_was_closed() {
        let mut life = open();
        life.failed();
        assert_eq!(life.phase(), Phase::Closed);
        assert_eq!(life.reconcile(true, true), Step::Nothing);
        assert_eq!(life.reconcile(false, true), Step::Nothing);
        assert_eq!(life.reconcile(true, true), Step::PostCreate);
    }

    #[test]
    fn a_user_close_destroys_the_window_unless_it_is_wanted_again() {
        let mut life = open();
        assert_eq!(life.reconcile(false, true), Step::PostDestroy);
        assert_eq!(life.reconcile(false, true), Step::Nothing);
        assert!(life.destroy_due(false));
        assert_eq!(life.phase(), Phase::Closed);

        let mut life = open();
        assert_eq!(life.reconcile(false, true), Step::PostDestroy);
        assert!(!life.destroy_due(true));
        assert_eq!(life.phase(), Phase::Open);
    }

    #[test]
    fn a_close_while_creating_tears_the_new_window_down() {
        let mut life = Lifecycle::default();
        assert_eq!(life.reconcile(true, true), Step::PostCreate);
        assert!(!life.begin_create(false), "closed before the job ran");
        assert_eq!(life.phase(), Phase::Closed);

        assert_eq!(life.reconcile(true, true), Step::PostCreate);
        assert!(life.begin_create(true));
        assert!(!life.created(false), "closed while the window was made");
        assert_eq!(life.phase(), Phase::Closed);
    }

    #[test]
    fn after_the_application_closes_nothing_opens_any_more() {
        let mut life = open();
        life.exit();
        assert_eq!(life.phase(), Phase::Closed);
        assert_eq!(life.reconcile(true, true), Step::Nothing);
        assert!(!life.begin_create(true));
        assert!(!life.destroy_due(false));
    }

    #[test]
    fn an_empty_change_set_lays_the_grid_out_only_after_a_missed_layout() {
        assert!(grid_due(true, false, true));
        assert!(!grid_due(false, false, true));
        assert!(grid_due(false, true, true));
        assert!(!grid_due(true, true, false));
    }

    #[test]
    fn input_is_refused_while_the_main_window_is_disabled_or_busy() {
        assert!(input_allowed(true, true));
        assert!(!input_allowed(false, true));
        assert!(!input_allowed(true, false));
    }

    #[test]
    fn the_zoom_is_the_fit_of_the_photo_in_the_window() {
        assert!((fit_zoom_in((6000, 4000), (1920, 1080)) - 0.27).abs() < 1e-12);
        assert!(fit_zoom_in((0, 0), (1920, 1080)).abs() < f64::EPSILON);
        assert!(fit_zoom_in((6000, 4000), (0, 0)).abs() < f64::EPSILON);
    }

    #[test]
    fn a_box_grows_when_it_appears_or_a_side_gets_longer() {
        let small = DecodeBox::new(100, 100);
        assert!(box_grew(None, Some(small)));
        assert!(box_grew(Some(small), Some(DecodeBox::new(50, 101))));
        assert!(!box_grew(Some(small), Some(small)));
        assert!(!box_grew(Some(small), None));
    }
}
