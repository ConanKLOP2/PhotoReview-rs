//! The queue/priority half of C# `PreloadScheduler.RunPreloadSchedulerAsync`: the order pass and the per-candidate
//! decision (window, headroom, fill limit, already queued, key lookup, already cached, busy back-off, remembered
//! failure).
//!
//! [`RunQueue`] is one run's single-threaded (`&mut self`), `Send` state. It never waits, starts a worker or touches the
//! scheduler's locks; the scheduler shell owns workers, the running set, wake-ups, cancellation and exit.

use std::collections::{HashMap, HashSet};
use std::error::Error;
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pr_core::abstractions::{Log, MemoryProbe};
use pr_core::catalog::types::{CatalogEntry, is_video_path};
use pr_core::diagnostics::perf::PhotoReviewPerf;
use pr_core::sync::CancelToken;
use pr_core::text::ignore_case_key;

use crate::cache_key::ImageCacheKey;
use crate::decode_types::DecodeBox;
use crate::preload_backoff::{PreloadBusyBackoff, PreviewSizeSampler};
use crate::preload_order::{PreloadOptions, PreloadWindow, build_preload_order};
use crate::ram_budget::{FolderEstimateCache, should_preload_whole_folder_estimate};

use super::policy::{
    HeadroomProbeState, LOW_RESOURCE_MAX_LEAD, LOW_RESOURCE_WINDOW, PreloadOutcome, Shape,
    WHOLE_FOLDER_CACHE_FILL_LIMIT, fill_limit_reached, fit_window, forget_unless_failed, format_paused_log,
    format_policy_log, format_skipped_cannot_stat, in_preload_window,
};
use super::target::{KeyError, PreloadTarget};

/// Rust-only (ADR-D-2026-12-24-preload-failure-memory): the files whose preload failed for good
/// ([`super::policy::is_permanent_failure`]), by the key they failed under. It outlives the run, so that the next
/// navigation does not read and decode them again. Only preload consults it: the viewer still decodes on demand.
#[derive(Debug, Default)]
pub struct PreloadFailureMemory {
    /// `pr_core::text::ignore_case_key(path)` => the key of the failed candidate.
    failed: Mutex<HashMap<String, ImageCacheKey>>,
}

impl PreloadFailureMemory {
    fn failed(&self) -> MutexGuard<'_, HashMap<String, ImageCacheKey>> {
        // A poisoned lock cannot leave the map half-written.
        self.failed.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// `path` failed for good while its identity was `key`.
    pub fn record(&self, path: &str, key: &ImageCacheKey) {
        self.failed().insert(ignore_case_key(path), key.clone());
    }

    /// `true` while `path` still has the identity it failed under; another identity (length, write time, box, backend)
    /// forgets the failure.
    pub fn should_skip(&self, path: &str, key: &ImageCacheKey) -> bool {
        let mut failed = self.failed();
        if failed.is_empty() {
            return false;
        }
        let path = ignore_case_key(path);
        match failed.get(&path) {
            Some(known) if known == key => true,
            Some(_) => {
                failed.remove(&path);
                false
            }
            None => false,
        }
    }

    /// `path` decoded after all.
    pub fn forget(&self, path: &str) {
        let mut failed = self.failed();
        if !failed.is_empty() {
            failed.remove(&ignore_case_key(path));
        }
    }

    /// Forgets the failures whose key path equals `normalized_path` ORDINALLY, like the warmed keys.
    pub fn remove_key_path(&self, normalized_path: &str) {
        self.failed().retain(|_, key| key.path() != normalized_path);
    }

    /// Forgets everything.
    pub fn clear(&self) {
        self.failed().clear();
    }
}

