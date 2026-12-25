//! The analysis planes of the pictures on screen (Rust-only: no C# counterpart), kept so that a move of another slider
//! does not analyse them again. Only a render run under a [`PlaneLease`] reads or fills the cache. A render without one
//! (prefetch, thumbnail, export) analyses for itself and cannot push anything out.

use std::cell::RefCell;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use super::RenderScale;
use super::analysis::{Analysis, AnalysisError};

/// Sets kept: the picture at rest and the reduced copy of a drag.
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

/// At most two sets of planes, the one used last at the end.
#[derive(Debug, Default)]
pub struct PlaneCache {
    state: Mutex<State>,
}

#[derive(Debug, Default)]
struct State {
    /// Raised by every clear: a lease taken before keeps nothing and finds nothing.
    generation: u64,
    made: u64,
    sets: Vec<(PlaneKey, Arc<Analysis>)>,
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

    fn find(&self, key: PlaneKey) -> Option<Arc<Analysis>> {
        let mut state = self.cache.lock();
        if state.generation != self.generation {
            return None;
        }
        let at = state.sets.iter().position(|(held, _)| *held == key)?;
        let set = state.sets.remove(at);
        let found = Arc::clone(&set.1);
        state.sets.push(set);
        Some(found)
    }

    fn keep(&self, key: PlaneKey, analysis: &Arc<Analysis>) {
        let mut state = self.cache.lock();
        if state.generation != self.generation {
            return;
        }
        state.sets.retain(|(held, _)| *held != key);
        if state.sets.len() >= CAPACITY {
            state.sets.remove(0);
        }
        state.sets.push((key, Arc::clone(analysis)));
        state.made = state.made.saturating_add(1);
    }
}

/// The set of `key` from the cache leased to this thread, else from `make`. No lock is held while it runs.
pub(super) fn planes(
    key: PlaneKey,
    make: impl FnOnce() -> Result<Analysis, AnalysisError>,
) -> Result<Arc<Analysis>, AnalysisError> {
    let Some(lease) = LEASE.with_borrow(Clone::clone) else {
        return make().map(Arc::new);
    };
    if let Some(found) = lease.find(key) {
        return Ok(found);
    }
    let analysis = Arc::new(make()?);
    lease.keep(key, &analysis);
    Ok(analysis)
}
