//! Port of `PhotoReview.Shell.Win32/ShellMainWindow.Viewing.cs`: the glue between the main window, the view model and the presentation layer (`PresentationComposer`, `PresentationPrefetcher`):
//! image changes with crossfade, upgrade promotion, compare, prefetch, `GpuImageCache.Retain`, the GPU cache clear and `DrawPresentation`.
//!
//! Not in C#: the hub calls the window's `ImageChanged` handler while the view model is borrowed, so the handler only QUEUES the image and `apply_changes` handles the queue after the borrow
//! was released (`MainWindowInner::drain_pending_images`). `present` still draws the first image in the same UI turn (`render_now`), as C# does.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, VecDeque};
use std::fmt::Debug;
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use pr_app::coordinators::proof::{ColourTables, ColourWindow};
use pr_app::coordinators::traits::IPreloadController;
use pr_app::input::primitives::{PointD, RectD, SizeD};
use pr_app::services::render::gpu_image::PrefetchStatus;
use pr_app::services::render::{DrawContext, GpuImageCache};
use pr_app::viewmodels::main::{ChangeSet, MainViewModel};
use pr_core::abstractions::{UiDispatcher, UiPriority};
use pr_core::diagnostics::perf::STOPWATCH_FREQUENCY;
use pr_core::model::enums::ImageTransition;
use pr_core::settings::app_settings::{MAX_IMAGE_TRANSITION_MS, MIN_IMAGE_TRANSITION_MS};
use pr_imaging::decode_types::{DecodedImage, DecodedImageView, PlatformImage};
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::service::CacheClearedSubscription;

use super::core::{
    LocalJob, LocalPoster, MainWindow, MainWindowFeature, MainWindowInner, WindowImageCache, post_to_window,
    with_window,
};
use super::lifecycle::TrimDelay;
use super::lookup_pool::{LookupPool, lookup_work};
use pr_app::viewport::sync_view::SyncView;

use crate::host::contracts::{ShellWindowApi, ShellWindowEvent};
use crate::shell_second::MainCells;
use crate::shell_viewing::compare::{CompareFrame, CompareSide, GridFrame, layout};
use crate::shell_viewing::composer::{
    ComposedFrame, ComposerOptions, PresentationComposer, PresentationInputs, ScheduleOnUi,
};
use crate::shell_viewing::frame_stats::FrameStats;
use crate::shell_viewing::pacer::FramePacer;
use crate::shell_viewing::prefetcher::{
    LookupRequest, PrefetchCache, PrefetchHost, PresentationPrefetcher, RetryRequest,
};

/// C# `DeferUploadBytes` = 16 MiB: an upgrade of the SAME image whose bitmap is larger than this is uploaded in the background before it replaces the
/// current one (about 4 MP, 6 ms of synchronous upload); a smaller one replaces at once.
pub const DEFER_UPLOAD_BYTES: i64 = 16 * 1024 * 1024;

// the window uses the concrete `PresentationComposer` and `PresentationPrefetcher` types. Tests inject fakes through the owners' seams
// (`PrefetchStatus` cache, `HostFrameClock`, `PrefetchCache`, `PrefetchHost`).

/// C# `OnImageChanging`: the crossfade length for the settings, or `None` when the transition is off (`ImageTransition.None`). The setting is clamped to
/// `MIN_IMAGE_TRANSITION_MS..=MAX_IMAGE_TRANSITION_MS`.
pub fn crossfade_duration(transition: ImageTransition, transition_ms: i32) -> Option<Duration> {
    if transition == ImageTransition::None {
        return None;
    }
    let ms = transition_ms.clamp(MIN_IMAGE_TRANSITION_MS, MAX_IMAGE_TRANSITION_MS);
    Some(Duration::from_millis(u64::try_from(ms).unwrap_or(0)))
}

/// C# `DrawPresentation` tail: does the frame count as "the image the presenter just assigned was drawn"? True when the main image was drawn AND the
/// composer's current image is the very buffer of the hub's current image (during an upgrade upload the frame has the OLD image and does not count),
/// else when compare images were drawn.
pub fn frame_contains_assigned_image(
    frame: &ComposedFrame,
    composer_current: Option<&Arc<PixelBuffer>>,
    hub_image: Option<&Arc<PixelBuffer>>,
) -> bool {
    let same = match (composer_current, hub_image) {
        (Some(current), Some(hub)) => Arc::ptr_eq(current, hub),
        (None, None) => true,
        _ => false,
    };
    if frame.main_drawn && same {
        return true;
    }
    frame.compare_images > 0
}

/// C# `UpdateRetained` compare part: the ids of the compare bitmaps that exist and are not disposed.
pub fn compare_retained_ids<const N: usize>(images: [Option<&Arc<PixelBuffer>>; N]) -> Vec<i64> {
    images
        .into_iter()
        .flatten()
        .filter(|buffer| !buffer.is_disposed())
        .map(|buffer| buffer.id())
        .collect()
}

/// C# `PrefetchHost` of the main window. Holds a `Weak` (never keeps the window alive); every method runs on the UI thread.
/// `path_at` reads the catalog (short borrow of the view model). `start_lookup` moves the request and an `Arc<PreviewImageService>` to a lane of the shared lookup pool (`lookup_pool.rs`), which
/// calls `try_get_cached_preview_path` per path (every key error is a quiet miss) and posts `prefetcher.apply_lookup(generation, &found)` to the window at
/// `UiPriority::Background` (skipped when the window is gone). `schedule_retry` is `poster.post_after(delay, Background, ..)` ending in
/// `prefetcher.run_retry(request)`.
pub struct MainWindowPrefetchHost {
    pub(super) window: Weak<MainWindowInner>,
}

