//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E6): the production [`JpegExporter`].
//!
//! Full-resolution pixels in sRGB (the `WicDirect` backend converts embedded profiles; a RAW goes through the full
//! decoder when that is switched on), then tone and crop (E2/E7a), then the longest side, then encode and publish (E6a).
//! The source photo is only read.

use std::io::Read;
use std::path::Path;
use std::sync::Arc;

use pr_app::coordinators::develop::CachedBytes;
use pr_app::coordinators::export::{
    ExportFailure, ExportRequest, ExportStage, Exported, JpegExporter, fit_longest_side,
};
use pr_core::abstractions::{FileSystem, SourceReadPriority};
use pr_core::catalog::types::is_raw_path;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{DecodeBox, DecodeRequest, PlatformImage, SourceBytes};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::render::{LookError, render_look_owned};
use pr_imaging::develop::{Look, RenderScale};
use pr_imaging::pixels::PixelBuffer;
use pr_imaging::service::{PreviewImage, PreviewImageService};
use pr_platform_win::wic::export::{ExportError, encode_export_jpeg, publish_export};
use pr_platform_win::wic::export_exif::ExportExif;
use pr_platform_win::wic::scaler::resize;

/// Buffer of the source read.
const READ_BUFFER: usize = 1024 * 1024;

/// The full decode of a RAW; `None` when the photo is to be decoded like any other (the switch is off).
pub type FullRawDecode = Box<dyn Fn(&str, &CancelToken) -> Option<Result<PreviewImage, ExportFailure>> + Send + Sync>;

/// Pixels, quality and what is kept of the source's EXIF to a complete JPEG.
pub type ExportEncoder = Box<dyn Fn(&PixelBuffer, i32, &ExportExif) -> Result<Vec<u8>, ExportError> + Send + Sync>;

/// The edit of the full-size picture; the picture itself when nothing changes. It owns the picture, so that it may paint
/// over one that nothing else holds. It takes the whole [`Look`], so that a new stage cannot be left out of the export.
/// The scale is that of the decoded picture; the token is that of the export.
pub type ExportRenderer = Box<
    dyn Fn(Arc<PixelBuffer>, &Look, RenderScale, &CancelToken) -> Result<Arc<PixelBuffer>, LookError> + Send + Sync,
>;

/// The full RAW decode of the preview service: one at a time, and only when the setting and LibRaw allow it.
pub fn full_raw_decode(previews: Arc<PreviewImageService>) -> FullRawDecode {
    Box::new(move |path: &str, cancel: &CancelToken| {
        if !previews.is_raw_full_decode_request(path) {
            return None;
        }
        Some(
            previews
                .get_current_cache_key(path)
                .map_err(|error| ExportFailure::Decode(error.to_string()))
                .and_then(|key| {
                    previews.decode_original(path, &key, cancel).wait().map_err(|error| {
                        if error.is_canceled() {
                            ExportFailure::Canceled
                        } else {
                            ExportFailure::Decode(error.to_string())
                        }
                    })
                }),
        )
    })
}

/// The whole file, read once. Shared with the merger.
pub(super) fn read_source(file_system: &dyn FileSystem, path: &str) -> std::io::Result<SourceBytes> {
    let mut stream = file_system.open_read_shared(Path::new(path), READ_BUFFER)?;
    let mut bytes = Vec::new();
    stream.read_to_end(&mut bytes)?;
    Ok(Arc::from(bytes))
}

/// The upright image within `decode_box`, decoded from `bytes` when they are given. Shared with the merger.
pub(super) fn decode_upright(
    decoder: &dyn ImageDecoder,
    path: &str,
    bytes: Option<SourceBytes>,
    decode_box: DecodeBox,
    cancel: &CancelToken,
) -> Result<PreviewImage, DecodeError> {
    let mut request = DecodeRequest::with_box(path, decode_box).with_priority(SourceReadPriority::Viewer);
    if let Some(bytes) = bytes {
        request = request.with_bytes(bytes);
    }
    match decoder.as_cancellable() {
        Some(cancellable) => cancellable.decode_cancellable(&request, cancel),
        None => decoder.decode(&request),
    }
}

/// See the module documentation.
pub struct WicJpegExporter {
    file_system: Arc<dyn FileSystem>,
    decoder: Arc<dyn ImageDecoder>,
    full_raw: FullRawDecode,
    cached: CachedBytes,
    renderer: ExportRenderer,
    encoder: ExportEncoder,
}

impl std::fmt::Debug for WicJpegExporter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WicJpegExporter").finish_non_exhaustive()
    }
}

fn check(cancel: &CancelToken) -> Result<(), ExportFailure> {
    if cancel.is_canceled() {
        Err(ExportFailure::Canceled)
    } else {
        Ok(())
    }
}

fn decode_failure(error: DecodeError) -> ExportFailure {
    match error {
        DecodeError::Canceled => ExportFailure::Canceled,
        DecodeError::FileNotFound { .. } | DecodeError::DirectoryNotFound { .. } => ExportFailure::PhotoMissing,
        other => ExportFailure::Decode(other.to_string()),
    }
}

fn export_failure(error: ExportError) -> ExportFailure {
    match error {
        ExportError::Canceled => ExportFailure::Canceled,
        ExportError::Encode(_) | ExportError::BadJpeg => ExportFailure::Process(error.to_string()),
        ExportError::SourcePath => ExportFailure::SourcePath,
        ExportError::NoFreeName => ExportFailure::NoFreeName,
        ExportError::Verify | ExportError::Io(_) => ExportFailure::Write(error.to_string()),
    }
}