/// The window to build the order with and how many of its photos in the direction of travel to keep. Both are uncut
/// (`i32::MAX` kept) while the previews the window and the lead queue around `center` (cut at the ends of the folder),
/// plus the current one, fit `capacity_bytes`; otherwise they are as many as [`fit_window`] keeps below the fill limit.
/// The lead is not cut: see [`keep_ahead`].
fn fit_to_cache(
    window: PreloadWindow,
    shape: Shape,
    center: i32,
    count: i32,
    mean_bytes: f64,
    capacity_bytes: i64,
) -> (PreloadWindow, i32) {
    let after = count.saturating_sub(center).saturating_sub(1);
    let (ahead_room, behind_room) = if shape.direction < 0 {
        (center, after)
    } else {
        (after, center)
    };
    let ahead = window.forward.saturating_add(shape.lead.max(0)).min(ahead_room);
    let behind = window.backward.min(behind_room);
    let photos = i64::from(ahead) + i64::from(behind) + 1;
    if photos as f64 * mean_bytes <= capacity_bytes as f64 {
        return (window, i32::MAX);
    }
    let (fitted, fitted_lead) = fit_window(
        window,
        shape.lead,
        mean_bytes,
        capacity_bytes as f64 * WHOLE_FOLDER_CACHE_FILL_LIMIT,
    );
    (
        PreloadWindow::new(window.forward, fitted.backward),
        fitted.forward.saturating_add(fitted_lead),
    )
}

/// Keeps the first `limit` photos of `order` in the direction of travel, and every photo behind. The order starts after
/// a burst's lead, so the photos the burst passes before their decodes end are the first to be dropped.
fn keep_ahead(order: &mut Vec<i32>, center: i32, direction: i32, limit: i32) {
    let mut left = limit;
    order.retain(|&index| {
        let ahead = if direction < 0 { index < center } else { index > center };
        if !ahead {
            return true;
        }
        let keep = left > 0;
        left = left.saturating_sub(1);
        keep
    });
}

/// What the loop reads at the top of every pass (C# `Interlocked.Read(ref _preloadPriorityVersion)`,
/// `Volatile.Read(ref _preloadCenter)` and `CurrentShape()`), passed in by the shell. Read order matters: the wake
/// sequence first, then `version`, then `shape`, then `center` (C# reads the centre only inside the rebuild, i.e. after
/// the version; a centre newer than the version only costs one extra rebuild, an older one would be a lost update).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PassInputs {
    /// The priority version (bumped by every navigation / kick).
    pub version: i64,
    /// The preload centre (current image index) as of now; only used when the order is rebuilt.
    pub center: i32,
    /// Direction and burst lead as of now (re-read every pass, not only on navigation).
    pub shape: Shape,
}

/// Borrowed collaborators of one call (the scheduler's fields). `clock_ms` is the monotonic millisecond clock of the
/// headroom cache (C# `Environment.TickCount64`); `perf_enabled` is `PhotoReviewPerf::log().is_enabled()` read by the
/// shell (the pause line then also emits the perf `preload_paused` event).
pub struct QueueContext<'a> {
    pub target: &'a dyn PreloadTarget,
    pub memory_probe: &'a dyn MemoryProbe,
    pub sizes: &'a PreviewSizeSampler,
    pub busy_backoff: &'a PreloadBusyBackoff,
    pub failures: &'a PreloadFailureMemory,
    pub log: &'a dyn Log,
    pub options: &'a PreloadOptions,
    pub clock_ms: &'a (dyn Fn() -> i64 + Sync),
    pub perf_enabled: bool,
}

impl fmt::Debug for QueueContext<'_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("QueueContext")
            .field("options", self.options)
            .field("perf_enabled", &self.perf_enabled)
            .finish_non_exhaustive()
    }
}

/// A candidate the run must hand to a worker now (C# the arguments of `PreloadOneAsync(order.Current, path, key, ct)`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// Index into the run's entries snapshot.
    pub index: i32,
    /// `entries[index].path()` as scanned (original spelling).
    pub path: String,
    /// The key built from the scan's metadata when the candidate was examined (reused by the worker's cache re-check).
    pub key: ImageCacheKey,
    /// C# `++examinedSinceYield >= workers` after this dispatch: the shell writes the progress line (if the log is on)
    /// and yields (C# `await Task.Delay(1, ct)`; off the caller's thread from then on).
    pub batch_yield: bool,
}

