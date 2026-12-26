//! Rust-only, no C# counterpart: the sensor data of the RAW photo being developed ("develop from sensor data").
//!
//! A linear decode takes seconds, so the data of ONE photo is held: at the full size when it fits and low-resource mode
//! is off, else reduced to [`RAW_KEPT_PIXELS`]. The 8-bit base of the photo is made from it
//! ([`make_base`]) for every change of the sensor values; the latest base at rest and the latest one of a drag are kept
//! with it, so that a render which only changes something else gets the same buffer (and finds its analysis planes
//! again), also after a drag. One decode runs at a time and has a token of its own, which is
//! canceled when the photo is left, not when a render job of the photo is replaced. A failure is kept until the photo
//! is left. There is no fallback: a photo that cannot be developed is reported, never developed from its preview.
//!
//! The lens profile of the file is read with its sensor data and goes with every base made from it. What a file says
//! about it is remembered per photo, as a photo seen again may be shown without a decode.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use pr_core::abstractions::SourceReadPriority;
use pr_core::edit::recipe::RawRecipe;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{DecodeBox, DecodeRequest};
use pr_imaging::decoder_traits::DecodeError;
use pr_imaging::develop::proxy::shrink;
use pr_imaging::develop::raw_base::{make_base, reduce_linear};
use pr_imaging::develop::{LensProfile, ProfileState};
use pr_imaging::memory_headroom::{MemoryInfoSource, has_headroom_from};
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::raw_linear::{HighlightMode, LinearImage, LinearRawDecoder};

/// Most pixels of sensor data kept when the full size is not (48 MB).
pub const RAW_KEPT_PIXELS: i64 = 8_000_000;

/// Size of the developed picture remembered for the thumbnail of a photo.
const THUMBNAIL_PIXELS: i64 = 320 * 320;
/// Most such pictures remembered.
const MAX_THUMBNAILS: usize = 256;
/// Most photos whose lens profile is remembered.
const MAX_PROFILES: usize = 256;
/// Bytes per sensor pixel a base at full size, its copy without spots and the render need beside the sensor data itself.
const RENDER_BYTES_PER_PIXEL: i64 = 12;

/// What a window needs to develop RAW photos from their sensor data.
#[derive(Clone)]
pub struct RawSensorBackend {
    pub decoder: Arc<dyn LinearRawDecoder>,
    pub memory: Arc<dyn MemoryInfoSource>,
    /// Why no photo can be developed (LibRaw is missing); `None` when it can.
    pub unavailable: Option<String>,
}

impl std::fmt::Debug for RawSensorBackend {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RawSensorBackend")
            .field("unavailable", &self.unavailable)
            .finish_non_exhaustive()
    }
}

/// What the window says about the sensor development of the photo on screen.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawState {
    /// The preview is on screen while the sensor data is decoded.
    Developing,
    /// The full-resolution view is made from reduced sensor data.
    Reduced,
    /// The preview is on screen: the photo could not be developed, and why.
    Failed(String),
}

/// Why there is no base.
pub(crate) enum SensorError {
    /// The job or the photo was left.
    Canceled,
    Failed(String),
}

/// The 8-bit base of a photo.
#[derive(Clone)]
pub(crate) struct SensorBase {
    pub(crate) pixels: Arc<PixelBuffer>,
    /// The size of the whole sensor picture.
    pub(crate) sensor: (i32, i32),
    /// It has fewer pixels than the sensor data at hand: a higher limit gives more.
    pub(crate) limited: bool,
    /// The usable lens profile of the file.
    pub(crate) profile: Option<Arc<LensProfile>>,
}

/// A base with the sensor values and the pixel limit it was made for.
struct MadeBase {
    recipe: RawRecipe,
    max_pixels: i64,
    base: SensorBase,
}

impl MadeBase {
    /// Whether [`make_base`] would give the same picture for these values.
    fn answers(&self, recipe: &RawRecipe, max_pixels: i64) -> bool {
        let pixels = &self.base.pixels;
        same_base(&self.recipe, recipe)
            && (self.max_pixels == max_pixels
                || (!self.base.limited
                    && i64::from(pixels.width()).saturating_mul(i64::from(pixels.height())) <= max_pixels))
    }
}

