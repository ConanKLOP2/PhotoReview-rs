//! Rust-only, no C# counterpart: how many pictures and photo writes one process gives in a sliding window. The counts
//! start again with the process.

use std::collections::VecDeque;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use crate::tools::Refusal;

/// A monotonic time since an arbitrary start.
pub type MonotonicClock = Arc<dyn Fn() -> Duration + Send + Sync>;

pub const WINDOW: Duration = Duration::from_secs(600);
pub const MAX_PICTURES: usize = 60;
pub const MAX_PHOTO_WRITES: usize = 300;

const CODE: &str = "rate_limited";

#[derive(Debug)]
struct Window {
    max: usize,
    what: &'static str,
    taken: VecDeque<Duration>,
}

impl Window {
    fn new(max: usize, what: &'static str) -> Self {
        Self {
            max,
            what,
            taken: VecDeque::new(),
        }
    }

    /// Takes `count` at `now`, all of them or none.
    fn take(&mut self, now: Duration, count: usize) -> Result<(), Refusal> {
        while self.taken.front().is_some_and(|&at| now.saturating_sub(at) >= WINDOW) {
            self.taken.pop_front();
        }
        if count > self.max {
            let message = format!(
                "At most {} {} in 10 minutes. Ask for fewer at once.",
                self.max, self.what
            );
            return Err(Refusal::new(CODE, message));
        }
        let over = self.taken.len().saturating_add(count).saturating_sub(self.max);
        // The newest of the `over` entries that have to leave the window first.
        if let Some(&at) = over.checked_sub(1).and_then(|index| self.taken.get(index)) {
            let left = at.saturating_add(WINDOW).saturating_sub(now);
            let seconds = left.as_secs().saturating_add(u64::from(left.subsec_nanos() > 0));
            let message = format!("Too many {}. Try again in {seconds} seconds.", self.what);
            return Err(Refusal::retry(CODE, message));
        }
        self.taken.extend(std::iter::repeat_n(now, count));
        Ok(())
    }
}

pub struct Limits {
    clock: MonotonicClock,
    pictures: Window,
    writes: Window,
}

impl fmt::Debug for Limits {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Limits")
            .field("pictures", &self.pictures)
            .field("writes", &self.writes)
            .finish_non_exhaustive()
    }
}

impl Limits {
    pub fn new(clock: MonotonicClock) -> Self {
        Self {
            clock,
            pictures: Window::new(MAX_PICTURES, "pictures"),
            writes: Window::new(MAX_PHOTO_WRITES, "photo writes"),
        }
    }

    /// Counts one picture.
    ///
    /// # Errors
    /// `rate_limited`.
    pub fn picture(&mut self) -> Result<(), Refusal> {
        self.pictures.take((self.clock)(), 1)
    }

    /// Counts the writes of `photos` photos, all of them or none.
    ///
    /// # Errors
    /// `rate_limited`.
    pub fn photo_writes(&mut self, photos: usize) -> Result<(), Refusal> {
        self.writes.take((self.clock)(), photos)
    }
}
