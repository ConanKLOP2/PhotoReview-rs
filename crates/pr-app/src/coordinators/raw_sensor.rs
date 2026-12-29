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
//! A look with a denoised picture ([`Denoise`]) has that mixed into the sensor data right after the decode, so the data,
//! its bases and its thumbnail belong to one picture and strength: another one decodes again. For a drag of the strength
//! a reduced pair of the data, without the picture and with all of it, is kept beside it; when memory is to be saved
//! there is none, and a drag shows the held strength until the rest. A picture that cannot be mixed in is a failure of
//! its own ([`NOISE_BASE_LOST`]): the photo is never developed without it in silence.
//!
//! With a camera profile the data is decoded in the colours of the camera, and the profile is read from the blob store.
//! A profile that cannot be read, of another camera, or beside a denoised picture (which is in sRGB) is a failure: the
//! photo is never shown with another colour.
//!
//! The lens profile of the file is read with its sensor data and goes with every base made from it. What a file says
//! about it is remembered per photo, as a photo seen again may be shown without a decode.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use pr_core::abstractions::SourceReadPriority;
use pr_core::camera_profile::CameraProfile;
use pr_core::edit::blob_store::BlobKey;
use pr_core::edit::recipe::RawRecipe;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{DecodeBox, DecodeRequest};
use pr_imaging::decoder_traits::DecodeError;
use pr_imaging::develop::proxy::shrink;
use pr_imaging::develop::raw_base::{blend_linear, make_base, make_profiled_base, reduce_linear};
use pr_imaging::develop::{LensProfile, Look, ProfileState};
use pr_imaging::memory_headroom::{MemoryInfoSource, has_headroom_from};
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::raw_linear::{
    CAMERA_PROFILE_WITH_NOISE, CAMERA_SPACE_UNAVAILABLE_MESSAGE, CameraTag, Denoise, DenoisedError, DenoisedSource,
    HighlightMode, LinearImage, LinearRawDecoder, fill_camera_match, load_camera_profile,
};

use crate::misc::app_log::AppLog;

/// Why a photo with a denoised picture was not developed when that picture cannot be mixed in.
pub const NOISE_BASE_LOST: &str = "the stored noise reduction picture is missing, damaged or does not fit this photo";

/// Most pixels of sensor data kept when the full size is not (48 MB).
pub const RAW_KEPT_PIXELS: i64 = 8_000_000;

/// Size of the developed picture remembered for the thumbnail of a photo.
const THUMBNAIL_PIXELS: i64 = 320 * 320;
/// Most such pictures remembered.
const MAX_THUMBNAILS: usize = 256;
/// Most photos whose lens profile is remembered.
const MAX_PROFILES: usize = 256;
/// Most photos whose camera match is remembered.
const MAX_MATCHES: usize = 256;
/// Most camera profiles kept read.
const MAX_CAMERA_PROFILES: usize = 4;
/// Bytes per sensor pixel a base at full size, its copy without spots and the render need beside the sensor data itself.
const RENDER_BYTES_PER_PIXEL: i64 = 12;

/// What a window needs to develop RAW photos from their sensor data.
#[derive(Clone)]
pub struct RawSensorBackend {
    pub decoder: Arc<dyn LinearRawDecoder>,
    pub memory: Arc<dyn MemoryInfoSource>,
    /// The stored denoised pictures; `None`: none can be read.
    pub denoised: Option<Arc<dyn DenoisedSource>>,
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

/// What of a look the base is made with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct BaseValues {
    pub(crate) raw: RawRecipe,
    pub(crate) noise: Option<Denoise>,
}

impl BaseValues {
    pub(crate) fn of(look: &Look) -> Self {
        Self {
            raw: look.raw,
            noise: look.noise,
        }
    }

    /// The values give the same base: the lens profile is applied to the base, not part of it.
    fn same_base(&self, other: &Self) -> bool {
        RawRecipe { profile: 0, ..self.raw }
            == RawRecipe {
                profile: 0,
                ..other.raw
            }
            && Denoise::visible(self.noise) == Denoise::visible(other.noise)
    }
}

/// What a base is asked for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BaseUse {
    /// The render at rest.
    Rest,
    /// The render while a slider is held: it may show the held noise strength.
    Drag,
    /// A measurement of the picture: it may end after the values changed, so it takes neither the thumbnail nor the
    /// kept base at rest, and it is made with exactly the values asked for.
    Read,
}

impl BaseUse {
    pub(crate) const fn of_drag(drag: bool) -> Self {
        if drag { Self::Drag } else { Self::Rest }
    }
}

/// A base with the values and the pixel limit it was made for.
struct MadeBase {
    values: BaseValues,
    max_pixels: i64,
    /// Made from the reduced pair: good for a drag only.
    rough: bool,
    base: SensorBase,
}