/// The values give the same base: the lens profile is applied to the base, not part of it.
fn same_base(one: &RawRecipe, other: &RawRecipe) -> bool {
    RawRecipe { profile: 0, ..*one } == RawRecipe { profile: 0, ..*other }
}

struct Held {
    image: LinearImage,
    sensor: (i32, i32),
    profile: ProfileState,
}

struct Slot {
    /// The photo (path key) whose data may be decoded and held; empty for none.
    key: String,
    cancel: CancelToken,
    held: Option<Arc<Held>>,
    failed: Option<String>,
    /// The latest bases made from `held`: at rest and of a drag. A drag that changes no sensor value leaves the first
    /// one as it is, so what was computed from that buffer stays good.
    bases: [Option<MadeBase>; 2],
    /// The latest decode of the photo gave less than the sensor picture. Stays when the data is freed: what was made
    /// from it may still be on screen.
    reduced: bool,
    /// How often the data was freed: a decode that was running then is not kept.
    releases: u64,
}

impl Slot {
    fn clear(&mut self) {
        self.cancel.cancel();
        self.cancel = CancelToken::new();
        self.held = None;
        self.failed = None;
        self.bases = [None, None];
        self.reduced = false;
    }
}

/// A developed picture kept for the thumbnail: photo key, sensor values, pixels, lens profile of the file.
type Thumbnail = (String, RawRecipe, Arc<PixelBuffer>, Option<Arc<LensProfile>>);

/// See the module documentation. Shared by the UI thread and the render jobs.
pub(crate) struct RawSensor {
    backend: RawSensorBackend,
    low_resource: AtomicBool,
    slot: Mutex<Slot>,
    /// Held during a decode.
    decoding: Mutex<()>,
    /// Oldest first.
    thumbnails: Mutex<Vec<Thumbnail>>,
    /// Photo key and what its file says about its lens profile, oldest first. Locked after `slot`, never before it.
    profiles: Mutex<Vec<(String, ProfileState)>>,
}

impl RawSensor {
    pub(crate) fn new(backend: RawSensorBackend) -> Self {
        Self {
            backend,
            low_resource: AtomicBool::new(false),
            slot: Mutex::new(Slot {
                key: String::new(),
                cancel: CancelToken::new(),
                held: None,
                failed: None,
                bases: [None, None],
                reduced: false,
                releases: 0,
            }),
            decoding: Mutex::new(()),
            thumbnails: Mutex::default(),
            profiles: Mutex::default(),
        }
    }

    fn slot(&self) -> std::sync::MutexGuard<'_, Slot> {
        self.slot.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn thumbnails(&self) -> std::sync::MutexGuard<'_, Vec<Thumbnail>> {
        self.thumbnails.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn profiles(&self) -> std::sync::MutexGuard<'_, Vec<(String, ProfileState)>> {
        self.profiles.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn unavailable(&self) -> Option<&str> {
        self.backend.unavailable.as_deref()
    }

    /// The photo `key` is the one that may be decoded; the data of another one goes. Empty: none.
    pub(crate) fn focus(&self, key: &str) {
        let mut slot = self.slot();
        if slot.key != key {
            slot.clear();
            key.clone_into(&mut slot.key);
        }
    }

    /// The file of `key` changed.
    pub(crate) fn forget(&self, key: &str) {
        let mut slot = self.slot();
        if slot.key == key {
            slot.clear();
        }
        drop(slot);
        self.thumbnails().retain(|(of, ..)| of != key);
        self.profiles().retain(|(of, _)| of != key);
    }

    /// Files were renamed (old key to new key): the pixels are the same.
    pub(crate) fn rename(&self, moved: &HashMap<String, (String, &str)>) {
        let mut slot = self.slot();
        if let Some((new, _)) = moved.get(&slot.key) {
            slot.key.clone_from(new);
        }
        drop(slot);
        let mut thumbnails = self.thumbnails();
        for (key, ..) in thumbnails.iter_mut() {
            if let Some((new, _)) = moved.get(key.as_str()) {
                key.clone_from(new);
            }
        }
        drop(thumbnails);
        let mut profiles = self.profiles();
        // What was known under a new name belonged to another file.
        profiles.retain(|(key, _)| moved.contains_key(key) || !moved.values().any(|(new, _)| new == key));
        for (key, _) in profiles.iter_mut() {
            if let Some((new, _)) = moved.get(key.as_str()) {
                key.clone_from(new);
            }
        }
    }

