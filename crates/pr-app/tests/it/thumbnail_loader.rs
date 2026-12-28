//! Rust-only (workspace plan W2): the queue, limits and cache of `ThumbnailLoader` over a fake source, a queued runner
//! and a fake preload gate. No file, no clock; `recv_timeout` is only a hang guard.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::metadata_index::PreloadGate;
use pr_app::coordinators::thumbnail_loader::{
    Effort, Loaded, Thumb, ThumbEvent, ThumbOrigin, ThumbRequest, ThumbnailLoader, ThumbnailSource, crop_pixels,
    thumbnail_budget, thumbnail_content_rect,
};
use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner};
use pr_core::abstractions::FileStat;
use pr_core::sync::CancelToken;
use pr_core::time::DateTimeUtc;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

const GUARD: Duration = Duration::from_secs(20);
/// Bytes of one fake thumbnail (10 x 10 pixels).
const THUMB_BYTES: i64 = 400;

/// The loads in order.
type Loads = Vec<(String, Effort)>;
type Script = Box<dyn Fn(&ThumbRequest, Effort) -> bool + Send + Sync>;

/// Records every load; `script` says whether it gives a thumbnail (it may block or panic).
struct FakeSource {
    log: Mutex<Loads>,
    tokens: Mutex<Vec<CancelToken>>,
    script: Script,
    /// The next [`Effort::Full`] load answers [`Loaded::Later`].
    busy_once: AtomicBool,
}

impl FakeSource {
    fn log(&self) -> Loads {
        self.log.lock().unwrap().clone()
    }
}

impl ThumbnailSource for FakeSource {
    fn load(&self, request: &ThumbRequest, effort: Effort, cancel: &CancelToken) -> Loaded {
        self.log.lock().unwrap().push((request.path.clone(), effort));
        self.tokens.lock().unwrap().push(cancel.clone());
        if effort == Effort::Full && self.busy_once.swap(false, Ordering::SeqCst) {
            return Loaded::Later;
        }
        if !(self.script)(request, effort) {
            return Loaded::Nothing;
        }
        Loaded::Thumb(Thumb {
            pixels: Arc::new(PixelBuffer::allocate(10, 10, PixelLayout::Bgr32).unwrap()),
            stat: request.stat,
            origin: if effort == Effort::Preview {
                ThumbOrigin::Preview
            } else {
                ThumbOrigin::Embedded
            },
        })
    }
}

#[derive(Default)]
struct QueuedRunner {
    jobs: Mutex<VecDeque<BackgroundJob>>,
    started: AtomicUsize,
}

impl QueuedRunner {
    fn take(&self) -> Option<BackgroundJob> {
        self.jobs.lock().unwrap().pop_front()
    }
}

impl BackgroundRunner for QueuedRunner {
    fn run(&self, _name: &'static str, job: BackgroundJob) {
        self.started.fetch_add(1, Ordering::SeqCst);
        self.jobs.lock().unwrap().push_back(job);
    }
}

type Hook = Box<dyn FnMut() + Send>;

/// `on_wait` runs on every real wait (timeout above zero).
struct FakeGate {
    idle: Arc<AtomicBool>,
    waits: AtomicUsize,
    on_wait: Mutex<Option<Hook>>,
}

impl PreloadGate for FakeGate {
    fn wait_idle(&self, timeout: Duration) -> bool {
        if !timeout.is_zero() {
            assert!(
                self.waits.fetch_add(1, Ordering::SeqCst) < 1000,
                "the worker waits for ever"
            );
            if let Some(hook) = self.on_wait.lock().unwrap().as_mut() {
                hook();
            }
        }
        self.idle.load(Ordering::SeqCst)
    }
}

struct Harness {
    loader: ThumbnailLoader,
    source: Arc<FakeSource>,
    runner: Arc<QueuedRunner>,
    gate: Arc<FakeGate>,
    events: Arc<Mutex<Vec<ThumbEvent>>>,
}

