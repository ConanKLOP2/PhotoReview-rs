//! Port of `PhotoReview.App.Shared/Coordinators/ZoomDetailLoader.cs` (310 lines): the on-demand full-resolution decode of the CURRENT image while the viewer is zoomed (ADR 0008). UI-thread only, no `async`: the decode waits on a worker (`BackgroundRunner`) that puts the outcome into the loader's [`CompletionInbox`], and [`ZoomDetailLoader::pump`] re-checks the navigation generation (INV-1, INV-9) and the target / load identity.
//! The C# callbacks (`_show`, `OriginalShown`, `RawDecodeIndicatorChanged`) are returned as [`ZoomDetailEffect`] values in the order C# invoked them; target / load / indicator identity is a monotonically increasing `u64` (C# `ReferenceEquals`).
//! Also defined here and reused by the presenter files: [`CompletionInbox`], [`BackgroundRunner`] / [`ThreadRunner`], [`WakeFn`], [`same_platform_image`].
use std::collections::VecDeque;
use std::fmt;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

use pr_core::abstractions::FileStat;
use pr_core::catalog::generation::GenerationClock;
use pr_core::catalog::types::is_raw_path;
use pr_core::sync::CancelToken;
use pr_imaging::cache_key::{ImageCacheKey, normalize_key_path};
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::service::{PreviewImage, PreviewImageService, PreviewResult};

use crate::misc::app_log::AppLog;

// ---- Shared seams (used by the presenter units too) -------------------------------------------------------------------

/// Called on any thread whenever a completion was put into an inbox ("the UI thread has work"). The shell implements it as
/// `UiScheduler::post(|| pump)`; tests count calls. It must not block and must not call back into the inbox owner.
pub type WakeFn = Arc<dyn Fn() + Send + Sync>;

/// Runs the blocking `work` of a worker job and turns a panic into the job's own failure result (`on_panic` gets the panic text),
/// so the job still sends its completion event and the coordinator releases its phase / slot / pending count (a worker reports a panic as an error; C# a faulted `Task` continuation still runs). The non-panic path is `work()` unchanged.
pub fn catch_job<T>(work: impl FnOnce() -> T, on_panic: impl FnOnce(String) -> T) -> T {
    std::panic::catch_unwind(std::panic::AssertUnwindSafe(work))
        .unwrap_or_else(|payload| on_panic(pr_core::abstractions::panic_message(payload.as_ref())))
}

/// A unit of blocking work for a worker thread.
pub type BackgroundJob = Box<dyn FnOnce() + Send + 'static>;

/// Runs blocking work (a `PreviewHandle::wait`, a stat, a hash, a delay) off the UI thread. Production: [`ThreadRunner`]
/// (one named `std::thread` per job). Tests inject an inline or queued runner so no wall-clock time is involved.
pub trait BackgroundRunner: Send + Sync {
    /// Runs `job` somewhere else than the caller's stack frame. `name` is the thread name for the production runner.
    fn run(&self, name: &'static str, job: BackgroundJob);
}

/// Production [`BackgroundRunner`]: `std::thread::Builder::new().name(name).spawn(job)`. A spawn failure is logged with
/// `AppLog` and the job runs inline on the caller, so its completion event is still sent (a dropped job would leave a file
/// action in flight with the gate held).
#[derive(Debug, Default, Clone, Copy)]
pub struct ThreadRunner;

impl BackgroundRunner for ThreadRunner {
    fn run(&self, name: &'static str, job: BackgroundJob) {
        run_with_spawner(
            |name, body| std::thread::Builder::new().name(name.to_owned()).spawn(body).map(drop),
            name,
            job,
        );
    }
}

/// `ThreadRunner::run` with the thread spawn injected (tests make it fail).
fn run_with_spawner(
    spawn: impl FnOnce(&'static str, BackgroundJob) -> std::io::Result<()>,
    name: &'static str,
    job: BackgroundJob,
) {
    // `spawn` consumes the closure even when it fails, so the job sits in a shared slot that either side can take.
    let slot = Arc::new(Mutex::new(Some(job)));
    let worker_slot = Arc::clone(&slot);
    let body: BackgroundJob = Box::new(move || {
        let job = worker_slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(job) = job {
            job();
        }
    });
    if let Err(error) = spawn(name, body) {
        AppLog::global().error(&format!("Could not start the worker thread {name}"), Some(&error));
        // The job is the only sender of the completion event (file-action gate release, INV-5 restore): run it inline.
        let job = slot.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(job) = job {
            job();
        }
    }
}

#[cfg(test)]
mod thread_runner_tests {
    use super::*;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn job_still_runs_when_the_thread_spawn_fails() {
        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        run_with_spawner(
            |_, _| Err(std::io::Error::other("spawn failed")),
            "test-worker",
            Box::new(move || flag.store(true, Ordering::SeqCst)),
        );
        assert!(ran.load(Ordering::SeqCst), "the completion-producing job was dropped");
    }
}

/// Worker-to-UI mailbox (C# `Task` continuation resumed on the UI context). `send` is called on workers, `drain` on the UI thread.
/// Cloning shares the same queue.
pub struct CompletionInbox<T> {
    shared: Arc<InboxShared<T>>,
}

struct InboxShared<T> {
    queue: Mutex<VecDeque<T>>,
    ready: Condvar,
    wake: WakeFn,
}

impl<T> Clone for CompletionInbox<T> {
    fn clone(&self) -> Self {
        Self {
            shared: Arc::clone(&self.shared),
        }
    }
}

impl<T> fmt::Debug for CompletionInbox<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CompletionInbox").finish_non_exhaustive()
    }
}