/// The decision for the next candidate (one iteration of the C# inner `while (running.Count < limit &&
/// order.MoveNext())` body). The shell checks `running < limit` BEFORE calling [`RunQueue::next`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum QueueStep {
    /// `order.MoveNext()` was false: this pass has nothing left (the inner loop ends).
    Exhausted,
    /// The lifetime token was cancelled (C# `ThrowIfCancellationRequested` right after `MoveNext`): the run drains and
    /// ends. The candidate is consumed.
    Canceled,
    /// C# `ForceYielding`: on the caller's thread and the candidate is outside the preload window. The
    /// candidate is KEPT; the shell moves the run off the caller's thread and calls `next(ctx, false, ..)`, which
    /// resumes with this same candidate at the headroom check (no second cancellation check, as in C#).
    LeaveCallerThread,
    /// No headroom: the pause line was logged, [`RunQueue::is_paused`] is now `true`; the inner loop ends and the run
    /// exits (the shell's exit check arms the memory re-check).
    Paused,
    /// Whole-folder pass, cache at the fill limit, candidate outside the window: the inner loop ends (C# `break`). The
    /// order is NOT reset: the next pass of the same order resumes after this candidate.
    FillLimitStop,
    /// Examined and nothing to do: already queued in this run, key lookup failed with I/O (warning logged), already
    /// cached (busy and failure history forgotten), within its busy cooldown, or failed for good in an earlier run.
    Skipped,
    /// Queue this candidate on a worker now. The path is already in the queued set and the headroom cache knows a
    /// decode was queued.
    Dispatch(Candidate),
}

/// An error that ends the run as `"Preload scheduler failed"` (C# an exception escaping the loop body): a non-I/O key
/// error ([`super::target::KeyError::Other`]) at the centre or at a candidate, or `ArgumentOutOfRange` from the
/// whole-folder decision (a negative estimate).
#[derive(Debug)]
pub struct QueueError(pub Box<dyn Error + Send + Sync>);

impl fmt::Display for QueueError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Display::fmt(&self.0, f)
    }
}

impl Error for QueueError {
    fn source(&self) -> Option<&(dyn Error + 'static)> {
        Some(self.0.as_ref())
    }
}

/// The index of the order is outside the entries snapshot (C# `IndexOutOfRangeException` from `entries[order.Current]`;
/// unreachable: `build_preload_order` only yields indices in `0..entries.len()`, so its `Display` text has no test).
#[derive(Debug)]
struct IndexOutOfRange(i32);

impl fmt::Display for IndexOutOfRange {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "preload order index {} is outside the entries snapshot", self.0)
    }
}

impl Error for IndexOutOfRange {}

/// The per-run state of C# `RunPreloadSchedulerAsync` that is about WHAT to preload (not about workers).
pub struct RunQueue {
    /// The entries snapshot this run iterates (C# `CatalogEntry[] entries`, taken when the run started). Identity
    /// (`Arc::ptr_eq`) feeds [`FolderEstimateCache`].
    entries: Arc<[CatalogEntry]>,
    /// Rust-only: the indices of the videos in `entries`, ascending. They are never preloaded.
    videos: Vec<i32>,
    /// C# `workers = _workerCount` (the batch-yield size; NOT the per-pass limit).
    workers: i32,
    /// Paths in flight plus paths whose preload failed, by `pr_core::text::ignore_case_key` (C# `HashSet<string>` with
    /// `StringComparer.OrdinalIgnoreCase`).
    queued: HashSet<String>,
    seen_version: i64,
    seen_shape: Shape,
    seen_box: DecodeBox,
    seen_calibrated: bool,
    seen_whole_folder: bool,
    estimate_cache: FolderEstimateCache,
    order_center: i32,
    /// The current order (C# lazy `IEnumerator<int>`; `None` before the first build). `build_preload_order`
    /// returns an eager `Vec<i32>`.
    order: Option<std::vec::IntoIter<i32>>,
    /// The candidate held back by [`QueueStep::LeaveCallerThread`].
    pending: Option<i32>,
    examined_since_yield: i32,
    headroom: HeadroomProbeState,
    paused: bool,
    /// Rust-only, "save CPU and RAM": the preview bytes the window must fit; `None` = the switch is off.
    low_resource_budget: Option<i64>,
    /// Rust-only: the photos are a list from several folders; never load all of it.
    window_only: bool,
}

impl fmt::Debug for RunQueue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("RunQueue")
            .field("entries", &self.entries.len())
            .field("workers", &self.workers)
            .field("queued", &self.queued.len())
            .field("seen_version", &self.seen_version)
            .field("seen_shape", &self.seen_shape)
            .field("paused", &self.paused)
            .finish_non_exhaustive()
    }
}