    /// Frees the sensor data (an export is about to decode its own); the next render decodes again. A decode that
    /// is running still answers its job, but neither its data nor its failure (likely memory) is kept.
    pub(crate) fn release(&self) {
        let mut slot = self.slot();
        slot.held = None;
        slot.bases = [None, None];
        slot.releases = slot.releases.wrapping_add(1);
    }

    pub(crate) fn set_low_resource(&self, on: bool) {
        self.low_resource.store(on, Ordering::SeqCst);
        if on {
            self.release();
        }
    }

    pub(crate) fn is_held(&self, key: &str) -> bool {
        let slot = self.slot();
        slot.key == key && slot.held.is_some()
    }

    /// The sensor data last decoded for `key` is smaller than the sensor picture.
    pub(crate) fn is_reduced(&self, key: &str) -> bool {
        let slot = self.slot();
        slot.key == key && slot.reduced
    }

    /// What the file of `key` says about its lens profile; none before it was decoded.
    pub(crate) fn profile(&self, key: &str) -> ProfileState {
        self.profiles()
            .iter()
            .find(|(of, _)| of == key)
            .map_or(ProfileState::None, |(_, state)| state.clone())
    }

    /// The developed base of `key` with `recipe` and the lens profile of the file, when this session made one.
    pub(crate) fn thumbnail(
        &self,
        key: &str,
        recipe: &RawRecipe,
    ) -> Option<(Arc<PixelBuffer>, Option<Arc<LensProfile>>)> {
        self.thumbnails()
            .iter()
            .find(|(of, with, ..)| of == key && same_base(with, recipe))
            .map(|(.., pixels, profile)| (Arc::clone(pixels), profile.clone()))
    }

    /// The base of the photo at `path` developed with `recipe`, of at most `max_pixels`; `drag` says that a
    /// slider is held. Decodes on first use; call it on a worker only. `cancel` is that of the job.
    pub(crate) fn base(
        &self,
        path: &str,
        key: &str,
        recipe: &RawRecipe,
        max_pixels: i64,
        drag: bool,
        cancel: &CancelToken,
    ) -> Result<SensorBase, SensorError> {
        if let Some(reason) = &self.backend.unavailable {
            return Err(SensorError::Failed(reason.clone()));
        }
        if let Some(made) = self.kept_base(key, recipe, max_pixels) {
            // It may be the base of a drag, which left no thumbnail.
            if !drag {
                self.remember_thumbnail(key, *recipe, &made);
            }
            return Ok(made);
        }
        let held = self.held(path, key, cancel)?;
        if cancel.is_canceled() {
            return Err(SensorError::Canceled);
        }
        let pixels =
            make_base(&held.image, recipe, max_pixels).map_err(|error| SensorError::Failed(error.to_string()))?;
        // A job replaced meanwhile must not put its older values over those of the job that replaced it.
        if cancel.is_canceled() {
            return Err(SensorError::Canceled);
        }
        let made = SensorBase {
            limited: pixels.width() < held.image.width,
            pixels: Arc::new(pixels),
            sensor: held.sensor,
            profile: held.profile.usable().cloned(),
        };
        // Values of a drag may be taken back: the thumbnail is that of the latest base at rest.
        if !drag {
            self.remember_thumbnail(key, *recipe, &made);
        }
        let mut slot = self.slot();
        if slot.key == key && slot.held.as_ref().is_some_and(|now| Arc::ptr_eq(now, &held)) {
            slot.bases[usize::from(drag)] = Some(MadeBase {
                recipe: *recipe,
                max_pixels,
                base: made.clone(),
            });
        }
        Ok(made)
    }

    /// A kept base, when it is the one asked for.
    fn kept_base(&self, key: &str, recipe: &RawRecipe, max_pixels: i64) -> Option<SensorBase> {
        let slot = self.slot();
        slot.bases
            .iter()
            .flatten()
            .find(|made| slot.key == key && made.answers(recipe, max_pixels))
            .map(|made| made.base.clone())
    }