impl<T> CompletionInbox<T> {
    /// An empty inbox that calls `wake` after every `send`.
    pub fn new(wake: WakeFn) -> Self {
        Self {
            shared: Arc::new(InboxShared {
                queue: Mutex::new(VecDeque::new()),
                ready: Condvar::new(),
                wake,
            }),
        }
    }

    /// Appends `event`, wakes a thread blocked in [`wait_ready`](Self::wait_ready), then calls the wake function (outside the lock).
    pub fn send(&self, event: T) {
        {
            let mut queue = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
            queue.push_back(event);
        }
        self.shared.ready.notify_all();
        (self.shared.wake)();
    }

    /// Takes every queued event in arrival order (UI thread).
    pub fn drain(&self) -> Vec<T> {
        let mut queue = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
        queue.drain(..).collect()
    }

    /// Number of queued events.
    pub fn len(&self) -> usize {
        self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner).len()
    }

    /// True when nothing is queued.
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Blocks until an event is queued or `timeout` elapsed; true when an event is queued. Hang guard for tests and probes
    /// (AGENTS.md: no fixed-delay asserts); never call it on the UI thread of the app.
    pub fn wait_ready(&self, timeout: Duration) -> bool {
        let queue = self.shared.queue.lock().unwrap_or_else(PoisonError::into_inner);
        let (queue, _) = self
            .shared
            .ready
            .wait_timeout_while(queue, timeout, |queue| queue.is_empty())
            .unwrap_or_else(PoisonError::into_inner);
        !queue.is_empty()
    }
}

/// C# `ReferenceEquals(a.PlatformImage, b.PlatformImage)`: same pixel buffer allocation (`Arc::ptr_eq`), or the same opaque
/// object. Never compares pixel contents. Different variants are never the same image.
pub fn same_platform_image(a: &PlatformImage, b: &PlatformImage) -> bool {
    match (a, b) {
        (PlatformImage::Pixels(a), PlatformImage::Pixels(b)) => Arc::ptr_eq(a, b),
        (PlatformImage::Opaque(a), PlatformImage::Opaque(b)) => std::ptr::addr_eq(Arc::as_ptr(a), Arc::as_ptr(b)),
        _ => false,
    }
}

/// What is left of a start delay that ends at `not_before`.
fn remaining_delay(not_before: Option<Instant>, now: Instant) -> Duration {
    not_before.map_or(Duration::ZERO, |at| at.saturating_duration_since(now))
}

// ---- Public types of the loader ---------------------------------------------------------------------------------------------

/// C# `ZoomDetailRefreshResult`: what `Refresh` did about resolution. Discriminants are the C# values.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ZoomDetailRefreshResult {
    /// The shown bitmap is already the full-resolution image (or there is no image): nothing to load.
    AlreadyFullResolution = 0,
    /// The preview already has at least as many pixels as the screen shows: nothing to load.
    PreviewSufficient = 1,
    /// The held original was put on screen at once.
    ShowedOriginal = 2,
    /// A full-resolution decode started; it replaces the preview when done.
    LoadingOriginal = 3,
    /// Like `LoadingOriginal`, after an earlier decode of this image had failed.
    RetryingOriginal = 4,
}