impl RunQueue {
    /// A fresh run: `seen_version = -1`, `seen_shape = Shape::INITIAL`, `seen_box = DecodeBox::UNBOUNDED`,
    /// `seen_calibrated = false`, `seen_whole_folder = false`, `order_center = 0`, no order, nothing queued, headroom
    /// never probed, not paused.
    pub fn new(entries: Arc<[CatalogEntry]>, workers: i32) -> Self {
        let videos = entries
            .iter()
            .enumerate()
            .filter(|(_, entry)| is_video_path(entry.path()))
            .filter_map(|(index, _)| i32::try_from(index).ok())
            .collect();
        Self {
            entries,
            videos,
            workers,
            queued: HashSet::new(),
            seen_version: -1,
            seen_shape: Shape::INITIAL,
            seen_box: DecodeBox::UNBOUNDED,
            seen_calibrated: false,
            seen_whole_folder: false,
            estimate_cache: FolderEstimateCache::new(),
            order_center: 0,
            order: None,
            pending: None,
            examined_since_yield: 0,
            headroom: HeadroomProbeState::default(),
            paused: false,
            low_resource_budget: None,
            window_only: false,
        }
    }

    /// The snapshot this run iterates.
    pub fn entries(&self) -> &Arc<[CatalogEntry]> {
        &self.entries
    }

    /// Rust-only: `Some(bytes)` preloads only a small window that fits them, never the whole folder. Takes effect at the
    /// next rebuild of the order.
    pub fn set_low_resource_budget(&mut self, budget: Option<i64>) {
        self.low_resource_budget = budget;
    }

    /// Rust-only: on, the order is the window around the current image, however small the list is. Takes effect at the
    /// next rebuild of the order.
    pub fn set_window_only(&mut self, on: bool) {
        self.window_only = on;
    }