impl Harness {
    fn paused(budget: i64, script: impl Fn(&ThumbRequest, Effort) -> bool + Send + Sync + 'static) -> Self {
        let source = Arc::new(FakeSource {
            log: Mutex::default(),
            tokens: Mutex::default(),
            script: Box::new(script),
            busy_once: AtomicBool::new(false),
        });
        let runner = Arc::new(QueuedRunner::default());
        let gate = Arc::new(FakeGate {
            idle: Arc::new(AtomicBool::new(true)),
            waits: AtomicUsize::new(0),
            on_wait: Mutex::new(None),
        });
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let loader = ThumbnailLoader::new(
            Arc::clone(&source) as Arc<dyn ThumbnailSource>,
            Arc::clone(&gate) as Arc<dyn PreloadGate>,
            Arc::clone(&runner) as Arc<dyn BackgroundRunner>,
            budget,
            move |event| sink.lock().unwrap().push(event),
        )
        .unwrap();
        Self {
            loader,
            source,
            runner,
            gate,
            events,
        }
    }

    fn new(script: impl Fn(&ThumbRequest, Effort) -> bool + Send + Sync + 'static) -> Self {
        let mut harness = Self::paused(1 << 20, script);
        harness.loader.set_paused(false);
        harness
    }

    fn run_jobs(&self) {
        while let Some(job) = self.runner.take() {
            job();
        }
    }

    /// Gives every answer to the loader; returns how many stored a thumbnail.
    fn deliver(&mut self) -> usize {
        let events: Vec<ThumbEvent> = self.events.lock().unwrap().drain(..).collect();
        events
            .into_iter()
            .map(|event| usize::from(self.loader.complete(event)))
            .sum()
    }

    fn settle(&mut self) -> usize {
        self.run_jobs();
        self.deliver()
    }

    /// While the gate is closed: notes the log at the first wait, then opens it.
    fn open_gate_on_first_wait(&self) -> Arc<Mutex<Option<Loads>>> {
        self.gate.idle.store(false, Ordering::SeqCst);
        let seen = Arc::new(Mutex::new(None));
        let (note, source, idle) = (Arc::clone(&seen), Arc::clone(&self.source), Arc::clone(&self.gate.idle));
        *self.gate.on_wait.lock().unwrap() = Some(Box::new(move || {
            note.lock().unwrap().get_or_insert_with(|| source.log());
            idle.store(true, Ordering::SeqCst);
        }));
        seen
    }
}

fn request(path: &str) -> ThumbRequest {
    ThumbRequest {
        path: path.to_owned(),
        stat: None,
    }
}

fn requests(paths: &[&str]) -> Vec<ThumbRequest> {
    paths.iter().map(|path| request(path)).collect()
}

fn loaded(path: &str, effort: Effort) -> (String, Effort) {
    (path.to_owned(), effort)
}

/// A script that blocks the first load matching `effort` until the returned sender is used.
fn blocking(
    effort: Effort,
    answer: impl Fn(Effort) -> bool + Send + Sync + 'static,
) -> (
    impl Fn(&ThumbRequest, Effort) -> bool + Send + Sync + 'static,
    Receiver<()>,
    Sender<()>,
) {
    let (entered_tx, entered_rx) = channel();
    let (release_tx, release_rx) = channel::<()>();
    let gate = Mutex::new(Some((entered_tx, release_rx)));
    let script = move |_: &ThumbRequest, now: Effort| {
        if now == effort {
            let taken = gate.lock().unwrap().take();
            if let Some((entered, release)) = taken {
                entered.send(()).unwrap();
                release.recv_timeout(GUARD).unwrap();
            }
        }
        answer(now)
    };
    (script, entered_rx, release_tx)
}

#[test]
fn new_loader_is_paused_and_runs_nothing() {
    let mut h = Harness::paused(1 << 20, |_, _| true);
    h.loader.want(&requests(&["a.jpg"]), &requests(&["b.jpg"]));
    assert_eq!(h.runner.started.load(Ordering::SeqCst), 0);
    h.loader.set_paused(false);
    assert_eq!(h.settle(), 2);
    assert!(h.loader.get("a.jpg").is_some());
}

#[test]
fn want_loads_only_the_visible_cells_then_the_read_ahead() {
    let mut h = Harness::new(|_, _| true);
    let folder: Vec<ThumbRequest> = (0..5000).map(|i| request(&format!("p{i:04}.jpg"))).collect();
    h.loader.want(&folder[100..130], &folder[130..160]);
    assert_eq!(h.settle(), 60);
    let expected: Vec<(String, Effort)> = folder[100..160]
        .iter()
        .map(|r| loaded(&r.path, Effort::Cheap))
        .collect();
    assert_eq!(h.source.log(), expected);
    assert!(h.loader.get("p0099.jpg").is_none());
}

