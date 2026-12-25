//! The analysis planes of the pictures on screen (Rust-only: no C# counterpart) - those of clarity, haze removal and
//! surface detail - kept so that a move of another slider does not analyse them again. Only a render run under a
//! [`PlaneLease`] reads or fills the cache. A render without one (prefetch, thumbnail, export) analyses for itself and
//! cannot push anything out.

use std::any::Any;
use std::cell::RefCell;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::RenderScale;
use super::analysis::AnalysisError;

/// Sets kept of each kind of planes: the picture at rest and the reduced copy of a drag.
const CAPACITY: usize = 2;

/// What one set of planes was made of: the source buffer, and what noise reduction did to it first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PlaneKey {
    /// [`crate::pixels::PixelBuffer::id`] of the source.
    pub(super) buffer: i64,
    /// Luminance and colour noise reduction done before the analysis; `(0, 0)` when none was.
    pub(super) noise: (i32, i32),
    /// Of that noise reduction; [`RenderScale::OFF`] when none was done.
    pub(super) scale: RenderScale,
}

/// One set of planes of any kind.
type Set = Arc<dyn Any + Send + Sync>;

/// At most two sets of planes of each kind, the one used last at the end.
#[derive(Debug, Default)]
pub struct PlaneCache {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// Raised by every clear: a lease taken before keeps nothing and finds nothing.
    generation: u64,
    made: u64,
    sets: Vec<(PlaneKey, Set)>,
}

impl PlaneCache {
    /// The right to use the cache until the next [`PlaneCache::clear`].
    pub fn lease(self: &Arc<Self>) -> PlaneLease {
        PlaneLease {
            cache: Arc::clone(self),
            generation: self.lock().generation,
        }
    }

    /// Frees every set, also for renders that still run.
    pub fn clear(&self) {
        let mut state = self.lock();
        state.generation = state.generation.wrapping_add(1);
        state.sets.clear();
    }

    /// Sets held now.
    pub fn held(&self) -> usize {
        self.lock().sets.len()
    }

    /// Sets put into the cache since it was made: a render that found its set adds none.
    pub fn made(&self) -> u64 {
        self.lock().made
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// See [`PlaneCache::lease`].
#[derive(Debug, Clone)]
pub struct PlaneLease {
    cache: Arc<PlaneCache>,
    generation: u64,
}

thread_local! {
    static LEASE: RefCell<Option<PlaneLease>> = const { RefCell::new(None) };
}

/// Puts back what was leased before, also when the render panics.
struct Scope(Option<PlaneLease>);

impl Drop for Scope {
    fn drop(&mut self) {
        LEASE.set(self.0.take());
    }
}

impl PlaneLease {
    /// Runs `work`; the renders it starts on this thread use the cache.
    pub fn run<T>(&self, work: impl FnOnce() -> T) -> T {
        let _scope = Scope(LEASE.replace(Some(self.clone())));
        work()
    }

    fn find<T: Any + Send + Sync>(&self, key: PlaneKey) -> Option<Arc<T>> {
        let mut state = self.cache.lock();
        if state.generation != self.generation {
            return None;
        }
        let at = state
            .sets
            .iter()
            .position(|(held, set)| *held == key && set.is::<T>())?;
        let set = state.sets.remove(at);
        let found = Arc::clone(&set.1);
        state.sets.push(set);
        found.downcast::<T>().ok()
    }

    fn keep<T: Any + Send + Sync>(&self, key: PlaneKey, planes: &Arc<T>) {
        let mut state = self.cache.lock();
        if state.generation != self.generation {
            return;
        }
        state.sets.retain(|(held, set)| *held != key || !set.is::<T>());
        let same = state.sets.iter().filter(|(_, set)| set.is::<T>()).count();
        let oldest = state.sets.iter().position(|(_, set)| set.is::<T>());
        if let Some(oldest) = oldest.filter(|_| same >= CAPACITY) {
            state.sets.remove(oldest);
        }
        let set: Set = planes.clone();
        state.sets.push((key, set));
        state.made = state.made.saturating_add(1);
    }
}

/// The set of `key` from the cache leased to this thread, else from `make`. No lock is held while it runs.
pub(super) fn planes<T: Any + Send + Sync>(
    key: PlaneKey,
    make: impl FnOnce() -> Result<T, AnalysisError>,
) -> Result<Arc<T>, AnalysisError> {
    let Some(lease) = LEASE.with_borrow(Clone::clone) else {
        return make().map(Arc::new);
    };
    if let Some(found) = lease.find(key) {
        return Ok(found);
    }
    let made = Arc::new(make()?);
    lease.keep(key, &made);
    Ok(made)
}
