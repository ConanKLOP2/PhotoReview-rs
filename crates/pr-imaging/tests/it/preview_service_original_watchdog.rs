//! Rust-only hung-holder watchdog of the one-slot original decode gate (security review item `media-3`; C#
//! `PreviewImageService._originalDecodeGate` has no twin: it waits forever). The holder timer runs on an injected clock,
//! so no test waits for real time: every wait is a condvar event or a handle with a hang guard.

use crate::support;

use std::collections::HashSet;
use std::error::Error;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::Duration;

use pr_core::abstractions::Log;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{DecodeRequest, DecodedImageView, ImageInfo};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::service::handle::{
    ORIGINAL_GATE_BUSY_MESSAGE, ORIGINAL_HOLDER_HANG_LIMIT, ORIGINAL_HOLDER_HANG_LOG_MESSAGE, PreviewHandle,
};
use pr_imaging::service::{PreviewError, PreviewImageService, PreviewResult};
use pr_test_support::TempRoot;
use support::preview_service::{FakeDecoder, TIMEOUT, config, lock};

const TICK: Duration = Duration::from_millis(1);
/// A start delay no test waits out.
const NEVER: Duration = Duration::from_secs(3600);

/// `(now, reads)` of the injected clock.
#[derive(Default)]
struct FakeClock {
    state: Mutex<(Duration, u64)>,
    read: Condvar,
}

impl FakeClock {
    /// Sets the time and returns the number of reads made before it.
    fn set(&self, now: Duration) -> u64 {
        let mut state = lock(&self.state);
        state.0 = now;
        state.1
    }

    fn reads(&self) -> u64 {
        lock(&self.state).1
    }

    /// Blocks until the clock was read more than `reads` times.
    fn await_reads_above(&self, reads: u64) {
        let (_state, timeout) = self
            .read
            .wait_timeout_while(lock(&self.state), TIMEOUT, |state| state.1 <= reads)
            .unwrap_or_else(PoisonError::into_inner);
        assert!(!timeout.timed_out(), "the clock was not read");
    }
}

/// A decoder whose decode of a file blocks until that file is released.
#[derive(Debug)]
struct HeldDecoder {
    inner: Arc<FakeDecoder>,
    started: Mutex<HashSet<String>>,
    released: Mutex<HashSet<String>>,
    changed: Condvar,
}

impl HeldDecoder {
    fn release(&self, name: &str) {
        lock(&self.released).insert(name.to_owned());
        self.changed.notify_all();
    }
}

impl ImageDecoder for HeldDecoder {
    fn decode(&self, request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
        let name = request
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        lock(&self.started).insert(name.clone());
        self.changed.notify_all();
        let (released, timeout) = self
            .changed
            .wait_timeout_while(lock(&self.released), TIMEOUT, |released| !released.contains(&name))
            .unwrap_or_else(PoisonError::into_inner);
        drop(released);
        assert!(!timeout.timed_out(), "{name} was never released");
        self.inner.decode(request)
    }

    fn read_info(&self, path: &str) -> Result<ImageInfo, DecodeError> {
        self.inner.read_info(path)
    }
}

#[derive(Default)]
struct Warnings(Mutex<Vec<String>>);

