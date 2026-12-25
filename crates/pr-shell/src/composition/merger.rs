//! Rust-only, no C# counterpart: the production [`Merger`], the exposure blend.
//!
//! Sizes are read from the headers first, so that photos of different sizes are refused and [`plan_scale`] can say how
//! large the frames may be before anything is decoded. Then every photo is decoded at that size (as `WicJpegExporter`
//! does, in sRGB), given its stored quarter turn, aligned to the reference (the middle exposure), blended
//! ([`fuse`]), encoded and published in the `Merged` folder beside the reference. The sources are only read, and the
//! only thing written is the published file, so any failure writes nothing.
//!
//! When the memory plan has no room for the full decode of a RAW at any size, or only for a result less than half as
//! wide as the embedded previews would give, the blend is made from the previews and says so
//! ([`Merged::preview_only`]).

use std::num::NonZeroUsize;
use std::path::Path;
use std::sync::Arc;

use pr_app::coordinators::develop::CachedBytes;
use pr_app::coordinators::export::ExportFailure;
use pr_app::coordinators::merge::{
    MAX_MERGE_PHOTOS, MIN_MERGE_PHOTOS, MergeFailure, MergePhoto, MergeRequest, MergeStage, Merged, Merger,
};
use pr_core::abstractions::FileSystem;
use pr_core::catalog::types::is_raw_path;
use pr_core::edit::export_name::{MergeKind, merged_file_name, merged_folder};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{DecodeBox, PlatformImage, SourceBytes};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::render::{LookError, render_look_owned};
use pr_imaging::develop::{Geometry, Look, RenderScale};
use pr_imaging::exif_summary::ExifSummary;
use pr_imaging::memory_headroom::MemoryInfoSource;
use pr_imaging::merge::AlignError;
use pr_imaging::merge::align::{Homography, align};
use pr_imaging::merge::features::analyse;
use pr_imaging::merge::fusion::{FuseError, FuseFrame, FuseOptions, Fusion, fuse};
use pr_imaging::merge::plan::{MergePlanError, MergeRequest as PlanRequest, MergeSource, plan_scale};
use pr_imaging::merge::warp::covered_area;
use pr_imaging::pixels::{PixelBuffer, PixelBufferError};
use pr_imaging::service::{PreviewImage, PreviewImageService};
use pr_platform_win::wic::export::{ExportError, encode_export_jpeg, publish_new_file};
use pr_platform_win::wic::export_exif::ExportExif;
use pr_platform_win::wic::scaler::{ScaleError, resize};

use super::exporter::{ExportEncoder, FullRawDecode, decode_upright, read_source};

/// What the RAM preview cache is lowered to while a blend runs: the memory plan does not count what it holds.
pub const MERGE_CACHE_BYTES: i64 = 256 * 1024 * 1024;

/// Estimated peak of a full RAW decode per pixel: sensor data, the 16-bit working image and the 8-bit results.
const FULL_RAW_BYTES_PER_PIXEL: u64 = 14;

/// A full RAW decode is kept only while the blend it leaves room for, this many times as wide, reaches the width of the
/// blend of the previews.
const FULL_RAW_WIDTH_FACTOR: u32 = 2;

/// Whether a RAW photo will be decoded in full.
pub type FullRawCheck = Box<dyn Fn(&str) -> bool + Send + Sync>;

/// Undoes what a [`CacheTrim`] did when it is dropped.
pub struct Restore(Option<Box<dyn FnOnce()>>);

impl Restore {
    pub fn new(restore: impl FnOnce() + 'static) -> Self {
        Self(Some(Box::new(restore)))
    }
}

impl Drop for Restore {
    fn drop(&mut self) {
        if let Some(restore) = self.0.take() {
            restore();
        }
    }
}

impl std::fmt::Debug for Restore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Restore").finish_non_exhaustive()
    }
}

/// Frees memory held by caches before the blend is planned.
pub type CacheTrim = Box<dyn Fn() -> Restore + Send + Sync>;