impl MadeBase {
    /// Whether [`make_base`] would give the same picture for these values.
    fn answers(&self, values: &BaseValues, max_pixels: i64) -> bool {
        let pixels = &self.base.pixels;
        self.values.same_base(values)
            && (self.max_pixels == max_pixels
                || (!self.base.limited
                    && i64::from(pixels.width()).saturating_mul(i64::from(pixels.height())) <= max_pixels))
    }
}

struct Held {
    image: LinearImage,
    sensor: (i32, i32),
    profile: ProfileState,
    /// The denoised picture mixed into `image`.
    noise: Option<Denoise>,
    /// Set when `image` is in the colours of the camera.
    camera: Option<CameraTag>,
}

/// The data of the photo without its denoised picture and with all of it, each at most [`RAW_KEPT_PIXELS`].
struct Pair {
    base: BlobKey,
    plain: LinearImage,
    mixed: LinearImage,
    sensor: (i32, i32),
    profile: ProfileState,
}

struct Slot {
    /// The photo (path key) whose data may be decoded and held; empty for none.
    key: String,
    cancel: CancelToken,
    held: Option<Arc<Held>>,
    /// Why the data was not decoded, and whether it was asked in the colours of the camera.
    failed: Option<(bool, String)>,
    /// A denoised picture that could not be mixed in: not tried again until the photo is left.
    lost: Option<BlobKey>,
    pair: Option<Arc<Pair>>,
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
        self.lost = None;
        self.pair = None;
        self.bases = [None, None];
        self.reduced = false;
    }
}