    fn held(&self, path: &str, key: &str, cancel: &CancelToken) -> Result<Arc<Held>, SensorError> {
        let _turn = self.decoding.lock().unwrap_or_else(PoisonError::into_inner);
        if cancel.is_canceled() {
            return Err(SensorError::Canceled);
        }
        let (token, releases) = {
            let slot = self.slot();
            if slot.key != key {
                return Err(SensorError::Canceled);
            }
            if let Some(reason) = &slot.failed {
                return Err(SensorError::Failed(reason.clone()));
            }
            if let Some(held) = &slot.held {
                return Ok(Arc::clone(held));
            }
            (slot.cancel.clone(), slot.releases)
        };
        let decoded = self.decode(path, &token);
        let mut slot = self.slot();
        // The photo was left: nothing of this decode is kept.
        if token.is_canceled() {
            return Err(SensorError::Canceled);
        }
        let kept = slot.releases == releases;
        match decoded {
            Ok(held) => {
                let held = Arc::new(held);
                slot.reduced = held.image.width < held.sensor.0;
                // Under the key of the slot: the file may have been renamed during the decode.
                self.remember_profile(&slot.key, &held.profile);
                if kept {
                    slot.held = Some(Arc::clone(&held));
                }
                Ok(held)
            }
            Err(SensorError::Failed(reason)) => {
                if kept {
                    slot.failed = Some(reason.clone());
                }
                Err(SensorError::Failed(reason))
            }
            Err(SensorError::Canceled) => Err(SensorError::Canceled),
        }
    }

    fn decode(&self, path: &str, cancel: &CancelToken) -> Result<Held, SensorError> {
        let request = DecodeRequest::with_box(path, DecodeBox::UNBOUNDED).with_priority(SourceReadPriority::Viewer);
        // Blend keeps the data above white, which exposure and highlight recovery work on.
        let image = self
            .backend
            .decoder
            .decode_linear(&request, HighlightMode::Blend, cancel)
            .map_err(|error| {
                if matches!(error, DecodeError::Canceled) {
                    SensorError::Canceled
                } else {
                    SensorError::Failed(error.message())
                }
            })?;
        let sensor = (image.width, image.height);
        let profile = self.backend.decoder.lens_profile(&request, image.width, image.height);
        let bytes = i64::from(image.width.max(0))
            .saturating_mul(i64::from(image.height.max(0)))
            .saturating_mul(RENDER_BYTES_PER_PIXEL);
        let keep_full = !self.low_resource.load(Ordering::SeqCst) && has_headroom_from(&*self.backend.memory, bytes);
        let image = if keep_full {
            image
        } else {
            reduce_linear(&image, RAW_KEPT_PIXELS)
                .map_err(|error| SensorError::Failed(error.to_string()))?
                .unwrap_or(image)
        };
        Ok(Held { image, sensor, profile })
    }

    fn remember_profile(&self, key: &str, state: &ProfileState) {
        let mut profiles = self.profiles();
        profiles.retain(|(of, _)| of != key);
        if *state == ProfileState::None {
            return;
        }
        if profiles.len() >= MAX_PROFILES {
            profiles.remove(0);
        }
        profiles.push((key.to_owned(), state.clone()));
    }

    fn remember_thumbnail(&self, key: &str, recipe: RawRecipe, base: &SensorBase) {
        let SensorBase { pixels, profile, .. } = base;
        if self.thumbnail(key, &recipe).is_some() {
            return;
        }
        let small = match shrink(pixels, THUMBNAIL_PIXELS) {
            Ok(small) => small.map_or_else(|| Arc::clone(pixels), Arc::new),
            // The cell shows the preview with its badge.
            Err(_) => return,
        };
        let mut thumbnails = self.thumbnails();
        thumbnails.retain(|(of, ..)| of != key);
        if thumbnails.len() >= MAX_THUMBNAILS {
            thumbnails.remove(0);
        }
        thumbnails.push((key.to_owned(), recipe, small, profile.clone()));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use pr_imaging::memory_headroom::MemoryInfo;

    use super::*;

    type Hook = Box<dyn Fn() + Send + Sync>;

    struct Linear {
        size: (i32, i32),
        decodes: AtomicUsize,
        fail: AtomicBool,
        /// Run inside a decode.
        during: Mutex<Option<Hook>>,
    }

    impl LinearRawDecoder for Linear {
        fn decode_linear(
            &self,
            _request: &DecodeRequest,
            _highlight: HighlightMode,
            _cancel: &CancelToken,
        ) -> Result<LinearImage, DecodeError> {
            self.decodes.fetch_add(1, Ordering::SeqCst);
            if let Some(during) = self.during.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                during();
            }
            if self.fail.load(Ordering::SeqCst) {
                return Err(DecodeError::InvalidData {
                    message: "broken".to_owned(),
                });
            }
            let (width, height) = self.size;
            let samples = usize::try_from(width * height * 3).expect("size");
            Ok(LinearImage {
                width,
                height,
                rgb: vec![32_768; samples],
                scale: 1.0,
            })
        }
    }

