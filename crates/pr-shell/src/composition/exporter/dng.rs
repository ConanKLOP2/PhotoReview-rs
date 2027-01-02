//! Rust-only, no C# counterpart: the export of a RAW as a linear DNG.
//!
//! The samples are the demosaiced sensor data as decoded, with the noise reduction picture mixed in. Exposure and white
//! balance of the sensor development are values of the file, quarter turns its orientation, and a crop its default crop
//! unless the picture is also straightened or corrected for perspective. The rest of the edit is only in the preview;
//! [`Exported::notes`] names it. XMP holds the texts only. A camera profile is among what is left out: the samples
//! are sRGB.

use std::sync::Arc;

use pr_app::coordinators::export::{
    ExportFailure, ExportNote, ExportRequest, ExportStage, Exported, Sharpening, fit_longest_side,
};
use pr_core::catalog::types::is_raw_path;
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::ExportOptions;
use pr_core::sync::CancelToken;
use pr_imaging::develop::raw_base::{make_base, sensor_gains};
use pr_imaging::develop::{CropRect, Geometry, Look, Perspective, RawRecipe, RenderScale};
use pr_platform_win::wic::export::ExportContent;
use pr_platform_win::wic::export_dng::{DngContent, DngSpec};
use pr_platform_win::wic::export_exif::ExportExif;

use super::{
    WicJpegExporter, check, export_failure, look_of, matched, process_failure, render_failure, sensor_profile,
};

/// The name readers know the colours of the samples by. Not that of the camera: the samples are no longer its own.
const CAMERA_MODEL: &str = "PhotoReviewRs linear sRGB";

const PREVIEW_QUALITY: i32 = 90;

/// `AsShotNeutral` and `BaselineExposure` of sensor data decoded with `scale` and developed by `raw`: a reader divides
/// each channel by its neutral and then adds the stops, which gives the gains of the development.
fn values_of(scale: f32, raw: &RawRecipe) -> ([f64; 3], f64) {
    let gains = sensor_gains(raw);
    let least = gains.rgb.into_iter().fold(f64::INFINITY, f64::min);
    let neutral = gains.rgb.map(|gain| least / gain);
    let stops = f64::from(scale).log2() + gains.exposure.log2() + least.log2();
    (neutral, stops)
}

/// The EXIF orientation of `turns` quarter turns clockwise.
fn orientation(turns: i32) -> u16 {
    match turns.rem_euclid(4) {
        1 => 6,
        2 => 3,
        3 => 8,
        _ => 1,
    }
}

/// Straightened or corrected for perspective, which the samples of a DNG cannot be.
fn bent(geometry: Geometry) -> bool {
    let geometry = geometry.clamped();
    geometry.straighten != 0 || geometry.perspective != Perspective::default()
}

/// What `look` and `options` hold that the DNG of a `full` (width, height) picture, shown as `kept` of it, does not.
fn left_out(look: &Look, options: &ExportOptions, full: (i32, i32), kept: CropRect) -> Vec<ExportNote> {
    let tone = &look.tone;
    let develop = &look.develop;
    let detail = develop.detail;
    let bent = bent(look.geometry);
    let cropped = look
        .crop
        .is_some_and(|crop| !crop.rect(full.0, full.1).is_full(full.0, full.1));
    [
        (
            ExportNote::Tone,
            tone.exposure != 0
                || tone.contrast != 0
                || [develop.highlights, develop.shadows, develop.whites, develop.blacks] != [0; 4]
                || develop.curve != [0; 3]
                || develop.curves.is_some()
                || look.raw.recovery > 0,
        ),
        (
            ExportNote::Colour,
            tone.temperature != 0
                || tone.tint != 0
                || develop.vibrance != 0
                || develop.saturation != 0
                || !develop.mix.is_neutral()
                || develop.grading.changes_pixels()
                || develop.calibration != Default::default(),
        ),
        (
            ExportNote::Detail,
            detail.sharpen > 0
                || detail.noise_luminance > 0
                || detail.noise_color > 0
                || !develop.presence.is_neutral(),
        ),
        (
            ExportNote::Masks,
            look.locals.as_ref().is_some_and(|locals| {
                locals
                    .masks
                    .iter()
                    .any(|mask| mask.on && mask.tone != Default::default())
            }),
        ),
        (ExportNote::Spots, !look.spots().is_empty()),
        (ExportNote::Removal, look.removals().iter().any(|removal| removal.on)),
        (ExportNote::Geometry, bent),
        (ExportNote::CameraProfile, look.raw.camera_profile.is_some()),
        (
            ExportNote::Lens,
            look.lens != Default::default() || look.raw.profile > 0,
        ),
        (ExportNote::Vignette, develop.vignette.amount != 0),
        (ExportNote::Grain, develop.grain.amount > 0),
        (ExportNote::Crop, bent && cropped),
        (
            ExportNote::Size,
            fit_longest_side(kept.width, kept.height, options.longest_side).is_some(),
        ),
        (ExportNote::Watermark, options.watermark.is_some()),
        (ExportNote::Sharpening, options.sharpening != Sharpening::None),
    ]
    .into_iter()
    .filter_map(|(note, left)| left.then_some(note))
    .collect()
}

