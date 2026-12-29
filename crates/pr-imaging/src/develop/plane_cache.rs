//! What the renders of the picture on screen keep so that a move of another slider does not make it again (Rust-only:
//! no C# counterpart): the analysis planes of clarity, haze removal and surface detail, copies of the picture and its
//! preview with their removals and spots applied, their range maps with the planes of the last ranges, the masks of the
//! last render with their tables, one small picture with its noise reduced before the local stages, and one small picture
//! straightened or corrected but not yet painted. Only a render run
//! under a [`PlaneLease`] reads or fills the cache. A render without one (prefetch, thumbnail, export) makes everything
//! for itself and cannot push anything out. A worker beside the renders takes a [`PlaneCache::reader`], which only looks.

use std::any::Any;
use std::cell::RefCell;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use pr_core::edit::local::{RangeKind, Spot};
use pr_core::sync::CancelToken;

use crate::pixels::{PixelBuffer, PixelBufferError};

use super::analysis::AnalysisError;
use super::lens::Warp;
use super::mask::{MaskError, MaskStage};
use super::range::{RangeMap, RangePlane};
use super::render::LookError;
use super::{CropRect, Geometry, Healing, RawRecipe, RenderScale};

/// Sets kept of each kind of planes: the picture at rest and the reduced copy of a drag.
const CAPACITY: usize = 2;
/// Healed pictures kept: with the original on screen, a slider renders the preview and then the original again. While
/// one spot is changed again and again, one of them is the picture of the spots before it.
const HEALED_CAPACITY: usize = 2;
/// Range maps kept, as the sets of planes.
const RANGE_CAPACITY: usize = 2;

/// The planes of the kinds of range one render uses; masks of an equal kind share one.
pub(super) type RangePlanes = Vec<(RangeKind, Arc<RangePlane>)>;

/// The range map of one buffer developed with `raw`, and the planes the last render of it used.
#[derive(Debug, Clone)]
struct Ranged {
    buffer: i64,
    raw: RawRecipe,
    map: Arc<RangeMap>,
    planes: RangePlanes,
}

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

/// What a kept denoised picture was made of. The development of the source is part of it because the range of a mask,
/// which decides where its noise reduction works, is taken with it.
pub(super) type DenoisedKey = (PlaneKey, RawRecipe);

/// Everything a reshaped, unpainted picture is made of.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct ReshapeKey {
    /// [`PixelBuffer::id`] of the picture that is reshaped: the source, the healed one or the denoised one, so whatever
    /// made those is part of it.
    pub(super) buffer: i64,
    pub(super) rect: CropRect,
    pub(super) shape: Geometry,
    pub(super) warp: Option<Warp>,
}

/// One set of planes of any kind.
type Set = Arc<dyn Any + Send + Sync>;

/// A buffer with its removals and spots applied, and what it was made of.
#[derive(Debug)]
struct Healed {
    /// [`PixelBuffer::id`] of the source.
    source: i64,
    healing: Healing,
    picture: Arc<PixelBuffer>,
    /// Made of the spots before a changed one, for the next change of it: not the picture of any look shown.
    start: bool,
}

/// What [`PlaneLease::find_healed`] knows of a healed picture that is asked for.
#[derive(Debug, Default)]
struct Found {
    /// The kept picture with the most spots it grew from, and how many it has.
    kept: Option<(Arc<PixelBuffer>, usize)>,
    /// How many spots it starts with alike with a picture kept until now.
    alike: usize,
}

/// At most two sets of planes of each kind, two healed pictures (of one [`Healing`], or of spots it starts with) and two
/// range maps (in each, the one used last at the end), one mask stage, one denoised and one reshaped picture.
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
    grown: u64,
    healed_reads: u64,
    ranges: Vec<Ranged>,
    ranges_made: u64,
    range_planes_made: u64,
    masks: Option<MaskStage>,
    tables: u64,
    denoised: Option<(DenoisedKey, Arc<PixelBuffer>)>,
    denoised_made: u64,
    reshaped: Option<(ReshapeKey, Arc<PixelBuffer>)>,
    reshaped_made: u64,
    /// The key of the last reshaped picture that was asked for and not kept.
    reshape_asked: Option<ReshapeKey>,
}

