//! Rust-only (workspace plan W13): `HistogramCoordinator` over a queued runner. No thread, no clock.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pr_app::coordinators::histogram::{HistogramCoordinator, HistogramEvent};
use pr_app::coordinators::zoom_detail::{BackgroundJob, BackgroundRunner};
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::pixels::{PixelBuffer, PixelLayout};

#[derive(Default)]
struct QueuedRunner {
    jobs: Mutex<VecDeque<BackgroundJob>>,
    started: AtomicUsize,
}

impl QueuedRunner {
    fn run_all(&self) {
        loop {
            let job = self.jobs.lock().unwrap().pop_front();
            let Some(job) = job else { return };
            job();
        }
    }

    fn started(&self) -> usize {
        self.started.load(Ordering::SeqCst)
    }
}

impl BackgroundRunner for QueuedRunner {
    fn run(&self, _name: &'static str, job: BackgroundJob) {
        self.started.fetch_add(1, Ordering::SeqCst);
        self.jobs.lock().unwrap().push_back(job);
    }
}

struct Env {
    runner: Arc<QueuedRunner>,
    events: Arc<Mutex<Vec<HistogramEvent>>>,
    coordinator: HistogramCoordinator,
}

impl Env {
    fn new() -> Self {
        let runner = Arc::new(QueuedRunner::default());
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let coordinator = HistogramCoordinator::new(runner.clone(), move |event| sink.lock().unwrap().push(event));
        Self {
            runner,
            events,
            coordinator,
        }
    }

    fn take_events(&self) -> Vec<HistogramEvent> {
        std::mem::take(&mut *self.events.lock().unwrap())
    }

    /// Runs the queued jobs and hands every answer back; true when the histogram changed.
    fn finish(&mut self) -> bool {
        self.runner.run_all();
        let mut changed = false;
        for event in self.take_events() {
            changed |= self.coordinator.complete(event);
        }
        changed
    }

    /// The only red value of the shown histogram.
    fn shown_red(&self) -> Option<usize> {
        self.coordinator
            .current()
            .and_then(|histogram| histogram.red.iter().position(|count| *count != 0))
    }
}

fn buffer(red: u8) -> PixelBuffer {
    let mut buffer = PixelBuffer::allocate(4, 4, PixelLayout::Bgr32).unwrap();
    for pixel in buffer.bytes_mut().unwrap().chunks_exact_mut(4) {
        pixel.copy_from_slice(&[0, 0, red, 255]);
    }
    buffer
}

fn image(red: u8) -> PlatformImage {
    PlatformImage::Pixels(Arc::new(buffer(red)))
}

#[test]
fn no_job_unless_asked() {
    let mut env = Env::new();
    assert!(!env.coordinator.want(None));
    assert!(!env.coordinator.want(Some(&PlatformImage::Opaque(Arc::new(1_u8)))));
    assert_eq!(env.runner.started(), 0);
    assert!(env.coordinator.current().is_none());
}

#[test]
fn result_becomes_current() {
    let mut env = Env::new();
    env.coordinator.want(Some(&image(7)));
    assert!(!env.coordinator.is_current());
    assert!(env.finish());
    assert!(env.coordinator.is_current());
    assert_eq!(env.shown_red(), Some(7));
}

#[test]
fn same_image_is_not_computed_twice() {
    let mut env = Env::new();
    let first = image(7);
    env.coordinator.want(Some(&first));
    env.finish();
    env.coordinator.want(Some(&first.clone()));
    assert_eq!(env.runner.started(), 1);
}

#[test]
fn latest_wins_with_one_job() {
    let mut env = Env::new();
    env.coordinator.want(Some(&image(1)));
    env.coordinator.want(Some(&image(2)));
    assert_eq!(env.runner.started(), 1);
    env.runner.run_all();
    let mut events = env.take_events();
    assert_eq!(events.len(), 1);
    assert!(env.coordinator.complete(events.remove(0)));
    assert_eq!(env.shown_red(), Some(2));
}

#[test]
fn stale_answer_is_ignored() {
    let mut env = Env::new();
    env.coordinator.want(Some(&image(1)));
    env.runner.run_all();
    let stale = env.take_events().remove(0);
    env.coordinator.want(Some(&image(2)));
    assert!(!env.coordinator.complete(stale));
    assert!(env.coordinator.current().is_none());
    env.finish();
    assert_eq!(env.shown_red(), Some(2));
}

#[test]
fn old_histogram_stays_until_the_new_one() {
    let mut env = Env::new();
    env.coordinator.want(Some(&image(1)));
    env.finish();
    assert!(!env.coordinator.want(Some(&image(2))));
    assert_eq!(env.shown_red(), Some(1));
    assert!(!env.coordinator.is_current());
    env.finish();
    assert_eq!(env.shown_red(), Some(2));
}

#[test]
fn clear_drops_job_and_result() {
    let mut env = Env::new();
    let first = image(1);
    env.coordinator.want(Some(&first));
    assert!(!env.coordinator.want(None));
    env.runner.run_all();
    assert!(env.take_events().is_empty());

    env.coordinator.want(Some(&first));
    env.runner.run_all();
    let late = env.take_events().remove(0);
    env.coordinator.clear();
    assert!(!env.coordinator.complete(late));
    assert!(env.coordinator.current().is_none());

    env.coordinator.want(Some(&first));
    assert!(env.finish());
    assert!(env.coordinator.clear(), "a shown histogram was dropped");
}

#[test]
fn disposed_buffer_gives_nothing_and_is_not_retried() {
    let mut env = Env::new();
    env.coordinator.want(Some(&image(1)));
    env.finish();
    let mut disposed = buffer(2);
    disposed.dispose();
    let disposed = PlatformImage::Pixels(Arc::new(disposed));
    env.coordinator.want(Some(&disposed));
    assert!(env.finish(), "the histogram of the other image is dropped");
    assert!(env.coordinator.current().is_none());
    env.coordinator.want(Some(&disposed));
    assert_eq!(env.runner.started(), 2);
}