    fn sensor(width: i32, height: i32) -> (Arc<RawSensor>, Arc<Linear>) {
        let linear = Arc::new(Linear {
            size: (width, height),
            decodes: AtomicUsize::new(0),
            fail: AtomicBool::new(false),
            during: Mutex::new(None),
        });
        let sensor = RawSensor::new(RawSensorBackend {
            decoder: Arc::clone(&linear) as Arc<dyn LinearRawDecoder>,
            memory: Arc::new(|| MemoryInfo {
                total_available: 1 << 33,
                load: 0,
            }),
            unavailable: None,
        });
        (Arc::new(sensor), linear)
    }

    fn neutral() -> RawRecipe {
        RawRecipe {
            source: 1,
            ..RawRecipe::default()
        }
    }

    fn base(sensor: &RawSensor, key: &str) -> Result<SensorBase, SensorError> {
        sensor.base(key, key, &neutral(), i64::MAX, false, &CancelToken::new())
    }

    fn decodes(linear: &Linear) -> usize {
        linear.decodes.load(Ordering::SeqCst)
    }

    #[test]
    fn the_data_of_one_photo_is_decoded_once_until_it_is_released_or_left() {
        let (sensor, linear) = sensor(4, 2);
        sensor.focus("a");
        let (Ok(first), Ok(second)) = (base(&sensor, "a"), base(&sensor, "a")) else {
            panic!("no base");
        };
        assert!(Arc::ptr_eq(&first.pixels, &second.pixels), "the base is kept");
        assert_eq!(decodes(&linear), 1);
        let warmer = RawRecipe {
            temperature: 50,
            ..neutral()
        };
        let Ok(third) = sensor.base("a", "a", &warmer, i64::MAX, false, &CancelToken::new()) else {
            panic!("no base");
        };
        assert!(!Arc::ptr_eq(&first.pixels, &third.pixels));

        sensor.release();
        assert!(base(&sensor, "a").is_ok());
        assert_eq!(decodes(&linear), 2);

        sensor.focus("b");
        assert!(!sensor.is_held("a"));
        assert!(matches!(base(&sensor, "a"), Err(SensorError::Canceled)));
        assert!(sensor.thumbnail("a", &neutral()).is_some(), "the thumbnail stays");
        sensor.forget("a");
        assert!(sensor.thumbnail("a", &neutral()).is_none());
    }

    #[test]
    fn a_drag_does_not_take_the_thumbnail_of_the_base_at_rest() {
        let (sensor, _linear) = sensor(4, 2);
        sensor.focus("a");
        let made = |recipe: &RawRecipe, drag| {
            assert!(
                sensor
                    .base("a", "a", recipe, i64::MAX, drag, &CancelToken::new())
                    .is_ok()
            );
        };
        let warmer = RawRecipe {
            temperature: 50,
            ..neutral()
        };
        made(&neutral(), false);
        made(&warmer, true);
        assert!(sensor.thumbnail("a", &neutral()).is_some());
        assert!(sensor.thumbnail("a", &warmer).is_none());

        // The drag ends on these values, and its base answers the render at rest.
        made(&warmer, false);
        assert!(sensor.thumbnail("a", &warmer).is_some());
    }