/// What a loader call asks its caller to do, in the order the C# code invoked the callbacks.
#[derive(Debug, Clone)]
pub enum ZoomDetailEffect {
    /// C# `_show(image, w, h)`: display this platform image with this original size (preview: the preview's recorded original
    /// size; held original: ITS OWN pixel size, ADR 0008 amendment R4). The presenter wraps it in `ShowZoomDetailImage`.
    ShowImage {
        image: PlatformImage,
        original_width: i32,
        original_height: i32,
    },
    /// C# event `OriginalShown(path)`: raised right after the original replaced the preview (measure seam).
    OriginalShown { path: String },
    /// C# event `RawDecodeIndicatorChanged(visible)`: raised only when the visibility really changed.
    RawDecodeIndicatorChanged { visible: bool },
}

/// Effects of one call (C# callbacks), possibly empty.
pub type ZoomDetailEffects = Vec<ZoomDetailEffect>;

/// How long a RAW full decode runs before its indicator shows (C# `TimeSpan.FromMilliseconds(300)`).
pub const RAW_INDICATOR_DELAY: Duration = Duration::from_millis(300);

/// C# `IndicatorDelay` test seam (`Func<TimeSpan, CancellationToken, Task>`), blocking form: waits `delay` or until the token
/// is cancelled; returns true when the delay elapsed, false when it was cancelled. Runs on a [`BackgroundRunner`] thread.
pub type IndicatorDelay = Arc<dyn Fn(Duration, &CancelToken) -> bool + Send + Sync>;

/// The production delay: waits in slices of at most 20 ms and re-checks the token between slices (`CancelToken` has no wait
/// primitive). Tests never use it (they inject a gate they release themselves).
pub fn default_indicator_delay() -> IndicatorDelay {
    /// Longest wait between two checks of the token.
    const SLICE: Duration = Duration::from_millis(20);
    Arc::new(|delay: Duration, cancel: &CancelToken| {
        let deadline = Instant::now() + delay;
        loop {
            if cancel.is_canceled() {
                return false;
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return true;
            }
            std::thread::sleep(remaining.min(SLICE));
        }
    })
}

/// What a worker reports back to the loader (private protocol between the worker jobs and `pump`; tests do not construct it).
pub(crate) enum ZoomDetailEvent {
    /// The decode of load `load_id` for target `target_id` ended.
    OriginalDecoded {
        load_id: u64,
        target_id: u64,
        result: PreviewResult,
    },
    /// The indicator delay of `indicator_id` elapsed (it was not cancelled).
    IndicatorElapsed { indicator_id: u64 },
}

/// C# `private sealed record Target(...)`; identity is `id`, not value equality (C# uses `ReferenceEquals`).
#[derive(Debug, Clone)]
struct Target {
    id: u64,
    token: i64,
    path: String,
    key: ImageCacheKey,
    preview: PlatformImage,
    preview_pixel_width: i32,
    original_width: i32,
    original_height: i32,
    /// Rust-only (E7): a RAW without the full decoder. Its whole embedded JPEG is worth a decode only when the photo
    /// is cropped, and keeps the sensor size.
    embedded_only: bool,
    /// Rust-only (D16): the preview of a RAW the full decoder reads already has every pixel, but not the pixels an export
    /// reads. Loaded for Develop only (see [`ZoomDetailLoader::require_full_decode`]).
    develop_only: bool,
}

/// C# `_cts` (the in-flight decode of the current target). Present = "already decoding this target" and `PendingLoad != null`.
#[derive(Debug, Clone)]
struct LoadSlot {
    id: u64,
    cancel: CancelToken,
    started: Instant,
    /// Rust-only: the start delay this decode was requested with.
    start_delay: Duration,
}

/// C# `_indicatorCts`.
#[derive(Debug, Clone)]
struct IndicatorSlot {
    id: u64,
    cancel: CancelToken,
}

