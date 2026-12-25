//! What the renders of the picture on screen keep so that a move of another slider does not make it again (Rust-only:
//! no C# counterpart): the analysis planes of clarity, haze removal and surface detail, copies of the picture and its
//! preview with their spots applied, and the masks of the last render with their tables. Only a render run under a
//! [`PlaneLease`] reads or fills the cache. A render without one (prefetch, thumbnail, export) makes everything for
//! itself and cannot push anything out.

use std::any::Any;
use std::cell::RefCell;
use std::collections::TryReserveError;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use crate::pixels::PixelBuffer;

use super::RenderScale;
use super::analysis::AnalysisError;
use super::mask::MaskStage;
use super::render::LookError;
use super::spot::Spot;

/// Sets kept of each kind of planes: the picture at rest and the reduced copy of a drag.
const CAPACITY: usize = 2;
/// Healed pictures kept: with the original on screen, a slider renders the preview and then the original again.
const HEALED_CAPACITY: usize = 2;

/// What one set of planes was made of: the source buffer, and what noise reduction did to it first.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct PlaneKey {
    /// [`crate::pixels::PixelBuffer::id`] of the source.
    pub(super) buffer: i64,
    /// Luminance and colour noise reduction done before the analysis; `(0, 0)` when none was.
    pub(super) noise: (i32, i32),
    /// Of that noise reduction; [`RenderScale::OFF`] when none was done.
    pub(super) scale: RenderScale,
    /// What the masks added to that noise reduction by place ([`MaskStage::noise_key`]); 0 when nothing.
    pub(super) masked_noise: u64,
}

/// One set of planes of any kind.
type Set = Arc<dyn Any + Send + Sync>;

/// A buffer with its spots applied, and what it was made of.
#[derive(Debug)]
struct Healed {
    /// [`PixelBuffer::id`] of the source.
    source: i64,
    spots: Vec<Spot>,
    picture: Arc<PixelBuffer>,
}

/// At most two sets of planes of each kind and two healed pictures of one list of spots (in both, the one used last at
/// the end), and one mask stage.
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
    healed: Vec<Healed>,
    heals: u64,
    masks: Option<MaskStage>,
    tables: u64,
}

impl PlaneCache {
    /// The right to use the cache until the next [`PlaneCache::clear`].
    pub fn lease(self: &Arc<Self>) -> PlaneLease {
        PlaneLease {
            cache: Arc::clone(self),
            generation: self.lock().generation,
        }
    }

    /// Frees everything kept, also for renders that still run.
    pub fn clear(&self) {
        let mut state = self.lock();
        state.generation = state.generation.wrapping_add(1);
        state.sets.clear();
        state.healed.clear();
        state.masks = None;
    }

    /// Sets held now.
    pub fn held(&self) -> usize {
        self.lock().sets.len()
    }

    /// Sets put into the cache since it was made: a render that found its set adds none.
    pub fn made(&self) -> u64 {
        self.lock().made
    }

    /// Healed pictures put into the cache since it was made: a render that found its picture adds none.
    pub fn heals(&self) -> u64 {
        self.lock().heals
    }

    /// Bytes of the healed pictures held now.
    pub fn healed_bytes(&self) -> i64 {
        self.lock()
            .healed
            .iter()
            .map(|healed| healed.picture.byte_count())
            .sum()
    }

    /// Mask tables built by the renders under a lease since the cache was made: one that was kept is not counted.
    pub fn tables_built(&self) -> u64 {
        self.lock().tables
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

    /// The healed picture of `source` and `spots`. Pictures of other spots are freed here, and the oldest one when
    /// there is no room, before the successor is allocated.
    fn find_healed(&self, source: i64, spots: &[Spot]) -> Option<Arc<PixelBuffer>> {
        let mut state = self.cache.lock();
        if state.generation != self.generation {
            return None;
        }
        state.healed.retain(|healed| healed.spots == spots);
        let Some(at) = state.healed.iter().position(|healed| healed.source == source) else {
            if state.healed.len() >= HEALED_CAPACITY {
                state.healed.remove(0);
            }
            return None;
        };
        let healed = state.healed.remove(at);
        let found = Arc::clone(&healed.picture);
        state.healed.push(healed);
        Some(found)
    }

    fn keep_healed(&self, source: i64, spots: &[Spot], picture: &Arc<PixelBuffer>) {
        let mut state = self.cache.lock();
        if state.generation != self.generation {
            return;
        }
        // Another render may have kept something since this one looked.
        state
            .healed
            .retain(|healed| healed.spots == spots && healed.source != source);
        if state.healed.len() >= HEALED_CAPACITY {
            state.healed.remove(0);
        }
        state.healed.push(Healed {
            source,
            spots: spots.to_vec(),
            picture: Arc::clone(picture),
        });
        state.heals = state.heals.saturating_add(1);
    }

    /// The mask stage of the last render; empty without one.
    fn kept_masks(&self) -> MaskStage {
        let state = self.cache.lock();
        let kept = state.masks.as_ref().filter(|_| state.generation == self.generation);
        kept.cloned().unwrap_or_default()
    }

    fn keep_masks(&self, masks: &MaskStage) {
        let mut state = self.cache.lock();
        if state.generation != self.generation {
            return;
        }
        state.masks = Some(masks.clone());
        let built = u64::try_from(masks.cost().tables).unwrap_or(u64::MAX);
        state.tables = state.tables.saturating_add(built);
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

/// The healed picture of the buffer `source` and `spots` from the cache leased to this thread, else from `make`. No
/// lock is held while it runs.
pub(super) fn healed(
    source: i64,
    spots: &[Spot],
    make: impl FnOnce() -> Result<PixelBuffer, LookError>,
) -> Result<Arc<PixelBuffer>, LookError> {
    let Some(lease) = LEASE.with_borrow(Clone::clone) else {
        return make().map(Arc::new);
    };
    if let Some(found) = lease.find_healed(source, spots) {
        return Ok(found);
    }
    let made = Arc::new(make()?);
    lease.keep_healed(source, spots, &made);
    Ok(made)
}

/// The mask stage `build` makes from the one of the last render under the lease of this thread, which it keeps; from
/// an empty one without a lease. No lock is held while it runs.
pub(super) fn masks(
    build: impl FnOnce(&MaskStage) -> Result<MaskStage, TryReserveError>,
) -> Result<MaskStage, TryReserveError> {
    let Some(lease) = LEASE.with_borrow(Clone::clone) else {
        return build(&MaskStage::default());
    };
    let made = build(&lease.kept_masks())?;
    lease.keep_masks(&made);
    Ok(made)
}
