//! Rust-only, no C# counterpart: the export of a RAW developed from its sensor data as an HDR JPEG (gain map).
//!
//! The first picture is the one the JPEG export makes of the same request. The gain comes from the linear sensor data of
//! the same decode (with a camera profile: in the colours of the camera, weighted as if sRGB), goes through the geometry of the look only, and is cleared under the watermark. A photo with nothing
//! above white is written as that first picture alone, with [`ExportNote::NoHighlights`].

use std::sync::Arc;

use pr_app::coordinators::export::{ExportFailure, ExportNote, ExportRequest, ExportStage, Exported, Sharpening};
use pr_core::catalog::types::is_raw_path;
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_settings::ExportOptions;
use pr_core::sync::CancelToken;
use pr_imaging::develop::RenderScale;
use pr_imaging::develop::raw_base::sensor_gains;
use pr_imaging::hdr::gainmap::{DEFAULT_MAX_STOPS, GainError, GainMap, finish, scene_gain};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::watermark::{margin_pixels, origin};
use pr_platform_win::wic::export::ExportContent;
use pr_platform_win::wic::export_exif::ExportExif;
use pr_platform_win::wic::export_gainmap::GainMapContent;

use super::{
    WicJpegExporter, base_of, check, export_failure, look_of, matched, process_failure, reduced, render_failure,
    sensor_profile,
};

const GAIN_QUALITY: i32 = 90;

fn gain_failure(error: GainError) -> ExportFailure {
    match error {
        GainError::Canceled => ExportFailure::Canceled,
        other => ExportFailure::Process(other.to_string()),
    }
}

/// The bytes of `map` as a grey picture the JPEG encoder takes.
fn grey_picture(map: &GainMap) -> Result<PixelBuffer, ExportFailure> {
    let mut picture = PixelBuffer::allocate(map.width, map.height, PixelLayout::Bgr32).map_err(process_failure)?;
    let bytes = picture.bytes_mut().map_err(process_failure)?;
    for (pixel, &grey) in bytes.chunks_exact_mut(4).zip(&map.gray) {
        pixel.copy_from_slice(&[grey, grey, grey, u8::MAX]);
    }
    Ok(picture)
}

impl WicJpegExporter {
    /// The JPEG of `pixels` in memory.
    fn jpeg_of(
        &self,
        pixels: Arc<PixelBuffer>,
        options: &ExportOptions,
        exif: &ExportExif,
        cancel: &CancelToken,
    ) -> Result<Vec<u8>, ExportFailure> {
        let encoded = (self.encoder)(pixels, options, exif, cancel).map_err(export_failure)?;
        let mut bytes = Vec::new();
        encoded.write_to(&mut bytes).map_err(process_failure)?;
        check(cancel)?;
        Ok(bytes)
    }

    /// See the module documentation.
    pub(super) fn export_hdr(
        &self,
        request: &ExportRequest,
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        let path = request.source.as_str();
        let look = &request.edit;
        if !is_raw_path(path) || !look.raw.is_on() {
            return Err(ExportFailure::NeedsSensorDevelop);
        }
        if look.removals().iter().any(|removal| removal.on) {
            return Err(ExportFailure::HdrRemoval);
        }
        stage(ExportStage::Reading);
        check(cancel)?;
        let sidecar = self.sidecar_of(path)?;
        let camera_profile = self.camera_profile_of(look)?;
        let (linear, decode, image, tag) = self.decode_sensor(path, look.noise, camera_profile.is_some(), cancel)?;
        let matched = matched(linear, &decode, &image, look);
        let look = &matched;
        let profile = sensor_profile(linear, &decode, &image, &look.raw)?;
        // Both the gain plane (a sixteenth of the pixels) and the base are made while the sensor data is held, which is
        // then released: the peak is that of the JPEG export and the small plane.
        let tone_exposure = f64::from(look.tone.exposure) / 100.0;
        let plane =
            scene_gain(&image, &sensor_gains(&look.raw), tone_exposure, DEFAULT_MAX_STOPS).map_err(gain_failure)?;
        check(cancel)?;
        let base = base_of(&image, tag.as_ref(), &look.raw, camera_profile.as_ref())?;
        drop(image);
        check(cancel)?;
        let source = self.bytes_of(path, request.version.is_some())?;
        Self::check_picture(&source, std::slice::from_ref(request))?;
        let options = &request.options;
        let exif = self.exif_of(path, &sidecar, &source, options.keywords_rating, options.keep_location)?;
        let lens = self.lens_of(path, &source, look.asks_database());
        drop(source);

        let shown = look_of(look, profile.as_ref(), lens.as_ref())?;
        let rendered = self
            .render(&shown, Arc::new(base), RenderScale::FULL, cancel, stage)
            .map_err(render_failure)?;
        let mut output = reduced(rendered, request.options.longest_side)?;
        output = self.sharpened(output, request.options.sharpening)?;
        let mut overlay = None;
        if let Some(mark) = &request.options.watermark {
            output = self.watermarked(output, mark, &mut overlay)?;
        }
        check(cancel)?;
        let (width, height) = (output.width(), output.height());

        let mut plane = plane
            .shaped(&shown, cancel)
            .map_err(gain_failure)?
            .fitted_to(width, height);
        if let Some(overlay) = &overlay {
            let (mark, pixels) = (&overlay.mark, &overlay.pixels);
            let margin = margin_pixels(width, height, mark.margin);
            let at = origin(mark.anchor, (width, height), (pixels.width(), pixels.height()), margin);
            plane
                .clear_under(pixels, at, (width, height))
                .map_err(process_failure)?;
        }
        drop(overlay);
        let map = finish(&plane);
        drop(plane);
        check(cancel)?;

        let plain = ExportOptions {
            format: ExportFormat::Jpeg,
            ..request.options.clone()
        };
        let primary = self.jpeg_of(output, &plain, &exif, cancel)?;
        let mut notes = Vec::new();
        let content: Box<dyn ExportContent> = if map.max_log2 > 0.0 {
            let options = ExportOptions {
                format: ExportFormat::Jpeg,
                quality: GAIN_QUALITY,
                longest_side: None,
                watermark: None,
                upscale: None,
                target: Default::default(),
                sharpening: Sharpening::None,
                keywords_rating: false,
                keep_location: false,
            };
            let gain = self.jpeg_of(Arc::new(grey_picture(&map)?), &options, &ExportExif::of(&[]), cancel)?;
            Box::new(GainMapContent::new(&primary, &gain, map.max_log2).map_err(export_failure)?)
        } else {
            notes.push(ExportNote::NoHighlights);
            Box::new(primary)
        };
        check(cancel)?;

        Ok(Exported {
            path: self.publish(request, &exif, &*content, cancel, stage)?,
            width,
            height,
            bytes: i64::try_from(content.byte_len()).unwrap_or(i64::MAX),
            preview_only: false,
            levels16: None,
            notes,
        })
    }
}