/// C# `ZoomDetailLoader`.
pub struct ZoomDetailLoader {
    service: Arc<PreviewImageService>,
    clock: Arc<GenerationClock>,
    runner: Arc<dyn BackgroundRunner>,
    inbox: CompletionInbox<ZoomDetailEvent>,
    indicator_delay: IndicatorDelay,
    target: Option<Target>,
    original: Option<PreviewImage>,
    showing_original: bool,
    /// C# `double? _zoom`: `None` = Fit.
    zoom: Option<f64>,
    /// C# `_refreshHold`.
    refresh_hold: bool,
    /// Rust-only (E7): the photo on screen is cropped (see [`ZoomDetailLoader::require_original`]).
    cropped: bool,
    /// Rust-only (D16): Develop asked for the full decode of the photo on screen.
    developing: bool,
    /// Rust-only: how long the decode of a newly presented photo waits (the viewer's key-held burst delay).
    burst_delay: Duration,
    /// Rust-only: no decode of the current target starts before this.
    not_before: Option<Instant>,
    load: Option<LoadSlot>,
    /// C# `_failedToken`: navigation token whose full-resolution decode failed; -1 = none.
    failed_token: i64,
    indicator: Option<IndicatorSlot>,
    raw_indicator_visible: bool,
    next_id: u64,
}

impl fmt::Debug for ZoomDetailLoader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ZoomDetailLoader")
            .field("zoom", &self.zoom)
            .field("showing_original", &self.showing_original)
            .field("refresh_hold", &self.refresh_hold)
            .field("has_original", &self.original.is_some())
            .field("loading", &self.load.is_some())
            .finish_non_exhaustive()
    }
}

impl ZoomDetailLoader {
    /// C# `RetargetPath(long newToken, string newPath)`: the file behind the current target was renamed (same pixels). Cancels the not-yet-started decode, re-arms the target under `new_path` and `new_token` with a NEW target `id`
    /// (a decode already running for the old path must see another target and drop its pixels), keeps a held original and the shown state, moves a latched failure to the new token, and restarts the decode when zoomed without an original.
    /// No target is a no-op; a blank path is a caller bug (debug assertion).
    pub fn retarget_path(&mut self, new_token: i64, new_path: &str) -> ZoomDetailEffects {
        let Some(previous) = self.target.clone() else {
            return ZoomDetailEffects::new();
        };
        if new_path.trim().is_empty() {
            return ZoomDetailEffects::new();
        }
        let Ok(key) = previous.key.with_path(new_path) else {
            return ZoomDetailEffects::new();
        };

        let mut effects = ZoomDetailEffects::new();
        self.cancel_pending();
        self.stop_raw_decode_indicator(&mut effects);
        let id = self.next_id();
        self.target = Some(Target {
            id,
            token: new_token,
            path: new_path.to_owned(),
            key,
            ..previous.clone()
        });
        if self.failed_token == previous.token {
            self.failed_token = new_token;
        }
        self.update(&mut effects);
        effects
    }

    /// Rust-only (R7b): the file behind the current target got a new stat but kept its pixels. A target of `path` and
    /// the stat `before` is re-keyed to `after` with a new `id` (a decode still running reads for the old stat), keeps a
    /// held original and restarts the decode when zoomed without one.
    pub fn restat(&mut self, path: &str, before: FileStat, after: FileStat) -> ZoomDetailEffects {
        let mut effects = ZoomDetailEffects::new();
        let Some(previous) = self.target.clone() else {
            return effects;
        };
        let identity = |stat: FileStat| {
            (
                i64::try_from(stat.length).unwrap_or(i64::MAX),
                stat.last_write_utc.ticks(),
            )
        };
        let same_path = normalize_key_path(path).is_ok_and(|normalized| previous.key.path() == normalized);
        if !same_path || (previous.key.length(), previous.key.last_write_utc_ticks()) != identity(before) {
            return effects;
        }
        let (length, ticks) = identity(after);
        let key = previous.key.with_source_stat(length, ticks);
        self.cancel_pending();
        self.stop_raw_decode_indicator(&mut effects);
        let id = self.next_id();
        if self.failed_token == previous.token {
            self.failed_token = -1;
        }
        self.target = Some(Target { id, key, ..previous });
        self.update(&mut effects);
        effects
    }
}