impl WicJpegExporter {
    /// See the module documentation. The preview is the full-size render of the look without its quarter turns, which
    /// the orientation of the file gives it.
    pub(super) fn export_dng(
        &self,
        request: &ExportRequest,
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        let path = request.source.as_str();
        let look = &request.edit;
        if !is_raw_path(path) {
            return Err(ExportFailure::NeedsRaw);
        }
        stage(ExportStage::Reading);
        check(cancel)?;
        let sidecar = self.sidecar_of(path)?;
        let (linear, decode, image, _) = self.decode_sensor(path, look.noise, false, cancel)?;
        let matched = matched(linear, &decode, &image, look);
        let look = &matched;
        let profile = sensor_profile(linear, &decode, &image, &look.raw)?;
        // Without sensor development `look.raw` is neutral.
        let base = make_base(&image, &look.raw, i64::MAX).map_err(process_failure)?;
        check(cancel)?;
        let source = self.bytes_of(path, request.version.is_some())?;
        Self::check_picture(&source, std::slice::from_ref(request))?;
        let options = &request.options;
        let exif = self.exif_of(path, &sidecar, &source, options.keywords_rating, options.keep_location)?;
        let lens = self.lens_of(path, &source, look.asks_database());
        drop(source);

        let mut unturned = look.clone();
        unturned.geometry.turns = 0;
        let shown = look_of(&unturned, profile.as_ref(), lens.as_ref())?;
        let rendered = self
            .render(&shown, Arc::new(base), RenderScale::FULL, cancel, stage)
            .map_err(render_failure)?;
        check(cancel)?;
        let (preview_width, preview_height) = (rendered.width(), rendered.height());
        let options = ExportOptions {
            format: ExportFormat::Jpeg,
            quality: PREVIEW_QUALITY,
            longest_side: None,
            watermark: None,
            upscale: None,
            target: Default::default(),
            sharpening: Sharpening::None,
            keywords_rating: false,
            keep_location: false,
        };
        // The texts and camera tags are those of the DNG itself.
        let encoded = (self.encoder)(rendered, &options, &ExportExif::of(&[]), cancel).map_err(export_failure)?;
        let mut preview_jpeg = Vec::new();
        encoded.write_to(&mut preview_jpeg).map_err(process_failure)?;
        drop(encoded);
        check(cancel)?;

        let (width, height) = (image.width, image.height);
        let turns = look.geometry.clamped().turns;
        let full = CropRect {
            x: 0,
            y: 0,
            width,
            height,
        };
        let kept = look
            .crop
            .filter(|_| !bent(look.geometry))
            .map_or(full, |crop| crop.rect(width, height));
        let unsigned = |value: i32| u32::try_from(value).map_err(process_failure);
        let crop = if kept.is_full(width, height) {
            None
        } else {
            Some((
                unsigned(kept.x)?,
                unsigned(kept.y)?,
                unsigned(kept.width)?,
                unsigned(kept.height)?,
            ))
        };
        let notes = left_out(look, &request.options, (width, height), kept);
        let (neutral, baseline_exposure) = values_of(image.scale, &look.raw);
        let content = DngContent::new(DngSpec {
            width: unsigned(width)?,
            height: unsigned(height)?,
            samples: image.rgb,
            neutral,
            baseline_exposure,
            crop,
            orientation: orientation(turns),
            preview_jpeg,
            preview_width: unsigned(preview_width)?,
            preview_height: unsigned(preview_height)?,
            exif: &exif,
            xmp: None,
            camera_model: CAMERA_MODEL.to_owned(),
        })
        .map_err(export_failure)?;
        check(cancel)?;

        let (width, height) = if turns % 2 == 0 {
            (kept.width, kept.height)
        } else {
            (kept.height, kept.width)
        };
        Ok(Exported {
            path: self.publish(request, &exif, &content, cancel, stage)?,
            width,
            height,
            bytes: i64::try_from(content.byte_len()).unwrap_or(i64::MAX),
            preview_only: false,
            levels16: None,
            notes,
        })
    }
}
