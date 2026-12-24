//! Rust-only (workspace plan W12, W13): one worker job at a time where the latest request wins. A request made while the
//! job runs cancels the running one and replaces any request still waiting.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pr_core::sync::CancelToken;

use crate::coordinators::zoom_detail::{BackgroundRunner, catch_job};
use crate::misc::app_log::AppLog;

type Job<I> = dyn Fn(I, u64, &CancelToken) + Send + Sync;

struct Pending<I> {
    input: I,
    ticket: u64,
    cancel: CancelToken,
}

struct State<I> {
    pending: Option<Pending<I>>,
    /// A worker is draining `pending`.
    running: bool,
    /// The token of the latest request.
    cancel: CancelToken,
    last_ticket: u64,
}

struct Shared<I> {
    state: Mutex<State<I>>,
    job: Box<Job<I>>,
}

impl<I> Shared<I> {
    fn state(&self) -> MutexGuard<'_, State<I>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn drain(&self) {
        loop {
            let next = {
                let mut state = self.state();
                let next = state.pending.take();
                state.running = next.is_some();
                next
            };
            let Some(Pending { input, ticket, cancel }) = next else {
                return;
            };
            // A panic must not leave `running` set, or no later request would ever start.
            catch_job(
                || (self.job)(input, ticket, &cancel),
                |text| AppLog::global().error(&format!("Background job failed: {text}"), None),
            );
        }
    }
}

/// The job runs outside the lock; it is given the ticket of its request so the caller can tell a stale answer.
pub(crate) struct LatestJob<I: Send + 'static> {
    shared: Arc<Shared<I>>,
    runner: Arc<dyn BackgroundRunner>,
    thread: &'static str,
}

impl<I: Send + 'static> fmt::Debug for LatestJob<I> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LatestJob")
            .field("thread", &self.thread)
            .finish_non_exhaustive()
    }
}

impl<I: Send + 'static> LatestJob<I> {
    pub(crate) fn new(
        thread: &'static str,
        runner: Arc<dyn BackgroundRunner>,
        job: impl Fn(I, u64, &CancelToken) + Send + Sync + 'static,
    ) -> Self {
        Self {
            shared: Arc::new(Shared {
                state: Mutex::new(State {
                    pending: None,
                    running: false,
                    cancel: CancelToken::new(),
                    last_ticket: 0,
                }),
                job: Box::new(job),
            }),
            runner,
            thread,
        }
    }

    /// Asks for `input` to be processed and returns the ticket of the request.
    pub(crate) fn submit(&self, input: I) -> u64 {
        let (ticket, start) = {
            let mut state = self.shared.state();
            state.cancel.cancel();
            state.cancel = CancelToken::new();
            state.last_ticket = state.last_ticket.wrapping_add(1);
            let ticket = state.last_ticket;
            let cancel = state.cancel.clone();
            state.pending = Some(Pending { input, ticket, cancel });
            let start = !state.running;
            state.running = true;
            (ticket, start)
        };
        // Outside the lock: a runner may run the job on the caller.
        if start {
            let shared = Arc::clone(&self.shared);
            self.runner.run(self.thread, Box::new(move || shared.drain()));
        }
        ticket
    }

    /// Cancels the running job and forgets the waiting request.
    pub(crate) fn clear(&self) {
        let mut state = self.shared.state();
        state.cancel.cancel();
        state.pending = None;
    }
}

impl<I: Send + 'static> Drop for LatestJob<I> {
    fn drop(&mut self) {
        self.clear();
    }
}