/// Lowers the RAM preview cache to [`MERGE_CACHE_BYTES`] and puts the earlier limit back afterwards, unless another
/// limit was set in between.
pub fn trim_previews(previews: Arc<PreviewImageService>) -> CacheTrim {
    Box::new(move || {
        let before = previews.ram_limit();
        let limit = before.min(MERGE_CACHE_BYTES);
        drop(previews.set_ram_limit(Some(limit)));
        let previews = Arc::clone(&previews);
        Restore::new(move || {
            if previews.ram_limit() == limit {
                drop(previews.set_ram_limit(Some(before)));
            }
        })
    })
}

/// See the module documentation.
pub struct WicMerger {
    file_system: Arc<dyn FileSystem>,
    decoder: Arc<dyn ImageDecoder>,
    full_raw: FullRawDecode,
    is_full_raw: FullRawCheck,
    cached: CachedBytes,
    memory: Arc<dyn MemoryInfoSource>,
    trim: CacheTrim,
    encoder: ExportEncoder,
}

impl std::fmt::Debug for WicMerger {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WicMerger").finish_non_exhaustive()
    }
}

/// One decoded photo, turned.
struct Frame {
    pixels: Arc<PixelBuffer>,
    /// `None` for a RAW, whose bytes are only read when it is the reference.
    exif: Option<ExportExif>,
    exposure: Option<f64>,
    /// Upright size of the photo itself, turned.
    original: (i32, i32),
    preview_only: bool,
}

fn check(cancel: &CancelToken) -> Result<(), MergeFailure> {
    if cancel.is_canceled() {
        Err(MergeFailure::Canceled)
    } else {
        Ok(())
    }
}

/// `(width, height)` after `turns` quarter turns.
fn turned((width, height): (i32, i32), turns: i32) -> (i32, i32) {
    if turns.rem_euclid(2) == 1 {
        (height, width)
    } else {
        (width, height)
    }
}

/// Light that reached the sensor, as far as the EXIF says: time times ISO over the F-number squared.
fn exposure_of(exif: Option<&ExifSummary>) -> Option<f64> {
    let exif = exif?;
    let time = exif.exposure_time?.value();
    let f_number = exif.f_number.map_or(1.0, |number| number.value());
    let light = time * f64::from(exif.iso.unwrap_or(100)) / (f_number * f_number);
    (light.is_finite() && light > 0.0).then_some(light)
}

/// The middle exposure (the darker of two middle ones); the middle photo when an exposure is unknown.
fn reference_index(frames: &[Frame]) -> usize {
    let middle = frames.len().saturating_sub(1) / 2;
    let exposures: Option<Vec<f64>> = frames.iter().map(|frame| frame.exposure).collect();
    let Some(exposures) = exposures else {
        return middle;
    };
    let mut order: Vec<usize> = (0..exposures.len()).collect();
    order.sort_by(|&a, &b| exposures[a].total_cmp(&exposures[b]));
    order.get(middle).copied().unwrap_or(0)
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map_or_else(|| path.to_owned(), |name| name.to_string_lossy().into_owned())
}

fn pixel_failure(error: PixelBufferError) -> MergeFailure {
    match error {
        PixelBufferError::OutOfMemory { .. } => MergeFailure::NotEnoughMemory,
        other => MergeFailure::Decode(other.to_string()),
    }
}

fn align_failure(error: AlignError, path: &str) -> MergeFailure {
    match error {
        AlignError::OutOfMemory => MergeFailure::NotEnoughMemory,
        AlignError::Pixels(error) => pixel_failure(error),
        AlignError::TooFewMatches { .. } | AlignError::NotARotation => {
            MergeFailure::NoOverlap { name: file_name(path) }
        }
    }
}

fn scale_failure(error: ScaleError) -> MergeFailure {
    match error {
        ScaleError::InsufficientMemory { .. } => MergeFailure::NotEnoughMemory,
        ScaleError::TooLarge { .. } => MergeFailure::TooLarge,
        ScaleError::Pixels(error) => pixel_failure(error),
        other => MergeFailure::Decode(other.to_string()),
    }
}