    /// Loop head (C# lines 505-533). `calibrated = sizes.mean_bytes(seen_box).is_some()`; when `inputs.version !=
    /// seen_version || inputs.shape != seen_shape || calibrated != seen_calibrated` the order is rebuilt, in this order:
    /// `busy_backoff.begin_pass()`; `box = current_box(inputs.center)`; `measured = sizes.mean_bytes(box)`;
    /// `estimated = estimate_cache.get_or_compute(&entries, box, measured)`; `whole_folder =
    /// should_preload_whole_folder_estimate(estimated, options.full_folder_threshold_bytes, memory_probe,
    /// options.reserve_bytes, options.memory_load_limit)?`; the policy line if `log.enabled()`; `order =
    /// build_preload_order(center, entries.len() as i32, whole_folder, shape.direction, shape.lead, options.window)`;
    /// then `seen_version`, `seen_shape`, `seen_box = box`, `seen_calibrated = measured.is_some()`,
    /// `seen_whole_folder`, `order_center = center`. A pending caller-thread candidate is dropped with the old order.
    /// Returns `Ok(true)` when rebuilt.
    ///
    /// Rust-only (C# has no such check): without a whole-folder pass, an order that does not fit the preview cache at
    /// the measured size is cut ([`fit_window`]), so that a pass does not evict what it just decoded. The size
    /// is the mean of every preview sampled at this decode box, so that holds only while the folder's previews are of
    /// similar size: after many small ones, the mean lags behind much larger ones and the cut comes late.
    pub fn refresh(&mut self, ctx: &QueueContext<'_>, inputs: PassInputs) -> Result<bool, QueueError> {
        let calibrated = ctx.sizes.mean_bytes(self.seen_box).is_some();
        if inputs.version == self.seen_version && inputs.shape == self.seen_shape && calibrated == self.seen_calibrated
        {
            return Ok(false);
        }

        // C# `order?.Dispose()`: the old order (and a candidate held back from it) is gone.
        self.order = None;
        self.pending = None;
        ctx.busy_backoff.begin_pass();
        let center = inputs.center;
        let shape = inputs.shape;
        let decode_box = self.current_box(ctx, center)?;
        let measured = ctx.sizes.mean_bytes(decode_box);
        let estimated = self.estimate_cache.get_or_compute(&self.entries, decode_box, measured);
        // An explicit flag, not a zero threshold: an estimate of 0 bytes would still pass that.
        let whole_folder = !self.window_only
            && self.low_resource_budget.is_none()
            && should_preload_whole_folder_estimate(
                estimated,
                ctx.options.full_folder_threshold_bytes,
                ctx.memory_probe,
                ctx.options.reserve_bytes,
                ctx.options.memory_load_limit,
            )
            .map_err(|error| QueueError(Box::new(error)))?;
        if ctx.log.enabled() {
            ctx.log.info(&format_policy_log(
                self.entries.len(),
                decode_box,
                measured,
                estimated,
                ctx.options.full_folder_threshold_bytes,
                whole_folder,
                center,
                shape,
            ));
        }
        let count = i32::try_from(self.entries.len()).unwrap_or(i32::MAX);
        // Rust-only: with videos, the window and the order are counted over the photos (and the current entry), so that
        // they step over the videos. `position` and `places` stand for `center` and `count` there.
        let listed: Option<Vec<i32>> = (!self.videos.is_empty()).then(|| {
            (0..count)
                .filter(|index| *index == center || self.videos.binary_search(index).is_err())
                .collect()
        });
        let (position, places) = match &listed {
            Some(listed) => (
                listed
                    .binary_search(&center)
                    .ok()
                    .and_then(|position| i32::try_from(position).ok())
                    .unwrap_or(-1),
                i32::try_from(listed.len()).unwrap_or(i32::MAX),
            ),
            None => (center, count),
        };
        let (window, lead, ahead_limit) = match self.low_resource_budget {
            None => {
                let window = ctx.options.window;
                let capacity = ctx.options.full_folder_threshold_bytes;
                match measured {
                    // Measured sizes only: the estimate before calibration is far too high to shrink anything.
                    Some(mean)
                        if !whole_folder
                            && mean > 0.0
                            && capacity > 0
                            && window.forward >= 0
                            && window.backward >= 0 =>
                    {
                        let (fitted, ahead_limit) = fit_to_cache(window, shape, position, places, mean, capacity);
                        (fitted, shape.lead, ahead_limit)
                    }
                    _ => (window, shape.lead, i32::MAX),
                }
            }
            Some(budget) => {
                let mean = measured.filter(|value| *value > 0.0).unwrap_or_else(|| {
                    let photos = self.entries.len().saturating_sub(self.videos.len());
                    estimated as f64 / photos.max(1) as f64
                });
                let window = PreloadWindow::new(
                    ctx.options.window.forward.min(LOW_RESOURCE_WINDOW.forward),
                    ctx.options.window.backward.min(LOW_RESOURCE_WINDOW.backward),
                );
                let (window, lead) = fit_window(
                    window,
                    shape.lead.min(LOW_RESOURCE_MAX_LEAD),
                    mean,
                    budget as f64 * WHOLE_FOLDER_CACHE_FILL_LIMIT,
                );
                (window, lead, i32::MAX)
            }
        };
        let mut order = build_preload_order(position, places, whole_folder, shape.direction, lead, window);
        keep_ahead(&mut order, position, shape.direction, ahead_limit);
        if let Some(listed) = &listed {
            order = order
                .iter()
                .filter_map(|&position| listed.get(usize::try_from(position).ok()?).copied())
                .collect();
        }
        self.order = Some(order.into_iter());
        self.seen_version = inputs.version;
        self.seen_shape = shape;
        self.seen_box = decode_box;
        self.seen_calibrated = measured.is_some();
        self.seen_whole_folder = whole_folder;
        self.order_center = center;
        Ok(true)
    }

