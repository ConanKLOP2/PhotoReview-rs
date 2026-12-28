//! Rust-only, no C# counterpart (workspace plan 1.8): the thumbnail loader of the workspace layout.
//!
//! At most [`MAX_JOBS`] workers drain a REPLACEABLE queue: the visible cells first, then the read-ahead. A new
//! [`ThumbnailLoader::want`] drops whatever was queued before, so a cell that scrolled away is dropped before its file is
//! opened. Nothing runs while paused (the loader starts paused). Read-ahead and the box decode ([`Effort::Full`], one at
//! a time) also wait for the preload gate. Results come back through the `report` callback and count only when
//! [`ThumbnailLoader::complete`] still expects them: a folder change ([`ThumbnailLoader::reset`]) or a file action
//! ([`ThumbnailLoader::forget`]) drops them. UI thread only, except the workers.
//!
//! A soft embedded thumbnail on screen is replaced once by the preview of the photo when the preload has put that into
//! RAM ([`Effort::Preview`]): asked when the preload is idle, and again only after [`ThumbnailLoader::previews_moved`].
//!
//! The existing `ThumbnailCache` is not used here: it starts one thread per miss.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use pr_core::abstractions::FileStat;
use pr_core::caching::lru::{BoundedLruCache, InvalidCapacity};
use pr_core::sync::CancelToken;
use pr_core::text::ignore_case_key;
use pr_imaging::pixels::PixelBuffer;

use crate::coordinators::metadata_index::PreloadGate;
use crate::coordinators::zoom_detail::{BackgroundRunner, catch_job};

/// Longest side of a thumbnail held in RAM, in pixels.
pub const THUMB_SIDE: i32 = 320;
/// A preview in RAM with more pixels than this is not scaled down for a thumbnail.
pub const MAX_PREVIEW_PIXELS: i64 = 16 * 1024 * 1024;
/// Worker jobs at most.
pub const MAX_JOBS: usize = 2;
/// One wait on the preload gate; after it the queue is looked at again (visible cells do not wait).
const GATE_SLICE: Duration = Duration::from_millis(100);

/// RAM for thumbnails: 1/64 of the physical memory, at least 64 MB and at most 256 MB.
pub fn thumbnail_budget(physical_memory_bytes: i64) -> i64 {
    (physical_memory_bytes / 64).clamp(64 << 20, 256 << 20)
}

/// One cell that wants a thumbnail.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ThumbRequest {
    pub path: String,
    /// Size and write time from the catalog; `None` makes the source stat the file.
    pub stat: Option<FileStat>,
}

/// How far a source may go.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effort {
    /// Only a preview in RAM: no file is touched.
    Preview,
    /// Only what costs little: a preview in RAM, the embedded EXIF thumbnail.
    Cheap,
    /// Also a small-box decode of the file.
    Full,
}

/// Where a thumbnail came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThumbOrigin {
    Preview,
    Embedded,
    Decoded,
}

/// A finished thumbnail, at most [`THUMB_SIDE`] on its long side.
#[derive(Debug, Clone)]
pub struct Thumb {
    pub pixels: Arc<PixelBuffer>,
    /// The file the pixels were made from, when known.
    pub stat: Option<FileStat>,
    pub origin: ThumbOrigin,
}

/// What a source answers for one request.
#[derive(Debug, Clone)]
pub enum Loaded {
    Thumb(Thumb),
    /// Nothing at this effort, and the same file would give nothing again.
    Nothing,
    /// A transient failure (decoder busy, memory, I/O, canceled): not remembered, the next
    /// [`ThumbnailLoader::want`] asks again (INV-12).
    Later,
}

/// Makes thumbnails. Called on worker threads; an open file must be closed before it returns.
pub trait ThumbnailSource: Send + Sync {
    /// At [`Effort::Cheap`], `Nothing` and `Later` both send the visible cell on to [`Effort::Full`].
    fn load(&self, request: &ThumbRequest, effort: Effort, cancel: &CancelToken) -> Loaded;
}

/// A worker's answer, to be given back to [`ThumbnailLoader::complete`] on the UI thread.
#[derive(Debug)]
pub struct ThumbEvent {
    key: String,
    ticket: u64,
    loaded: Loaded,
}