    #[test]
    fn a_drag_leaves_the_base_at_rest_as_it_is() {
        let (sensor, _linear) = sensor(40, 20);
        sensor.focus("a");
        let made = |recipe: &RawRecipe, max_pixels, drag| {
            let made = sensor.base("a", "a", recipe, max_pixels, drag, &CancelToken::new());
            let Ok(made) = made else {
                panic!("no base");
            };
            made
        };
        let rest = made(&neutral(), i64::MAX, false);
        assert!(!rest.limited);

        let dragged = made(&neutral(), 200, true);
        assert_eq!((dragged.pixels.width(), dragged.limited), (20, true));
        assert!(Arc::ptr_eq(&made(&neutral(), 200, true).pixels, &dragged.pixels));
        let warmer = RawRecipe {
            temperature: 50,
            ..neutral()
        };
        made(&warmer, 200, true);

        assert!(Arc::ptr_eq(&made(&neutral(), i64::MAX, false).pixels, &rest.pixels));
        // The whole picture fits this limit too.
        assert!(Arc::ptr_eq(&made(&neutral(), 800, true).pixels, &rest.pixels));
        // Other values at rest: not those of the drag.
        let other = made(&warmer, i64::MAX, false);
        assert_eq!((other.pixels.width(), other.limited), (40, false));
    }

    #[test]
    fn a_photo_left_during_its_decode_keeps_nothing() {
        let (sensor, linear) = sensor(4, 2);
        sensor.focus("a");
        let left = Arc::clone(&sensor);
        *linear.during.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(move || left.focus("b")));

        assert!(matches!(base(&sensor, "a"), Err(SensorError::Canceled)));

        assert!(!sensor.is_held("a") && !sensor.is_held("b"));
        // The hook holds the sensor.
        *linear.during.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }

    #[test]
    fn a_failure_is_kept_until_the_photo_is_left() {
        let (sensor, linear) = sensor(4, 2);
        linear.fail.store(true, Ordering::SeqCst);
        sensor.focus("a");
        for _ in 0..2 {
            assert!(matches!(base(&sensor, "a"), Err(SensorError::Failed(reason)) if reason == "broken"));
        }
        assert_eq!(decodes(&linear), 1);

        linear.fail.store(false, Ordering::SeqCst);
        sensor.focus("");
        sensor.focus("a");
        assert!(base(&sensor, "a").is_ok());
    }

    #[test]
    fn low_resource_mode_keeps_at_most_eight_megapixels() {
        let (sensor, _linear) = sensor(4000, 2001);
        sensor.set_low_resource(true);
        sensor.focus("a");

        let Ok(made) = base(&sensor, "a") else {
            panic!("no base");
        };

        assert_eq!((made.pixels.width(), made.pixels.height()), (2000, 1001));
        assert_eq!(made.sensor, (4000, 2001));
        assert!(sensor.is_reduced("a"));
        sensor.release();
        assert!(sensor.is_reduced("a"), "the picture on screen is still the reduced one");
        sensor.focus("b");
        assert!(!sensor.is_reduced("a"));
    }

    #[test]
    fn a_job_canceled_during_the_decode_makes_no_base() {
        let (sensor, linear) = sensor(4, 2);
        sensor.focus("a");
        let job = CancelToken::new();
        let canceled = job.clone();
        *linear.during.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(move || canceled.cancel()));

        assert!(matches!(
            sensor.base("a", "a", &neutral(), i64::MAX, false, &job),
            Err(SensorError::Canceled)
        ));

        // The data is that of the photo, not of the job.
        assert!(sensor.is_held("a"));
        assert!(sensor.thumbnail("a", &neutral()).is_none());
    }

    #[test]
    fn a_decode_running_while_the_data_is_freed_keeps_neither_data_nor_failure() {
        let (sensor, linear) = sensor(4, 2);
        sensor.focus("a");
        let freed = Arc::clone(&sensor);
        *linear.during.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(move || freed.release()));

        assert!(base(&sensor, "a").is_ok());
        assert!(!sensor.is_held("a"));

        linear.fail.store(true, Ordering::SeqCst);
        for _ in 0..2 {
            assert!(matches!(base(&sensor, "a"), Err(SensorError::Failed(_))));
        }
        assert_eq!(decodes(&linear), 3);
        // The hook holds the sensor.
        *linear.during.lock().unwrap_or_else(PoisonError::into_inner) = None;
    }
}