fn write_failure(error: ExportError) -> MergeFailure {
    match error {
        ExportError::Canceled => MergeFailure::Canceled,
        ExportError::NoFreeName => MergeFailure::NoFreeName,
        other => MergeFailure::Write(other.to_string()),
    }
}

impl WicMerger {
    /// `decoder` must give sRGB pixels; `cached` returns bytes of a photo that are already in RAM. A RAW is assumed to
    /// be decoded in full when the memory is planned, until [`Self::with_full_raw_check`] says otherwise.
    pub fn new(
        file_system: Arc<dyn FileSystem>,
        decoder: Arc<dyn ImageDecoder>,
        full_raw: FullRawDecode,
        cached: CachedBytes,
        memory: Arc<dyn MemoryInfoSource>,
    ) -> Self {
        Self {
            file_system,
            decoder,
            full_raw,
            is_full_raw: Box::new(|_| true),
            cached,
            memory,
            trim: Box::new(|| Restore(None)),
            encoder: Box::new(encode_export_jpeg),
        }
    }

    /// Says which RAW photos the full decode takes.
    #[must_use]
    pub fn with_full_raw_check(self, is_full_raw: FullRawCheck) -> Self {
        Self { is_full_raw, ..self }
    }

    /// Frees cache memory for the time of a blend.
    #[must_use]
    pub fn with_cache_trim(self, trim: CacheTrim) -> Self {
        Self { trim, ..self }
    }

    /// Replaces the WIC encoder (tests).
    #[must_use]
    pub fn with_encoder(self, encoder: ExportEncoder) -> Self {
        Self { encoder, ..self }
    }

    /// Asked before every read of a source.
    fn unchanged(&self, photo: &MergePhoto) -> Result<(), MergeFailure> {
        match self.file_system.get_file_stat(Path::new(&photo.path)) {
            None => Err(MergeFailure::PhotoMissing),
            Some(stat) if stat != photo.stat => Err(MergeFailure::Changed),
            Some(_) => Ok(()),
        }
    }

    fn decode_failure(&self, path: &str, error: &DecodeError) -> MergeFailure {
        match error.kind() {
            DecodeError::Canceled => MergeFailure::Canceled,
            DecodeError::FileNotFound { .. } | DecodeError::DirectoryNotFound { .. } => MergeFailure::PhotoMissing,
            DecodeError::MemoryAdmission { .. } | DecodeError::OutOfMemory { .. } => MergeFailure::NotEnoughMemory,
            DecodeError::Overflow { .. } => MergeFailure::TooLarge,
            _ if !self.file_system.file_exists(Path::new(path)) => MergeFailure::PhotoMissing,
            _ => MergeFailure::Decode(error.to_string()),
        }
    }

    /// The whole file: from RAM when it is there, else read once and counted in `read`.
    fn bytes(&self, photo: &MergePhoto, read: &mut u64) -> Result<SourceBytes, MergeFailure> {
        self.unchanged(photo)?;
        let bytes = match (self.cached)(&photo.path) {
            Some(bytes) => bytes,
            None => {
                let bytes = read_source(&*self.file_system, &photo.path).map_err(|error| {
                    if error.kind() == std::io::ErrorKind::NotFound {
                        MergeFailure::PhotoMissing
                    } else {
                        MergeFailure::Decode(error.to_string())
                    }
                })?;
                *read = read.saturating_add(bytes.len() as u64);
                bytes
            }
        };
        if bytes.len() as u64 != photo.stat.length {
            return Err(MergeFailure::Changed);
        }
        Ok(bytes)
    }