#[test]
fn repeated_want_never_starts_more_than_two_jobs() {
    let mut h = Harness::new(|_, _| true);
    for _ in 0..10 {
        h.loader.want(&requests(&["a.jpg", "b.jpg", "c.jpg"]), &[]);
    }
    assert_eq!(h.runner.started.load(Ordering::SeqCst), 2);
}

#[test]
fn a_cell_scrolled_away_is_dropped_before_it_is_loaded() {
    let mut h = Harness::new(|_, _| true);
    h.loader.want(&requests(&["a.jpg"]), &requests(&["a2.jpg"]));
    h.loader.want(&requests(&["b.jpg"]), &[]);
    h.settle();
    assert_eq!(h.source.log(), [loaded("b.jpg", Effort::Cheap)]);
}

#[test]
fn pausing_stops_picking_the_next_item() {
    let (script, entered, release) = blocking(Effort::Cheap, |_| true);
    let mut h = Harness::new(script);
    h.loader.want(&requests(&["a.jpg", "b.jpg"]), &[]);
    let job = h.runner.take().unwrap();
    let worker = std::thread::spawn(job);
    entered.recv_timeout(GUARD).unwrap();
    h.loader.set_paused(true);
    release.send(()).unwrap();
    worker.join().unwrap();
    h.run_jobs();
    assert_eq!(h.source.log(), [loaded("a.jpg", Effort::Cheap)]);
    assert_eq!(h.deliver(), 1, "the load in progress still counts");
}

#[test]
fn read_ahead_waits_for_the_preload_gate_and_visible_cells_do_not() {
    let mut h = Harness::new(|_, _| true);
    let seen = h.open_gate_on_first_wait();
    h.loader.want(&requests(&["a.jpg"]), &requests(&["b.jpg"]));
    assert_eq!(h.settle(), 2);
    assert_eq!(seen.lock().unwrap().clone(), Some(vec![loaded("a.jpg", Effort::Cheap)]));
}

#[test]
fn a_visible_cheap_miss_decodes_only_when_the_preload_is_idle() {
    let mut h = Harness::new(|_, effort| effort == Effort::Full);
    let seen = h.open_gate_on_first_wait();
    h.loader.want(&requests(&["a.cr3"]), &[]);
    assert_eq!(h.settle(), 1);
    assert_eq!(seen.lock().unwrap().clone(), Some(vec![loaded("a.cr3", Effort::Cheap)]));
    assert_eq!(
        h.source.log(),
        [loaded("a.cr3", Effort::Cheap), loaded("a.cr3", Effort::Full)]
    );
}

#[test]
fn a_read_ahead_miss_decodes_only_once_the_cell_is_visible() {
    let mut h = Harness::new(|_, effort| effort == Effort::Full);
    h.loader.want(&[], &requests(&["a.cr3"]));
    h.settle();
    h.loader.want(&[], &requests(&["a.cr3"]));
    h.settle();
    assert_eq!(h.source.log(), [loaded("a.cr3", Effort::Cheap)]);
    h.loader.want(&requests(&["a.cr3"]), &[]);
    assert_eq!(h.settle(), 1);
    assert_eq!(
        h.source.log(),
        [loaded("a.cr3", Effort::Cheap), loaded("a.cr3", Effort::Full)]
    );
}

#[test]
fn a_soft_picture_on_screen_is_replaced_once_by_a_preview() {
    let mut h = Harness::new(|_, _| true);
    let (shown, next) = (requests(&["a.jpg"]), requests(&["b.jpg"]));
    h.loader.want(&shown, &next);
    h.settle();
    let soft = h.loader.get("a.jpg").unwrap().id();
    h.loader.want(&shown, &next);
    assert_eq!(h.settle(), 0, "the preload did not move");

    for expected in [1, 0] {
        h.loader.previews_moved();
        h.loader.want(&shown, &next);
        assert_eq!(h.settle(), expected);
    }

    assert_ne!(h.loader.get("a.jpg").unwrap().id(), soft);
    assert_eq!(
        h.source.log(),
        [
            loaded("a.jpg", Effort::Cheap),
            loaded("b.jpg", Effort::Cheap),
            loaded("a.jpg", Effort::Preview),
        ]
    );
}

