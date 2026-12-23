//! Cancellation (C# `CancellationToken`), per docs/adr/R0003-concurrency.md.

#[cfg(test)]
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

/// A cancellation flag shared by clones. Cancelling is one-way. Long-running work checks
/// [`is_canceled`](Self::is_canceled) between steps (per file, per batch, per decode stage); a thread that only has to
/// sleep until then uses [`wait_timeout`](Self::wait_timeout). There is no callback registration.
#[derive(Debug, Clone, Default)]
pub struct CancelToken {
    state: Arc<State>,
}

#[derive(Debug, Default)]
struct State {
    canceled: AtomicBool,
    /// Held while the flag is set and while a waiter looks at it, so no wake-up is lost. `is_canceled` does not take it.
    gate: Mutex<()>,
    changed: Condvar,
    #[cfg(test)]
    waits: AtomicUsize,
}

impl CancelToken {
    pub fn new() -> Self {
        Self::default()
    }

    /// A token nobody can cancel (C# `CancellationToken.None`).
    pub fn none() -> Self {
        Self::default()
    }

    pub fn cancel(&self) {
        let gate = self.gate();
        self.state.canceled.store(true, Ordering::Release);
        drop(gate);
        self.state.changed.notify_all();
    }

    fn gate(&self) -> MutexGuard<'_, ()> {
        self.state.gate.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn is_canceled(&self) -> bool {
        self.state.canceled.load(Ordering::Acquire)
    }

    /// Blocks until the token is canceled or `timeout` elapsed (C# `WaitHandle.WaitOne(timeout)`); `true` when canceled.
    pub fn wait_timeout(&self, timeout: Duration) -> bool {
        #[cfg(test)]
        self.state.waits.fetch_add(1, Ordering::Relaxed);
        let gate = self.gate();
        drop(
            self.state
                .changed
                .wait_timeout_while(gate, timeout, |_| !self.is_canceled())
                .unwrap_or_else(PoisonError::into_inner),
        );
        self.is_canceled()
    }

    /// How often [`wait_timeout`](Self::wait_timeout) was called on this token or a clone.
    #[cfg(test)]
    pub(crate) fn wait_calls(&self) -> usize {
        self.state.waits.load(Ordering::Relaxed)
    }

    /// `Err(Canceled)` once canceled: `token.check()?` at each step.
    pub fn check(&self) -> Result<(), Canceled> {
        if self.is_canceled() { Err(Canceled) } else { Ok(()) }
    }
}

/// The operation was canceled (C# `OperationCanceledException`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Canceled;

impl std::fmt::Display for Canceled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("operation canceled")
    }
}

impl std::error::Error for Canceled {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::thread;
    use std::time::Instant;

    #[test]
    fn cancel_is_seen_by_every_clone() {
        let token = CancelToken::new();
        let clone = token.clone();
        assert_eq!(clone.check(), Ok(()));
        token.cancel();
        assert!(clone.is_canceled());
        assert_eq!(clone.check(), Err(Canceled));
    }

    /// Far longer than [`HANG`]: a lost wake-up fails the test instead of passing once the span is over.
    const SPAN: Duration = Duration::from_secs(3600);
    const HANG: Duration = Duration::from_secs(10);

    fn wait_on_a_thread(token: &CancelToken) -> mpsc::Receiver<bool> {
        let (tx, rx) = mpsc::channel();
        let token = token.clone();
        thread::spawn(move || tx.send(token.wait_timeout(SPAN)));
        rx
    }

    #[test]
    fn wait_timeout_returns_at_once_when_already_canceled() {
        let token = CancelToken::new();
        token.cancel();
        assert_eq!(wait_on_a_thread(&token).recv_timeout(HANG), Ok(true));
    }

    #[test]
    fn cancel_wakes_every_waiter_and_is_never_lost() {
        // Repeated so that cancel lands before, during and after the waiter starts to wait.
        for _ in 0..200 {
            let token = CancelToken::new();
            let first = wait_on_a_thread(&token);
            let second = wait_on_a_thread(&token);
            token.cancel();
            assert_eq!(first.recv_timeout(HANG), Ok(true));
            assert_eq!(second.recv_timeout(HANG), Ok(true));
        }
    }

    #[test]
    fn wait_timeout_returns_false_after_the_whole_span() {
        let span = Duration::from_millis(20);
        let started = Instant::now();
        assert!(!CancelToken::new().wait_timeout(span));
        assert!(started.elapsed() >= span);
    }
}
