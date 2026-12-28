//! Rust-only, no C# counterpart: the merge of a RAW bracket to a linear DNG.
//!
//! The exposures are read from the headers first, so that a bracket without them costs no decode. Then one frame at a
//! time is decoded from its sensor data (clipped highlights, fixed white level), the middle exposure first, aligned on a
//! small 8-bit picture of it and added to [`Radiance`]. A full decode and the accumulator are all that is held at once;
//! when that does not fit, the frames are reduced by a whole factor. The result is written as a DNG whose
//! `BaselineExposure` carries the range above the reference, with a tone mapped preview.

use std::path::Path;

use pr_app::coordinators::merge::{
    MAX_MERGE_PHOTOS, MIN_MERGE_PHOTOS, MergeFailure, MergePhoto, MergeRequest, MergeStage, Merged, Merger, exposure_of,
};
use pr_core::abstractions::SourceReadPriority;
use pr_core::catalog::types::is_raw_path;
use pr_core::edit::export_name::{MergeKind, merged_file_name, merged_folder};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{DecodeBox, DecodeRequest};
use pr_imaging::decoder_traits::DecodeError;
use pr_imaging::develop::raw_base::{RAW_RECOVERY_LIMIT, RawBaseError, make_base, reduce_linear};
use pr_imaging::develop::render::{LookError, render_look_owned};
use pr_imaging::develop::{Geometry, Look, RawRecipe, RenderScale};
use pr_imaging::memory_headroom::MemoryInfoSource;
use pr_imaging::merge::align::{Homography, align};
use pr_imaging::merge::features::{FrameFeatures, analyse};
use pr_imaging::merge::plan::MIN_OUTPUT_LONG_EDGE;
use pr_imaging::merge::radiance::{Radiance, RadianceError, RadianceOptions, estimate_bytes};
use pr_imaging::merge::warp::CoveredArea;
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::raw_linear::{HighlightMode, LinearImage, LinearOptions, LinearRawDecoder};
use pr_libraw::decoder::NOT_ENOUGH_MEMORY_MESSAGE;
use pr_platform_win::wic::export::{ExportContent, ExportError, publish_new_file};
use pr_platform_win::wic::export_dng::{DngContent, DngSpec};
use pr_platform_win::wic::export_exif::ExportExif;
use std::num::NonZeroUsize;
use std::sync::Arc;

use super::{WicMerger, align_failure, check, pixel_failure, turned, write_failure};

const GIB: u64 = 1024 * 1024 * 1024;

/// The most an HDR merge plans to use.
const MAX_BUDGET_BYTES: u64 = 6 * GIB;
/// The budget when the memory of the machine cannot be read.
const UNKNOWN_MEMORY_BUDGET_BYTES: u64 = GIB;
/// Estimated peak of one full 16-bit decode per pixel: sensor data, the working image and the result.
const DECODE_BYTES_PER_PIXEL: u64 = 16;
/// The reference luma that "reduce moving things" keeps, per pixel.
const LUMA_BYTES_PER_PIXEL: u64 = 4;
/// The largest 8-bit picture the frames are aligned on.
const ALIGN_MAX_PIXELS: i64 = 4_000_000;
const PREVIEW_QUALITY: i32 = 90;
/// The name readers know the colours of the samples by, as the DNG export writes it.
const CAMERA_MODEL: &str = "PhotoReviewRs linear sRGB";

/// What the frames are aligned to: the small picture of the reference.
struct Reference {
    base: Arc<PixelBuffer>,
    features: FrameFeatures,
}

fn radiance_failure(error: RadianceError) -> MergeFailure {
    match error {
        RadianceError::Canceled => MergeFailure::Canceled,
        RadianceError::OutOfMemory => MergeFailure::NotEnoughMemory,
        RadianceError::FrameCount => MergeFailure::TooFewPhotos,
        RadianceError::InvalidInput => MergeFailure::Decode(error.to_string()),
    }
}

fn base_failure(error: RawBaseError) -> MergeFailure {
    match error {
        RawBaseError::Pixels(error) => pixel_failure(error),
        RawBaseError::InvalidImage | RawBaseError::Camera(_) | RawBaseError::Profile(_) => {
            MergeFailure::Decode(error.to_string())
        }
    }
}

/// Half of the free memory, at most [`MAX_BUDGET_BYTES`].
fn budget(memory: &dyn MemoryInfoSource) -> u64 {
    memory
        .read()
        .available_bytes()
        .map_or(UNKNOWN_MEMORY_BUDGET_BYTES, |available| {
            (u64::try_from(available).unwrap_or(0) / 2).min(MAX_BUDGET_BYTES)
        })
}

