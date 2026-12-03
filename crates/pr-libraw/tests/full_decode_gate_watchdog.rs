//! Rust-only hung-holder watchdog of `FullDecodeGate` (security review item `media-3`; C# `FullDecodeGate.cs` has no twin: it
//! waits forever). The holder timer runs on an injected clock, so no test waits for real time: every wait is a channel or
//! condvar event with a 30 s bound.

use std::error::Error;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Duration;

use pr_core::abstractions::SourceReadPriority::{Preload, Viewer};
use pr_core::abstractions::{Log, SourceReadPriority};
use pr_core::sync::CancelToken;
use pr_libraw::full_decode_gate::{
    FullDecodeGate, FullDecodeLease, GateError, HOLDER_HANG_LIMIT, HOLDER_HANG_LOG_MESSAGE, PRELOAD_QUEUE_BUSY_MESSAGE,
};

const BOUND: Duration = Duration::from_secs(30);
const TICK: Duration = Duration::from_millis(1);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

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

    /// Blocks until the clock was read after `reads`. The gate reads it under its lock, so a following gate query sees what
    /// the reader decided with the new time.
    fn await_read_after(&self, reads: u64) {
        let (_state, timeout) = self
            .read
            .wait_timeout_while(lock(&self.state), BOUND, |state| state.1 <= reads)
            .unwrap_or_else(PoisonError::into_inner);
        assert!(!timeout.timed_out(), "the waiter never read the clock");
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
    gate: FullDecodeGate,
    clock: Arc<FakeClock>,
    log: Arc<Warnings>,
    queued: Receiver<()>,
}

impl Rig {
    fn new() -> Self {
        let clock = Arc::new(FakeClock::default());
        let source = Arc::clone(&clock);
        let (queued_tx, queued) = mpsc::channel();
        let queued_tx: Mutex<Sender<()>> = Mutex::new(queued_tx);
        let gate = FullDecodeGate::with_clock(
            2,
            Arc::new(move |_| lock(&queued_tx).send(()).map_err(|error| error.to_string())),
            Arc::new(move || {
                let mut state = lock(&source.state);
                state.1 += 1;
                source.read.notify_all();
                state.0
            }),
        );
        let log = Arc::new(Warnings::default());
        gate.set_log(Arc::clone(&log) as Arc<dyn Log>);
        Self {
            gate,
            clock,
            log,
            queued,
        }
    }

    fn hold(&self) -> FullDecodeLease {
        self.gate
            .enter(Viewer, &CancelToken::none())
            .expect("the free slot is granted")
    }

    /// Starts a waiter and returns once it is in its lane.
    fn queue(&self, priority: SourceReadPriority) -> Receiver<Result<FullDecodeLease, GateError>> {
        let gate = self.gate.clone();
        let (done, result) = mpsc::channel();
        thread::spawn(move || done.send(gate.enter(priority, &CancelToken::new())));
        self.queued.recv_timeout(BOUND).expect("the waiter queued");
        result
    }

    fn warnings(&self) -> Vec<String> {
        lock(&self.log.0).clone()
    }
}

fn outcome(result: &Receiver<Result<FullDecodeLease, GateError>>) -> Result<FullDecodeLease, GateError> {
    result.recv_timeout(BOUND).expect("the waiter returned")
}

fn assert_gave_up(result: &Receiver<Result<FullDecodeLease, GateError>>) {
    assert_eq!(
        outcome(result).map(|_| ()),
        Err(GateError::Busy {
            message: PRELOAD_QUEUE_BUSY_MESSAGE.to_owned()
        })
    );
}

#[test]
fn enter_holder_past_the_limit_queued_and_later_waiters_get_busy_and_one_warning() {
    let rig = Rig::new();
    let hung = rig.hold();
    let viewer = rig.queue(Viewer);
    let preload = rig.queue(Preload);

    rig.clock.set(HOLDER_HANG_LIMIT + TICK);

    assert_gave_up(&viewer);
    assert_gave_up(&preload);
    assert_gave_up(&rig.queue(Viewer));
    assert_eq!((rig.gate.queued_viewers(), rig.gate.queued_preloads()), (0, 0));
    assert_eq!(rig.gate.slots_available(), 0, "the hung holder keeps the slot");
    assert_eq!(rig.warnings(), [HOLDER_HANG_LOG_MESSAGE]);
    drop(hung);
}

#[test]
fn enter_holder_exactly_at_the_limit_the_waiter_stays_queued_and_is_served() {
    let rig = Rig::new();
    let slow = rig.hold();
    let viewer = rig.queue(Viewer);

    let reads = rig.clock.set(HOLDER_HANG_LIMIT);
    rig.clock.await_read_after(reads);

    assert_eq!(rig.gate.queued_viewers(), 1);
    drop(slow);
    outcome(&viewer).expect("a slow decode below the limit still hands the slot on");
    assert!(rig.warnings().is_empty());
}

#[test]
fn enter_the_slot_changes_hands_the_limit_counts_from_the_new_holder() {
    let rig = Rig::new();
    let first = rig.hold();
    let second = rig.queue(Viewer);
    let reads = rig.clock.set(HOLDER_HANG_LIMIT);
    rig.clock.await_read_after(reads);
    drop(first);
    let second = outcome(&second).expect("granted");
    let third = rig.queue(Viewer);

    let reads = rig.clock.set(HOLDER_HANG_LIMIT * 2);
    rig.clock.await_read_after(reads);
    assert_eq!(
        rig.gate.queued_viewers(),
        1,
        "total waiting time is not what is limited"
    );

    rig.clock.set(HOLDER_HANG_LIMIT * 2 + TICK);
    assert_gave_up(&third);
    drop(second);
}

#[test]
fn enter_a_hung_holder_finally_releases_the_gate_works_again_and_warns_again_for_the_next() {
    let rig = Rig::new();
    let hung = rig.hold();
    let waiter = rig.queue(Viewer);
    rig.clock.set(HOLDER_HANG_LIMIT + TICK);
    assert_gave_up(&waiter);

    drop(hung);
    assert_eq!(rig.gate.slots_available(), 1);
    // The new holder starts its own timer at the current time.
    let next = rig.hold();
    let waiter = rig.queue(Viewer);
    let reads = rig.clock.set(HOLDER_HANG_LIMIT * 2);
    rig.clock.await_read_after(reads);
    assert_eq!(rig.gate.queued_viewers(), 1);

    rig.clock.set(HOLDER_HANG_LIMIT * 2 + TICK * 2);
    assert_gave_up(&waiter);
    assert_eq!(rig.warnings(), [HOLDER_HANG_LOG_MESSAGE, HOLDER_HANG_LOG_MESSAGE]);
    drop(next);
}