    /// The turned size of every photo from its header, which must be one, and what each costs apart from its frame.
    fn survey(
        &self,
        photos: &[MergePhoto],
        cancel: &CancelToken,
    ) -> Result<((u32, u32), Vec<MergeSource>), MergeFailure> {
        let mut common = None;
        let mut sources = Vec::with_capacity(photos.len());
        for photo in photos {
            check(cancel)?;
            self.unchanged(photo)?;
            let info = self
                .decoder
                .read_info(&photo.path)
                .map_err(|error| self.decode_failure(&photo.path, &error))?;
            let (width, height) = turned((info.width(), info.height()), photo.turns);
            let size = match (u32::try_from(width), u32::try_from(height)) {
                (Ok(width), Ok(height)) if width > 0 && height > 0 => (width, height),
                _ => return Err(MergeFailure::Decode("the photo has no size".to_owned())),
            };
            if *common.get_or_insert(size) != size {
                return Err(MergeFailure::SizesDiffer);
            }
            // The file is in RAM only while it is decoded, and one photo is decoded at a time.
            let full = if is_raw_path(&photo.path) && (self.is_full_raw)(&photo.path) {
                (u64::from(size.0) * u64::from(size.1)).saturating_mul(FULL_RAW_BYTES_PER_PIXEL)
            } else {
                0
            };
            sources.push(MergeSource {
                held_bytes: 0,
                full_decode_bytes: full.saturating_add(photo.stat.length),
            });
        }
        let size = common.ok_or(MergeFailure::TooFewPhotos)?;
        Ok((size, sources))
    }

    /// Decodes one photo, within `limit` (turned) when the plan reduces, and turns it.
    fn frame(
        &self,
        photo: &MergePhoto,
        limit: Option<(i32, i32)>,
        skip_full_raw: bool,
        read: &mut u64,
        cancel: &CancelToken,
    ) -> Result<Frame, MergeFailure> {
        let path = photo.path.as_str();
        self.unchanged(photo)?;
        // The box is applied before the stored quarter turn.
        let decode_box = limit.map_or(DecodeBox::UNBOUNDED, |limit| {
            let (width, height) = turned(limit, photo.turns);
            DecodeBox::new(width, height)
        });
        let raw = is_raw_path(path);
        let mut exif = None;
        let mut without_full_decode = false;
        let image: Result<PreviewImage, MergeFailure> = if raw {
            let full = if skip_full_raw {
                None
            } else {
                (self.full_raw)(path, cancel)
            };
            match full {
                Some(image) => image.map_err(|failure| match failure {
                    ExportFailure::Canceled => MergeFailure::Canceled,
                    ExportFailure::PhotoMissing => MergeFailure::PhotoMissing,
                    ExportFailure::Decode(message) if self.file_system.file_exists(Path::new(path)) => {
                        MergeFailure::Decode(message)
                    }
                    _ => MergeFailure::PhotoMissing,
                }),
                None => {
                    without_full_decode = true;
                    decode_upright(&*self.decoder, path, None, decode_box, cancel)
                        .map_err(|error| self.decode_failure(path, &error))
                }
            }
        } else {
            let bytes = self.bytes(photo, read)?;
            exif = Some(ExportExif::of(&bytes).without_shot_values());
            decode_upright(&*self.decoder, path, Some(bytes), decode_box, cancel)
                .map_err(|error| self.decode_failure(path, &error))
        };
        // A cancel wins over whatever the decode ended with.
        check(cancel)?;
        let image = image?;
        if image.is_degraded_fallback() {
            return Err(MergeFailure::ReducedOnly);
        }
        if raw {
            let counted = image.source_bytes_read().and_then(|bytes| u64::try_from(bytes).ok());
            *read = read.saturating_add(counted.unwrap_or(photo.stat.length));
        }
        let PlatformImage::Pixels(decoded) = image.platform_image() else {
            return Err(MergeFailure::Decode("the decoded image has no pixels".to_owned()));
        };
        let mut pixels = Arc::clone(decoded);
        let original = (image.original_width(), image.original_height());
        // `downscaled` cannot tell a planned reduction from the preview of a RAW: the sizes of a full decode can.
        let preview_only = raw && (without_full_decode || pixels.width() < original.0 || pixels.height() < original.1);
        let exposure = exposure_of(image.exif());
        drop(image);
        // A full RAW decode ignores the box.
        let (width, height) = (pixels.width(), pixels.height());
        let (fit_width, fit_height) = decode_box.fit(width, height);
        if (fit_width, fit_height) != (width, height) {
            pixels = Arc::new(resize(&pixels, fit_width, fit_height).map_err(scale_failure)?);
        }
        if photo.turns.rem_euclid(4) != 0 {
            let look = Look {
                geometry: Geometry {
                    turns: photo.turns,
                    straighten: 0,
                },
                ..Look::default()
            };
            pixels = render_look_owned(pixels, &look, RenderScale::FULL, cancel).map_err(|error| match error {
                LookError::Canceled => MergeFailure::Canceled,
                LookError::Pixels(error) => pixel_failure(error),
            })?;
        }
        Ok(Frame {
            pixels,
            exif,
            exposure,
            original: turned(original, photo.turns),
            preview_only,
        })
    }