#[test]
fn a_soft_picture_stays_without_a_preview_and_is_asked_once_per_photo_change() {
    let mut h = Harness::new(|_, effort| effort != Effort::Preview);
    let shown = requests(&["a.jpg"]);
    h.loader.want(&shown, &[]);
    h.settle();
    h.loader.previews_moved();
    for _ in 0..3 {
        h.loader.want(&shown, &[]);
        assert_eq!(h.settle(), 0);
        assert!(h.loader.get("a.jpg").is_some());
    }
    assert_eq!(
        h.source.log(),
        [loaded("a.jpg", Effort::Cheap), loaded("a.jpg", Effort::Preview)]
    );
}

#[test]
fn a_picture_loaded_during_the_preload_is_asked_again_when_it_is_idle() {
    let mut h = Harness::new(|_, _| true);
    h.gate.idle.store(false, Ordering::SeqCst);
    let shown = requests(&["a.jpg"]);
    h.loader.want(&shown, &[]);
    assert_eq!(h.settle(), 1);

    let seen = h.open_gate_on_first_wait();
    h.loader.want(&shown, &[]);
    assert_eq!(h.settle(), 1);

    assert_eq!(seen.lock().unwrap().as_ref().map(Vec::len), Some(1), "it waited");
    assert_eq!(
        h.source.log(),
        [loaded("a.jpg", Effort::Cheap), loaded("a.jpg", Effort::Preview)]
    );
}

#[test]
fn only_one_full_decode_runs_at_a_time() {
    let (script, entered, release) = blocking(Effort::Full, |effort| effort == Effort::Full);
    let mut h = Harness::new(script);
    h.loader.want(&requests(&["a.cr3", "b.cr3"]), &[]);
    let first = h.runner.take().unwrap();
    let second = h.runner.take().unwrap();
    let worker = std::thread::spawn(first);
    entered.recv_timeout(GUARD).unwrap();
    second();
    let full = |log: Vec<(String, Effort)>| log.iter().filter(|l| l.1 == Effort::Full).count();
    assert_eq!(full(h.source.log()), 1);
    release.send(()).unwrap();
    worker.join().unwrap();
    assert_eq!(h.deliver(), 2);
    assert_eq!(full(h.source.log()), 2);
}

#[test]
fn reset_ignores_the_results_of_the_old_folder() {
    let mut h = Harness::new(|_, _| true);
    h.loader.want(&requests(&["a.jpg"]), &[]);
    h.run_jobs();
    h.loader.reset();
    assert_eq!(h.deliver(), 0);
    assert!(h.loader.get("a.jpg").is_none());
    assert!(h.source.tokens.lock().unwrap()[0].is_canceled());

    h.loader.want(&requests(&["b.jpg"]), &[]);
    h.loader.reset();
    h.run_jobs();
    assert_eq!(h.source.log().len(), 1, "the queue was dropped before b was loaded");
    h.loader.want(&requests(&["c.jpg"]), &[]);
    assert_eq!(h.settle(), 1);
    assert!(!h.source.tokens.lock().unwrap()[1].is_canceled());
}

#[test]
fn forget_drops_a_thumbnail_and_a_load_in_progress() {
    let mut h = Harness::new(|_, _| true);
    h.loader.want(&requests(&["a.jpg"]), &[]);
    h.run_jobs();
    h.loader.forget("A.JPG");
    assert_eq!(h.deliver(), 0);
    assert!(h.loader.get("a.jpg").is_none());

    h.loader.want(&requests(&["a.jpg"]), &[]);
    assert_eq!(h.settle(), 1);
    h.loader.forget("a.jpg");
    assert!(h.loader.get("a.jpg").is_none());
}

#[test]
fn a_failure_is_not_retried_while_the_cell_stays_listed() {
    let mut h = Harness::new(|r, _| r.path != "bad.jpg");
    for _ in 0..3 {
        h.loader.want(&requests(&["bad.jpg"]), &[]);
        h.settle();
    }
    let once = [loaded("bad.jpg", Effort::Cheap), loaded("bad.jpg", Effort::Full)];
    assert_eq!(h.source.log(), once);
    h.loader.want(&requests(&["b.jpg"]), &[]);
    h.settle();
    h.loader.want(&requests(&["bad.jpg"]), &[]);
    h.settle();
    assert_eq!(h.source.log().len(), 5);
}