impl ZoomDetailLoader {
    /// C# constructor `(previewService, clock, show, uiScheduler)`. `show` and `uiScheduler` are gone (effects + inbox); `runner`
    /// runs the decode wait and the indicator delay; `wake` is called after every completion arrived (see [`WakeFn`]).
    /// Starts nothing, reads no file. Indicator delay: [`default_indicator_delay`].
    pub fn new(
        service: Arc<PreviewImageService>,
        clock: Arc<GenerationClock>,
        runner: Arc<dyn BackgroundRunner>,
        wake: WakeFn,
    ) -> Self {
        Self {
            service,
            clock,
            runner,
            inbox: CompletionInbox::new(wake),
            indicator_delay: default_indicator_delay(),
            target: None,
            original: None,
            showing_original: false,
            zoom: None,
            refresh_hold: false,
            cropped: false,
            developing: false,
            burst_delay: Duration::ZERO,
            not_before: None,
            load: None,
            failed_token: -1,
            indicator: None,
            raw_indicator_visible: false,
            next_id: 1,
        }
    }

    /// C# `IndicatorDelay { set }` (internal test seam): replaces the 300 ms wait.
    #[must_use]
    pub fn with_indicator_delay(mut self, delay: IndicatorDelay) -> Self {
        self.indicator_delay = delay;
        self
    }

    /// Rust-only: the delay for the photos presented from now on; zero starts their decode at once.
    pub fn set_burst_delay(&mut self, delay: Duration) {
        self.burst_delay = delay;
    }

    /// C# `HeldOriginal`: the full-resolution decode held for the current image.
    pub fn held_original(&self) -> Option<&PreviewImage> {
        self.original.as_ref()
    }

    /// C# `IsShowingOriginal`.
    pub fn is_showing_original(&self) -> bool {
        self.showing_original
    }

    /// C# `PendingLoad != null`: a decode is in flight (its outcome has not been pumped yet).
    pub fn pending_load(&self) -> bool {
        self.load.is_some()
    }

    /// Rust-only: the start delay of the decode in flight, so a test can see it without waiting it out.
    pub fn pending_start_delay(&self) -> Option<Duration> {
        self.load.as_ref().map(|load| load.start_delay)
    }

    /// C# `IsRawDecodeIndicatorVisible`.
    pub fn is_raw_decode_indicator_visible(&self) -> bool {
        self.raw_indicator_visible
    }

    /// Number of worker completions waiting for [`pump`](Self::pump).
    pub fn queued_events(&self) -> usize {
        self.inbox.len()
    }

    /// Hang guard for tests: blocks until a worker completion is queued or `timeout` elapsed.
    pub fn wait_for_event(&self, timeout: Duration) -> bool {
        self.inbox.wait_ready(timeout)
    }

    /// C# `Reset()` (navigation started or the presentation was cleared): cancels the not-yet-started decode, stops the RAW
    /// indicator (effect `RawDecodeIndicatorChanged { visible: false }` when it was visible), drops the target and the held
    /// original (the ~96 MB pixels), clears `showing_original` and the refresh hold. Does NOT reset the failed-token latch.
    pub fn reset(&mut self) -> ZoomDetailEffects {
        let mut effects = ZoomDetailEffects::new();
        self.cancel_pending();
        self.stop_raw_decode_indicator(&mut effects);
        self.target = None;
        self.original = None;
        self.showing_original = false;
        self.refresh_hold = false;
        self.cropped = false;
        self.developing = false;
        self.not_before = None;
        effects
    }

    /// Rust-only (E7): the photo on screen is cropped, so Fit magnifies the part that is kept and "the preview is enough for
    /// Fit" no longer holds. The viewport is not known here, so the original is wanted at every zoom until the next `reset`.
    /// (An explicit zoom is relative to the original, so its own preview check stays right.)
    pub fn require_original(&mut self) -> ZoomDetailEffects {
        let mut effects = ZoomDetailEffects::new();
        if !self.cropped {
            self.cropped = true;
            self.update(&mut effects);
        }
        effects
    }

    /// Rust-only (D16): the photo on screen is an edited RAW in Develop, which shows what an export reads: the full
    /// decode is wanted at every zoom, also when the preview is not downscaled, until the next `reset`.
    pub fn require_full_decode(&mut self) -> ZoomDetailEffects {
        let mut effects = ZoomDetailEffects::new();
        if !self.developing {
            self.developing = true;
            self.cropped = true;
            self.update(&mut effects);
        }
        effects
    }