impl Log for Warnings {
    fn enabled(&self) -> bool {
        true
    }
    fn info(&self, _message: &str) {}
    fn warn(&self, message: &str) {
        lock(&self.0).push(message.to_owned());
    }
    fn error(&self, _message: &str, _error: Option<&(dyn Error + 'static)>) {}
}

struct Rig {
    root: TempRoot,
    service: PreviewImageService,
    decoder: Arc<HeldDecoder>,
    clock: Arc<FakeClock>,
    log: Arc<Warnings>,
}

impl Rig {
    fn new(label: &str) -> Self {
        let root = TempRoot::new(label);
        let decoder = Arc::new(HeldDecoder {
            inner: FakeDecoder::new(),
            started: Mutex::new(HashSet::new()),
            released: Mutex::new(HashSet::new()),
            changed: Condvar::new(),
        });
        let clock = Arc::new(FakeClock::default());
        let source = Arc::clone(&clock);
        let log = Arc::new(Warnings::default());
        let mut config = config(&root.join("cache"), Arc::clone(&decoder) as Arc<dyn ImageDecoder>);
        config.log = Some(Arc::clone(&log) as Arc<dyn Log>);
        config.original_gate_clock = Some(Arc::new(move || {
            let mut state = lock(&source.state);
            state.1 += 1;
            source.read.notify_all();
            state.0
        }));
        let service = PreviewImageService::new(config).expect("the service builds");
        Self {
            root,
            service,
            decoder,
            clock,
            log,
        }
    }

    fn request(&self, name: &str, token: &CancelToken) -> PreviewHandle {
        self.request_after(name, token, Duration::ZERO)
    }

    fn request_after(&self, name: &str, token: &CancelToken, delay: Duration) -> PreviewHandle {
        let path = self.root.join(name);
        std::fs::write(&path, [1u8, 2, 3, 4]).expect("write the source file");
        let path = path.to_string_lossy().into_owned();
        let key = self.service.get_current_cache_key(&path).expect("key");
        self.service.decode_original_after(&path, &key, token, delay)
    }

    /// Starts the decode of `name` on the free slot and returns once it is inside the decoder.
    fn hold(&self, name: &str) -> PreviewHandle {
        let handle = self.request(name, &CancelToken::none());
        self.await_started(name);
        handle
    }

    fn await_started(&self, name: &str) {
        let (started, timeout) = self
            .decoder
            .changed
            .wait_timeout_while(lock(&self.decoder.started), TIMEOUT, |started| !started.contains(name))
            .unwrap_or_else(PoisonError::into_inner);
        drop(started);
        assert!(!timeout.timed_out(), "{name} never started");
    }

    /// Starts a request behind a holder and returns once it has timed the holder (it is waiting).
    fn queue(&self, name: &str) -> PreviewHandle {
        let reads = self.clock.reads();
        let handle = self.request(name, &CancelToken::none());
        self.clock.await_reads_above(reads);
        handle
    }

    /// Sets the time and returns once the single waiter looked at it AND chose to go on waiting (it looked again).
    fn set_and_expect_still_waiting(&self, now: Duration, waiter: PreviewHandle) -> PreviewHandle {
        let reads = self.clock.set(now);
        self.clock.await_reads_above(reads + 1);
        assert!(!waiter.is_ready(), "the waiter must still wait");
        waiter
    }

    fn warnings(&self) -> Vec<String> {
        lock(&self.log.0).clone()
    }
}

fn finish(handle: PreviewHandle) -> PreviewResult {
    match handle.wait_timeout(TIMEOUT) {
        Ok(result) => result,
        Err(_) => panic!("the request did not finish within {TIMEOUT:?}"),
    }
}

fn assert_served(handle: PreviewHandle) {
    if let Err(error) = finish(handle) {
        panic!("the request failed: {error:?}");
    }
}

fn assert_gave_up(handle: PreviewHandle) {
    match finish(handle) {
        Err(error @ PreviewError::Decode(_)) => {
            assert!(error.is_busy(), "{error:?}");
            assert_eq!(error.to_string(), ORIGINAL_GATE_BUSY_MESSAGE);
        }
        Err(error) => panic!("unexpected error: {error:?}"),
        Ok(_) => panic!("the request succeeded behind a hung holder"),
    }
}

#[test]
fn decode_original_holder_past_the_limit_waiting_and_later_requests_get_busy_and_one_warning() {
    let rig = Rig::new("original-watchdog-hung");
    let hung = rig.hold("hung.jpg");
    let first = rig.queue("first.jpg");
    let second = rig.queue("second.jpg");

    rig.clock.set(ORIGINAL_HOLDER_HANG_LIMIT + TICK);

    assert_gave_up(first);
    assert_gave_up(second);
    assert_gave_up(rig.request("later.jpg", &CancelToken::none()));
    assert!(!hung.is_ready(), "the holder is not touched");
    assert_eq!(rig.warnings(), [ORIGINAL_HOLDER_HANG_LOG_MESSAGE]);
    rig.decoder.release("hung.jpg");
    assert_served(hung);
    assert_eq!(rig.decoder.inner.calls(), 1, "only the holder ever decoded");
}

#[test]
fn decode_original_holder_exactly_at_the_limit_the_waiter_stays_and_is_served() {
    let rig = Rig::new("original-watchdog-limit");
    let slow = rig.hold("slow.jpg");
    let waiter = rig.queue("next.jpg");
    let waiter = rig.set_and_expect_still_waiting(ORIGINAL_HOLDER_HANG_LIMIT, waiter);

    rig.decoder.release("next.jpg");
    rig.decoder.release("slow.jpg");

    assert_served(slow);
    assert_served(waiter);
    assert!(rig.warnings().is_empty());
}

#[test]
fn decode_original_the_slot_changes_hands_the_limit_counts_from_the_new_holder() {
    let rig = Rig::new("original-watchdog-hands");
    let first = rig.hold("a.jpg");
    let second = rig.queue("b.jpg");
    let second = rig.set_and_expect_still_waiting(ORIGINAL_HOLDER_HANG_LIMIT, second);
    rig.decoder.release("a.jpg");
    assert_served(first);
    rig.await_started("b.jpg");

    let third = rig.queue("c.jpg");
    let third = rig.set_and_expect_still_waiting(ORIGINAL_HOLDER_HANG_LIMIT * 2, third);

    rig.clock.set(ORIGINAL_HOLDER_HANG_LIMIT * 2 + TICK);
    assert_gave_up(third);
    rig.decoder.release("b.jpg");
    assert_served(second);
}

#[test]
fn decode_original_a_hung_holder_finally_ends_the_gate_works_again_and_warns_for_the_next() {
    let rig = Rig::new("original-watchdog-recovers");
    let hung = rig.hold("a.jpg");
    let waiter = rig.queue("b.jpg");
    rig.clock.set(ORIGINAL_HOLDER_HANG_LIMIT + TICK);
    assert_gave_up(waiter);
    rig.decoder.release("a.jpg");
    assert_served(hung);

    // The new holder starts its own timer at the current time.
    let next = rig.hold("c.jpg");
    let waiter = rig.queue("d.jpg");
    let waiter = rig.set_and_expect_still_waiting(ORIGINAL_HOLDER_HANG_LIMIT * 2, waiter);

    rig.clock.set(ORIGINAL_HOLDER_HANG_LIMIT * 2 + TICK * 2);
    assert_gave_up(waiter);
    assert_eq!(
        rig.warnings()
            .iter()
            .filter(|line| *line == ORIGINAL_HOLDER_HANG_LOG_MESSAGE)
            .count(),
        2
    );
    rig.decoder.release("c.jpg");
    assert_served(next);
}

#[test]
fn decode_original_cancelled_waiter_behind_a_hung_holder_stays_canceled() {
    let rig = Rig::new("original-watchdog-cancel");
    let hung = rig.hold("a.jpg");
    let token = CancelToken::new();
    let reads = rig.clock.reads();
    let waiter = rig.request("b.jpg", &token);
    rig.clock.await_reads_above(reads);

    token.cancel();

    assert!(matches!(finish(waiter), Err(PreviewError::Canceled)));
    assert!(rig.warnings().is_empty());
    rig.decoder.release("a.jpg");
    assert_served(hung);
}

#[test]
fn decode_original_after_cancelled_during_its_start_delay_never_decodes() {
    let rig = Rig::new("original-delay-cancel");
    let token = CancelToken::new();
    let delayed = rig.request_after("a.jpg", &token, NEVER);
    assert!(!delayed.is_ready(), "the request waits its delay");

    token.cancel();

    assert!(matches!(finish(delayed), Err(PreviewError::Canceled)));
    assert_eq!(rig.decoder.inner.calls(), 0);
}

#[test]
fn decode_original_after_does_not_hold_the_gate_while_it_waits() {
    let rig = Rig::new("original-delay-gate");
    let token = CancelToken::new();
    let delayed = rig.request_after("a.jpg", &token, NEVER);
    rig.decoder.release("b.jpg");

    assert_served(rig.request("b.jpg", &CancelToken::none()));

    assert!(!delayed.is_ready());
    token.cancel();
    assert!(matches!(finish(delayed), Err(PreviewError::Canceled)));
    assert_eq!(rig.decoder.inner.calls(), 1, "only the request without a delay decoded");
}

#[test]
fn decode_original_after_a_short_delay_still_decodes() {
    let rig = Rig::new("original-delay-elapsed");
    rig.decoder.release("a.jpg");
    assert_served(rig.request_after("a.jpg", &CancelToken::new(), TICK));
    assert_eq!(rig.decoder.inner.calls(), 1);
}