/// The smallest whole factor by which frames of `width` x `height` are reduced so that one full decode and the
/// accumulator fit `budget`; `None` when no result of at least [`MIN_OUTPUT_LONG_EDGE`] (or the full size) does.
fn reduction(width: usize, height: usize, file_bytes: u64, budget: u64, reduce_moving: bool) -> Option<usize> {
    let decode = (width as u64)
        .saturating_mul(height as u64)
        .saturating_mul(DECODE_BYTES_PER_PIXEL)
        .saturating_add(file_bytes);
    let long_edge = width.max(height);
    let shortest = long_edge.min(MIN_OUTPUT_LONG_EDGE as usize);
    for factor in 1..=long_edge {
        let (across, down) = (width.div_ceil(factor), height.div_ceil(factor));
        if across.max(down) < shortest {
            break;
        }
        let area = CoveredArea {
            x: 0,
            y: 0,
            width: across,
            height: down,
        };
        let luma = if reduce_moving {
            (across as u64)
                .saturating_mul(down as u64)
                .saturating_mul(LUMA_BYTES_PER_PIXEL)
        } else {
            0
        };
        if decode.saturating_add(estimate_bytes(area)).saturating_add(luma) <= budget {
            return Some(factor);
        }
    }
    None
}

/// The homography of a picture `factor` times larger than the one `small` was found on, whose pixels are the means of
/// blocks of `factor` x `factor` pixels.
fn lifted(small: Homography, factor: f64) -> Homography {
    let [a, b, c, d, e, f, g, h, i] = small.elements();
    // The middle of the first block in the large picture.
    let shift = (factor - 1.0) / 2.0;
    // `small` after the way down.
    let row = |x: f64, y: f64, z: f64| [x / factor, y / factor, z - (x + y) * shift / factor];
    let (top, middle, bottom) = (row(a, b, c), row(d, e, f), row(g, h, i));
    // Then the way up.
    let up = |from: [f64; 3], column: usize| factor * from[column] + shift * bottom[column];
    Homography::new([
        up(top, 0),
        up(top, 1),
        up(top, 2),
        up(middle, 0),
        up(middle, 1),
        up(middle, 2),
        bottom[0],
        bottom[1],
        bottom[2],
    ])
}

/// The neutral 8-bit picture of `image`, turned as it is shown, and how many pixels of `image` one of its pixels is
/// wide.
fn align_base(image: &LinearImage, turns: i32, cancel: &CancelToken) -> Result<(Arc<PixelBuffer>, f64), MergeFailure> {
    let base = make_base(image, &RawRecipe::default(), ALIGN_MAX_PIXELS).map_err(base_failure)?;
    let factor = (f64::from(image.width) / f64::from(base.width().max(1)))
        .round()
        .max(1.0);
    let mut base = Arc::new(base);
    if turns != 0 {
        let look = Look {
            geometry: Geometry {
                turns,
                ..Geometry::default()
            },
            ..Look::default()
        };
        base = render_look_owned(base, &look, RenderScale::FULL, cancel).map_err(|error| match error {
            LookError::Canceled => MergeFailure::Canceled,
            LookError::Pixels(error) => pixel_failure(error),
        })?;
    }
    Ok((base, factor))
}

impl WicMerger {
    /// The exposure of every photo, in the order of `photos`.
    fn lights(&self, photos: &[MergePhoto], cancel: &CancelToken) -> Result<Vec<f64>, MergeFailure> {
        photos
            .iter()
            .map(|photo| {
                check(cancel)?;
                self.unchanged(photo)?;
                exposure_of(self.raw_exif(&photo.path).as_ref()).ok_or(MergeFailure::ExposureUnknown)
            })
            .collect()
    }

    /// One frame from its sensor data.
    fn sensor_frame(
        &self,
        linear: &dyn LinearRawDecoder,
        photo: &MergePhoto,
        request: DecodeRequest,
        cancel: &CancelToken,
    ) -> Result<LinearImage, MergeFailure> {
        let options = LinearOptions {
            highlight: HighlightMode::Clip,
            fixed_white: true,
        };
        let decoded = linear.decode_linear_with(&request, options, cancel);
        // A cancel wins over whatever the decode ended with.
        check(cancel)?;
        decoded.map_err(|error| match error.kind() {
            DecodeError::NotSupported { .. } => MergeFailure::NoSensorDecoder,
            // LibRaw reports a refused or failed allocation this way, as the C# app did.
            DecodeError::InvalidOperation { message } if message == NOT_ENOUGH_MEMORY_MESSAGE => {
                MergeFailure::NotEnoughMemory
            }
            _ => self.decode_failure(&photo.path, &error),
        })
    }