    /// One candidate (C# lines 561-640 minus the worker start). Order of checks, each observable by a test:
    /// 1. `pending` (after `LeaveCallerThread`) or `order.next()`; none => `Exhausted` (also when no order was built);
    /// 2. `cancel.is_canceled()` => `Canceled`;
    /// 3. `on_caller_thread && !in_preload_window(index, order_center, seen_shape, options.window)` => keep as pending,
    ///    `LeaveCallerThread`;
    /// 4. `!headroom.has_headroom_cached(clock_ms(), || memory_probe.has_headroom(limit, reserve))` => take the snapshot
    ///    ONLY if `log.enabled() || perf_enabled`, log [`super::policy::format_paused_log`] (Info, when enabled), emit
    ///    perf `preload_paused(load_percent as i32 or -1, available_bytes / MiB as i64 or -1)` (when perf is on),
    ///    `paused = true` => `Paused`;
    /// 5. `seen_whole_folder && fill_limit_reached(target.cache_bytes(), options.full_folder_threshold_bytes) &&
    ///    !in_preload_window(..)` => `FillLimitStop`;
    /// 6. path already in `queued` (ignore case) => `Skipped`;
    /// 7. `target.get_current_cache_key(entry)`: `Err(Io)` => Warn `format_skipped_cannot_stat(path)`, `Skipped`;
    ///    `Err(Other)` => `Err(QueueError)`;
    /// 8. `target.try_get_cached_preview(&key)` => `busy_backoff.record_success(path)`, `failures.forget(path)`,
    ///    `Skipped`;
    /// 9. `busy_backoff.should_skip(path, &key)` or `failures.should_skip(path, &key)` => `Skipped`;
    /// 10. insert into `queued`, `headroom.decode_queued_since_check = true`, `examined_since_yield += 1`; when it
    ///     reaches `workers` reset it to 0 and set `batch_yield` => `Dispatch`.
    pub fn next(
        &mut self,
        ctx: &QueueContext<'_>,
        on_caller_thread: bool,
        cancel: &CancelToken,
    ) -> Result<QueueStep, QueueError> {
        // 1. The held-back candidate resumes after the C# yield, i.e. at the headroom check (steps 2 and 3 already ran).
        let (index, resumed) = match self.pending.take() {
            Some(index) => (index, true),
            None => match self.order.as_mut().and_then(Iterator::next) {
                Some(index) => (index, false),
                None => return Ok(QueueStep::Exhausted),
            },
        };
        let window = ctx.options.window;
        if !resumed {
            // 2. C# `ThrowIfCancellationRequested` right after `MoveNext`: the candidate is consumed.
            if cancel.is_canceled() {
                return Ok(QueueStep::Canceled);
            }
            // 3. Only the window is examined on the caller's thread.
            if on_caller_thread && !self.in_window(index, window) {
                self.pending = Some(index);
                return Ok(QueueStep::LeaveCallerThread);
            }
        }

        // 4. IMG-03: cached headroom probe.
        let probe = ctx.memory_probe;
        let options = ctx.options;
        let now = (ctx.clock_ms)();
        if !self.headroom.has_headroom_cached(now, || {
            probe.has_headroom(options.memory_load_limit, options.reserve_bytes)
        }) {
            self.log_pause(ctx);
            self.paused = true;
            return Ok(QueueStep::Paused);
        }

        // 5. Whole folder: beyond the window, stop once the cache is nearly full.
        if self.seen_whole_folder
            && fill_limit_reached(ctx.target.cache_bytes(), options.full_folder_threshold_bytes)
            && !self.in_window(index, window)
        {
            return Ok(QueueStep::FillLimitStop);
        }

        let entries = Arc::clone(&self.entries);
        let entry = usize::try_from(index)
            .ok()
            .and_then(|i| entries.get(i))
            .ok_or_else(|| QueueError(Box::new(IndexOutOfRange(index))))?;
        let path = entry.path();
        // 6. Already in flight, or failed in this run.
        // With nothing queued the key is only needed for a dispatch.
        let queued_key = (!self.queued.is_empty()).then(|| ignore_case_key(path));
        if queued_key.as_ref().is_some_and(|key| self.queued.contains(key)) {
            return Ok(QueueStep::Skipped);
        }
        // 7. The key from the scan's metadata (no stat); only I/O failures are caught.
        let key = match ctx.target.get_current_cache_key(entry) {
            Ok(key) => key,
            Err(KeyError::Io(_)) => {
                ctx.log.warn(&format_skipped_cannot_stat(path));
                return Ok(QueueStep::Skipped);
            }
            Err(KeyError::Other(error)) => return Err(QueueError(error)),
        };
        // 8. Decoded by another route (viewer): its busy history no longer applies.
        if ctx.target.try_get_cached_preview(&key) {
            ctx.busy_backoff.record_success(path);
            ctx.failures.forget(path);
            return Ok(QueueStep::Skipped);
        }
        // 9. Busy recently: not retried on every order rebuild. Failed for good: not retried until the file changes.
        // The key is the scan's, so a remembered failure is also checked against the disk (one stat, only for it).
        if ctx.busy_backoff.should_skip(path, &key)
            || (ctx.failures.should_skip(path, &key) && ctx.target.source_matches(path, &key))
        {
            return Ok(QueueStep::Skipped);
        }
        // 10. Dispatch.
        self.queued.insert(queued_key.unwrap_or_else(|| ignore_case_key(path)));
        self.headroom.decode_queued_since_check = true;
        self.examined_since_yield = self.examined_since_yield.wrapping_add(1);
        let batch_yield = self.examined_since_yield >= self.workers;
        if batch_yield {
            self.examined_since_yield = 0;
        }
        Ok(QueueStep::Dispatch(Candidate {
            index,
            path: path.to_owned(),
            key,
            batch_yield,
        }))
    }