impl PlaneCache {
    /// The right to use the cache until the next [`PlaneCache::clear`].
    pub fn lease(self: &Arc<Self>) -> PlaneLease {
        PlaneLease {
            cache: Arc::clone(self),
            generation: self.lock().generation,
            read_only: false,
        }
    }

    /// [`PlaneCache::lease`] that takes what is kept and changes none of it: it keeps, frees and reorders nothing, and
    /// the only count it raises is [`PlaneCache::healed_reads`]. For a worker whose look may be outdated by the time it
    /// runs, which must not push out what the renders of the photo on screen keep.
    pub fn reader(self: &Arc<Self>) -> PlaneLease {
        PlaneLease {
            read_only: true,
            ..self.lease()
        }
    }

    /// Frees everything kept, also for renders that still run.
    pub fn clear(&self) {
        let mut state = self.lock();
        state.generation = state.generation.wrapping_add(1);
        state.sets.clear();
        state.healed.clear();
        state.ranges.clear();
        state.masks = None;
        state.denoised = None;
        state.reshaped = None;
        state.reshape_asked = None;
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

    /// Those of [`Self::heals`] that were made from a kept picture and only the spots it lacked.
    pub fn grown_heals(&self) -> u64 {
        self.lock().grown
    }

    /// Healed pictures a [`PlaneCache::reader`] found, whole or to grow a copy from.
    pub fn healed_reads(&self) -> u64 {
        self.lock().healed_reads
    }

    /// Bytes of the healed pictures held now.
    pub fn healed_bytes(&self) -> i64 {
        self.lock()
            .healed
            .iter()
            .map(|healed| healed.picture.byte_count())
            .sum()
    }

    /// Range maps put into the cache since it was made: a render that found its map adds none.
    pub fn ranges_made(&self) -> u64 {
        self.lock().ranges_made
    }

    /// Range planes made by the renders under a lease since the cache was made.
    pub fn range_planes_made(&self) -> u64 {
        self.lock().range_planes_made
    }

    /// Mask tables built by the renders under a lease since the cache was made: one that was kept is not counted.
    pub fn tables_built(&self) -> u64 {
        self.lock().tables
    }

    /// Denoised pictures put into the cache since it was made: a render that found its picture adds none.
    pub fn denoised_made(&self) -> u64 {
        self.lock().denoised_made
    }

    /// Reshaped pictures put into the cache since it was made: a render that found its picture adds none.
    pub fn reshaped_made(&self) -> u64 {
        self.lock().reshaped_made
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// See [`PlaneCache::lease`] and [`PlaneCache::reader`].
#[derive(Debug, Clone)]
pub struct PlaneLease {
    cache: Arc<PlaneCache>,
    generation: u64,
    read_only: bool,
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

    /// Whether this lease may change what is kept in `state`.
    fn writes(&self, state: &State) -> bool {
        !self.read_only && state.generation == self.generation
    }

    /// The healed picture of `source` that is `healing`, or the one it grew from. Pictures that are neither are freed
    /// here, and the oldest one when there is no room for `source`, before the successor is allocated. A reader frees
    /// nothing and is told of no spots alike, so that no start picture is made for it.
    fn find_healed(&self, source: i64, healing: &Healing) -> Found {
        let mut state = self.cache.lock();
        if state.generation != self.generation {
            return Found::default();
        }
        if self.read_only {
            let kept = state
                .healed
                .iter()
                .filter(|healed| healed.source == source && healing.tail_of(&healed.healing).is_some())
                .max_by_key(|healed| healed.healing.spots().len())
                .map(|healed| (Arc::clone(&healed.picture), healed.healing.spots().len()));
            state.healed_reads = state.healed_reads.saturating_add(u64::from(kept.is_some()));
            return Found { kept, alike: 0 };
        }
        let alike = state
            .healed
            .iter()
            .filter(|healed| healed.source == source)
            .filter_map(|healed| healing.common_spots(&healed.healing))
            .max()
            .unwrap_or(0);
        state.healed.retain(|healed| healing.tail_of(&healed.healing).is_some());
        let longest = state
            .healed
            .iter()
            .enumerate()
            .filter(|(_, healed)| healed.source == source)
            .max_by_key(|(_, healed)| healed.healing.spots().len())
            .map(|(at, _)| at);
        let Some(at) = longest else {
            if state.healed.len() >= HEALED_CAPACITY {
                state.healed.remove(0);
            }
            return Found { kept: None, alike };
        };
        let healed = state.healed.remove(at);
        let kept = Some((Arc::clone(&healed.picture), healed.healing.spots().len()));
        state.healed.push(healed);
        Found { kept, alike }
    }

    fn keep_healed(&self, source: i64, healing: &Healing, picture: &Arc<PixelBuffer>, start: bool, grown: bool) {
        let mut state = self.cache.lock();
        if !self.writes(&state) {
            return;
        }
        // Another render may have kept something since this one looked. The start of `source` stays beside the picture
        // of a whole look.
        state.healed.retain(|healed| {
            healing.tail_of(&healed.healing).is_some() && (healed.source != source || (healed.start && !start))
        });
        if state.healed.len() >= HEALED_CAPACITY {
            let other = state
                .healed
                .iter()
                .position(|healed| !healed.start || healed.source != source);
            state.healed.remove(other.unwrap_or(0));
        }
        state.healed.push(Healed {
            source,
            healing: healing.clone(),
            picture: Arc::clone(picture),
            start,
        });
        if !start {
            state.heals = state.heals.saturating_add(1);
            state.grown = state.grown.saturating_add(u64::from(grown));
        }
    }

    fn find_range(&self, buffer: i64, raw: RawRecipe) -> Option<Ranged> {
        let state = self.cache.lock();
        if state.generation != self.generation {
            return None;
        }
        let mut ranges = state.ranges.iter();
        ranges.find(|held| held.buffer == buffer && held.raw == raw).cloned()
    }

    /// Keeps `ranged` as the one used last. `made_map` and `made_planes` say what was computed for it.
    fn keep_range(&self, ranged: Ranged, made_map: bool, made_planes: u64) {
        let mut state = self.cache.lock();
        if !self.writes(&state) {
            return;
        }
        state
            .ranges
            .retain(|held| held.buffer != ranged.buffer || held.raw != ranged.raw);
        if state.ranges.len() >= RANGE_CAPACITY {
            state.ranges.remove(0);
        }
        state.ranges.push(ranged);
        state.ranges_made = state.ranges_made.saturating_add(u64::from(made_map));
        state.range_planes_made = state.range_planes_made.saturating_add(made_planes);
    }

    /// The mask stage of the last render; empty without one.
    fn kept_masks(&self) -> MaskStage {
        let state = self.cache.lock();
        let kept = state.masks.as_ref().filter(|_| state.generation == self.generation);
        kept.cloned().unwrap_or_default()
    }

    fn keep_masks(&self, masks: &MaskStage) {
        let mut state = self.cache.lock();
        if !self.writes(&state) {
            return;
        }
        state.masks = Some(masks.clone());
        let built = u64::try_from(masks.cost().tables).unwrap_or(u64::MAX);
        state.tables = state.tables.saturating_add(built);
    }

    /// The denoised picture of `key`. One of another key is freed here, before its successor is allocated.
    fn find_denoised(&self, key: DenoisedKey) -> Option<Arc<PixelBuffer>> {
        let mut state = self.cache.lock();
        if state.generation != self.generation {
            return None;
        }
        if self.read_only {
            let kept = state.denoised.as_ref().filter(|(held, _)| *held == key);
            return kept.map(|(_, picture)| Arc::clone(picture));
        }
        let kept = state.denoised.take().filter(|(held, _)| *held == key);
        let found = kept.as_ref().map(|(_, picture)| Arc::clone(picture));
        state.denoised = kept;
        found
    }

    fn keep_denoised(&self, key: DenoisedKey, picture: &Arc<PixelBuffer>) {
        let mut state = self.cache.lock();
        if !self.writes(&state) {
            return;
        }
        state.denoised = Some((key, Arc::clone(picture)));
        state.denoised_made = state.denoised_made.saturating_add(1);
    }

    /// The reshaped picture of `key`. One of another key is freed here, before its successor is allocated.
    fn find_reshaped(&self, key: ReshapeKey) -> Option<Arc<PixelBuffer>> {
        let mut state = self.cache.lock();
        if state.generation != self.generation {
            return None;
        }
        if !self.read_only && state.reshaped.as_ref().is_some_and(|(held, _)| *held != key) {
            state.reshaped = None;
        }
        let kept = state.reshaped.as_ref().filter(|(held, _)| *held == key);
        kept.map(|(_, picture)| Arc::clone(picture))
    }

    /// Whether `key` was the last one asked for and not found; it is from now on. Never for a lease that keeps nothing.
    fn asked_again(&self, key: ReshapeKey) -> bool {
        let mut state = self.cache.lock();
        self.writes(&state) && state.reshape_asked.replace(key) == Some(key)
    }

    fn keep_reshaped(&self, key: ReshapeKey, picture: &Arc<PixelBuffer>) {
        let mut state = self.cache.lock();
        if !self.writes(&state) {
            return;
        }
        state.reshaped = Some((key, Arc::clone(picture)));
        state.reshaped_made = state.reshaped_made.saturating_add(1);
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
        let found = Arc::clone(&state.sets[at].1);
        if !self.read_only {
            let set = state.sets.remove(at);
            state.sets.push(set);
        }
        found.downcast::<T>().ok()
    }

    fn keep<T: Any + Send + Sync>(&self, key: PlaneKey, planes: &Arc<T>) {
        let mut state = self.cache.lock();
        if !self.writes(&state) {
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

/// A lease is on this thread.
pub(super) fn is_leased() -> bool {
    LEASE.with_borrow(Option::is_some)
}

/// The denoised picture of `key` from the cache leased to this thread, else from `make`; it must not be written. One
/// made while `cancel` was canceled may be done only in part and is not kept. No lock is held while `make` runs.
pub(super) fn denoised(
    key: DenoisedKey,
    cancel: &CancelToken,
    make: impl FnOnce() -> Result<PixelBuffer, PixelBufferError>,
) -> Result<Arc<PixelBuffer>, PixelBufferError> {
    let Some(lease) = LEASE.with_borrow(Clone::clone) else {
        return make().map(Arc::new);
    };
    if let Some(found) = lease.find_denoised(key) {
        return Ok(found);
    }
    let made = Arc::new(make()?);
    if !cancel.is_canceled() {
        lease.keep_denoised(key, &made);
    }
    Ok(made)
}

/// The reshaped picture of `key` from the cache leased to this thread; it must not be written. One that is not there is
/// made by `make` only when `key` is asked for a second time: while the shape itself is dragged every key is new, and a
/// picture made to be kept costs more than one painted as it is shaped. `None`: the caller shapes it itself. As
/// [`denoised`], one made while `cancel` was canceled is not kept.
pub(super) fn reshaped(
    key: ReshapeKey,
    cancel: &CancelToken,
    make: impl FnOnce() -> Result<PixelBuffer, PixelBufferError>,
) -> Result<Option<Arc<PixelBuffer>>, PixelBufferError> {
    let Some(lease) = LEASE.with_borrow(Clone::clone) else {
        return Ok(None);
    };
    if let Some(found) = lease.find_reshaped(key) {
        return Ok(Some(found));
    }
    if !lease.asked_again(key) {
        return Ok(None);
    }
    let made = Arc::new(make()?);
    if !cancel.is_canceled() {
        lease.keep_reshaped(key, &made);
    }
    Ok(Some(made))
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

/// The healed picture of the buffer `source` and `healing` from the cache leased to this thread, else from `make`,
/// which applies the given spots to the given kept picture, or without one to a copy of the source with its removals.
/// A change of a spot also keeps the picture of the spots before it, so that the next change of it applies only that
/// spot and the ones after it. No lock is held while `make` runs.
pub(super) fn healed(
    source: i64,
    healing: &Healing,
    make: impl Fn(Option<&PixelBuffer>, &[Spot]) -> Result<PixelBuffer, LookError>,
) -> Result<Arc<PixelBuffer>, LookError> {
    let spots = healing.spots();
    let Some(lease) = LEASE.with_borrow(Clone::clone) else {
        return make(None, spots).map(Arc::new);
    };
    let Found { mut kept, alike } = lease.find_healed(source, healing);
    let grown = kept.is_some();
    if let Some((found, count)) = &kept
        && *count == spots.len()
    {
        return Ok(Arc::clone(found));
    }
    // `alike` below all of them: something after it changed or is new.
    if alike > kept.as_ref().map_or(0, |(_, count)| *count) && alike < spots.len() {
        let start = match &kept {
            Some((picture, count)) => make(Some(picture), &spots[*count..alike])?,
            None => make(None, &spots[..alike])?,
        };
        let start = Arc::new(start);
        lease.keep_healed(source, &healing.first_spots(alike), &start, true, false);
        kept = Some((start, alike));
    }
    let made = match kept {
        Some((picture, count)) => make(Some(&picture), &spots[count..])?,
        None => make(None, spots)?,
    };
    let made = Arc::new(made);
    lease.keep_healed(source, healing, &made, false, grown);
    Ok(made)
}

/// The planes of `kinds` over the range map of the buffer `buffer` developed with `raw`. With `cached` the map and the
/// planes come from the cache leased to this thread where it has them; `make_map` makes a missing map. No lock is held
/// while anything is made.
pub(super) fn range_planes(
    buffer: i64,
    raw: RawRecipe,
    kinds: &[&RangeKind],
    cached: bool,
    make_map: impl FnOnce() -> Result<RangeMap, PixelBufferError>,
) -> Result<RangePlanes, PixelBufferError> {
    let lease = LEASE.with_borrow(Clone::clone).filter(|_| cached);
    let kept = lease.as_ref().and_then(|lease| lease.find_range(buffer, raw));
    let made_map = kept.is_none();
    let (map, old) = match kept {
        Some(kept) => (kept.map, kept.planes),
        None => (Arc::new(make_map()?), Vec::new()),
    };
    let mut planes = RangePlanes::new();
    let mut made = 0_u64;
    for &kind in kinds {
        if planes.iter().any(|(held, _)| held == kind) {
            continue;
        }
        let plane = match old.iter().find(|(held, _)| held == kind) {
            Some((_, plane)) => Arc::clone(plane),
            None => {
                made += 1;
                let (width, height) = map.size();
                let plane = map.plane(kind).map_err(|_| PixelBufferError::OutOfMemory {
                    byte_count: i64::try_from(width.saturating_mul(height)).unwrap_or(i64::MAX),
                })?;
                Arc::new(plane)
            }
        };
        planes.push((kind.clone(), plane));
    }
    if let Some(lease) = lease {
        let ranged = Ranged {
            buffer,
            raw,
            map,
            planes: planes.clone(),
        };
        lease.keep_range(ranged, made_map, made);
    }
    Ok(planes)
}

/// The mask stage `build` makes from the one of the last render under the lease of this thread, which it keeps; from
/// an empty one without a lease. No lock is held while it runs.
pub(super) fn masks(build: impl FnOnce(&MaskStage) -> Result<MaskStage, MaskError>) -> Result<MaskStage, MaskError> {
    let Some(lease) = LEASE.with_borrow(Clone::clone) else {
        return build(&MaskStage::default());
    };
    let made = build(&lease.kept_masks())?;
    lease.keep_masks(&made);
    Ok(made)
}