impl ThumbEvent {
    /// A transient failure: only another [`ThumbnailLoader::want`] asks again.
    pub fn is_later(&self) -> bool {
        matches!(self.loaded, Loaded::Later)
    }
}

type Report = Arc<dyn Fn(ThumbEvent) + Send + Sync>;

#[derive(Debug)]
struct Item {
    key: String,
    request: ThumbRequest,
}

#[derive(Debug)]
struct State {
    paused: bool,
    stopped: bool,
    /// Visible cells, cheap sources.
    visible: VecDeque<Item>,
    /// Visible cells the cheap sources had nothing for.
    full: VecDeque<Item>,
    /// Read-ahead, cheap sources, only while the preload is idle.
    ahead: VecDeque<Item>,
    /// Visible cells with a soft picture, only a preview in RAM, only while the preload is idle.
    soft: VecDeque<Item>,
    /// Looked for a preview while the preload was idle, since it last moved.
    asked: HashSet<String>,
    /// Keys of the last visible list.
    wanted_visible: HashSet<String>,
    /// Keys of both lists of the last `want`.
    listed: HashSet<String>,
    /// Key to ticket of the load in progress, until `complete`.
    busy: HashMap<String, u64>,
    /// The cheap sources had nothing.
    missed: HashSet<String>,
    /// Every source had [`Loaded::Nothing`]: not tried again while the photo stays listed.
    failed: HashSet<String>,
    /// Bytes of each listed thumbnail stored: one that was evicted is loaded again only when it fits beside the
    /// cells on screen.
    sizes: HashMap<String, i64>,
    next_ticket: u64,
    jobs: usize,
    full_running: bool,
    cancel: CancelToken,
}

impl State {
    fn clear_queues(&mut self) {
        self.visible.clear();
        self.full.clear();
        self.ahead.clear();
        self.soft.clear();
    }
}

struct Shared {
    state: Mutex<State>,
    source: Arc<dyn ThumbnailSource>,
    gate: Arc<dyn PreloadGate>,
    report: Report,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The loader and its RAM cache. See the module docs.
pub struct ThumbnailLoader {
    shared: Arc<Shared>,
    runner: Arc<dyn BackgroundRunner>,
    ram: BoundedLruCache<String, Thumb>,
    budget_bytes: i64,
}

impl fmt::Debug for ThumbnailLoader {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThumbnailLoader")
            .field("ram", &self.ram)
            .finish_non_exhaustive()
    }
}

impl Drop for ThumbnailLoader {
    fn drop(&mut self) {
        let mut state = self.shared.lock();
        state.stopped = true;
        state.cancel.cancel();
        state.clear_queues();
    }
}