#[test]
fn a_transient_failure_is_asked_again_by_the_next_want_only() {
    let mut h = Harness::new(|_, effort| effort == Effort::Full);
    h.source.busy_once.store(true, Ordering::SeqCst);
    h.loader.want(&requests(&["a.cr3"]), &[]);
    assert_eq!(h.settle(), 0);
    assert!(h.runner.take().is_none(), "no retry on its own");
    h.loader.want(&requests(&["a.cr3"]), &[]);
    assert_eq!(h.settle(), 1);
    assert_eq!(
        h.source.log(),
        [
            loaded("a.cr3", Effort::Cheap),
            loaded("a.cr3", Effort::Full),
            loaded("a.cr3", Effort::Full)
        ]
    );
}

#[test]
fn a_panic_in_the_source_is_a_failure_and_frees_the_job() {
    let mut h = Harness::new(|r, _| {
        assert!(r.path != "bad.jpg", "fake decoder panic");
        true
    });
    h.loader.want(&requests(&["bad.jpg"]), &[]);
    assert_eq!(h.settle(), 0);
    h.loader.want(&requests(&["bad.jpg", "a.jpg", "b.jpg"]), &[]);
    assert_eq!(h.settle(), 2);
    assert_eq!(h.runner.started.load(Ordering::SeqCst), 3);
    assert_eq!(h.source.log().len(), 4);
}

#[test]
fn the_cache_stays_within_its_budget() {
    let mut h = Harness::paused(2 * THUMB_BYTES, |_, _| true);
    h.loader.set_paused(false);
    h.loader.want(&requests(&["a.jpg", "b.jpg", "c.jpg"]), &[]);
    assert_eq!(h.settle(), 3);
    assert!(h.loader.get("a.jpg").is_none());
    assert!(h.loader.get("b.jpg").is_some());
    assert!(h.loader.get("c.jpg").is_some());
}

#[test]
fn a_screen_larger_than_the_budget_stops_loading() {
    let mut h = Harness::paused(2 * THUMB_BYTES, |_, _| true);
    h.loader.set_paused(false);
    let screen = requests(&["a.jpg", "b.jpg", "c.jpg"]);
    // As the window does: a stored thumbnail lists the cells again.
    for _ in 0..4 {
        h.loader.want(&screen, &[]);
        h.settle();
    }
    assert_eq!(
        h.source.log().len(),
        3,
        "the evicted cell is not loaded again beside the others"
    );

    // Alone on screen it fits.
    h.loader.want(&requests(&["a.jpg"]), &[]);
    assert_eq!(h.settle(), 1);
    assert!(h.loader.get("a.jpg").is_some());
}

#[test]
fn a_changed_file_is_loaded_again() {
    let stat = |length| {
        Some(FileStat {
            length,
            last_write_utc: DateTimeUtc::from_ticks(1).unwrap(),
        })
    };
    let cell = |length| {
        [ThumbRequest {
            path: "a.jpg".to_owned(),
            stat: stat(length),
        }]
    };
    let mut h = Harness::new(|_, _| true);
    h.loader.want(&cell(1), &[]);
    h.settle();
    h.loader.want(&cell(1), &[]);
    h.settle();
    assert_eq!(h.source.log().len(), 1);
    h.loader.want(&cell(2), &[]);
    assert!(h.loader.get("a.jpg").is_none(), "the stale thumbnail is not shown");
    assert_eq!(h.settle(), 1);
    assert_eq!(h.source.log().len(), 2);
}

#[test]
fn paths_that_differ_only_in_case_load_once() {
    let mut h = Harness::new(|_, _| true);
    h.loader.want(&requests(&["A.jpg", "a.JPG", ""]), &requests(&["a.jpg"]));
    assert_eq!(h.settle(), 1);
    assert_eq!(h.source.log().len(), 1);
}