    /// C# `SetZoom(double?)`: `None` = Fit. A zoom different from the stored one (IEEE `!=` on the `Option`) ends the refresh
    /// hold; then `update`.
    pub fn set_zoom(&mut self, zoom: Option<f64>) -> ZoomDetailEffects {
        // A Refresh's "full resolution at Fit" lasts until the view actually changes zoom (a repeated Fit keeps it).
        if zoom != self.zoom {
            self.refresh_hold = false;
        }
        self.zoom = zoom;
        let mut effects = ZoomDetailEffects::new();
        self.update(&mut effects);
        effects
    }

    /// C# `Refresh(double effectiveZoom)`: returns one of the `ZoomDetailRefreshResult` outcomes.
    pub fn refresh(&mut self, effective_zoom: f64) -> (ZoomDetailRefreshResult, ZoomDetailEffects) {
        let mut effects = ZoomDetailEffects::new();
        // No target: the shown bitmap is already full resolution (Original mode, small source, RAW without full decode) or no image.
        let Some((token, original_width, preview_pixel_width)) = self
            .target
            .as_ref()
            .filter(|target| self.cropped || !target.embedded_only)
            .filter(|target| self.developing || !target.develop_only)
            .map(|target| (target.token, target.original_width, target.preview_pixel_width))
            .filter(|(token, _, _)| self.clock.is_navigation_current(*token))
        else {
            return (ZoomDetailRefreshResult::AlreadyFullResolution, effects);
        };
        let retried = self.failed_token == token;
        // Cleared before the early returns below: a Refresh always re-arms the retry.
        self.failed_token = -1;
        if self.showing_original {
            return (ZoomDetailRefreshResult::AlreadyFullResolution, effects);
        }
        // NaN and non-positive zooms land here, like C# `!(effectiveZoom > 0)`.
        if effective_zoom.is_nan()
            || effective_zoom <= 0.0
            || effective_zoom * f64::from(original_width) <= f64::from(preview_pixel_width)
        {
            return (ZoomDetailRefreshResult::PreviewSufficient, effects);
        }

        self.refresh_hold = true;
        // One snapshot of `held`, no second read after `update`: `showing_original` was false on entry (early return above) and
        // `update` sets it only in the branch that has `self.original`, so `held || showing_original` is `held`.
        let held = self.original.is_some();
        self.update(&mut effects);
        let result = if held {
            ZoomDetailRefreshResult::ShowedOriginal
        } else if retried {
            ZoomDetailRefreshResult::RetryingOriginal
        } else {
            ZoomDetailRefreshResult::LoadingOriginal
        };
        (result, effects)
    }

    /// C# `OnPreviewPresented(token, path, key, preview)`: `reset`, then arm a target for a downscaled preview unless the
    /// Original-mode rule says the shown bitmap is already as good as it gets; then `update`. A RAW without the full
    /// decoder is armed for a crop only (Rust-only, E7): without one it behaves as in C# and loads nothing. A RAW the
    /// full decoder reads is armed for Develop also when its preview is not downscaled (Rust-only, D16).
    pub fn on_preview_presented(
        &mut self,
        token: i64,
        path: &str,
        key: &ImageCacheKey,
        preview: &PreviewImage,
    ) -> ZoomDetailEffects {
        let mut effects = self.reset();
        if !self.burst_delay.is_zero() {
            self.not_before = Instant::now().checked_add(self.burst_delay);
        }
        let full_decoder = self.service.is_raw_full_decode_request(path);
        if !preview.downscaled() && !full_decoder {
            return effects; // already full resolution
        }
        // A RAW's shown image is only its embedded JPEG (downscaled while smaller than the sensor). Without the RAW full
        // decoder the ordinary one serves at most that whole JPEG: not worth it for a zoom (C#), but a crop keeps only a
        // part of it, so the shrunk preview is not enough then. An Original-mode key is already that whole image.
        if !full_decoder && key.is_original() {
            return effects;
        }
        let embedded_only = !full_decoder && is_raw_path(path);
        let id = self.next_id();
        self.target = Some(Target {
            id,
            token,
            path: path.to_owned(),
            key: key.clone(),
            preview: preview.platform_image().clone(),
            preview_pixel_width: preview.pixel_width(),
            original_width: preview.original_width(),
            original_height: preview.original_height(),
            embedded_only,
            develop_only: !preview.downscaled(),
        });
        self.update(&mut effects);
        effects
    }