    pub(super) fn hdr(
        &self,
        request: &MergeRequest,
        cancel: &CancelToken,
        stage: &dyn Fn(MergeStage),
    ) -> Result<Merged, MergeFailure> {
        let photos = request.photos.as_slice();
        let total = photos.len();
        if total < MIN_MERGE_PHOTOS {
            return Err(MergeFailure::TooFewPhotos);
        }
        if total > MAX_MERGE_PHOTOS {
            return Err(MergeFailure::TooLarge);
        }
        if !photos.iter().all(|photo| is_raw_path(&photo.path)) {
            return Err(MergeFailure::NeedsRawBracket);
        }
        let linear = self.linear.as_deref().ok_or(MergeFailure::NoSensorDecoder)?;
        stage(MergeStage::Reading { done: 0, total });
        let lights = self.lights(photos, cancel)?;
        // The middle exposure (the darker of two middle ones) first, then the others from dark to bright.
        let mut order: Vec<usize> = (0..total).collect();
        order.sort_by(|&a, &b| lights[a].total_cmp(&lights[b]));
        let reference = order.remove((total - 1) / 2);
        order.insert(0, reference);

        // Held until the merge is over, whatever its end.
        let _trimmed = (self.trim)();
        let budget = budget(&*self.memory);
        let file_bytes = photos.iter().map(|photo| photo.stat.length).max().unwrap_or(0);
        let cores = std::thread::available_parallelism().map_or(1, NonZeroUsize::get);
        let options = RadianceOptions {
            reduce_moving: request.options.reduce_moving,
            threads: cores.saturating_sub(2).max(1),
        };

        let mut read = 0_u64;
        let mut radiance: Option<Radiance> = None;
        let mut small: Option<Reference> = None;
        let mut exif = None;
        // The size the frames are shown at before they are reduced, the reduction, and the size after it.
        let mut full = (0, 0);
        let mut factor = 1;
        let mut size = (0, 0);
        for (done, &index) in order.iter().enumerate() {
            check(cancel)?;
            stage(MergeStage::Reading { done, total });
            let photo = &photos[index];
            let turns = photo.turns.rem_euclid(4);
            let bytes = self.bytes(photo, &mut read)?;
            if done == 0 {
                exif = Some(ExportExif::of(&bytes).without_shot_values());
            }
            let decode = DecodeRequest::with_box(&photo.path, DecodeBox::UNBOUNDED)
                .with_priority(SourceReadPriority::Viewer)
                .with_bytes(bytes);
            let mut image = self.sensor_frame(linear, photo, decode, cancel)?;
            let shown = turned((image.width, image.height), turns);
            if done == 0 {
                full = shown;
                let side = |side: i32| usize::try_from(side).map_err(|_| MergeFailure::TooLarge);
                let (width, height) = (side(image.width)?, side(image.height)?);
                factor = reduction(width, height, file_bytes, budget, options.reduce_moving)
                    .ok_or(MergeFailure::NotEnoughMemory)?;
            } else if shown != full {
                return Err(MergeFailure::SizesDiffer);
            }
            if factor > 1 {
                let across = i64::from(image.width.max(0)).unsigned_abs().div_ceil(factor as u64);
                let down = i64::from(image.height.max(0)).unsigned_abs().div_ceil(factor as u64);
                let most = i64::try_from(across.saturating_mul(down)).map_err(|_| MergeFailure::TooLarge)?;
                if let Some(reduced) = reduce_linear(&image, most).map_err(base_failure)? {
                    image = reduced;
                }
            }

            let mut homography = Homography::IDENTITY;
            if done == 0 {
                size = turned((image.width, image.height), turns);
                let side = |side: i32| usize::try_from(side).map_err(|_| MergeFailure::TooLarge);
                let area = CoveredArea {
                    x: 0,
                    y: 0,
                    width: side(size.0)?,
                    height: side(size.1)?,
                };
                radiance = Some(Radiance::new(area, lights[index], options).map_err(radiance_failure)?);
                if request.options.align {
                    let (base, _) = align_base(&image, turns, cancel)?;
                    let features = analyse(&base).map_err(|error| align_failure(error, &photo.path))?;
                    small = Some(Reference { base, features });
                }
            } else if let Some(first) = &small {
                stage(MergeStage::Aligning);
                check(cancel)?;
                let (base, grid) = align_base(&image, turns, cancel)?;
                let features = analyse(&base).map_err(|error| align_failure(error, &photo.path))?;
                let found = align(&first.base, &first.features, &base, &features)
                    .map_err(|error| align_failure(error, &photo.path))?;
                homography = lifted(found.homography, grid);
            }
            check(cancel)?;
            stage(MergeStage::Blending { done, total });
            // `turns` is 0 to 3.
            let quarter = u8::try_from(turns).unwrap_or(0);
            radiance
                .as_mut()
                .ok_or(MergeFailure::TooFewPhotos)?
                .add(&image, quarter, Some(homography), lights[index], cancel)
                .map_err(radiance_failure)?;
        }
        drop(small);
        check(cancel)?;
        let merged = radiance
            .ok_or(MergeFailure::TooFewPhotos)?
            .finish()
            .map_err(radiance_failure)?;
        check(cancel)?;

        stage(MergeStage::Writing);
        let linear_result = LinearImage {
            width: size.0,
            height: size.1,
            rgb: merged.rgb,
            scale: merged.max_log2.exp2(),
        };
        let tone = RawRecipe {
            source: 1,
            recovery: RAW_RECOVERY_LIMIT,
            ..RawRecipe::default()
        };
        let preview = make_base(&linear_result, &tone, i64::MAX).map_err(base_failure)?;
        let preview_jpeg = (self.encoder)(&preview, PREVIEW_QUALITY, &ExportExif::of(&[])).map_err(write_failure)?;
        drop(preview);
        check(cancel)?;
        let unsigned = |side: i32| u32::try_from(side).map_err(|_| MergeFailure::TooLarge);
        let (width, height) = size;
        let exif = exif.ok_or(MergeFailure::TooFewPhotos)?;
        let content = DngContent::new(DngSpec {
            width: unsigned(width)?,
            height: unsigned(height)?,
            samples: linear_result.rgb,
            // The camera white balance is in the samples already.
            neutral: [1.0; 3],
            baseline_exposure: f64::from(merged.max_log2),
            crop: None,
            // The quarter turns are in the samples already.
            orientation: 1,
            preview_jpeg,
            preview_width: unsigned(width)?,
            preview_height: unsigned(height)?,
            exif: &exif,
            xmp: None,
            camera_model: CAMERA_MODEL.to_owned(),
        })
        .map_err(write_failure)?;
        check(cancel)?;

        // Named after the first photo of the selection, not after the reference.
        let source = Path::new(&photos[0].path);
        let folder = merged_folder(source).ok_or_else(|| write_failure(ExportError::SourcePath))?;
        let path = publish_new_file(
            &*self.file_system,
            &folder,
            &|attempt| merged_file_name(source, MergeKind::Hdr, attempt),
            &content,
            cancel,
        )
        .map_err(write_failure)?;
        Ok(Merged {
            path,
            width,
            height,
            bytes: i64::try_from(content.byte_len()).unwrap_or(i64::MAX),
            reduced: factor > 1,
            preview_only: false,
            source_bytes_read: read,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_homography_of_block_means_moves_the_large_picture_by_blocks() {
        let shift = Homography::new([1.0, 0.0, 2.0, 0.0, 1.0, -1.0, 0.0, 0.0, 1.0]);
        let large = lifted(shift, 3.0);
        assert_eq!(large.map(10.0, 20.0), Some((16.0, 17.0)));

        // A quarter turn about the origin of the small picture: the centre of the first block stays.
        let turn = Homography::new([0.0, -1.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]);
        assert_eq!(lifted(turn, 3.0).map(1.0, 1.0), Some((1.0, 1.0)));
        assert_eq!(lifted(turn, 3.0).map(4.0, 1.0), Some((1.0, 4.0)));
    }

    #[test]
    fn frames_are_reduced_until_one_decode_and_the_accumulator_fit() {
        // 3200 x 100: 5_120_000 bytes of decode; the accumulator takes 9_600_000 bytes full and 2_400_000 at half.
        assert_eq!(reduction(3200, 100, 0, 14_720_000, false), Some(1));
        assert_eq!(reduction(3200, 100, 0, 14_719_999, false), Some(2));
        assert_eq!(reduction(3200, 100, 0, 7_520_000, false), Some(2));
        assert_eq!(reduction(3200, 100, 0, 7_519_999, false), None);
        assert_eq!(reduction(3200, 100, 1, 14_720_000, false), Some(2));
        assert_eq!(reduction(3200, 100, 0, 14_720_000, true), Some(2));
        // A small original is never reduced.
        assert_eq!(reduction(40, 30, 0, 1_000, false), None);
    }
}