impl std::fmt::Debug for MainWindowPrefetchHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MainWindowPrefetchHost").finish_non_exhaustive()
    }
}

impl PrefetchHost for MainWindowPrefetchHost {
    fn path_at(&self, index: i32) -> Option<String> {
        let window = self.window.upgrade()?;
        // A modal command may hold the view model: no path then, the caller treats it as "not known".
        let view_model = window.view_model.try_borrow().ok()?;
        let catalog = view_model.catalog();
        // `ReviewCatalog::path_at` panics outside the range, so the range test comes first.
        let index = usize::try_from(index).ok().filter(|index| *index < catalog.count())?;
        Some(catalog.path_at(index).to_owned())
    }

    fn start_lookup(&self, request: LookupRequest) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        if window.disposed.get() {
            return;
        }
        let Ok(view_model) = window.view_model.try_borrow() else {
            return; // a modal command holds the view model: the lookup is not needed for a window that cannot navigate meanwhile
        };
        let service = Arc::clone(view_model.preview_service());
        drop(view_model);
        let dispatcher = window.dispatcher.clone();
        let id = window.id;
        // the job holds only `Send` data (the service, the request, the dispatcher, the window id). The shared named pool runs all lookups; a panic inside a job is caught, logged and counted by the pool.
        let work = lookup_work(
            request,
            move |path| {
                service
                    .try_get_cached_preview_path(path)
                    .and_then(|image| image.platform_image().as_pixels().cloned())
            },
            move |generation, found| {
                dispatcher.post_with_priority(
                    Box::new(move || {
                        with_window(id, |window| window.apply_prefetch_lookup(generation, &found));
                    }),
                    UiPriority::Background,
                );
            },
        );
        match LookupPool::shared() {
            Ok(pool) => {
                if !pool.submit(Arc::clone(&window.log), work) {
                    window.log.error("Prefetch lookup pool is gone", None);
                }
            }
            Err(error) => window.log.error("Prefetch lookup thread failed to start", Some(&error)),
        }
    }

    fn schedule_retry(&self, delay: Duration, request: RetryRequest) {
        let Some(window) = self.window.upgrade() else {
            return;
        };
        let weak = self.window.clone();
        window.poster.post_after(
            delay,
            UiPriority::Background,
            Box::new(move || {
                let Some(window) = weak.upgrade() else {
                    return;
                };
                if window.disposed.get() {
                    return;
                }
                if let Some(prefetcher) = window.current_prefetcher() {
                    prefetcher.run_retry(request);
                }
            }),
        );
    }
}

/// One image the hub reported, waiting for `drain_pending_images`.
#[derive(Debug, Clone)]
pub struct PendingImage {
    /// `image as PixelBuffer`: `None` for an opaque (non-pixel) platform image, an empty folder or compare mode.
    pub buffer: Option<Arc<PixelBuffer>>,
    /// The hub's `isFileChange`.
    pub is_file_change: bool,
}

/// The fields that `ShellMainWindow.Viewing.cs` added (`_viewingClock` is `MainWindowInner::frame_clock`).
pub struct ViewingState {
    /// C# `_composer`.
    pub(super) composer: RefCell<Option<Rc<PresentationComposer>>>,
    /// Rust-only: the room below the compare panel of the last compare frame; the hit tests use what is on screen.
    pub(super) compare_bottom: Cell<f64>,
    /// C# `_prefetcher`.
    pub(super) prefetcher: RefCell<Option<Rc<PresentationPrefetcher>>>,
    /// Ids of the subscriptions on the composer (`CurrentChanged`) and the prefetcher (`PlanChanged`).
    pub(super) composer_subscription: Cell<Option<u64>>,
    pub(super) prefetcher_subscription: Cell<Option<u64>>,
    /// C# `_onCacheCleared` on `_clearSource` (the preview service); dropping it unsubscribes.
    pub(super) cache_cleared: RefCell<Option<CacheClearedSubscription>>,
    /// Images reported by the hub and not yet handled (FIFO).
    pub(super) pending_images: RefCell<VecDeque<PendingImage>>,
    /// C# `_pacer` (`FramePacer`).
    pub(super) pacer: RefCell<FramePacer>,
    /// C# `Stats` (`FrameStats`, built with `STOPWATCH_FREQUENCY`).
    pub(super) stats: RefCell<FrameStats>,
    /// C# `GpuCacheClearCount`.
    pub(super) gpu_cache_clear_count: Cell<i32>,
    /// The client area had a zero side at the last size change (minimised): the GPU memory was released when that began.
    pub(super) client_hidden: Cell<bool>,
    /// Rust-only (P-521): the delay before a minimised window trims the preview RAM cache.
    pub(super) trim_delay: TrimDelay,
    /// Rust-only (P-521): the preload a trim suspended; taken at the restore, which needs no view-model borrow to resume it.
    pub(super) trimmed: RefCell<Option<Option<Arc<dyn IPreloadController>>>>,
    /// The compare state of the last paint that could borrow the view model; the paint inside a modal command (mutable borrow held) reuses it.
    pub(super) compare_paint_cache: RefCell<ComparePaintSnapshot>,
}