    /// Applies every queued worker completion (decode outcomes, indicator delays) on the UI thread, in arrival order, and
    /// returns their effects. This is the C# `LoadAsync` / `ShowIndicatorAfterDelayAsync` continuation code.
    pub fn pump(&mut self) -> ZoomDetailEffects {
        let mut effects = ZoomDetailEffects::new();
        for event in self.inbox.drain() {
            match event {
                ZoomDetailEvent::OriginalDecoded {
                    load_id,
                    target_id,
                    result,
                } => self.on_original_decoded(load_id, target_id, result, &mut effects),
                ZoomDetailEvent::IndicatorElapsed { indicator_id } => {
                    self.on_indicator_elapsed(indicator_id, &mut effects);
                }
            }
        }
        effects
    }

    // ---- private, one per C# member ----

    /// The next identity of a target, load or indicator slot.
    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id = self.next_id.wrapping_add(1);
        id
    }

    /// C# `Update()`.
    fn update(&mut self, effects: &mut ZoomDetailEffects) {
        let Some(target) = self.target.clone() else {
            return;
        };
        if !self.clock.is_navigation_current(target.token) {
            return;
        }
        if (target.embedded_only && !self.cropped) || (target.develop_only && !self.developing) {
            return;
        }

        if self.zoom.is_none() && !self.refresh_hold && !self.cropped {
            if self.showing_original {
                self.showing_original = false;
                effects.push(ZoomDetailEffect::ShowImage {
                    image: target.preview,
                    original_width: target.original_width,
                    original_height: target.original_height,
                });
            }
            return;
        }

        if let Some(original) = &self.original {
            if !self.showing_original {
                // An embedded JPEG stands for the sensor: the geometry and the zoom levels do not change.
                let (width, height) = if target.embedded_only {
                    (target.original_width, target.original_height)
                } else {
                    (original.pixel_width(), original.pixel_height())
                };
                effects.push(ZoomDetailEffect::ShowImage {
                    image: original.platform_image().clone(),
                    original_width: width,
                    original_height: height,
                });
                self.showing_original = true;
                effects.push(ZoomDetailEffect::OriginalShown { path: target.path });
            }
            return;
        }

        // The preview already has at least as many pixels as the screen shows: no decode needed. (A Refresh hold was set only
        // after Refresh measured the opposite, so it skips this check.)
        if !self.refresh_hold
            && !self.developing
            && self
                .zoom
                .is_some_and(|zoom| zoom * f64::from(target.original_width) <= f64::from(target.preview_pixel_width))
        {
            return;
        }
        if self.load.is_some() {
            return; // already decoding this target
        }
        if self.failed_token == target.token {
            return;
        }

        let cancel = CancelToken::new();
        let load_id = self.next_id();
        let start_delay = remaining_delay(self.not_before, Instant::now());
        self.load = Some(LoadSlot {
            id: load_id,
            cancel: cancel.clone(),
            started: Instant::now(),
            start_delay,
        });
        if self.service.is_raw_full_decode_request(&target.path) {
            self.start_raw_decode_indicator(effects);
        }
        let service = Arc::clone(&self.service);
        let inbox = self.inbox.clone();
        let target_id = target.id;
        let (path, key) = (target.path, target.key);
        self.runner.run(
            "zoom-detail-decode",
            Box::new(move || {
                let result = catch_job(
                    || service.decode_original_after(&path, &key, &cancel, start_delay).wait(),
                    |text| Err(pr_imaging::service::PreviewError::Panicked(text)),
                );
                inbox.send(ZoomDetailEvent::OriginalDecoded {
                    load_id,
                    target_id,
                    result,
                });
            }),
        );
    }

    /// C# `LoadAsync` continuation: the code after `await DecodeOriginalAsync`, the `catch` blocks and the `finally`.
    fn on_original_decoded(
        &mut self,
        load_id: u64,
        target_id: u64,
        result: PreviewResult,
        effects: &mut ZoomDetailEffects,
    ) {
        let slot_owner = self.load.as_ref().is_some_and(|load| load.id == load_id);
        let elapsed_ms = self
            .load
            .as_ref()
            .filter(|load| load.id == load_id)
            .map_or(0, |load| load.started.elapsed().as_millis());
        let same_target = self.target.as_ref().filter(|target| target.id == target_id);
        let mut accepted = false;
        let mut failed_token = None;
        match result {
            Ok(original) => {
                // INV-1: a navigation (or a newer target) superseded this decode -- drop the pixels.
                if let Some(target) = same_target.filter(|target| self.clock.is_navigation_current(target.token)) {
                    let log = AppLog::global();
                    if log.enabled() {
                        log.info(&format!(
                            "ZoomDetail original ready token={} {}x{} ms={} path={}",
                            target.token,
                            original.pixel_width(),
                            original.pixel_height(),
                            elapsed_ms,
                            target.path
                        ));
                    }
                    self.original = Some(original);
                    accepted = true;
                }
            }
            // A cancelled decode is not a failure: no latch, nothing shown.
            Err(error) if error.is_canceled() => {}
            Err(error) => {
                // Zoom detail is best effort: on any decode failure the preview simply stays on screen.
                let (token, path) = same_target.map_or((-1, ""), |target| (target.token, target.path.as_str()));
                AppLog::global().error(
                    &format!("ZoomDetail original decode failed token={token} path={path}"),
                    Some(&error),
                );
                failed_token = same_target.map(|target| target.token);
            }
        }
        if let Some(token) = failed_token {
            self.failed_token = token;
        }
        // Only the load that still owns the slot may touch the shared state. A superseded load finishing late must not
        // kill the newer load's RAW indicator.
        if slot_owner {
            self.stop_raw_decode_indicator(effects);
            self.load = None;
        }
        if accepted {
            self.update(effects);
        }
    }

    /// C# `CancelPending()`: cancels and forgets the in-flight decode token.
    fn cancel_pending(&mut self) {
        if let Some(load) = self.load.take() {
            load.cancel.cancel();
        }
    }

    /// C# `StartRawDecodeIndicator(loadToken)`: `stop`, then a new slot and a worker that runs the delay.
    fn start_raw_decode_indicator(&mut self, effects: &mut ZoomDetailEffects) {
        self.stop_raw_decode_indicator(effects);
        let cancel = CancelToken::new();
        let indicator_id = self.next_id();
        self.indicator = Some(IndicatorSlot {
            id: indicator_id,
            cancel: cancel.clone(),
        });
        let delay = Arc::clone(&self.indicator_delay);
        let inbox = self.inbox.clone();
        self.runner.run(
            "zoom-detail-indicator",
            Box::new(move || {
                if delay(RAW_INDICATOR_DELAY, &cancel) {
                    inbox.send(ZoomDetailEvent::IndicatorElapsed { indicator_id });
                }
            }),
        );
    }

    /// C# `StopRawDecodeIndicator()` (idempotent): forget and cancel the slot, hide the indicator.
    fn stop_raw_decode_indicator(&mut self, effects: &mut ZoomDetailEffects) {
        let slot = self.indicator.take();
        self.set_raw_decode_indicator_visible(false, effects);
        if let Some(slot) = slot {
            slot.cancel.cancel();
        }
    }

    /// C# `SetRawDecodeIndicatorVisible(visible)`: pushes an effect only on a transition.
    fn set_raw_decode_indicator_visible(&mut self, visible: bool, effects: &mut ZoomDetailEffects) {
        if self.raw_indicator_visible == visible {
            return;
        }
        self.raw_indicator_visible = visible;
        effects.push(ZoomDetailEffect::RawDecodeIndicatorChanged { visible });
    }

    /// C# `ShowIndicatorAfterDelayAsync` tail (`ShowIfCurrent`): visible only when the slot is still the current one and not cancelled.
    fn on_indicator_elapsed(&mut self, indicator_id: u64, effects: &mut ZoomDetailEffects) {
        let current = self
            .indicator
            .as_ref()
            .is_some_and(|slot| slot.id == indicator_id && !slot.cancel.is_canceled());
        if current {
            self.set_raw_decode_indicator_visible(true, effects);
        }
    }
}

#[cfg(test)]
mod remaining_delay_tests {
    use super::*;

    #[test]
    fn only_a_future_instant_leaves_a_delay() {
        let now = Instant::now();
        let step = Duration::from_millis(40);
        assert_eq!(remaining_delay(None, now), Duration::ZERO);
        assert_eq!(remaining_delay(Some(now + step), now), step);
        assert_eq!(remaining_delay(Some(now), now + step), Duration::ZERO);
    }
}