impl WicJpegExporter {
    /// `decoder` must give sRGB pixels; `cached` returns bytes of a photo that are already in RAM.
    pub fn new(
        file_system: Arc<dyn FileSystem>,
        decoder: Arc<dyn ImageDecoder>,
        full_raw: FullRawDecode,
        cached: CachedBytes,
    ) -> Self {
        Self {
            file_system,
            decoder,
            full_raw,
            cached,
            renderer: Box::new(render_look_owned),
            encoder: Box::new(encode_export_jpeg),
        }
    }

    /// Replaces the renderer of the edit (tests).
    #[must_use]
    pub fn with_renderer(self, renderer: ExportRenderer) -> Self {
        Self { renderer, ..self }
    }

    /// Replaces the WIC encoder (tests).
    #[must_use]
    pub fn with_encoder(self, encoder: ExportEncoder) -> Self {
        Self { encoder, ..self }
    }

    /// The whole file: from RAM when it is there, else read once.
    fn source_bytes(&self, path: &str) -> Result<SourceBytes, ExportFailure> {
        if let Some(bytes) = (self.cached)(path) {
            return Ok(bytes);
        }
        read_source(&*self.file_system, path).map_err(|error| {
            if error.kind() == std::io::ErrorKind::NotFound {
                ExportFailure::PhotoMissing
            } else {
                ExportFailure::Decode(error.to_string())
            }
        })
    }

    /// The full-size upright image.
    fn decode(
        &self,
        path: &str,
        bytes: Option<SourceBytes>,
        cancel: &CancelToken,
    ) -> Result<PreviewImage, ExportFailure> {
        decode_upright(&*self.decoder, path, bytes, DecodeBox::UNBOUNDED, cancel).map_err(decode_failure)
    }

    /// The decoded image, the bytes of the file, and whether the image is only the preview of a RAW.
    fn read(&self, path: &str, cancel: &CancelToken) -> Result<(PreviewImage, SourceBytes, bool), ExportFailure> {
        // A RAW decoder reads the file itself; its bytes are read afterwards, for the EXIF only.
        let (image, bytes, without_full_decode) = if is_raw_path(path) {
            match (self.full_raw)(path, cancel) {
                Some(image) => (image, None, false),
                None => (self.decode(path, None, cancel), None, true),
            }
        } else {
            let bytes = self.source_bytes(path)?;
            let image = self.decode(path, Some(Arc::clone(&bytes)), cancel);
            (image, Some(bytes), false)
        };
        // A cancel wins over whatever the decode ended with.
        check(cancel)?;
        let image = image.map_err(|failure| {
            if matches!(failure, ExportFailure::Decode(_)) && !self.file_system.file_exists(Path::new(path)) {
                ExportFailure::PhotoMissing
            } else {
                failure
            }
        })?;
        let bytes = match bytes {
            Some(bytes) => bytes,
            None => self.source_bytes(path)?,
        };
        // Without the full decode a RAW gives its embedded preview, also when the container declares no sensor size
        // and the decoder therefore cannot mark it as downscaled.
        let preview_only = without_full_decode || (is_raw_path(path) && image.downscaled());
        Ok((image, bytes, preview_only))
    }
}

impl JpegExporter for WicJpegExporter {
    fn export(
        &self,
        request: &ExportRequest,
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        stage(ExportStage::Reading);
        check(cancel)?;
        let path = request.source.as_str();
        let (image, source, preview_only) = self.read(path, cancel)?;
        if image.is_degraded_fallback() {
            return Err(ExportFailure::ReducedOnly);
        }
        let PlatformImage::Pixels(decoded) = image.platform_image() else {
            return Err(ExportFailure::Process("the decoded image has no pixels".to_owned()));
        };
        // Below full only for a RAW that gives just its preview: the same rule as on screen.
        let scale = RenderScale::of(
            (decoded.width(), decoded.height()),
            (image.original_width(), image.original_height()),
        );
        // Each full-size buffer is released as soon as the next one replaces it.
        let decoded = Arc::clone(decoded);
        drop(image);
        // Only a few tags of the file are needed from here on.
        let exif = ExportExif::of(&source);
        drop(source);

        stage(ExportStage::Processing);
        check(cancel)?;
        let rendered = (self.renderer)(decoded, &request.edit, scale, cancel);
        // A cancel wins: nothing is resized for an export that is over.
        check(cancel)?;
        let current = rendered.map_err(|error| match error {
            LookError::Canceled => ExportFailure::Canceled,
            LookError::Pixels(error) => ExportFailure::Process(error.to_string()),
        })?;
        let output = match fit_longest_side(current.width(), current.height(), request.options.longest_side) {
            Some((width, height)) => {
                let resized =
                    resize(&current, width, height).map_err(|error| ExportFailure::Process(error.to_string()))?;
                drop(current);
                Arc::new(resized)
            }
            None => current,
        };
        check(cancel)?;
        let jpeg = (self.encoder)(&output, request.options.quality, &exif).map_err(export_failure)?;
        let (width, height) = (output.width(), output.height());
        // The pixels are not needed while the file is written, flushed and read back.
        drop(output);
        check(cancel)?;

        stage(ExportStage::Writing);
        let target = publish_export(&*self.file_system, Path::new(path), &jpeg, cancel).map_err(export_failure)?;
        Ok(Exported {
            path: target,
            width,
            height,
            bytes: i64::try_from(jpeg.len()).unwrap_or(i64::MAX),
            preview_only,
        })
    }
}