/// Rust-only (C8): the survey as one paint needs it.
#[derive(Debug, Clone)]
pub(super) struct SurveyPaint {
    /// The previews by cell; `None` while a cell is loading or when it failed.
    images: [Option<Arc<PixelBuffer>>; layout::MAX_CELLS],
    count: usize,
    selected: usize,
}

/// `None` while the survey is closed.
fn survey_paint(view_model: &MainViewModel) -> Option<SurveyPaint> {
    let survey = view_model.survey();
    let cells = survey.cells();
    survey.is_open().then(|| SurveyPaint {
        images: std::array::from_fn(|index| {
            cells
                .get(index)
                .and_then(|cell| cell.image())
                .and_then(|image| image.platform_image().as_pixels().cloned())
        }),
        count: cells.len().min(layout::MAX_CELLS),
        selected: survey.selected_index(),
    })
}

/// `(visible, left, right, left selected, right selected, synced view, survey)` as `draw_presentation` reads them from the view model.
pub(super) type ComparePaintSnapshot = (
    bool,
    Option<Arc<DecodedImage>>,
    Option<Arc<DecodedImage>>,
    bool,
    bool,
    SyncView,
    Option<SurveyPaint>,
);

impl std::fmt::Debug for ViewingState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ViewingState").finish_non_exhaustive()
    }
}

impl Default for ViewingState {
    /// No composer, no prefetcher, empty queue, fresh pacer and statistics, count 0.
    fn default() -> Self {
        Self {
            composer: RefCell::new(None),
            compare_bottom: Cell::new(layout::PANEL_BOTTOM_MARGIN),
            prefetcher: RefCell::new(None),
            composer_subscription: Cell::new(None),
            prefetcher_subscription: Cell::new(None),
            cache_cleared: RefCell::new(None),
            pending_images: RefCell::new(VecDeque::new()),
            pacer: RefCell::new(FramePacer::new()),
            stats: RefCell::new(FrameStats::new(STOPWATCH_FREQUENCY)),
            gpu_cache_clear_count: Cell::new(0),
            client_hidden: Cell::new(false),
            trim_delay: TrimDelay::default(),
            trimmed: RefCell::new(None),
            compare_paint_cache: RefCell::new((false, None, None, false, false, SyncView::fit(), None)),
        }
    }
}

const COLOUR_FEATURE: &str = "colour";

/// Rust-only (C3): gives the surface and the composer of the main window the colour tables of the view model.
struct ColourFeature {
    window: Weak<MainWindowInner>,
    /// The tables the surface has.
    applied: RefCell<ColourTables>,
}

impl ColourFeature {
    fn apply(&self) {
        let Some(window) = self.window.upgrade().filter(|window| !window.disposed.get()) else {
            return;
        };
        let Ok(tables) = window
            .view_model
            .try_borrow()
            .map(|view_model| view_model.proof_tables(ColourWindow::Main))
        else {
            return;
        };
        if *self.applied.borrow() == tables {
            return;
        }
        {
            let Ok(mut guard) = window.surface.try_borrow_mut() else {
                return;
            };
            let Some(surface) = guard.as_mut() else {
                return;
            };
            surface.set_tables(tables.screen.clone(), tables.proof.clone());
        }
        // After the surface: a proof without its table would read as a device failure.
        if let Some(composer) = window.current_composer() {
            composer.set_proof(tables.proof.is_some());
        }
        *self.applied.borrow_mut() = tables;
        window.window.invalidate();
    }
}