#[test]
fn a_dropped_loader_loads_nothing_more() {
    let mut h = Harness::new(|_, _| true);
    h.loader.want(&requests(&["a.jpg"]), &[]);
    let Harness {
        loader, source, runner, ..
    } = h;
    drop(loader);
    while let Some(job) = runner.take() {
        job();
    }
    assert!(source.log().is_empty());
}

#[test]
fn thumbnail_budget_is_a_64th_of_the_memory_within_its_limits() {
    assert_eq!(thumbnail_budget(1 << 30), 64 << 20);
    assert_eq!(thumbnail_budget(8 << 30), 128 << 20);
    assert_eq!(thumbnail_budget(32 << 30), 256 << 20);
}

#[test]
fn content_rect_cuts_the_bars_of_an_exif_thumbnail() {
    assert_eq!(thumbnail_content_rect((160, 120), (6000, 4000)), (0, 6, 160, 107));
    assert_eq!(thumbnail_content_rect((120, 160), (4000, 6000)), (6, 0, 107, 160));
    assert_eq!(thumbnail_content_rect((160, 120), (1920, 1080)), (0, 15, 160, 90));
    assert_eq!(thumbnail_content_rect((160, 120), (4000, 3000)), (0, 0, 160, 120));
    // One pixel of difference is left alone, two are cut.
    assert_eq!(thumbnail_content_rect((160, 120), (160, 119)), (0, 0, 160, 120));
    assert_eq!(thumbnail_content_rect((160, 120), (160, 118)), (0, 1, 160, 118));
    assert_eq!(thumbnail_content_rect((160, 120), (0, 4000)), (0, 0, 160, 120));
    assert_eq!(thumbnail_content_rect((160, 120), (6000, -1)), (0, 0, 160, 120));
    assert_eq!(thumbnail_content_rect((0, 120), (6000, 4000)), (0, 0, 0, 120));
    assert_eq!(thumbnail_content_rect((160, 120), (i32::MAX, 1)), (0, 59, 160, 1));
    assert_eq!(
        thumbnail_content_rect((i32::MAX, i32::MAX), (i32::MAX, i32::MAX)),
        (0, 0, i32::MAX, i32::MAX)
    );
}

#[test]
fn crop_pixels_copies_the_rect_and_refuses_one_outside() {
    let mut source = PixelBuffer::allocate(4, 3, PixelLayout::Pbgra32).unwrap();
    for (i, byte) in source.bytes_mut().unwrap().iter_mut().enumerate() {
        *byte = u8::try_from(i).unwrap();
    }
    let crop = crop_pixels(&source, (1, 1, 2, 2)).unwrap();
    assert_eq!((crop.width(), crop.height(), crop.stride()), (2, 2, 8));
    assert_eq!(crop.layout(), PixelLayout::Pbgra32);
    assert_eq!(crop.get_row(0).unwrap(), &source.get_row(1).unwrap()[4..12]);
    assert_eq!(crop.get_row(1).unwrap(), &source.get_row(2).unwrap()[4..12]);
    for outside in [
        (-1, 0, 2, 2),
        (0, -1, 2, 2),
        (3, 0, 2, 1),
        (0, 2, 1, 2),
        (0, 0, 0, 1),
        (1, 0, i32::MAX, 1),
    ] {
        assert!(crop_pixels(&source, outside).is_none(), "{outside:?}");
    }
}

#[test]
fn is_on_screen_is_true_only_for_a_cell_of_the_last_visible_list() {
    let mut h = Harness::new(|_, _| true);
    h.loader.want(&requests(&["a.jpg"]), &requests(&["b.jpg"]));
    h.run_jobs();
    let events: Vec<ThumbEvent> = h.events.lock().unwrap().drain(..).collect();
    let on_screen = |h: &Harness| -> Vec<bool> { events.iter().map(|event| h.loader.is_on_screen(event)).collect() };
    assert_eq!(on_screen(&h), [true, false], "visible, then read-ahead");

    // The read-ahead one is wanted on screen before its answer is taken.
    h.loader.want(&requests(&["B.JPG"]), &[]);
    assert_eq!(on_screen(&h), [false, true]);

    h.loader.forget("b.jpg");
    assert_eq!(on_screen(&h), [false, false], "forgotten");

    h.loader.want(&requests(&["c.jpg"]), &[]);
    assert_eq!(on_screen(&h), [false, false], "not listed");
}
