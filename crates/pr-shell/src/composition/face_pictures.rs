//! Rust-only, no C# counterpart: the pictures faces are searched in. Upright, without edits, the long side at most
//! `PICTURE_SIDE`: from the preview cache when it holds enough pixels, else decoded as the pictures of the photo
//! analysis are, a RAW from its embedded preview. A file that is only in the cloud is left there. Nothing is logged.

use std::path::Path;
use std::sync::Arc;

use pr_ai::faces::PICTURE_SIDE;
use pr_app::coordinators::export::{ExportEdit, ExportFailure, fit_longest_side};
use pr_app::coordinators::faces::{FacePictureError, FacePictures};
use pr_core::model::enums::DecoderBackend;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{PlatformImage, SourceBytes};
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::service::{PreviewImage, PreviewImageService};
use pr_turbojpeg::decoder::FineScaler;

use super::cloud_files::cloud_only;
use super::exporter::WicJpegExporter;
use super::registry::{RegistryError, SharedServices};

/// See the module documentation.
pub struct ShellFacePictures {
    previews: Arc<PreviewImageService>,
    /// Without the full decode of a RAW.
    exporter: WicJpegExporter,
    scaler: Arc<dyn FineScaler>,
}

impl std::fmt::Debug for ShellFacePictures {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ShellFacePictures").finish_non_exhaustive()
    }
}

impl ShellFacePictures {
    /// Resolving it builds the preview service: call it only after the settings are loaded.
    pub fn new(services: &SharedServices) -> Result<Self, RegistryError> {
        let decoder = services.decoder_factory()?.create(DecoderBackend::WicDirect);
        let source_bytes = services.source_bytes_policy()?.cache().cloned();
        let cached =
            Box::new(move |photo: &str| -> Option<SourceBytes> { source_bytes.as_ref()?.peek_file(Path::new(photo)) });
        Ok(Self {
            previews: services.preview_service()?,
            exporter: WicJpegExporter::new(
                services.file_system(),
                decoder,
                Box::new(|_: &str, _: &CancelToken| None),
                cached,
            ),
            scaler: services.decoder_deps().fine_scaler,
        })
    }

    /// The cached preview at the size faces are searched in; `None` when it holds fewer pixels than that and than
    /// the photo.
    fn picture_from_preview(&self, image: &PreviewImage, side: i32) -> Option<Arc<PixelBuffer>> {
        let PlatformImage::Pixels(pixels) = image.platform_image() else {
            return None;
        };
        if image.is_degraded_fallback() || (image.downscaled() && pixels.width().max(pixels.height()) < side) {
            return None;
        }
        match fit_longest_side(pixels.width(), pixels.height(), Some(side)) {
            Some((width, height)) => self.scaler.resize(pixels, width, height).ok().map(Arc::new),
            None => Some(Arc::clone(pixels)),
        }
    }
}

impl FacePictures for ShellFacePictures {
    fn load(&self, path: &str, cancel: &CancelToken) -> Result<Arc<PixelBuffer>, FacePictureError> {
        if cancel.is_canceled() {
            return Err(FacePictureError::Canceled);
        }
        if cloud_only(Path::new(path)) {
            return Err(FacePictureError::CloudOnly);
        }
        let side = i32::try_from(PICTURE_SIDE).map_err(|_| FacePictureError::Unreadable)?;
        // A peek: the scan must not change what the review keeps in the cache.
        if let Some(pixels) = self
            .previews
            .peek_cached_preview_path(path)
            .and_then(|image| self.picture_from_preview(&image, side))
        {
            return Ok(pixels);
        }
        self.exporter
            .render_reduced(path, &ExportEdit::default(), side, cancel)
            .map(|render| render.pixels)
            .map_err(|failure| match failure {
                ExportFailure::Canceled => FacePictureError::Canceled,
                _ => FacePictureError::Unreadable,
            })
    }
}