impl ThumbnailLoader {
    /// A paused loader. `budget_bytes` bounds the RAM cache (see [`thumbnail_budget`]); `report` is called on worker
    /// threads and must only hand the event to the UI thread.
    pub fn new(
        source: Arc<dyn ThumbnailSource>,
        gate: Arc<dyn PreloadGate>,
        runner: Arc<dyn BackgroundRunner>,
        budget_bytes: i64,
        report: impl Fn(ThumbEvent) + Send + Sync + 'static,
    ) -> Result<Self, InvalidCapacity> {
        let ram = BoundedLruCache::new(budget_bytes, |thumb: &Thumb| thumb.pixels.byte_count())?;
        Ok(Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    paused: true,
                    stopped: false,
                    visible: VecDeque::new(),
                    full: VecDeque::new(),
                    ahead: VecDeque::new(),
                    soft: VecDeque::new(),
                    asked: HashSet::new(),
                    wanted_visible: HashSet::new(),
                    listed: HashSet::new(),
                    busy: HashMap::new(),
                    missed: HashSet::new(),
                    failed: HashSet::new(),
                    sizes: HashMap::new(),
                    next_ticket: 0,
                    jobs: 0,
                    full_running: false,
                    cancel: CancelToken::new(),
                }),
                source,
                gate,
                report: Arc::new(report),
            }),
            runner,
            ram,
            budget_bytes,
        })
    }

    /// Replaces the queue with the cells on screen (`visible`) and the next screen (`ahead`).
    pub fn want(&mut self, visible: &[ThumbRequest], ahead: &[ThumbRequest]) {
        {
            let mut guard = self.shared.lock();
            let state = &mut *guard;
            state.clear_queues();
            state.wanted_visible.clear();
            let mut seen = HashSet::new();
            // RAM left beside the cells on screen that are in it or loading. Reloads of evicted cells come out of it:
            // without the bound, a screen larger than the budget would evict and load for ever.
            let mut counted = HashSet::new();
            let mut room = self.budget_bytes;
            for request in visible {
                let key = ignore_case_key(&request.path);
                let bytes = match self.ram.peek(&key) {
                    Some(thumb) => Some(thumb.pixels.byte_count()),
                    None => state.sizes.get(&key).copied().filter(|_| state.busy.contains_key(&key)),
                };
                if let Some(bytes) = bytes.filter(|_| counted.insert(key)) {
                    room = room.saturating_sub(bytes);
                }
            }
            let cells = visible
                .iter()
                .map(|request| (request, true))
                .chain(ahead.iter().map(|request| (request, false)));
            for (request, on_screen) in cells {
                if request.path.is_empty() {
                    continue;
                }
                let key = ignore_case_key(&request.path);
                if !seen.insert(key.clone()) {
                    continue;
                }
                if on_screen {
                    state.wanted_visible.insert(key.clone());
                }
                let cached = if on_screen {
                    self.ram.try_get(&key)
                } else {
                    self.ram.peek(&key)
                };
                if let Some(thumb) = cached {
                    let changed = matches!((request.stat, thumb.stat), (Some(now), Some(then)) if now != then);
                    if !changed {
                        let soft = thumb.origin == ThumbOrigin::Embedded
                            && thumb.pixels.width().max(thumb.pixels.height()) < THUMB_SIDE;
                        if on_screen && soft && !state.asked.contains(&key) && !state.busy.contains_key(&key) {
                            state.soft.push_back(Item {
                                key,
                                request: request.clone(),
                            });
                        }
                        continue;
                    }
                    self.ram.remove(&key);
                    state.missed.remove(&key);
                    state.failed.remove(&key);
                    state.sizes.remove(&key);
                }
                if state.failed.contains(&key) || state.busy.contains_key(&key) {
                    continue;
                }
                if let Some(&bytes) = state.sizes.get(&key).filter(|_| on_screen) {
                    if bytes > room {
                        continue;
                    }
                    room -= bytes;
                }
                let missed = state.missed.contains(&key);
                let queue = match (on_screen, missed) {
                    (true, false) => &mut state.visible,
                    (true, true) => &mut state.full,
                    (false, false) => &mut state.ahead,
                    // Read-ahead never decodes.
                    (false, true) => continue,
                };
                queue.push_back(Item {
                    key,
                    request: request.clone(),
                });
            }
            state.failed.retain(|key| seen.contains(key));
            state.missed.retain(|key| seen.contains(key));
            state.sizes.retain(|key, _| seen.contains(key));
            state.listed = seen;
        }
        self.kick();
    }

    /// Another photo is current, so the preload puts other previews into RAM: the next [`Self::want`] looks for them.
    pub fn previews_moved(&mut self) {
        self.shared.lock().asked.clear();
    }

    /// While paused no new item is picked; a load in progress finishes.
    pub fn set_paused(&mut self, paused: bool) {
        self.shared.lock().paused = paused;
        if !paused {
            self.kick();
        }
    }

    /// The thumbnail in RAM. Does not change the eviction order (painting calls it).
    pub fn get(&self, path: &str) -> Option<Arc<PixelBuffer>> {
        self.ram.peek(&ignore_case_key(path)).map(|thumb| thumb.pixels)
    }

    /// The answer is for a cell of the last visible list, not only read-ahead or a cell that scrolled away.
    pub fn is_on_screen(&self, event: &ThumbEvent) -> bool {
        self.shared.lock().wanted_visible.contains(&event.key)
    }

    /// Takes a worker's answer. True when a thumbnail was stored (something to repaint). One that is not on screen is
    /// dropped when the cache cannot hold it beside the cells on screen.
    pub fn complete(&mut self, event: ThumbEvent) -> bool {
        let ThumbEvent { key, ticket, loaded } = event;
        let mut state = self.shared.lock();
        if state.busy.get(&key) != Some(&ticket) {
            return false;
        }
        state.busy.remove(&key);
        match loaded {
            Loaded::Thumb(thumb) => {
                state.missed.remove(&key);
                if !state.wanted_visible.contains(&key) {
                    // Its answer brings no refresh, so nothing would ask again for a cell on screen that it evicted.
                    // `try_get` also makes those cells the last to be evicted.
                    let on_screen: i64 = state
                        .wanted_visible
                        .iter()
                        .filter_map(|visible| self.ram.try_get(visible))
                        .map(|shown| shown.pixels.byte_count())
                        .sum();
                    if thumb.pixels.byte_count() > self.budget_bytes - on_screen {
                        return false;
                    }
                }
                state.sizes.insert(key.clone(), thumb.pixels.byte_count());
                self.ram.set(key, thumb);
                true
            }
            Loaded::Nothing => {
                if state.listed.contains(&key) {
                    state.failed.insert(key);
                }
                false
            }
            // Only the next `want` asks again: queueing it here would spin while the cause lasts.
            Loaded::Later => false,
        }
    }

    /// The file at `path` was renamed, moved, deleted or rewritten: drops its thumbnail and any load of it.
    pub fn forget(&mut self, path: &str) {
        let key = ignore_case_key(path);
        self.ram.remove(&key);
        let mut guard = self.shared.lock();
        let state = &mut *guard;
        state.busy.remove(&key);
        state.missed.remove(&key);
        state.failed.remove(&key);
        state.sizes.remove(&key);
        state.wanted_visible.remove(&key);
        state.listed.remove(&key);
        state.asked.remove(&key);
        for queue in [&mut state.visible, &mut state.full, &mut state.ahead, &mut state.soft] {
            queue.retain(|item| item.key != key);
        }
    }

    /// Another folder: cancels the loads in progress and empties the queue and the cache. The job and decode limits keep
    /// counting the loads still running.
    pub fn reset(&mut self) {
        {
            let mut state = self.shared.lock();
            state.cancel.cancel();
            state.cancel = CancelToken::new();
            state.clear_queues();
            state.wanted_visible.clear();
            state.listed.clear();
            state.busy.clear();
            state.missed.clear();
            state.failed.clear();
            state.sizes.clear();
            state.asked.clear();
        }
        self.ram.clear();
    }

    /// Starts workers for the queued items, up to [`MAX_JOBS`]. The lock is released before `run`: a runner may run
    /// the job inline.
    fn kick(&self) {
        let start = {
            let mut state = self.shared.lock();
            if state.paused || state.stopped {
                return;
            }
            let queued = state.visible.len() + state.full.len() + state.ahead.len() + state.soft.len();
            let start = MAX_JOBS.saturating_sub(state.jobs).min(queued);
            state.jobs += start;
            start
        };
        for _ in 0..start {
            let shared = Arc::clone(&self.shared);
            self.runner
                .run("PhotoReview.Thumbnail", Box::new(move || drain(&shared)));
        }
    }
}