    /// Aligns the frames to the reference and blends them.
    fn blend(
        frames: &[Frame],
        photos: &[MergePhoto],
        reference: usize,
        request: &MergeRequest,
        cancel: &CancelToken,
        stage: &dyn Fn(MergeStage),
    ) -> Result<Fusion, MergeFailure> {
        let first = &frames[reference].pixels;
        // The fusion takes the reference first.
        let order: Vec<usize> = std::iter::once(reference)
            .chain((0..frames.len()).filter(|&index| index != reference))
            .collect();
        let mut fuse_frames: Vec<FuseFrame<'_>> = order
            .iter()
            .map(|&index| FuseFrame {
                pixels: &frames[index].pixels,
                homography: Homography::IDENTITY,
            })
            .collect();
        if request.options.align {
            stage(MergeStage::Aligning);
            check(cancel)?;
            let features = analyse(first).map_err(|error| align_failure(error, &photos[reference].path))?;
            for (frame, &index) in fuse_frames.iter_mut().zip(&order).skip(1) {
                check(cancel)?;
                let path = &photos[index].path;
                let moving = analyse(frame.pixels).map_err(|error| align_failure(error, path))?;
                frame.homography = align(first, &features, frame.pixels, &moving)
                    .map_err(|error| align_failure(error, path))?
                    .homography;
            }
        }
        check(cancel)?;
        let cores = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
        let options = FuseOptions {
            threads: cores.saturating_sub(2).max(1),
            deghost: request.options.reduce_moving,
            ..FuseOptions::default()
        };
        let result = fuse(&fuse_frames, &options, cancel, &mut |done, total| {
            stage(MergeStage::Blending { done, total });
        });
        result.map_err(|error| match error {
            FuseError::Canceled => MergeFailure::Canceled,
            FuseError::OutOfMemory => MergeFailure::NotEnoughMemory,
            FuseError::TooFewFrames => MergeFailure::TooFewPhotos,
            FuseError::Pixels(error) => pixel_failure(error),
            FuseError::NoOverlap => {
                // The photo that alone covers nothing of the reference; else only all together do not.
                let width = usize::try_from(first.width()).unwrap_or(0);
                let height = usize::try_from(first.height()).unwrap_or(0);
                let alone = fuse_frames.iter().zip(&order).skip(1).find(|(frame, _)| {
                    let shape = (
                        frame.homography,
                        usize::try_from(frame.pixels.width()).unwrap_or(0),
                        usize::try_from(frame.pixels.height()).unwrap_or(0),
                    );
                    covered_area(width, height, &[shape]).is_err()
                });
                let index = alone.map(|(_, &index)| index).or_else(|| order.last().copied());
                MergeFailure::NoOverlap {
                    name: index.map_or_else(String::new, |index| file_name(&photos[index].path)),
                }
            }
        })
    }
}