impl MainWindowFeature for ColourFeature {
    fn name(&self) -> &'static str {
        COLOUR_FEATURE
    }

    fn release_renderer(&self) {
        *self.applied.borrow_mut() = ColourTables::default();
    }

    fn on_changes(&self, changes: &ChangeSet) {
        if changes.features {
            self.apply();
        }
    }

    fn on_monitor_changed(&self) {
        if let Some(window) = self.window.upgrade() {
            window.refresh_colour();
        }
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

impl MainWindowInner {
    /// The composer, cloned out of its cell (no cell borrow is held across a call into it).
    pub(super) fn current_composer(&self) -> Option<Rc<PresentationComposer>> {
        self.viewing.composer.borrow().clone()
    }

    /// The prefetcher, cloned out of its cell.
    fn current_prefetcher(&self) -> Option<Rc<PresentationPrefetcher>> {
        self.viewing.prefetcher.borrow().clone()
    }

    /// The GPU cache, cloned out of its cell (a cell that is being written counts as a missing cache).
    fn current_cache(&self) -> Option<Rc<WindowImageCache>> {
        self.cache.try_borrow().ok().and_then(|cache| cache.clone())
    }

    /// Composer, cache and prefetch errors are logged, never thrown (the C# exceptions were caught by `Present`).
    fn log_viewing_failure(&self, what: &str, error: &dyn Debug) {
        self.log.error(&format!("{what}: {error:?}"), None);
    }

    /// The job of a finished prefetch lookup, on the UI thread: `prefetcher.apply_lookup(generation, &found)`; an `Err` is logged.
    /// Rust-only: dropped while the window is minimised, or a late retry would fill the GPU memory that was just released.
    fn apply_prefetch_lookup(&self, generation: u64, found: &[Option<Arc<PixelBuffer>>]) {
        if self.viewing.client_hidden.get() {
            return;
        }
        let Some(prefetcher) = self.current_prefetcher() else {
            return;
        };
        if let Err(error) = prefetcher.apply_lookup(generation, found) {
            self.log_viewing_failure("Prefetch lookup failed", &error);
        }
    }

    /// C# `InitializeViewing(frameClock)` (lines 46-59), called from the constructor before a surface exists: the pacer `Degraded` event logs
    /// "Present(1) blocked the UI thread; the shell now presents without waiting for vblank (WP-21)." as a warning (the `FramePacer` has no event;
    /// `present` logs once when `observe_present` first returns `true`); subscribes `CacheCleared` on `vm.preview_service()` with a `Send` listener that posts
    /// `clear_gpu_cache` (default priority) through `post_to_window`. (`ImageChanging`, the compare and navigation `PropertyChanged` subscriptions are gone:
    /// they are steps of `apply_changes`.)
    pub(super) fn initialize_viewing(&self) {
        let service = Arc::clone(self.view_model.borrow().preview_service());
        let dispatcher = self.dispatcher.clone();
        let id = self.id;
        // the listener runs on whatever thread called `clear_cache`; it holds only `Send` data and posts to the UI thread.
        let subscription = service.subscribe_cache_cleared(Arc::new(move || {
            post_to_window(&dispatcher, id, UiPriority::Normal, MainWindowInner::clear_gpu_cache);
        }));
        *self.viewing.cache_cleared.borrow_mut() = Some(subscription);
    }

    /// The hub's `ImageChanged` handler (C# `OnImageChanged` -> `HandleImageChanged`): pushes a [`PendingImage`] and posts a safety-net job at `UiPriority::Render`
    /// that calls `drain_pending_images` (a hub call whose caller forgot `apply_changes` is still handled). Does not touch the view model.
    pub(super) fn on_hub_image_changed(&self, image: Option<&PlatformImage>, is_file_change: bool) {
        // only the queue; the view model may be borrowed right now.
        self.viewing.pending_images.borrow_mut().push_back(PendingImage {
            buffer: image.and_then(PlatformImage::as_pixels).cloned(),
            is_file_change,
        });
        let weak = self.weak_self.clone();
        let job: LocalJob = Box::new(move || {
            if let Some(window) = weak.upgrade() {
                if !window.disposed.get() {
                    window.drain_pending_images();
                }
            }
        });
        self.poster.post(UiPriority::Render, job);
    }

    /// Handles every queued image in FIFO order with [`handle_image_changed`](Self::handle_image_changed). Called by `apply_changes` (step 2) and by the
    /// safety-net job; re-entrant calls (the first-image `render_now` can raise messages) find the queue already popped.
    pub(super) fn drain_pending_images(&self) {
        loop {
            // The borrow ends before the handler runs (it can render and re-enter).
            let next = self.viewing.pending_images.borrow_mut().pop_front();
            let Some(pending) = next else {
                break;
            };
            self.handle_image_changed(pending.buffer, pending.is_file_change);
        }
    }

    /// C# `AttachViewing()` (62-73): builds `PresentationComposer::new(cache, frame_clock, invalidate, schedule_on_ui, ComposerOptions::default())` (invalidate =
    /// `window.invalidate`, `schedule_on_ui` = `poster.post_after`) and `PresentationPrefetcher::new(cache, MainWindowPrefetchHost)`, then
    /// [`attach_viewing_with`](Self::attach_viewing_with).
    pub(super) fn attach_viewing(&self) {
        let Some(cache) = self.current_cache() else {
            return;
        };
        let weak = self.weak_self.clone();
        let invalidate: Rc<dyn Fn()> = Rc::new(move || {
            if let Some(window) = weak.upgrade() {
                window.window.invalidate();
            }
        });
        let poster = self.poster.clone();
        let schedule_on_ui: ScheduleOnUi = Rc::new(move |delay, job| {
            poster.post_after(delay, UiPriority::Background, job);
        });
        let status: Rc<dyn PrefetchStatus> = cache.clone();
        let composer = Rc::new(PresentationComposer::new(
            status,
            Rc::clone(&self.frame_clock),
            invalidate,
            schedule_on_ui,
            ComposerOptions::default(),
        ));
        let prefetch_cache: Rc<dyn PrefetchCache> = cache;
        let host = Rc::new(MainWindowPrefetchHost {
            window: self.weak_self.clone(),
        });
        let prefetcher = Rc::new(PresentationPrefetcher::new(prefetch_cache, host));
        self.attach_viewing_with(composer, prefetcher);
        self.register_colour();
    }

    /// Rust-only (C3): adds the colour feature, once, and asks for the tables of this window. Posted: attaching the
    /// renderer must not run the view model.
    fn register_colour(&self) {
        if self
            .features
            .borrow()
            .iter()
            .any(|feature| feature.name() == COLOUR_FEATURE)
        {
            return;
        }
        self.features.borrow_mut().push(Rc::new(ColourFeature {
            window: self.weak_self.clone(),
            applied: RefCell::default(),
        }));
        let weak = self.weak_self.clone();
        // A changed Windows profile sends no reliable message: activation asks again, for every window.
        self.window.subscribe(
            ShellWindowEvent::Activated,
            Box::new(move || {
                if let Some(window) = weak.upgrade() {
                    post_to_window(
                        &window.dispatcher,
                        window.id,
                        UiPriority::Background,
                        Self::refresh_all_colour,
                    );
                }
            }),
        );
        post_to_window(&self.dispatcher, self.id, UiPriority::Background, Self::refresh_colour);
    }

    /// Rust-only (C3): the tables of this window, for the monitor it is on now.
    fn refresh_colour(&self) {
        if self.disposed.get() || self.window.is_destroyed() {
            return;
        }
        let hwnd = self.window.hwnd();
        self.update_view_model(|view_model| view_model.proof_window_shown(ColourWindow::Main, hwnd));
    }

    fn refresh_all_colour(&self) {
        if self.disposed.get() || self.window.is_destroyed() {
            return;
        }
        self.update_view_model(MainViewModel::proof_refresh);
    }

    fn report_colour_failure(&self) {
        self.update_view_model(MainViewModel::proof_effect_failed);
    }

    /// The part of `attach_viewing` after construction, so tests can inject composers and prefetchers built over fakes: store both, subscribe `CurrentChanged` ->
    /// `on_composer_current_changed` and `PlanChanged` -> `on_prefetch_plan_changed` (closures with a `Weak`), and `composer.set(image)` when `image` exists and is not disposed.
    pub(super) fn attach_viewing_with(
        &self,
        composer: Rc<PresentationComposer>,
        prefetcher: Rc<PresentationPrefetcher>,
    ) {
        *self.viewing.composer.borrow_mut() = Some(Rc::clone(&composer));
        *self.viewing.prefetcher.borrow_mut() = Some(Rc::clone(&prefetcher));
        let weak = self.weak_self.clone();
        let composer_id = composer.subscribe_current_changed(Rc::new(move || {
            if let Some(window) = weak.upgrade() {
                window.on_composer_current_changed();
            }
        }));
        self.viewing.composer_subscription.set(Some(composer_id));
        let weak = self.weak_self.clone();
        let prefetcher_id = prefetcher.subscribe_plan_changed(Rc::new(move || {
            if let Some(window) = weak.upgrade() {
                window.on_prefetch_plan_changed();
            }
        }));
        self.viewing.prefetcher_subscription.set(Some(prefetcher_id));
        // A bitmap that arrived before the renderer existed.
        let existing = self.image.borrow().clone().filter(|buffer| !buffer.is_disposed());
        if existing.is_some() {
            composer.set(existing);
        }
    }

    /// C# `DisposeViewing()` (75-88), idempotent: drop the cache-cleared subscription, unsubscribe from composer and prefetcher, `composer.dispose()`, composer
    /// and prefetcher to `None`, clear the pending-image queue.
    pub(super) fn dispose_viewing(&self) {
        let cache_cleared = self.viewing.cache_cleared.borrow_mut().take();
        drop(cache_cleared);
        let composer = self.viewing.composer.borrow_mut().take();
        let prefetcher = self.viewing.prefetcher.borrow_mut().take();
        if let (Some(prefetcher), Some(id)) = (prefetcher.as_ref(), self.viewing.prefetcher_subscription.take()) {
            prefetcher.unsubscribe_plan_changed(id);
        }
        if let Some(composer) = composer.as_ref() {
            if let Some(id) = self.viewing.composer_subscription.take() {
                composer.unsubscribe_current_changed(id);
            }
            composer.dispose();
        }
        self.viewing.pending_images.borrow_mut().clear();
    }

    /// C# `OnImageChanging(sender, e)` (96-111): synchronous, BEFORE the new bitmap replaces the old one, so the last presented frame can freeze for the
    /// crossfade. Does nothing when disposed, without a composer, or when `!is_file_change`; `settings.image_transition == None` -> nothing; else
    /// `composer.begin_crossfade(clamp(settings.image_transition_ms, MIN, MAX) ms)` (an `Err` is logged).
    pub(super) fn on_image_changing(&self, is_file_change: bool) {
        if self.disposed.get() || !is_file_change {
            return;
        }
        let Some(composer) = self.current_composer() else {
            return;
        };
        let Ok(view_model) = self.view_model.try_borrow() else {
            return;
        };
        let settings = view_model.settings();
        drop(view_model);
        let Some(duration) = crossfade_duration(settings.image_transition, settings.image_transition_ms) else {
            return;
        };
        if let Err(error) = composer.begin_crossfade(duration) {
            self.log_viewing_failure("Crossfade could not start", &error);
        }
    }

    /// C# `HandleImageChanged(image, isFileChange)` (114-139). Without a composer: `image = buffer`. With one: `replace = composer.set_incoming(buffer,
    /// is_file_change, DEFER_UPLOAD_BYTES)` (an `Err` is logged and counts as `false`); `replace` -> `image = composer.current()`; `update_retained()`. Then
    /// `viewport.invalidate_layout()`, `window.invalidate()`, and when an image exists, the window is not disposed and `!first_image_drawn`: `render_now()` IN
    /// THIS CALL (the "first image drawn" mark must not wait for the next frame tick).
    pub(super) fn handle_image_changed(&self, image: Option<Arc<PixelBuffer>>, is_file_change: bool) {
        if let Some(composer) = self.current_composer() {
            let replace = match composer.set_incoming(image, is_file_change, DEFER_UPLOAD_BYTES) {
                Ok(replace) => replace,
                Err(error) => {
                    self.log_viewing_failure("Image could not be handed to the composer", &error);
                    false
                }
            };
            if replace {
                *self.image.borrow_mut() = composer.current();
            }
            // After `set_incoming`: a pending upgrade must be in the retained set before the cache can evict it.
            self.update_retained();
        } else {
            *self.image.borrow_mut() = image;
        }
        self.viewport.invalidate_layout();
        self.window.invalidate();
        let has_image = self.image.borrow().is_some();
        if has_image && !self.disposed.get() && !self.frame.first_image_drawn.get() {
            // The first image is drawn IN this turn; its mark does not wait for the next frame tick.
            self.render_now();
        }
    }

    /// C# `OnComposerCurrentChanged` (142-147): `image = composer.current()`; `viewport.invalidate_layout()`; `update_retained()`.
    pub(super) fn on_composer_current_changed(&self) {
        let current = self.current_composer().and_then(|composer| composer.current());
        *self.image.borrow_mut() = current;
        self.viewport.invalidate_layout();
        self.update_retained();
    }

    /// C# `OnCompareChanged` (149-158): unless disposed, `update_retained()` and `window.invalidate()`.
    pub(super) fn on_compare_changed(&self) {
        if self.disposed.get() {
            return;
        }
        self.update_retained();
        self.window.invalidate();
    }

    /// C# `OnNavigationChanged` for `CurrentIndex` (160-168): unless disposed or without a prefetcher, `prefetcher.navigated(vm.current_index(), vm.total_files())`.
    pub(super) fn on_navigation_changed(&self) {
        if self.disposed.get() {
            return;
        }
        let Some(prefetcher) = self.current_prefetcher() else {
            return;
        };
        let (index, count) = {
            let Ok(view_model) = self.view_model.try_borrow() else {
                return;
            };
            (
                view_model.current_index(),
                i32::try_from(view_model.total_files()).unwrap_or(i32::MAX),
            )
        };
        prefetcher.navigated(index, count);
    }

    /// C# `OnPrefetchPlanChanged` (170): `update_retained()`.
    pub(super) fn on_prefetch_plan_changed(&self) {
        self.update_retained();
    }

    /// C# `UpdateRetained()` (176-208): needs a cache and a composer; ids = `composer.collect_retained_ids` + `prefetcher.planned_ids()` + (compare visible)
    /// the ids of the left and right bitmaps that are not disposed; `cache.retain(&ids)` (an `Err` is logged, not thrown).
    pub(super) fn update_retained(&self) {
        let (Some(cache), Some(composer)) = (self.current_cache(), self.current_composer()) else {
            return;
        };
        let mut ids = BTreeSet::new();
        composer.collect_retained_ids(&mut ids);
        if let Some(prefetcher) = self.current_prefetcher() {
            ids.extend(prefetcher.planned_ids());
        }
        // A modal command holds the mutable borrow while its nested loop runs: retaining is housekeeping, the next change retains again.
        let compare_ids = {
            let Ok(view_model) = self.view_model.try_borrow() else {
                return;
            };
            let compare = view_model.compare();
            if let Some(paint) = survey_paint(&view_model) {
                compare_retained_ids(paint.images.each_ref().map(Option::as_ref))
            } else if view_model.multi_view_visible() {
                let pixels = |image: Option<&Arc<DecodedImage>>| {
                    image.and_then(|image| image.platform_image().as_pixels().cloned())
                };
                // What is drawn: an original in use replaces its preview, which may then be evicted (C4).
                let left = pixels(compare.left_shown());
                let right = pixels(compare.right_shown());
                compare_retained_ids([left.as_ref(), right.as_ref()])
            } else {
                Vec::new()
            }
        };
        ids.extend(compare_ids);
        let ids: Vec<i64> = ids.into_iter().collect();
        if let Err(error) = cache.retain(&ids) {
            self.log_viewing_failure("GPU cache retain failed", &error);
        }
    }

    /// C# `ClearGpuCache()` (214-225), posted by the cache-cleared listener and (Rust-only) run when the client area
    /// becomes empty: unless disposed, `gpu_cache_clear_count += 1`, `cache.clear()`,
    /// `composer.cancel_crossfade()`, `window.invalidate()`. (INV-2: a GPU bitmap must not outlive the RAM entry; the current image still has its CPU buffer
    /// and is uploaded again by the next frame.)
    pub(super) fn clear_gpu_cache(&self) {
        if self.disposed.get() {
            return;
        }
        let count = &self.viewing.gpu_cache_clear_count;
        count.set(count.get().saturating_add(1));
        if let Some(cache) = self.current_cache() {
            cache.clear();
        }
        if let Some(thumbnails) = self.thumbnail_cache() {
            thumbnails.clear();
        }
        if let Some(composer) = self.current_composer() {
            composer.cancel_crossfade();
        }
        self.window.invalidate();
    }

    /// The compare state as a paint reads it. The view model is not lent out; the borrow ends with the clones. A modal command (`show_settings`)
    /// holds the mutable borrow for its whole nested message loop and that loop paints (C# has no lock: the paint reads the object as it is):
    /// `try_borrow` then falls back to the compare state of the last frame that could read it, instead of panicking on the UI thread.
    fn compare_paint(&self) -> ComparePaintSnapshot {
        match self.view_model.try_borrow() {
            Ok(view_model) => {
                let compare = view_model.compare();
                let snapshot = (
                    view_model.multi_view_visible(),
                    compare.left_shown().cloned(),
                    compare.right_shown().cloned(),
                    compare.is_left_selected(),
                    compare.is_right_selected(),
                    compare.view(),
                    survey_paint(&view_model),
                );
                *self.viewing.compare_paint_cache.borrow_mut() = snapshot.clone();
                snapshot
            }
            Err(_) => self.viewing.compare_paint_cache.borrow().clone(),
        }
    }

    /// Rust-only: the cells the main window draws for Compare or the survey now; `None` while it shows one photo.
    #[allow(dead_code)] // For the second window, which is not wired yet.
    pub(crate) fn main_cells(&self) -> Option<MainCells> {
        let (visible, left, right, left_selected, right_selected, view, survey) = self.compare_paint();
        if !visible {
            return None;
        }
        if let Some(paint) = survey {
            return Some(MainCells {
                images: paint.images[..paint.count].to_vec(),
                selected: Some(paint.selected),
                view: SyncView::fit(),
            });
        }
        let pixels =
            |image: Option<Arc<DecodedImage>>| image.and_then(|image| image.platform_image().as_pixels().cloned());
        let selected = if left_selected {
            Some(0)
        } else {
            right_selected.then_some(1)
        };
        Some(MainCells {
            images: vec![pixels(left), pixels(right)],
            selected,
            view,
        })
    }

    /// C# `DrawPresentation(context)` (229-261): without a composer nothing. `inputs` from the viewer (`effective_scaling_quality`, `scaling_quality`), the
    /// viewport (`image_origin`, `image_actual_width/height`), the image area (`client_size_dip` converted to `pr_app`'s `SizeD`, `dpi_scale`) and `vm.compare()`
    /// (short borrow); `frame = composer.draw(context, &inputs)` (an `Err` is logged and the frame goes on). `image_drawn_in_frame = true` when `frame.main_drawn`
    /// and `composer.current()` is the image the presenter assigned (`Arc::ptr_eq` with `hub.current_image()`'s pixels), else when `frame.compare_images > 0`.
    pub(super) fn draw_presentation(&self, context: &mut dyn DrawContext) {
        let Some(composer) = self.current_composer() else {
            return;
        };
        let (effective_quality, compare_quality) = {
            let viewer = self.viewer.borrow();
            (viewer.effective_scaling_quality(), viewer.scaling_quality())
        };
        let origin = self.viewport.image_origin();
        let destination = RectD {
            x: origin.x,
            y: origin.y,
            width: self.viewport.image_actual_width(),
            height: self.viewport.image_actual_height(),
        };
        let (compare_visible, left, right, left_selected, right_selected, compare_view, survey) = self.compare_paint();
        let client = self.area_window.client_size_dip();
        let inputs = PresentationInputs {
            viewport: SizeD {
                width: client.width,
                height: client.height,
            },
            main_destination: destination,
            effective_quality,
            compare_quality,
            dpi_scale: self.window.dpi_scale(),
            compare_visible,
            compare: CompareFrame {
                left: left
                    .as_ref()
                    .and_then(|image| image.platform_image().as_pixels())
                    .map(AsRef::as_ref),
                right: right
                    .as_ref()
                    .and_then(|image| image.platform_image().as_pixels())
                    .map(AsRef::as_ref),
                left_selected,
                right_selected,
            },
        };
        // Rust-only (C8): the survey cells take the place of the two compare cells, always at Fit.
        let cells = survey
            .as_ref()
            .map(|paint| paint.images.each_ref().map(Option::as_deref));
        let grid = survey.as_ref().zip(cells.as_ref()).map(|(paint, images)| GridFrame {
            images: &images[..paint.count],
            selected: Some(paint.selected),
        });
        composer.set_compare_view(if grid.is_some() { SyncView::fit() } else { compare_view });
        let drawn = composer.draw_with_grid(context, &inputs, grid.as_ref());
        if composer.take_table_failure() {
            post_to_window(
                &self.dispatcher,
                self.id,
                UiPriority::Normal,
                Self::report_colour_failure,
            );
        }
        let frame = match drawn {
            Ok(frame) => frame,
            Err(error) => {
                // The composer popped its clips before reporting, so the frame can still end.
                self.log_viewing_failure("Presentation draw failed", &error);
                return;
            }
        };
        let hub_image = self.hub.current_image();
        let hub_pixels = hub_image.as_ref().and_then(PlatformImage::as_pixels);
        let current = composer.current();
        if frame_contains_assigned_image(&frame, current.as_ref(), hub_pixels) {
            self.frame.image_drawn_in_frame.set(true);
        }
    }

    /// Rust-only: before a compare frame, asks the features how much room the status panel needs below the compare panel and gives
    /// the answer to the composer and the scroll bars. Nothing outside compare (no second overlay layout on the review path).
    pub(super) fn update_compare_bottom(&self, features: &[Rc<dyn MainWindowFeature>]) {
        let Ok(shown) = self.view_model.try_borrow().map(|view_model| {
            view_model
                .multi_view_visible()
                .then(|| (view_model.survey().is_open(), view_model.compare().geometry()))
        }) else {
            return;
        };
        let Some((survey_open, geometry)) = shown else {
            return;
        };
        let bottom = features
            .iter()
            .find_map(|feature| feature.compare_bottom_margin())
            .unwrap_or(layout::PANEL_BOTTOM_MARGIN);
        self.viewing.compare_bottom.set(bottom);
        if let Some(composer) = self.current_composer() {
            composer.set_compare_bottom_margin(bottom);
        }
        let bars = self.scroll_bars.bars.try_borrow().ok().and_then(|bars| bars.clone());
        if let Some(bars) = bars {
            bars.set_compare_bottom_margin(bottom);
        }
        // Window size, DPI and status panel height all reach a frame: tell the view model when the cells moved (C4).
        // The survey has no synced view to tell.
        if !survey_open && self.compare_cells(bottom).is_some_and(|cells| geometry != Some(cells)) {
            self.post_compare_layout();
        }
    }

    /// The contents of the two compare cells and the DPI scale; `None` while the cells have no room (a minimised window
    /// keeps the originals).
    fn compare_cells(&self, bottom: f64) -> Option<([RectD; 2], f64)> {
        let client = self.area_window.client_size_dip();
        let contents = [CompareSide::Left, CompareSide::Right].map(|side| layout::content_above(client, side, bottom));
        contents
            .iter()
            .all(|content| content.width > 0.0 && content.height > 0.0)
            .then(|| (contents, self.window.dpi_scale()))
    }

    /// Posted: a paint must not change the view model.
    fn post_compare_layout(&self) {
        let weak = self.weak_self.clone();
        let job: LocalJob = Box::new(move || {
            let Some(window) = weak.upgrade() else {
                return;
            };
            // A modal command holds the view model: a later frame asks again.
            if window.disposed.get() || window.view_model.try_borrow_mut().is_err() {
                return;
            }
            if let Some((contents, dpi_scale)) = window.compare_cells(window.compare_bottom_margin()) {
                window.update_view_model(|view_model| view_model.compare_layout_changed(contents, dpi_scale));
            }
        });
        self.poster.post(UiPriority::Render, job);
    }

    /// Rust-only: the room below the compare panel on screen.
    pub(crate) fn compare_bottom_margin(&self) -> f64 {
        self.viewing.compare_bottom.get()
    }

    /// C# `TrySelectCompareAt` (267-285): not disposed and compare visible; `layout::hit_test(client_size_dip, point)`: Left -> select left, Right ->
    /// select right (through the view model, `MainViewModel` has no public selector yet), result `true`; otherwise `false`.
    pub(super) fn try_select_compare_at(&self, client_dip: PointD) -> bool {
        if self.disposed.get()
            || !self
                .view_model
                .try_borrow()
                .is_ok_and(|view_model| view_model.multi_view_visible())
        {
            return false;
        }
        let client = self.area_window.client_size_dip();
        // Rust-only (C8).
        let survey_cells = self
            .view_model
            .try_borrow()
            .map_or(0, |view_model| view_model.survey().cells().len());
        if survey_cells > 0 {
            let bottom = self.viewing.compare_bottom.get();
            let Some(index) = layout::hit_test_cells_above(client, survey_cells, client_dip, bottom) else {
                return false;
            };
            self.update_view_model(|view_model| view_model.survey_select(index));
            return true;
        }
        match layout::hit_test_above(client, client_dip, self.viewing.compare_bottom.get()) {
            Some(CompareSide::Left) => {
                self.update_view_model(|view_model| view_model.select_compare_left());
                true
            }
            Some(CompareSide::Right) => {
                self.update_view_model(|view_model| view_model.select_compare_right());
                true
            }
            None => false,
        }
    }
}

impl MainWindow {
    /// C# `GpuCacheClearCount`.
    pub fn gpu_cache_clear_count(&self) -> i32 {
        self.inner.viewing.gpu_cache_clear_count.get()
    }

    /// C# `Composer` (tests and other packs).
    pub fn composer(&self) -> Option<Rc<PresentationComposer>> {
        self.inner.current_composer()
    }

    /// C# `Prefetcher`.
    pub fn prefetcher(&self) -> Option<Rc<PresentationPrefetcher>> {
        self.inner.current_prefetcher()
    }

    /// A new `PrefetchHost` over this window (the same type the prefetcher of `attach_renderer` uses), so tests can drive `path_at`, `start_lookup` and
    /// `schedule_retry` directly. Holds only a `Weak`: it never keeps the window alive and does nothing once the window is gone.
    pub fn prefetch_host(&self) -> Rc<dyn PrefetchHost> {
        Rc::new(MainWindowPrefetchHost {
            window: self.inner.weak_self.clone(),
        })
    }

    /// C# `Stats`: runs `f` on the frame statistics.
    pub fn with_stats<R>(&self, f: impl FnOnce(&mut FrameStats) -> R) -> R {
        f(&mut self.inner.viewing.stats.borrow_mut())
    }

    /// C# `Pacer`: runs `f` on the frame pacer.
    pub fn with_pacer<R>(&self, f: impl FnOnce(&mut FramePacer) -> R) -> R {
        f(&mut self.inner.viewing.pacer.borrow_mut())
    }

    /// C# `TrySelectCompareAt(PointD clientDip)` (`internal`; the pointer input calls it).
    pub fn try_select_compare_at(&self, client_dip: PointD) -> bool {
        self.inner.try_select_compare_at(client_dip)
    }
}