/// One worker: loads item after item until there is nothing it may do.
fn drain(shared: &Shared) {
    loop {
        let idle = shared.gate.wait_idle(Duration::ZERO);
        let mut state = shared.lock();
        if state.paused || state.stopped {
            state.jobs -= 1;
            return;
        }
        let mut picked = state.visible.pop_front().map(|item| (item, Effort::Cheap));
        if picked.is_none() && idle && !state.full_running {
            picked = state.full.pop_front().map(|item| (item, Effort::Full));
            state.full_running = picked.is_some();
        }
        if picked.is_none() && idle {
            picked = state.ahead.pop_front().map(|item| (item, Effort::Cheap));
        }
        if picked.is_none() && idle {
            picked = state.soft.pop_front().map(|item| (item, Effort::Preview));
        }
        let Some((item, effort)) = picked else {
            let gated = !idle
                && (!state.ahead.is_empty()
                    || !state.soft.is_empty()
                    || (!state.full.is_empty() && !state.full_running));
            if !gated {
                state.jobs -= 1;
                return;
            }
            drop(state);
            shared.gate.wait_idle(GATE_SLICE);
            continue;
        };
        let ticket = state.next_ticket;
        state.next_ticket = ticket.wrapping_add(1);
        state.busy.insert(item.key.clone(), ticket);
        // Every source looks for a preview first. One that the running preload has not made yet is asked for again.
        if idle {
            state.asked.insert(item.key.clone());
        }
        let cancel = state.cancel.clone();
        drop(state);

        let loaded = catch_job(
            || shared.source.load(&item.request, effort, &cancel),
            |_| Loaded::Nothing,
        );

        let mut state = shared.lock();
        if effort == Effort::Full {
            state.full_running = false;
        }
        if state.busy.get(&item.key) != Some(&ticket) {
            // Forgotten or reset while loading.
            continue;
        }
        if effort == Effort::Preview && !matches!(loaded, Loaded::Thumb(_)) {
            // The soft picture stays.
            state.busy.remove(&item.key);
            continue;
        }
        if effort == Effort::Cheap && !matches!(loaded, Loaded::Thumb(_)) {
            state.busy.remove(&item.key);
            state.missed.insert(item.key.clone());
            if state.wanted_visible.contains(&item.key) {
                state.full.push_back(item);
            }
            continue;
        }
        drop(state);
        (shared.report)(ThumbEvent {
            key: item.key,
            ticket,
            loaded,
        });
    }
}