impl Merger for WicMerger {
    fn merge(
        &self,
        request: &MergeRequest,
        cancel: &CancelToken,
        stage: &dyn Fn(MergeStage),
    ) -> Result<Merged, MergeFailure> {
        let photos = request.photos.as_slice();
        check(cancel)?;
        if photos.len() < MIN_MERGE_PHOTOS {
            return Err(MergeFailure::TooFewPhotos);
        }
        if photos.len() > MAX_MERGE_PHOTOS {
            return Err(MergeFailure::TooLarge);
        }
        let total = photos.len();
        stage(MergeStage::Reading { done: 0, total });
        let ((width, height), sources) = self.survey(photos, cancel)?;
        // Held until the blend is over, whatever its end.
        let _trimmed = (self.trim)();
        let plan_for = |sources: &[MergeSource]| {
            plan_scale(
                &PlanRequest {
                    width,
                    height,
                    sources,
                    output: request.options.size,
                },
                &*self.memory,
            )
        };
        // A full RAW decode costs the same at every output size, so it can leave room for a small result only, or none.
        let previews: Vec<MergeSource> = sources
            .iter()
            .zip(photos)
            .map(|(source, photo)| MergeSource {
                full_decode_bytes: photo.stat.length,
                ..*source
            })
            .collect();
        let planned = plan_for(&sources);
        let from_previews = plan_for(&previews);
        let skip_full_raw = previews != sources
            && match (&planned, &from_previews) {
                (Ok(full), Ok(preview)) => full.width.saturating_mul(FULL_RAW_WIDTH_FACTOR) < preview.width,
                (Err(error), _) => *error == MergePlanError::NotEnoughMemory,
                (Ok(_), Err(_)) => false,
            };
        let planned = if skip_full_raw { from_previews } else { planned };
        let plan = planned.map_err(|error| match error {
            MergePlanError::TooFewPhotos => MergeFailure::TooFewPhotos,
            MergePlanError::EmptySize => MergeFailure::Decode(error.to_string()),
            MergePlanError::NotEnoughMemory => MergeFailure::NotEnoughMemory,
        })?;
        let reduced = plan.width < width;
        let limit = if reduced {
            let side = |side: u32| i32::try_from(side).map_err(|_| MergeFailure::TooLarge);
            Some((side(plan.width)?, side(plan.height)?))
        } else {
            None
        };

        let mut read = 0_u64;
        let mut frames: Vec<Frame> = Vec::with_capacity(total);
        for (done, photo) in photos.iter().enumerate() {
            check(cancel)?;
            stage(MergeStage::Reading { done, total });
            let frame = self.frame(photo, limit, skip_full_raw, &mut read, cancel)?;
            if frames.first().is_some_and(|first| first.original != frame.original) {
                return Err(MergeFailure::SizesDiffer);
            }
            frames.push(frame);
        }
        let reference = reference_index(&frames);
        let photo = &photos[reference];
        let exif = match frames[reference].exif.take() {
            Some(exif) => exif,
            None => ExportExif::of(&self.bytes(photo, &mut read)?).without_shot_values(),
        };
        let preview_only = frames.iter().any(|frame| frame.preview_only);

        let fusion = Self::blend(&frames, photos, reference, request, cancel, stage)?;
        // Only the result is needed from here on.
        drop(frames);
        check(cancel)?;
        let output = fusion.pixels;
        let jpeg = (self.encoder)(&output, request.options.quality, &exif).map_err(write_failure)?;
        let (width, height) = (output.width(), output.height());
        drop(output);
        check(cancel)?;

        stage(MergeStage::Writing);
        let source = Path::new(&photo.path);
        let folder = merged_folder(source).ok_or_else(|| write_failure(ExportError::SourcePath))?;
        let path = publish_new_file(
            &*self.file_system,
            &folder,
            &|attempt| merged_file_name(source, MergeKind::Blend, attempt),
            &jpeg,
            cancel,
        )
        .map_err(write_failure)?;
        Ok(Merged {
            path,
            width,
            height,
            bytes: i64::try_from(jpeg.len()).unwrap_or(i64::MAX),
            reduced,
            preview_only,
            source_bytes_read: read,
        })
    }
}