/// A developed picture kept for the thumbnail: photo key, values, pixels, lens profile of the file.
type Thumbnail = (String, BaseValues, Arc<PixelBuffer>, Option<Arc<LensProfile>>);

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
    /// Photo key and its camera match, oldest first: measured once, until the edit holds it. Never locked with another.
    matches: Mutex<Vec<(String, i32)>>,
    /// The camera profiles read, oldest first. A key names its content, so one that was read stays good.
    camera_profiles: Mutex<Vec<(BlobKey, Arc<CameraProfile>)>>,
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
                lost: None,
                pair: None,
                bases: [None, None],
                reduced: false,
                releases: 0,
            }),
            decoding: Mutex::new(()),
            thumbnails: Mutex::default(),
            profiles: Mutex::default(),
            matches: Mutex::default(),
            camera_profiles: Mutex::default(),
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

    fn matches(&self) -> std::sync::MutexGuard<'_, Vec<(String, i32)>> {
        self.matches.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The camera match measured for `key` in this session.
    pub(crate) fn camera_match(&self, key: &str) -> Option<i32> {
        self.matches().iter().find(|(of, _)| of == key).map(|&(_, found)| found)
    }

    fn remember_match(&self, key: &str, found: i32) {
        let mut matches = self.matches();
        matches.retain(|(of, _)| of != key);
        if matches.len() >= MAX_MATCHES {
            matches.remove(0);
        }
        matches.push((key.to_owned(), found));
    }

    /// `values` with the camera match measured before, when they still need one.
    fn matched(&self, key: &str, mut values: BaseValues) -> BaseValues {
        if values.raw.needs_camera_match() {
            values.raw.base_exposure = self.camera_match(key);
        }
        values
    }

    fn camera_profiles(&self) -> std::sync::MutexGuard<'_, Vec<(BlobKey, Arc<CameraProfile>)>> {
        self.camera_profiles.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The camera profile `key`, read on first use: call it on a worker only.
    pub(crate) fn camera_profile(&self, key: BlobKey) -> Result<Arc<CameraProfile>, String> {
        let kept = self.kept_camera_profile(key);
        if let Some(profile) = kept {
            return Ok(profile);
        }
        let profile = Arc::new(load_camera_profile(self.backend.denoised.as_deref(), key)?);
        let mut profiles = self.camera_profiles();
        if profiles.len() >= MAX_CAMERA_PROFILES {
            profiles.remove(0);
        }
        profiles.push((key, Arc::clone(&profile)));
        Ok(profile)
    }

    /// The camera profile `key` when it was read already; reads nothing.
    pub(crate) fn kept_camera_profile(&self, key: BlobKey) -> Option<Arc<CameraProfile>> {
        self.camera_profiles()
            .iter()
            .find(|(of, _)| *of == key)
            .map(|(_, profile)| Arc::clone(profile))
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

    /// The denoised picture `base` was stored again: whether it had been found lost for `key`, and may be tried now.
    pub(crate) fn retry_noise(&self, key: &str, base: BlobKey) -> bool {
        let mut slot = self.slot();
        let lost = slot.key == key && slot.lost == Some(base);
        if lost {
            slot.lost = None;
        }
        lost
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
        self.matches().retain(|(of, _)| of != key);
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
        let mut matches = self.matches();
        matches.retain(|(key, _)| moved.contains_key(key) || !moved.values().any(|(new, _)| new == key));
        for (key, _) in matches.iter_mut() {
            if let Some((new, _)) = moved.get(key.as_str()) {
                key.clone_from(new);
            }
        }
        drop(matches);
        let mut profiles = self.profiles();
        // What was known under a new name belonged to another file.
        profiles.retain(|(key, _)| moved.contains_key(key) || !moved.values().any(|(new, _)| new == key));
        for (key, _) in profiles.iter_mut() {
            if let Some((new, _)) = moved.get(key.as_str()) {
                key.clone_from(new);
            }
        }
    }

    /// Frees the sensor data and the reduced pair (an export is about to decode its own); the next render decodes
    /// again. A decode that is running still answers its job, but neither its data nor its failure (likely memory) is
    /// kept.
    pub(crate) fn release(&self) {
        let mut slot = self.slot();
        slot.held = None;
        slot.pair = None;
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

    /// The developed base of `key` with `values` and the lens profile of the file, when this session made one.
    pub(crate) fn thumbnail(
        &self,
        key: &str,
        values: &BaseValues,
    ) -> Option<(Arc<PixelBuffer>, Option<Arc<LensProfile>>)> {
        let values = self.matched(key, *values);
        self.thumbnails()
            .iter()
            .find(|(of, with, ..)| of == key && with.same_base(&values))
            .map(|(.., pixels, profile)| (Arc::clone(pixels), profile.clone()))
    }

    /// The base of the photo at `path` developed with `values`, of at most `max_pixels`. Decodes on first use; call it
    /// on a worker only. `cancel` is that of the job.
    pub(crate) fn base(
        &self,
        path: &str,
        key: &str,
        values: BaseValues,
        max_pixels: i64,
        usage: BaseUse,
        cancel: &CancelToken,
    ) -> Result<SensorBase, SensorError> {
        let drag = usage != BaseUse::Rest;
        if let Some(reason) = &self.backend.unavailable {
            return Err(SensorError::Failed(reason.clone()));
        }
        let mut values = self.matched(key, values);
        let profiled = values.raw.camera_profile;
        let camera_space = profiled.is_some();
        if camera_space && Denoise::visible(values.noise).is_some() {
            return Err(SensorError::Failed(CAMERA_PROFILE_WITH_NOISE.to_owned()));
        }
        if let Some(made) = self.kept_base(key, &values, max_pixels, drag) {
            // It may be the base of a drag, which left no thumbnail.
            if !drag {
                self.remember_thumbnail(key, values, &made);
            }
            return Ok(made);
        }
        let camera_profile = profiled
            .map(|profile| self.camera_profile(profile))
            .transpose()
            .map_err(SensorError::Failed)?;
        if drag
            && !camera_space
            && let Some(made) = self.pair_base(key, values, max_pixels, cancel)
        {
            return made;
        }
        let other = (usage == BaseUse::Drag && !camera_space)
            .then(|| self.other_strength(key, values.noise))
            .flatten();
        // Not what was asked for: it is neither kept nor remembered.
        let stale = other.is_some();
        let held = match other {
            Some(held) => held,
            None => self.held(path, key, values.noise, camera_space, cancel)?,
        };
        if cancel.is_canceled() {
            return Err(SensorError::Canceled);
        }
        // Measured on the data already decoded: no second sensor decode.
        if values.raw.needs_camera_match() {
            let request = DecodeRequest::with_box(path, DecodeBox::UNBOUNDED).with_priority(SourceReadPriority::Viewer);
            fill_camera_match(&*self.backend.decoder, &request, &held.image, &mut values.raw);
            // Kept before the cancel check: a replaced job does not throw the measurement away.
            if let Some(found) = values.raw.base_exposure {
                self.remember_match(key, found);
            }
            if cancel.is_canceled() {
                return Err(SensorError::Canceled);
            }
        }
        let pixels = match (&camera_profile, &held.camera) {
            (None, _) => make_base(&held.image, &values.raw, max_pixels),
            (Some(profile), Some(camera)) => make_profiled_base(&held.image, camera, &values.raw, profile, max_pixels),
            (Some(_), None) => return Err(SensorError::Failed(CAMERA_SPACE_UNAVAILABLE_MESSAGE.to_owned())),
        }
        .map_err(|error| SensorError::Failed(error.to_string()))?;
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
            self.remember_thumbnail(key, values, &made);
        }
        let mut slot = self.slot();
        if !stale && slot.key == key && slot.held.as_ref().is_some_and(|now| Arc::ptr_eq(now, &held)) {
            slot.bases[usize::from(drag)] = Some(MadeBase {
                values,
                max_pixels,
                rough: false,
                base: made.clone(),
            });
        }
        Ok(made)
    }

    /// The data of the photo at `path` as decoded at full size; nothing of it is kept here. `None` when it cannot be
    /// decoded.
    pub(crate) fn plain(&self, path: &str, cancel: &CancelToken) -> Option<LinearImage> {
        if self.backend.unavailable.is_some() {
            return None;
        }
        let _turn = self.decoding.lock().unwrap_or_else(PoisonError::into_inner);
        let request = DecodeRequest::with_box(path, DecodeBox::UNBOUNDED).with_priority(SourceReadPriority::Viewer);
        match self
            .backend
            .decoder
            .decode_linear(&request, HighlightMode::Blend, cancel)
        {
            Ok(image) => Some(image),
            Err(DecodeError::Canceled) => None,
            Err(error) => {
                let detail = error.message();
                AppLog::global().error(&format!("A RAW was not decoded for noise reduction: {detail}"), None);
                None
            }
        }
    }

    /// The held data of the picture of `noise` at another strength: what a drag shows without a reduced pair, as a
    /// decode for each step would take seconds.
    fn other_strength(&self, key: &str, noise: Option<Denoise>) -> Option<Arc<Held>> {
        let noise = noise?;
        let slot = self.slot();
        if slot.key != key || slot.lost == Some(noise.base) {
            return None;
        }
        let shown = Denoise::visible(Some(noise));
        slot.held
            .as_ref()
            .filter(|held| {
                held.camera.is_none() && held.noise != shown && held.noise.is_none_or(|of| of.base == noise.base)
            })
            .map(Arc::clone)
    }

    /// The base of a drag of the noise strength, from the reduced pair; `None` when the held data has this strength or
    /// there is no pair of this picture.
    fn pair_base(
        &self,
        key: &str,
        values: BaseValues,
        max_pixels: i64,
        cancel: &CancelToken,
    ) -> Option<Result<SensorBase, SensorError>> {
        let noise = values.noise?;
        let pair = {
            let slot = self.slot();
            let shown = Denoise::visible(Some(noise));
            if slot.key != key || slot.held.as_ref().is_some_and(|held| held.noise == shown) {
                return None;
            }
            Arc::clone(slot.pair.as_ref().filter(|pair| pair.base == noise.base)?)
        };
        let made = blend_linear(&pair.plain, &pair.mixed, noise.strength)
            .and_then(|image| make_base(&image, &values.raw, max_pixels))
            .map_err(|error| SensorError::Failed(error.to_string()));
        let pixels = match made {
            Ok(pixels) => pixels,
            Err(error) => return Some(Err(error)),
        };
        if cancel.is_canceled() {
            return Some(Err(SensorError::Canceled));
        }
        let made = SensorBase {
            limited: pixels.width() < pair.sensor.0,
            pixels: Arc::new(pixels),
            sensor: pair.sensor,
            profile: pair.profile.usable().cloned(),
        };
        let mut slot = self.slot();
        if slot.key == key && slot.pair.as_ref().is_some_and(|now| Arc::ptr_eq(now, &pair)) {
            slot.bases[1] = Some(MadeBase {
                values,
                max_pixels,
                rough: true,
                base: made.clone(),
            });
        }
        Some(Ok(made))
    }

    /// A kept base, when it is the one asked for. One made from the reduced pair answers a drag only.
    fn kept_base(&self, key: &str, values: &BaseValues, max_pixels: i64, drag: bool) -> Option<SensorBase> {
        let slot = self.slot();
        slot.bases
            .iter()
            .flatten()
            .find(|made| slot.key == key && (drag || !made.rough) && made.answers(values, max_pixels))
            .map(|made| made.base.clone())
    }

    fn held(
        &self,
        path: &str,
        key: &str,
        noise: Option<Denoise>,
        camera: bool,
        cancel: &CancelToken,
    ) -> Result<Arc<Held>, SensorError> {
        let _turn = self.decoding.lock().unwrap_or_else(PoisonError::into_inner);
        if cancel.is_canceled() {
            return Err(SensorError::Canceled);
        }
        let mixed = Denoise::visible(noise);
        let (token, releases, paired) = {
            let mut slot = self.slot();
            if slot.key != key {
                return Err(SensorError::Canceled);
            }
            if let Some((_, reason)) = slot.failed.as_ref().filter(|(of, _)| *of == camera) {
                return Err(SensorError::Failed(reason.clone()));
            }
            if mixed.is_some_and(|noise| slot.lost == Some(noise.base)) {
                return Err(SensorError::Failed(NOISE_BASE_LOST.to_owned()));
            }
            if let Some(held) = slot
                .held
                .as_ref()
                .filter(|held| held.noise == mixed && held.camera.is_some() == camera)
            {
                return Ok(Arc::clone(held));
            }
            // Freed before the decode: two full pictures are not held at once.
            slot.held = None;
            let paired = noise.is_some_and(|noise| slot.pair.as_ref().is_some_and(|pair| pair.base == noise.base));
            (slot.cancel.clone(), slot.releases, paired)
        };
        let decoded = self.decode(path, noise, paired, camera, &token);
        let mut slot = self.slot();
        // The photo was left: nothing of this decode is kept.
        if token.is_canceled() {
            return Err(SensorError::Canceled);
        }
        let kept = slot.releases == releases;
        match decoded {
            Ok((held, pair)) => {
                let held = Arc::new(held);
                slot.reduced = held.image.width < held.sensor.0;
                // Under the key of the slot: the file may have been renamed during the decode.
                self.remember_profile(&slot.key, &held.profile);
                if kept {
                    slot.held = Some(Arc::clone(&held));
                    if let Some(pair) = pair {
                        slot.pair = Some(Arc::new(pair));
                    }
                }
                Ok(held)
            }
            Err(SensorError::Failed(reason)) => {
                if kept {
                    match mixed {
                        Some(noise) if reason == NOISE_BASE_LOST => {
                            slot.lost = Some(noise.base);
                            slot.pair = None;
                        }
                        _ => slot.failed = Some((camera, reason.clone())),
                    }
                }
                Err(SensorError::Failed(reason))
            }
            Err(SensorError::Canceled) => Err(SensorError::Canceled),
        }
    }

    /// Mixes the denoised picture of `noise` into `image`, decoded with [`HighlightMode::Blend`].
    fn mix(&self, noise: Denoise, image: &mut LinearImage, cancel: &CancelToken) -> Result<(), SensorError> {
        let lost = || SensorError::Failed(NOISE_BASE_LOST.to_owned());
        let source = self.backend.denoised.as_ref().ok_or_else(lost)?;
        source
            .mix(noise, image, HighlightMode::Blend, cancel)
            .map_err(|error| match error {
                DenoisedError::Canceled => SensorError::Canceled,
                DenoisedError::Unusable(detail) => {
                    AppLog::global().error(&format!("The noise reduction picture was not used: {detail}"), None);
                    lost()
                }
            })
    }

    /// The reduced pair of `image`, which holds no denoised picture yet; `None` when memory is to be saved (it takes a
    /// second picture at full size) or it cannot be made (the mix at rest says why).
    fn reduced_pair(
        &self,
        base: BlobKey,
        image: &LinearImage,
        cancel: &CancelToken,
    ) -> Option<(LinearImage, LinearImage)> {
        let bytes = i64::try_from(size_of_val(image.rgb.as_slice())).unwrap_or(i64::MAX);
        if self.low_resource.load(Ordering::SeqCst) || !has_headroom_from(&*self.backend.memory, bytes) {
            return None;
        }
        let mut rgb = Vec::new();
        rgb.try_reserve_exact(image.rgb.len()).ok()?;
        rgb.extend_from_slice(&image.rgb);
        let mut full = LinearImage {
            width: image.width,
            height: image.height,
            rgb,
            scale: image.scale,
        };
        self.mix(Denoise { base, strength: 100 }, &mut full, cancel).ok()?;
        let mixed = reduce_linear(&full, RAW_KEPT_PIXELS).ok()?.unwrap_or(full);
        let plain = reduce_linear(image, RAW_KEPT_PIXELS)
            .ok()?
            .unwrap_or_else(|| image.clone());
        Some((plain, mixed))
    }

    /// The data of the photo with the picture of `noise` mixed in, and its reduced pair unless it is `paired` already.
    /// `camera`: in the colours of the camera, which no denoised picture goes into and no pair is made of.
    fn decode(
        &self,
        path: &str,
        noise: Option<Denoise>,
        paired: bool,
        camera: bool,
        cancel: &CancelToken,
    ) -> Result<(Held, Option<Pair>), SensorError> {
        let request = DecodeRequest::with_box(path, DecodeBox::UNBOUNDED).with_priority(SourceReadPriority::Viewer);
        // Blend keeps the data above white, which exposure and highlight recovery work on.
        let decoder = &self.backend.decoder;
        let decoded = if camera {
            decoder
                .decode_camera(&request, HighlightMode::Blend, cancel)
                .map(|(image, tag)| (image, Some(tag)))
        } else {
            decoder
                .decode_linear(&request, HighlightMode::Blend, cancel)
                .map(|image| (image, None))
        };
        let (mut image, tag) = decoded.map_err(|error| {
            if matches!(error, DecodeError::Canceled) {
                SensorError::Canceled
            } else {
                SensorError::Failed(error.message())
            }
        })?;
        let sensor = (image.width, image.height);
        let profile = self.backend.decoder.lens_profile(&request, image.width, image.height);
        // Before the mix below: the pair needs the data without the picture.
        let pair = noise.filter(|_| !paired && !camera).and_then(|noise| {
            let (plain, mixed) = self.reduced_pair(noise.base, &image, cancel)?;
            Some(Pair {
                base: noise.base,
                plain,
                mixed,
                sensor,
                profile: profile.clone(),
            })
        });
        let noise = Denoise::visible(noise);
        if let Some(noise) = noise {
            self.mix(noise, &mut image, cancel)?;
        }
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
        let held = Held {
            image,
            sensor,
            profile,
            noise,
            camera: tag,
        };
        Ok((held, pair))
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

    fn remember_thumbnail(&self, key: &str, values: BaseValues, base: &SensorBase) {
        let SensorBase { pixels, profile, .. } = base;
        if self.thumbnail(key, &values).is_some() {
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
        thumbnails.push((key.to_owned(), values, small, profile.clone()));
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::AtomicUsize;

    use pr_imaging::memory_headroom::MemoryInfo;
    use pr_imaging::raw_linear::CAMERA_PROFILE_LOST;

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

    /// Adds 100 to every sample for each percent of strength.
    #[derive(Default)]
    struct Mixer {
        lost: AtomicBool,
        /// The strength of every mix.
        mixed: Mutex<Vec<u8>>,
    }

    impl DenoisedSource for Mixer {
        fn mix(
            &self,
            noise: Denoise,
            image: &mut LinearImage,
            _highlight: HighlightMode,
            _cancel: &CancelToken,
        ) -> Result<(), DenoisedError> {
            if self.lost.load(Ordering::SeqCst) {
                return Err(DenoisedError::Unusable("gone".to_owned()));
            }
            self.mixed
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .push(noise.strength);
            for sample in &mut image.rgb {
                *sample = sample.saturating_add(u16::from(noise.strength) * 100);
            }
            Ok(())
        }
    }

    fn mixes(mixer: &Mixer) -> Vec<u8> {
        mixer.mixed.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn denoising(width: i32, height: i32) -> (Arc<RawSensor>, Arc<Linear>, Arc<Mixer>) {
        let mixer = Arc::new(Mixer::default());
        let (sensor, linear) = sensor_with(width, height, Some(Arc::clone(&mixer) as Arc<dyn DenoisedSource>));
        (sensor, linear, mixer)
    }

    fn noisy(strength: u8) -> BaseValues {
        let base = BlobKey::parse(&"ab".repeat(32)).expect("key");
        BaseValues {
            raw: neutral(),
            noise: Some(Denoise { base, strength }),
        }
    }

    /// The bytes of the neutral base of a 4 x 2 picture whose samples are all `value`.
    fn flat(value: u16) -> Vec<u8> {
        let image = LinearImage {
            width: 4,
            height: 2,
            rgb: vec![value; 4 * 2 * 3],
            scale: 1.0,
        };
        let base = make_base(&image, &neutral(), i64::MAX).expect("base");
        base.bytes().expect("bytes").to_vec()
    }

    fn shown(sensor: &RawSensor, key: &str, values: BaseValues, drag: bool) -> Option<Vec<u8>> {
        let made = sensor.base(key, key, values, i64::MAX, BaseUse::of_drag(drag), &CancelToken::new());
        made.ok().map(|made| made.pixels.bytes().expect("bytes").to_vec())
    }

    fn lost(sensor: &RawSensor, values: BaseValues) -> bool {
        matches!(
            sensor.base("a", "a", values, i64::MAX, BaseUse::Rest, &CancelToken::new()),
            Err(SensorError::Failed(reason)) if reason == NOISE_BASE_LOST
        )
    }

    #[test]
    fn a_drag_of_the_strength_mixes_the_reduced_pair_and_the_rest_decodes_again() {
        let (sensor, linear, mixer) = denoising(4, 2);
        sensor.focus("a");

        assert_eq!(shown(&sensor, "a", noisy(100), false), Some(flat(42_768)));
        assert_eq!((decodes(&linear), mixes(&mixer)), (1, vec![100, 100]));

        assert_eq!(shown(&sensor, "a", noisy(50), true), Some(flat(37_768)));
        assert_eq!((decodes(&linear), mixes(&mixer)), (1, vec![100, 100]));

        // The base of the drag does not answer at rest, and the pair is made once.
        assert_eq!(shown(&sensor, "a", noisy(50), false), Some(flat(37_768)));
        assert_eq!((decodes(&linear), mixes(&mixer)), (2, vec![100, 100, 50]));
        assert!(sensor.thumbnail("a", &noisy(50)).is_some());
        assert!(sensor.thumbnail("a", &noisy(100)).is_none(), "one for each photo");
        assert!(sensor.thumbnail("a", &plain(neutral())).is_none());

        // At 0 nothing is read, and the data is that of the photo without a picture.
        assert_eq!(shown(&sensor, "a", noisy(0), false), Some(flat(32_768)));
        assert_eq!(shown(&sensor, "a", plain(neutral()), false), Some(flat(32_768)));
        assert_eq!((decodes(&linear), mixes(&mixer)), (3, vec![100, 100, 50]));
    }

    #[test]
    fn a_picture_that_cannot_be_mixed_in_gives_no_base_and_is_not_tried_again() {
        let (sensor, linear, mixer) = denoising(4, 2);
        mixer.lost.store(true, Ordering::SeqCst);
        sensor.focus("a");

        assert!(lost(&sensor, noisy(60)));
        assert!(lost(&sensor, noisy(70)));
        assert_eq!(decodes(&linear), 1);
        assert_eq!(
            shown(&sensor, "a", noisy(60), true),
            None,
            "a drag shows nothing either"
        );
        assert!(sensor.thumbnail("a", &noisy(60)).is_none());
        // The photo without the picture is another matter.
        assert_eq!(shown(&sensor, "a", plain(neutral()), false), Some(flat(32_768)));
        assert_eq!(decodes(&linear), 2);

        mixer.lost.store(false, Ordering::SeqCst);
        sensor.focus("");
        sensor.focus("a");
        assert!(!lost(&sensor, noisy(60)));
    }

    #[test]
    fn without_a_reader_of_denoised_pictures_the_photo_is_not_developed() {
        let (sensor, _linear) = sensor(4, 2);
        sensor.focus("a");

        assert!(lost(&sensor, noisy(60)));
    }

    #[test]
    fn a_renamed_photo_keeps_its_data_and_pair_and_a_changed_one_neither() {
        let (sensor, linear, mixer) = denoising(4, 2);
        sensor.focus("a");
        assert!(shown(&sensor, "a", noisy(40), false).is_some());

        sensor.rename(&HashMap::from([("a".to_owned(), ("b".to_owned(), "b"))]));

        assert_eq!(shown(&sensor, "b", noisy(40), false), Some(flat(36_768)));
        assert_eq!(shown(&sensor, "b", noisy(10), true), Some(flat(33_768)));
        assert_eq!((decodes(&linear), mixes(&mixer)), (1, vec![100, 40]));

        sensor.forget("b");
        assert!(!sensor.is_held("b") && sensor.slot().pair.is_none());
        assert!(sensor.thumbnail("b", &noisy(40)).is_none());
        assert!(shown(&sensor, "b", noisy(40), false).is_some());
        assert_eq!((decodes(&linear), mixes(&mixer)), (2, vec![100, 40, 100, 40]));
    }

    #[test]
    fn the_denoised_picture_adds_only_the_reduced_pair_and_low_resource_mode_frees_it() {
        let (sensor, _linear, _mixer) = denoising(4000, 2001);
        let widths = |sensor: &RawSensor| {
            let slot = sensor.slot();
            let held = slot.held.as_ref().map(|held| held.image.width);
            let pair = slot.pair.as_ref().map(|pair| (pair.plain.width, pair.mixed.width));
            (held, pair, slot.bases.iter().flatten().count())
        };
        sensor.focus("a");

        assert!(shown(&sensor, "a", noisy(40), false).is_some());
        assert_eq!(widths(&sensor), (Some(4000), Some((2000, 2000)), 1));

        sensor.set_low_resource(true);
        assert_eq!(widths(&sensor), (None, None, 0));

        assert!(shown(&sensor, "a", noisy(40), false).is_some());
        assert_eq!(widths(&sensor), (Some(2000), None, 1));
    }

    #[test]
    fn without_a_pair_a_drag_of_the_strength_shows_the_held_one_and_the_rest_decodes() {
        let (sensor, linear, mixer) = denoising(4, 2);
        sensor.set_low_resource(true);
        sensor.focus("a");

        assert_eq!(shown(&sensor, "a", noisy(40), false), Some(flat(36_768)));
        // No second picture at full size is mixed for a pair.
        assert_eq!((decodes(&linear), mixes(&mixer)), (1, vec![40]));
        assert_eq!(shown(&sensor, "a", noisy(60), true), Some(flat(36_768)));
        assert_eq!(shown(&sensor, "a", noisy(0), true), Some(flat(36_768)));
        assert_eq!((decodes(&linear), mixes(&mixer)), (1, vec![40]));
        assert!(sensor.thumbnail("a", &noisy(40)).is_some());
        assert!(sensor.thumbnail("a", &noisy(60)).is_none());

        assert_eq!(shown(&sensor, "a", noisy(60), false), Some(flat(38_768)));
        assert_eq!((decodes(&linear), mixes(&mixer)), (2, vec![40, 60]));
    }

    #[test]
    fn without_a_pair_a_read_of_another_strength_decodes_it() {
        let (sensor, linear, mixer) = denoising(4, 2);
        sensor.set_low_resource(true);
        sensor.focus("a");
        assert_eq!(shown(&sensor, "a", noisy(40), false), Some(flat(36_768)));

        let read = sensor.base("a", "a", noisy(60), i64::MAX, BaseUse::Read, &CancelToken::new());

        let bytes = read.ok().map(|made| made.pixels.bytes().expect("bytes").to_vec());
        assert_eq!(bytes, Some(flat(38_768)));
        assert_eq!((decodes(&linear), mixes(&mixer)), (2, vec![40, 60]));
        assert!(
            sensor.thumbnail("a", &noisy(60)).is_none(),
            "a read leaves no thumbnail"
        );
    }

    fn sensor(width: i32, height: i32) -> (Arc<RawSensor>, Arc<Linear>) {
        sensor_with(width, height, None)
    }

    fn sensor_with(
        width: i32,
        height: i32,
        denoised: Option<Arc<dyn DenoisedSource>>,
    ) -> (Arc<RawSensor>, Arc<Linear>) {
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
            denoised,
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

    fn plain(raw: RawRecipe) -> BaseValues {
        BaseValues { raw, noise: None }
    }

    fn base(sensor: &RawSensor, key: &str) -> Result<SensorBase, SensorError> {
        sensor.base(key, key, plain(neutral()), i64::MAX, BaseUse::Rest, &CancelToken::new())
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
        let Ok(third) = sensor.base("a", "a", plain(warmer), i64::MAX, BaseUse::Rest, &CancelToken::new()) else {
            panic!("no base");
        };
        assert!(!Arc::ptr_eq(&first.pixels, &third.pixels));

        sensor.release();
        assert!(base(&sensor, "a").is_ok());
        assert_eq!(decodes(&linear), 2);

        sensor.focus("b");
        assert!(!sensor.is_held("a"));
        assert!(matches!(base(&sensor, "a"), Err(SensorError::Canceled)));
        assert!(
            sensor.thumbnail("a", &plain(neutral())).is_some(),
            "the thumbnail stays"
        );
        sensor.forget("a");
        assert!(sensor.thumbnail("a", &plain(neutral())).is_none());
    }

    #[test]
    fn a_drag_does_not_take_the_thumbnail_of_the_base_at_rest() {
        let (sensor, _linear) = sensor(4, 2);
        sensor.focus("a");
        let made = |recipe: &RawRecipe, drag| {
            assert!(
                sensor
                    .base(
                        "a",
                        "a",
                        plain(*recipe),
                        i64::MAX,
                        BaseUse::of_drag(drag),
                        &CancelToken::new()
                    )
                    .is_ok()
            );
        };
        let warmer = RawRecipe {
            temperature: 50,
            ..neutral()
        };
        made(&neutral(), false);
        made(&warmer, true);
        assert!(sensor.thumbnail("a", &plain(neutral())).is_some());
        assert!(sensor.thumbnail("a", &plain(warmer)).is_none());

        // The drag ends on these values, and its base answers the render at rest.
        made(&warmer, false);
        assert!(sensor.thumbnail("a", &plain(warmer)).is_some());
    }

    #[test]
    fn a_drag_leaves_the_base_at_rest_as_it_is() {
        let (sensor, _linear) = sensor(40, 20);
        sensor.focus("a");
        let made = |recipe: &RawRecipe, max_pixels, drag| {
            let usage = BaseUse::of_drag(drag);
            let made = sensor.base("a", "a", plain(*recipe), max_pixels, usage, &CancelToken::new());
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
    fn a_camera_profile_is_part_of_the_base_and_excludes_the_noise_reduction() {
        let (sensor, linear) = sensor(4, 2);
        sensor.focus("a");
        let profiled = RawRecipe {
            camera_profile: BlobKey::parse(&"ab".repeat(32)),
            ..neutral()
        };
        assert!(!plain(profiled).same_base(&plain(neutral())));
        let noisy = BaseValues {
            raw: profiled,
            noise: BlobKey::parse(&"cd".repeat(32)).map(|base| Denoise { base, strength: 50 }),
        };
        for (values, expected) in [
            (noisy, CAMERA_PROFILE_WITH_NOISE),
            // No store is connected, so the profile cannot be read.
            (plain(profiled), CAMERA_PROFILE_LOST),
        ] {
            let made = sensor.base("a", "a", values, i64::MAX, BaseUse::Rest, &CancelToken::new());
            assert!(matches!(made, Err(SensorError::Failed(reason)) if reason == expected));
        }
        assert_eq!(decodes(&linear), 0);
        // The failure is not kept: without the profile the photo is developed.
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
            sensor.base("a", "a", plain(neutral()), i64::MAX, BaseUse::Rest, &job),
            Err(SensorError::Canceled)
        ));

        // The data is that of the photo, not of the job.
        assert!(sensor.is_held("a"));
        assert!(sensor.thumbnail("a", &plain(neutral())).is_none());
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