    /// [`in_preload_window`] around the order's centre, counted like the order: without the videos.
    fn in_window(&self, index: i32, window: PreloadWindow) -> bool {
        let center = self.order_center;
        let position = |of: i32| {
            let before = self.videos.partition_point(|&video| video < of);
            let kept = center < of && self.videos.binary_search(&center).is_ok();
            of.wrapping_sub(i32::try_from(before).unwrap_or(i32::MAX))
                .wrapping_add(i32::from(kept))
        };
        in_preload_window(position(index), position(center), self.seen_shape, window)
    }

    /// The pause line and the perf event of step 4. The memory snapshot is a syscall in production: taken only when
    /// the log or the perf trace will use it.
    fn log_pause(&self, ctx: &QueueContext<'_>) {
        let log_enabled = ctx.log.enabled();
        let memory = if log_enabled || ctx.perf_enabled {
            ctx.memory_probe.get_snapshot()
        } else {
            None
        };
        if log_enabled {
            ctx.log.info(&format_paused_log(
                self.queued.len(),
                ctx.target.cache_count(),
                ctx.target.cache_bytes(),
                memory,
            ));
        }
        if ctx.perf_enabled {
            // C# `(int)m.LoadPercent` and `(long)(a.AvailableBytes / (1024 * 1024))`: unchecked casts.
            let load_percent = memory.map_or(-1, |m| m.load_percent as i32);
            let available_mb = memory.map_or(-1, |m| (m.available_bytes / (1024 * 1024)) as i64);
            PhotoReviewPerf::log().preload_paused(load_percent, available_mb);
        }
    }

    /// A worker of this run finished (or a dispatch completed inline): C# `ForgetUnlessFailed(queued, path, outcome)`.
    pub fn on_finished(&mut self, path: &str, outcome: PreloadOutcome) {
        if forget_unless_failed(outcome) {
            self.queued.remove(&ignore_case_key(path));
        }
    }

    /// C# `paused`: this run stopped for memory headroom.
    pub fn is_paused(&self) -> bool {
        self.paused
    }

    /// The version the current order was built for (C# `seenVersion`, `-1` before the first build): the shell's exit
    /// check compares it with the live priority version.
    pub fn seen_version(&self) -> i64 {
        self.seen_version
    }

    /// The shape the current order was built for.
    pub fn seen_shape(&self) -> Shape {
        self.seen_shape
    }

    /// The centre the current order was built around.
    pub fn order_center(&self) -> i32 {
        self.order_center
    }

    /// C# `queued.Count` (log lines).
    pub fn queued_count(&self) -> usize {
        self.queued.len()
    }

    /// C# line 644: `(sizes.mean_bytes(seen_box).is_some()) != seen_calibrated`. The shell takes one more pass instead
    /// of exiting when this is true, the run is not paused and nothing is running.
    pub fn calibration_changed(&self, sizes: &PreviewSizeSampler) -> bool {
        sizes.mean_bytes(self.seen_box).is_some() != self.seen_calibrated
    }

    /// C# `CurrentBox(entries, center)`: `DecodeBox::UNBOUNDED` when `center` is outside `0..entries.len()`; else the
    /// `target_box()` of `target.get_current_cache_key(&entries[center])` (no stat: the scan's metadata); `Err(Io)` =>
    /// `UNBOUNDED` (no log); `Err(Other)` => `Err(QueueError)`.
    fn current_box(&self, ctx: &QueueContext<'_>, center: i32) -> Result<DecodeBox, QueueError> {
        let Some(at) = usize::try_from(center).ok().filter(|&i| i < self.entries.len()) else {
            return Ok(DecodeBox::UNBOUNDED);
        };
        // Rust-only: no key is made for a video; the nearest photo gives the box.
        let (before, from) = self.entries.split_at(at);
        let Some(entry) = from
            .iter()
            .chain(before.iter().rev())
            .find(|entry| !is_video_path(entry.path()))
        else {
            return Ok(DecodeBox::UNBOUNDED);
        };
        match ctx.target.get_current_cache_key(entry) {
            Ok(key) => Ok(key.target_box()),
            Err(KeyError::Io(_)) => Ok(DecodeBox::UNBOUNDED),
            Err(KeyError::Other(error)) => Err(QueueError(error)),
        }
    }
}