/// EXIF thumbnails are often 4:3 boxes with black bars: the centred part of `thumb` `(width, height)` that has the
/// aspect of the photo `original`, as `(x, y, width, height)`. The whole thumbnail when the difference is under 2 pixels
/// or a size is not positive.
pub fn thumbnail_content_rect(thumb: (i32, i32), original: (i32, i32)) -> (i32, i32, i32, i32) {
    let whole = (0, 0, thumb.0, thumb.1);
    if thumb.0 <= 0 || thumb.1 <= 0 || original.0 <= 0 || original.1 <= 0 {
        return whole;
    }
    // Products of two i32 values fit i64, also with half a divisor added.
    let (tw, th) = (i64::from(thumb.0), i64::from(thumb.1));
    let (ow, oh) = (i64::from(original.0), i64::from(original.1));
    if tw * oh > th * ow {
        // The clamp keeps the value in 1..=thumb.0, so it fits i32.
        let width = ((th * ow + oh / 2) / oh).clamp(1, tw) as i32;
        if thumb.0 - width < 2 {
            return whole;
        }
        ((thumb.0 - width) / 2, 0, width, thumb.1)
    } else {
        // The clamp keeps the value in 1..=thumb.1, so it fits i32.
        let height = ((tw * oh + ow / 2) / ow).clamp(1, th) as i32;
        if thumb.1 - height < 2 {
            return whole;
        }
        (0, (thumb.1 - height) / 2, thumb.0, height)
    }
}

/// A copy of the part `(x, y, width, height)` of `source`; `None` when it does not lie inside or cannot be copied.
pub fn crop_pixels(source: &PixelBuffer, rect: (i32, i32, i32, i32)) -> Option<PixelBuffer> {
    let (x, y, width, height) = rect;
    let right = x.checked_add(width)?;
    let bottom = y.checked_add(height)?;
    if x < 0 || y < 0 || width <= 0 || height <= 0 || right > source.width() || bottom > source.height() {
        return None;
    }
    let mut target = PixelBuffer::allocate(width, height, source.layout()).ok()?;
    let from = usize::try_from(x).ok()?.checked_mul(4)?;
    let to = usize::try_from(right).ok()?.checked_mul(4)?;
    for row in 0..height {
        let bytes = source.get_row(y + row).ok()?.get(from..to)?;
        let into = target.get_row_mut(row).ok()?;
        if into.len() != bytes.len() {
            return None;
        }
        into.copy_from_slice(bytes);
    }
    Some(target)
}
