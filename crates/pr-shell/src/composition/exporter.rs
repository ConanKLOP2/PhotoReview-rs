//! Rust-only, no C# counterpart (`docs/LIGHTROOM-PLAN.md`, E6): the production [`JpegExporter`].
//!
//! Full-resolution pixels in sRGB (the `WicDirect` backend converts embedded profiles; a RAW goes through the full
//! decoder when that is switched on), then tone and crop (E2/E7a), then the longest side or the enlargement by a local
//! model, then the output sharpening, then the watermark, then encode and publish (E6a). The source photo is only read. A watermark that cannot be
//! drawn or an enlargement that cannot be made refuses the export.
//!
//! A 16-bit format keeps 16 bits from the sensor data to the file when the look holds nothing else than sensor values, a
//! crop and quarter turns ([`sensor_values_only`]); any other look gives its 8-bit levels in the larger file.
//!
//! A RAW developed from its sensor data is decoded in full here and never exported from its preview: without the decoder,
//! or when it fails, the export is refused. So is one whose edit asks for a lens profile the file does not give, or for the
//! correction of the lens database when that has no profile for the photo now, and so is one whose camera profile is
//! missing, damaged or of another camera: it is never exported with another colour.
//!
//! Several requests of one photo (the versions of its edits) are rendered from one decoded picture; when there is no
//! memory for a second full-size buffer, the photo is read again for each.

mod dng;
mod hdr;

use std::borrow::Cow;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_app::coordinators::develop::CachedBytes;
use pr_app::coordinators::export::{
    ExportEdit, ExportFailure, ExportOptions, ExportRequest, ExportStage, Exported, JpegExporter, Sharpening, Upscale,
    UpscaleFailure, fit_longest_side,
};
use pr_app::coordinators::lens_lookup::{LensAnswers, LensFound, LensRefusal};
use pr_app::misc::app_log::AppLog;
use pr_core::abstractions::{FileSystem, SourceReadPriority};
use pr_core::camera_profile::CameraProfile;
use pr_core::catalog::types::{JPEG_EXTENSIONS, extension_in, get_extension, is_raw_path};
use pr_core::edit::export_format::ExportFormat;
use pr_core::edit::export_name::{DATE_TOKEN, is_name_pattern};
use pr_core::edit::export_settings::Watermark;
use pr_core::edit::store::identify;
use pr_core::metadata::gps::{GeoPoint, location_from_xmp};
use pr_core::metadata::{TextValues, XmpError, XmpMetadata, export_marks, export_sidecar, merge_export_text};
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{DecodeBox, DecodeRequest, PlatformImage, SourceBytes};
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder};
use pr_imaging::develop::raw_base::{
    RawBaseError, make_base, make_base16, make_profiled_base, make_profiled_base16, reduce_rgb16, sensor_values_only,
};
use pr_imaging::develop::render::{LookError, render_look_owned};
use pr_imaging::develop::{LensProfile, Look, ProfileState, RawRecipe, RenderScale};
use pr_imaging::gps::{LocationRead, from_jpeg_bytes, from_tiff};
use pr_imaging::metadata_reader::ExifReader;
use pr_imaging::output_sharpen::{sharpen, sharpen16};
use pr_imaging::pixels::{PixelBuffer, PixelBufferError};
use pr_imaging::raw_linear::{
    CAMERA_PROFILE_WITH_NOISE, CAMERA_SPACE_UNAVAILABLE_MESSAGE, CameraTag, Denoise, DenoisedError, DenoisedSource,
    HighlightMode, LinearImage, LinearRawDecoder, fill_camera_match, load_camera_profile,
};
use pr_imaging::service::{PreviewImage, PreviewImageService};
use pr_imaging::watermark::{WatermarkRaster, stamp, stamp16};
use pr_imaging_raw::InMemoryRawHeaderSource;
use pr_imaging_raw::location::read_raw_location;
use pr_platform_win::wic::export::{
    ExportContent, ExportError, PublishTarget, encode_export_jpeg, is_available_folder, publish_export_to,
};
use pr_platform_win::wic::export_exif::{ExportExif, source_exif_block};
use pr_platform_win::wic::export_png::PngContent;
use pr_platform_win::wic::export_tiff::TiffContent;
use pr_platform_win::wic::scaler::resize;
use pr_platform_win::wic::watermark::WicWatermarkRaster;

/// Buffer of the source read.
const READ_BUFFER: usize = 1024 * 1024;

/// The full decode of a RAW; `None` when the photo is to be decoded like any other (the switch is off).
pub type FullRawDecode = Box<dyn Fn(&str, &CancelToken) -> Option<Result<PreviewImage, ExportFailure>> + Send + Sync>;

/// Pixels, quality and what is kept of the source's EXIF to a complete JPEG (merged pictures).
pub type ExportEncoder = Box<dyn Fn(&PixelBuffer, i32, &ExportExif) -> Result<Vec<u8>, ExportError> + Send + Sync>;

/// The rendered 8-bit picture, the chosen options, what is kept of the source's EXIF and the token of the export to
/// the file of an export. It owns the picture: a JPEG and a PNG release it once encoded, a TIFF keeps it until it is
/// written.
pub type PhotoEncoder = Box<
    dyn Fn(Arc<PixelBuffer>, &ExportOptions, &ExportExif, &CancelToken) -> Result<Box<dyn ExportContent>, ExportError>
        + Send
        + Sync,
>;

fn encode_photo(
    pixels: Arc<PixelBuffer>,
    options: &ExportOptions,
    exif: &ExportExif,
    cancel: &CancelToken,
) -> Result<Box<dyn ExportContent>, ExportError> {
    match options.format {
        ExportFormat::Jpeg => Ok(Box::new(encode_export_jpeg(&pixels, options.quality, exif)?)),
        ExportFormat::Png8 | ExportFormat::Png16 => Ok(Box::new(PngContent::new(
            pixels,
            options.format.sixteen(),
            exif,
            cancel,
        )?)),
        ExportFormat::Tiff8 | ExportFormat::Tiff16 => {
            Ok(Box::new(TiffContent::new(pixels, options.format.sixteen(), exif)?))
        }
        // Made from sensor data too, not from a rendered picture alone (`dng`, `hdr`).
        ExportFormat::Dng | ExportFormat::JpegHdr => Err(ExportError::BadContent),
    }
}

/// The edit of the full-size picture; the picture itself when nothing changes. It owns the picture, so that it may paint
/// over one that nothing else holds. It takes the whole [`Look`], so that a new stage cannot be left out of the export.
/// The scale is that of the decoded picture; the token is that of the export.
pub type ExportRenderer = Box<
    dyn Fn(Arc<PixelBuffer>, &Look, RenderScale, &CancelToken) -> Result<Arc<PixelBuffer>, LookError> + Send + Sync,
>;

/// The model that enlarges a picture. Call it on a worker only.
pub trait Upscaler: Send + Sync {
    /// Looks at files.
    fn is_installed(&self) -> bool;

    /// `picture` enlarged, in the same layout; `progress` is told the percent done.
    fn enlarge(
        &self,
        picture: &PixelBuffer,
        upscale: Upscale,
        cancel: &CancelToken,
        progress: &dyn Fn(u8),
    ) -> Result<PixelBuffer, ExportFailure>;
}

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

/// The decoded pixels of a photo and the file they came from.
struct Decoded {
    pixels: Arc<PixelBuffer>,
    scale: RenderScale,
    /// Always there for a JPEG; a RAW is read into it only when the caller asks for the file.
    file: Option<SourceBytes>,
    preview_only: bool,
    profile: Option<Arc<LensProfile>>,
    /// The camera match the base of sensor data was developed with; the render of the edit needs it too.
    base_exposure: Option<i32>,
}

/// What [`WicJpegExporter::render_reduced`] gives.
#[derive(Debug, Clone)]
pub struct ReducedRender {
    pub pixels: Arc<PixelBuffer>,
    /// Made from the preview of a RAW.
    pub preview_only: bool,
    /// Size of the edited picture before it was reduced.
    pub full_width: i32,
    pub full_height: i32,
}

/// What [`WicJpegExporter::render_sizes`] gives.
#[derive(Debug, Clone)]
pub struct SizedRender {
    /// One for each asked size.
    pub pictures: Vec<Arc<PixelBuffer>>,
    pub preview_only: bool,
    pub full_width: i32,
    pub full_height: i32,
}

/// The edited picture before it is reduced.
struct FullRender {
    picture: Arc<PixelBuffer>,
    preview_only: bool,
}

/// What one decode of a photo gives every render of it.
struct Loaded {
    pixels: Arc<PixelBuffer>,
    scale: RenderScale,
    exif: ExportExif,
    preview_only: bool,
    /// Of a picture developed from sensor data whose edit asks for it.
    profile: Option<Arc<LensProfile>>,
    /// See [`Decoded::base_exposure`].
    base_exposure: Option<i32>,
    /// What the lens database says about the photo, when a request asks and a database is connected.
    lens: Option<LensFound>,
}

/// What the sidecar of a photo holds for its export.
struct Sidecar {
    texts: TextValues,
    bytes: Option<Vec<u8>>,
}

/// The position to keep: that of the sidecar, else that of the photo file `source` at `path` (a RAW as the places
/// panel reads it, a JPEG or a TIFF-structured one; of other containers only a sidecar is read). A position that
/// cannot be read refuses the export: the file may hold one the sidecar replaced.
fn location_of(path: &str, sidecar: Option<&[u8]>, source: &[u8]) -> Result<Option<GeoPoint>, ExportFailure> {
    let failed = |reason: &str| ExportFailure::PhotoInfo(format!("the location cannot be read: {reason}"));
    if let Some(text) = sidecar
        && let Some(point) = location_from_xmp(text).map_err(|error| failed(&error.to_string()))?
    {
        return Ok(Some(point));
    }
    let read = if is_raw_path(path) {
        // RAF is no TIFF, RW2 and CR3 keep the position outside IFD0.
        read_raw_location(&mut InMemoryRawHeaderSource::new(source))
    } else if source.starts_with(&[0xFF, 0xD8]) {
        from_jpeg_bytes(source)
    } else {
        let mut block = source_exif_block(source);
        if block.is_empty() {
            return Ok(None);
        }
        from_tiff(&mut block)
    };
    match read {
        LocationRead::Found(point) => Ok(Some(point)),
        LocationRead::Absent => Ok(None),
        LocationRead::Failed(reason) => Err(failed(reason)),
    }
}

/// The watermark overlay drawn last, for pictures of `size`.
struct Overlay {
    mark: Arc<Watermark>,
    size: (i32, i32),
    pixels: PixelBuffer,
}

/// What [`WicJpegExporter::finish`] takes besides the render of a request.
struct Finish<'a> {
    exif: &'a ExportExif,
    preview_only: bool,
    /// Kept for the requests of one [`JpegExporter::export_each`].
    overlay: &'a mut Option<Overlay>,
}

fn copy_of(pixels: &PixelBuffer) -> Result<PixelBuffer, PixelBufferError> {
    let mut copy = PixelBuffer::allocate(pixels.width(), pixels.height(), pixels.layout())?;
    copy.bytes_mut()?.copy_from_slice(pixels.bytes()?);
    Ok(copy)
}

/// `edit`, with the lens profiles of the photo it asks for. Refused when it asks for the correction of
/// the lens database and there is none: the export would be another picture than the screen showed.
fn look_of<'a>(
    edit: &'a Look,
    profile: Option<&Arc<LensProfile>>,
    lens: Option<&LensFound>,
) -> Result<Cow<'a, Look>, ExportFailure> {
    let database = if edit.asks_database() {
        match lens {
            Some(LensFound::Found { profile, .. }) => Some(*profile),
            Some(LensFound::Refused(reason)) => return Err(ExportFailure::LensDatabase(*reason)),
            // No database is connected.
            None => return Err(ExportFailure::LensDatabase(LensRefusal::NotInstalled)),
        }
    } else {
        None
    };
    let profile = profile.cloned();
    Ok(if profile.is_none() && database.is_none() {
        Cow::Borrowed(edit)
    } else {
        Cow::Owned(Look {
            profile,
            database,
            ..edit.clone()
        })
    })
}

fn render_failure(error: LookError) -> ExportFailure {
    match error {
        LookError::Canceled => ExportFailure::Canceled,
        LookError::Pixels(error) => ExportFailure::Process(error.to_string()),
    }
}

/// `edit` with the camera match its base was developed with, when the edit does not store one: a range mask reads the
/// recipe to take the development out of the picture, and must see the values of the base.
fn with_camera_match(edit: &Look, base_exposure: Option<i32>) -> Cow<'_, Look> {
    if base_exposure.is_none() || !edit.raw.needs_camera_match() {
        return Cow::Borrowed(edit);
    }
    let mut look = edit.clone();
    look.raw.base_exposure = base_exposure;
    Cow::Owned(look)
}

/// `picture` with its longer side at most `limit`; the picture itself when it fits.
fn reduced(picture: Arc<PixelBuffer>, limit: Option<i32>) -> Result<Arc<PixelBuffer>, ExportFailure> {
    let Some((width, height)) = fit_longest_side(picture.width(), picture.height(), limit) else {
        return Ok(picture);
    };
    resize(&picture, width, height)
        .map(Arc::new)
        .map_err(|error| ExportFailure::Process(error.to_string()))
}

/// See the module documentation.
pub struct WicJpegExporter {
    file_system: Arc<dyn FileSystem>,
    decoder: Arc<dyn ImageDecoder>,
    full_raw: FullRawDecode,
    cached: CachedBytes,
    linear: Option<Arc<dyn LinearRawDecoder>>,
    denoised: Option<Arc<dyn DenoisedSource>>,
    lens: Option<Arc<LensAnswers>>,
    renderer: ExportRenderer,
    encoder: PhotoEncoder,
    raster: Box<dyn WatermarkRaster>,
    upscaler: Option<Arc<dyn Upscaler>>,
    dates: Option<Arc<dyn ExifReader>>,
}

/// The pixels of a photo, its bytes when they were asked for, and the lens profile and camera match of its sensor data.
type ReadPixels = (PixelBuffer, Option<SourceBytes>, Option<Arc<LensProfile>>, Option<i32>);

impl std::fmt::Debug for WicJpegExporter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WicJpegExporter").finish_non_exhaustive()
    }
}

/// The lens profile of the file when `recipe` asks for it. An export without the correction the screen showed would be
/// another picture.
fn sensor_profile(
    linear: &dyn LinearRawDecoder,
    request: &DecodeRequest,
    image: &LinearImage,
    recipe: &RawRecipe,
) -> Result<Option<Arc<LensProfile>>, ExportFailure> {
    if recipe.profile <= 0 {
        return Ok(None);
    }
    match linear.lens_profile(request, image.width, image.height) {
        ProfileState::Usable(profile) => Ok(Some(profile)),
        ProfileState::Refused(reason) => Err(ExportFailure::LensProfile(Some(reason))),
        ProfileState::None => Err(ExportFailure::LensProfile(None)),
    }
}

fn check(cancel: &CancelToken) -> Result<(), ExportFailure> {
    if cancel.is_canceled() {
        Err(ExportFailure::Canceled)
    } else {
        Ok(())
    }
}

fn base_failure(error: RawBaseError) -> ExportFailure {
    match error {
        RawBaseError::Camera(_) => ExportFailure::CameraProfile(error.to_string()),
        other => ExportFailure::Process(other.to_string()),
    }
}

/// `look` with the camera match its sensor values still need, so that an export of a photo whose match was never stored
/// is the picture the view shows.
fn matched(linear: &dyn LinearRawDecoder, request: &DecodeRequest, image: &LinearImage, look: &Look) -> Look {
    let mut look = look.clone();
    fill_camera_match(linear, request, image, &mut look.raw);
    look
}

/// The 8-bit base of the sensor data: with `profile` for data in the colours of the camera.
fn base_of(
    image: &LinearImage,
    camera: Option<&CameraTag>,
    recipe: &RawRecipe,
    profile: Option<&CameraProfile>,
) -> Result<PixelBuffer, ExportFailure> {
    match profile {
        None => make_base(image, recipe, i64::MAX),
        Some(profile) => {
            let camera = camera.ok_or_else(|| ExportFailure::Decode(CAMERA_SPACE_UNAVAILABLE_MESSAGE.to_owned()))?;
            make_profiled_base(image, camera, recipe, profile, i64::MAX)
        }
    }
    .map_err(base_failure)
}

fn decode_failure(error: DecodeError) -> ExportFailure {
    match error {
        DecodeError::Canceled => ExportFailure::Canceled,
        DecodeError::FileNotFound { .. } | DecodeError::DirectoryNotFound { .. } => ExportFailure::PhotoMissing,
        other => ExportFailure::Decode(other.to_string()),
    }
}

fn process_failure(error: impl std::fmt::Display) -> ExportFailure {
    ExportFailure::Process(error.to_string())
}

fn export_failure(error: ExportError) -> ExportFailure {
    match error {
        ExportError::Canceled => ExportFailure::Canceled,
        ExportError::Encode(_) | ExportError::BadContent => ExportFailure::Process(error.to_string()),
        ExportError::SourcePath => ExportFailure::SourcePath,
        ExportError::NoFreeName => ExportFailure::NoFreeName,
        ExportError::FolderUnavailable(folder) => {
            ExportFailure::FolderUnavailable(folder.to_string_lossy().into_owned())
        }
        ExportError::NamePattern => ExportFailure::NamePattern,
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
        let raster = Box::new(WicWatermarkRaster::new(Arc::clone(&file_system), Arc::clone(&decoder)));
        Self {
            raster,
            file_system,
            decoder,
            full_raw,
            cached,
            linear: None,
            denoised: None,
            lens: None,
            upscaler: None,
            dates: None,
            renderer: Box::new(render_look_owned),
            encoder: Box::new(encode_photo),
        }
    }

    /// The decoder of sensor data, for a RAW developed from it.
    #[must_use]
    pub fn with_linear(self, linear: Arc<dyn LinearRawDecoder>) -> Self {
        Self {
            linear: Some(linear),
            ..self
        }
    }

    /// The stored denoised pictures, for an edit that names one. Without them such an edit is not exported.
    #[must_use]
    pub fn with_denoised(self, denoised: Arc<dyn DenoisedSource>) -> Self {
        Self {
            denoised: Some(denoised),
            ..self
        }
    }

    /// The lens database, for an edit that asks for its correction.
    #[must_use]
    pub fn with_lens(self, lens: Arc<LensAnswers>) -> Self {
        Self {
            lens: Some(lens),
            ..self
        }
    }

    /// The model that enlarges. Without one an export that asks for it is refused.
    #[must_use]
    pub fn with_upscaler(self, upscaler: Arc<dyn Upscaler>) -> Self {
        Self {
            upscaler: Some(upscaler),
            ..self
        }
    }

    /// The header reader of the app, for the capture date of a file whose EXIF this export does not read (CR3, RAF,
    /// HEIC). Without one `{date}` of such a photo is `no-date`.
    #[must_use]
    pub fn with_capture_dates(self, dates: Arc<dyn ExifReader>) -> Self {
        Self {
            dates: Some(dates),
            ..self
        }
    }

    /// Asks the lens database about the photo at `path`, whose file holds `bytes`, when it is `wanted`.
    fn lens_of(&self, path: &str, bytes: &[u8], wanted: bool) -> Option<LensFound> {
        let lens = self.lens.as_ref()?;
        if !wanted {
            return None;
        }
        let jpeg = extension_in(JPEG_EXTENSIONS, get_extension(path)).then_some(bytes);
        Some(lens.read(path, jpeg))
    }

    /// Replaces the renderer of the edit (tests).
    #[must_use]
    pub fn with_renderer(self, renderer: ExportRenderer) -> Self {
        Self { renderer, ..self }
    }

    /// Replaces the encoder of 8-bit pictures (tests); a 16-bit export of sensor values does not use it.
    #[must_use]
    pub fn with_encoder(self, encoder: PhotoEncoder) -> Self {
        Self { encoder, ..self }
    }

    /// Replaces the raster of the watermark (tests).
    #[must_use]
    pub fn with_raster(self, raster: Box<dyn WatermarkRaster>) -> Self {
        Self { raster, ..self }
    }

    /// The whole file: from RAM when it is there, else read once.
    fn source_bytes(&self, path: &str) -> Result<SourceBytes, ExportFailure> {
        match (self.cached)(path) {
            Some(bytes) => Ok(bytes),
            None => self.file_bytes(path),
        }
    }

    /// The whole file; `fresh`: from the file, not from RAM.
    fn bytes_of(&self, path: &str, fresh: bool) -> Result<SourceBytes, ExportFailure> {
        if fresh {
            self.file_bytes(path)
        } else {
            self.source_bytes(path)
        }
    }

    fn file_bytes(&self, path: &str) -> Result<SourceBytes, ExportFailure> {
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

    /// The decoded image, the bytes of the file, and whether the image is only the preview of a RAW. `fresh`: the
    /// bytes come from the file, not from RAM, which may still hold the picture that was there before. A RAW is read
    /// for them only with `keep_file`.
    fn read(
        &self,
        path: &str,
        fresh: bool,
        keep_file: bool,
        cancel: &CancelToken,
    ) -> Result<(PreviewImage, Option<SourceBytes>, bool), ExportFailure> {
        let whole = |path: &str| self.bytes_of(path, fresh);
        // A RAW decoder reads the file itself; its bytes are read afterwards, for the EXIF and the identity only.
        let (image, bytes, without_full_decode) = if is_raw_path(path) {
            match (self.full_raw)(path, cancel) {
                Some(image) => (image, None, false),
                None => (self.decode(path, None, cancel), None, true),
            }
        } else {
            let bytes = whole(path)?;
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
            None if keep_file => Some(whole(path)?),
            bytes => bytes,
        };
        // Without the full decode a RAW gives its embedded preview, also when the container declares no sensor size
        // and the decoder therefore cannot mark it as downscaled.
        let preview_only = without_full_decode || (is_raw_path(path) && image.downscaled());
        Ok((image, bytes, preview_only))
    }

    /// The camera profile of `look`, read from the blob store. Refused beside a denoised picture, which is in sRGB.
    fn camera_profile_of(&self, look: &Look) -> Result<Option<CameraProfile>, ExportFailure> {
        let Some(key) = look.raw.camera_profile else {
            return Ok(None);
        };
        if Denoise::visible(look.noise).is_some() {
            return Err(ExportFailure::CameraProfile(CAMERA_PROFILE_WITH_NOISE.to_owned()));
        }
        load_camera_profile(self.denoised.as_deref(), key)
            .map(Some)
            .map_err(ExportFailure::CameraProfile)
    }

    /// The sensor data of the RAW at `path` with the picture of `noise` mixed in, with the decoder and the request
    /// that read it. Both depths of an export get their data here. `camera`: in the colours of the camera, for a
    /// camera profile; the tag is then given too.
    fn decode_sensor(
        &self,
        path: &str,
        noise: Option<Denoise>,
        camera: bool,
        cancel: &CancelToken,
    ) -> Result<(&dyn LinearRawDecoder, DecodeRequest, LinearImage, Option<CameraTag>), ExportFailure> {
        let linear = self
            .linear
            .as_ref()
            .filter(|_| is_raw_path(path))
            .ok_or_else(|| ExportFailure::Decode("no decoder for the sensor data of this photo".to_owned()))?;
        let request = DecodeRequest::with_box(path, DecodeBox::UNBOUNDED).with_priority(SourceReadPriority::Viewer);
        let decoded = if camera {
            linear
                .decode_camera(&request, HighlightMode::Blend, cancel)
                .map(|(image, tag)| (image, Some(tag)))
        } else {
            linear
                .decode_linear(&request, HighlightMode::Blend, cancel)
                .map(|image| (image, None))
        };
        // A cancel wins over whatever the decode ended with.
        check(cancel)?;
        let (mut image, tag) = decoded.map_err(decode_failure).map_err(|failure| {
            if matches!(failure, ExportFailure::Decode(_)) && !self.file_system.file_exists(Path::new(path)) {
                ExportFailure::PhotoMissing
            } else {
                failure
            }
        })?;
        if let Some(noise) = Denoise::visible(noise) {
            let source = self.denoised.as_ref().ok_or(ExportFailure::NoiseBase)?;
            let mixed = source.mix(noise, &mut image, HighlightMode::Blend, cancel);
            check(cancel)?;
            mixed.map_err(|error| match error {
                DenoisedError::Canceled => ExportFailure::Canceled,
                DenoisedError::Unusable(detail) => {
                    AppLog::global().error(&format!("The noise reduction picture was not used: {detail}"), None);
                    ExportFailure::NoiseBase
                }
            })?;
        }
        Ok((&**linear, request, image, tag))
    }

    /// The full-size base of a RAW developed with the sensor values and denoised picture of `look`, the bytes of the file
    /// with `keep_file`, and the lens profile of the file when `look` asks for it.
    fn read_sensor(
        &self,
        path: &str,
        look: &Look,
        fresh: bool,
        keep_file: bool,
        cancel: &CancelToken,
    ) -> Result<ReadPixels, ExportFailure> {
        let camera_profile = self.camera_profile_of(look)?;
        let (linear, request, image, tag) = self.decode_sensor(path, look.noise, camera_profile.is_some(), cancel)?;
        let recipe = matched(linear, &request, &image, look).raw;
        let profile = sensor_profile(linear, &request, &image, &recipe)?;
        let base = base_of(&image, tag.as_ref(), &recipe, camera_profile.as_ref())?;
        drop(image);
        check(cancel)?;
        let bytes = if keep_file {
            Some(self.bytes_of(path, fresh)?)
        } else {
            None
        };
        Ok((base, bytes, profile, recipe.base_exposure))
    }

    /// The sidecar, asked before the decode: a file command does not wait for an export, and takes the sidecar along
    /// with the photo. So no sidecar and no photo is a photo that is gone.
    fn sidecar_of(&self, path: &str) -> Result<Sidecar, ExportFailure> {
        let sidecar =
            export_sidecar(&*self.file_system, path).map_err(|error| ExportFailure::PhotoInfo(error.to_string()))?;
        match sidecar {
            Some((texts, bytes)) => Ok(Sidecar {
                texts,
                bytes: Some(bytes),
            }),
            None if self.file_system.file_exists(Path::new(path)) => Ok(Sidecar {
                texts: TextValues::default(),
                bytes: None,
            }),
            None => Err(ExportFailure::PhotoMissing),
        }
    }

    /// What an export of the photo at `path`, whose file holds `source`, keeps beside the pixels: the camera EXIF, the
    /// texts, `sidecar` being that of [`Self::sidecar_of`], with `keep_marks` the rating, label and keywords, and with
    /// `keep_location` the position ([`location_of`]).
    fn exif_of(
        &self,
        path: &str,
        sidecar: &Sidecar,
        source: &[u8],
        keep_marks: bool,
        keep_location: bool,
    ) -> Result<ExportExif, ExportFailure> {
        let unreadable = |error: std::io::Error| ExportFailure::PhotoInfo(error.to_string());
        let texts = merge_export_text(path, &sidecar.texts, source).map_err(unreadable)?;
        let marks = if keep_marks {
            export_marks(path, sidecar.bytes.as_deref(), source).map_err(unreadable)?
        } else {
            XmpMetadata::default()
        };
        let location = if keep_location {
            location_of(path, sidecar.bytes.as_deref(), source)?
        } else {
            None
        };
        let exif = ExportExif::of(source).with_metadata(texts, &marks).map_err(|error| {
            ExportFailure::Process(match error {
                XmpError::TooLarge => {
                    "the title, caption, keywords and other texts do not fit in the exported file".to_owned()
                }
                other => other.to_string(),
            })
        })?;
        Ok(match location {
            Some(point) => exif.with_location(point),
            None => exif,
        })
    }

    /// The bytes the pixels and the EXIF come from must be the picture every requested version was made for.
    fn check_picture(source: &SourceBytes, requests: &[ExportRequest]) -> Result<(), ExportFailure> {
        if requests.iter().all(|request| request.version.is_none()) {
            return Ok(());
        }
        let found = identify(&mut Cursor::new(&source[..]))
            .map_err(|error| ExportFailure::Decode(error.to_string()))?
            .fingerprint;
        if requests
            .iter()
            .filter_map(|request| request.version)
            .any(|version| version.picture != found)
        {
            return Err(ExportFailure::OtherPicture);
        }
        Ok(())
    }

    /// The photo of `requests`, decoded. Refused when it is not the picture a requested version was made for.
    fn load(
        &self,
        path: &str,
        requests: &[ExportRequest],
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Loaded, ExportFailure> {
        stage(ExportStage::Reading);
        check(cancel)?;
        let sidecar = self.sidecar_of(path)?;
        // A request with sensor values is loaded alone (`export_each`).
        let sensor = requests
            .iter()
            .map(|request| &request.edit)
            .find(|look| look.raw.is_on());
        let Decoded {
            pixels,
            scale,
            file,
            preview_only,
            profile,
            base_exposure,
        } = self.decode_photo(path, sensor, requests, true, cancel)?;
        let Some(source) = file else {
            return Err(ExportFailure::Process("the file of the photo was not read".to_owned()));
        };
        // Only a few tags of the file are needed from here on.
        // The requests of one job share their options.
        let keep_marks = requests.iter().any(|request| request.options.keywords_rating);
        let keep_location = requests.iter().any(|request| request.options.keep_location);
        let exif = self.exif_of(path, &sidecar, &source, keep_marks, keep_location)?;
        let lens = self.lens_of(
            path,
            &source,
            requests.iter().any(|request| request.edit.asks_database()),
        );
        drop(source);
        Ok(Loaded {
            pixels,
            scale,
            exif,
            preview_only,
            profile,
            base_exposure,
            lens,
        })
    }

    /// The pixels of the photo at `path`, developed from its sensor data when `sensor` is given, and its file.
    /// `requests` are those of an export, whose versions say which picture it must be. `keep_file`: the caller needs
    /// the file (see [`Decoded::file`]).
    fn decode_photo(
        &self,
        path: &str,
        sensor: Option<&Look>,
        requests: &[ExportRequest],
        keep_file: bool,
        cancel: &CancelToken,
    ) -> Result<Decoded, ExportFailure> {
        let versioned = requests.iter().any(|request| request.version.is_some());
        if let Some(look) = sensor {
            let (base, file, profile, base_exposure) = self.read_sensor(path, look, versioned, keep_file, cancel)?;
            if let Some(file) = &file {
                Self::check_picture(file, requests)?;
            }
            return Ok(Decoded {
                pixels: Arc::new(base),
                scale: RenderScale::FULL,
                file,
                preview_only: false,
                profile,
                base_exposure,
            });
        }
        let (image, file, preview_only) = self.read(path, versioned, keep_file, cancel)?;
        // The bytes the pixels and the EXIF come from; a RAW decoder read the same file just before.
        if let Some(file) = &file {
            Self::check_picture(file, requests)?;
        }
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
        let pixels = Arc::clone(decoded);
        drop(image);
        Ok(Decoded {
            pixels,
            scale,
            file,
            preview_only,
            profile: None,
            base_exposure: None,
        })
    }

    /// The photo at `photo` with `edit` applied, its longer side at most `longest_side` (never enlarged), decoded and
    /// rendered as an export does it, and refused where an export is. Nothing is written, marked or published. Call it
    /// on a worker only.
    pub fn render_reduced(
        &self,
        photo: &str,
        edit: &ExportEdit,
        longest_side: i32,
        cancel: &CancelToken,
    ) -> Result<ReducedRender, ExportFailure> {
        let full = self.render_full(photo, edit, cancel)?;
        let (full_width, full_height) = (full.picture.width(), full.picture.height());
        let pixels = reduced(full.picture, Some(longest_side))?;
        check(cancel)?;
        Ok(ReducedRender {
            pixels,
            preview_only: full.preview_only,
            full_width,
            full_height,
        })
    }

    /// [`Self::render_reduced`] for each of `sizes`, in that order, from one decode and one render.
    pub fn render_sizes(
        &self,
        photo: &str,
        edit: &ExportEdit,
        sizes: &[i32],
        cancel: &CancelToken,
    ) -> Result<SizedRender, ExportFailure> {
        let full = self.render_full(photo, edit, cancel)?;
        let mut pictures = Vec::with_capacity(sizes.len());
        for &side in sizes {
            check(cancel)?;
            pictures.push(reduced(Arc::clone(&full.picture), Some(side))?);
        }
        check(cancel)?;
        Ok(SizedRender {
            pictures,
            preview_only: full.preview_only,
            full_width: full.picture.width(),
            full_height: full.picture.height(),
        })
    }

    /// The photo at `photo` with `edit` applied, at the size it was decoded.
    fn render_full(&self, photo: &str, edit: &ExportEdit, cancel: &CancelToken) -> Result<FullRender, ExportFailure> {
        check(cancel)?;
        let sensor = Some(edit).filter(|look| look.raw.is_on());
        let Decoded {
            pixels,
            scale,
            file,
            preview_only,
            profile,
            base_exposure,
        } = self.decode_photo(photo, sensor, &[], false, cancel)?;
        // The lens database reads the bytes of a JPEG only, and those are always there.
        let lens = self.lens_of(photo, file.as_deref().unwrap_or_default(), edit.asks_database());
        drop(file);
        let edit = with_camera_match(edit, base_exposure);
        let look = look_of(&edit, profile.as_ref(), lens.as_ref())?;
        let picture = self
            .render(&look, pixels, scale, cancel, &|_| {})
            .map_err(render_failure)?;
        Ok(FullRender { picture, preview_only })
    }

    /// There is a file at `photo`.
    pub(super) fn has_file(&self, photo: &str) -> bool {
        self.file_system.file_exists(Path::new(photo))
    }

    /// `look` on `pixels`; a buffer nothing else holds may be painted over.
    fn render(
        &self,
        look: &Look,
        pixels: Arc<PixelBuffer>,
        scale: RenderScale,
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Arc<PixelBuffer>, LookError> {
        stage(ExportStage::Processing);
        if cancel.is_canceled() {
            return Err(LookError::Canceled);
        }
        let rendered = (self.renderer)(pixels, look, scale, cancel);
        // A cancel wins: nothing is resized for an export that is over.
        if cancel.is_canceled() {
            return Err(LookError::Canceled);
        }
        rendered
    }

    /// The overlay of `mark` for a picture of `size`: `drawn` when that is the one.
    fn overlay_of(
        &self,
        mark: &Arc<Watermark>,
        size: (i32, i32),
        drawn: Option<Overlay>,
    ) -> Result<Overlay, ExportFailure> {
        // Switched on with nothing to draw, which only a hand-written `export.json` gives.
        if mark.clamped().is_none() {
            return Err(ExportFailure::Watermark(
                "it has no picture file, or its text is empty, too long or holds a control character".to_owned(),
            ));
        }
        Ok(match drawn.filter(|drawn| drawn.size == size && drawn.mark == *mark) {
            Some(overlay) => overlay,
            None => Overlay {
                mark: Arc::clone(mark),
                size,
                pixels: self
                    .raster
                    .raster(mark, size.0, size.1)
                    .map_err(ExportFailure::Watermark)?,
            },
        })
    }

    /// `picture` with `mark` drawn on it. A picture that something else still holds (the decoded or a cached one) is
    /// copied first.
    fn watermarked(
        &self,
        picture: Arc<PixelBuffer>,
        mark: &Arc<Watermark>,
        kept: &mut Option<Overlay>,
    ) -> Result<Arc<PixelBuffer>, ExportFailure> {
        let overlay = self.overlay_of(mark, (picture.width(), picture.height()), kept.take())?;
        let mut picture = match Arc::try_unwrap(picture) {
            Ok(picture) => picture,
            Err(shared) => copy_of(&shared).map_err(|error| ExportFailure::Process(error.to_string()))?,
        };
        stamp(&mut picture, &overlay.pixels, mark).map_err(|error| ExportFailure::Process(error.to_string()))?;
        *kept = Some(overlay);
        Ok(Arc::new(picture))
    }

    /// `picture` sharpened for `choice`; a picture that something else still holds is copied first.
    fn sharpened(&self, picture: Arc<PixelBuffer>, choice: Sharpening) -> Result<Arc<PixelBuffer>, ExportFailure> {
        if choice == Sharpening::None {
            return Ok(picture);
        }
        let mut picture = match Arc::try_unwrap(picture) {
            Ok(picture) => picture,
            Err(shared) => copy_of(&shared).map_err(process_failure)?,
        };
        sharpen(&mut picture, choice).map_err(process_failure)?;
        Ok(Arc::new(picture))
    }

    /// `picture` enlarged by the model.
    fn enlarged(
        &self,
        picture: &PixelBuffer,
        upscale: Upscale,
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Arc<PixelBuffer>, ExportFailure> {
        let upscaler = self
            .upscaler
            .as_ref()
            .ok_or(ExportFailure::Upscale(UpscaleFailure::NotInstalled))?;
        check(cancel)?;
        stage(ExportStage::Enlarging { upscale, percent: 0 });
        let enlarged = upscaler.enlarge(picture, upscale, cancel, &|percent| {
            stage(ExportStage::Enlarging { upscale, percent });
        });
        // A cancel wins over whatever the model ended with.
        check(cancel)?;
        enlarged.map(Arc::new)
    }

    /// Resizes or enlarges, sharpens, marks, encodes and publishes what [`Self::render`] gave.
    fn finish(
        &self,
        request: &ExportRequest,
        rendered: Result<Arc<PixelBuffer>, LookError>,
        with: Finish<'_>,
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        let current = rendered.map_err(render_failure)?;
        let output = reduced(current, request.options.longest_side)?;
        let output = match request.options.effective_upscale() {
            Some(upscale) => self.enlarged(&output, upscale, cancel, stage)?,
            None => output,
        };
        let output = self.sharpened(output, request.options.sharpening)?;
        let output = match &request.options.watermark {
            Some(mark) => self.watermarked(output, mark, with.overlay)?,
            None => output,
        };
        check(cancel)?;
        let (width, height) = (output.width(), output.height());
        // A JPEG and a PNG do not need the pixels while the file is written, flushed and read back; a TIFF is made from them.
        let content = (self.encoder)(output, &request.options, with.exif, cancel).map_err(export_failure)?;
        check(cancel)?;

        Ok(Exported {
            path: self.publish(request, with.exif, &*content, cancel, stage)?,
            width,
            height,
            bytes: i64::try_from(content.byte_len()).unwrap_or(i64::MAX),
            preview_only: with.preview_only,
            levels16: request.options.format.sixteen().then_some(false),
            notes: Vec::new(),
        })
    }

    fn publish(
        &self,
        request: &ExportRequest,
        exif: &ExportExif,
        content: &dyn ExportContent,
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<PathBuf, ExportFailure> {
        stage(ExportStage::Writing);
        let source = Path::new(&request.source);
        let target = &request.options.target;
        let date = exif.capture_date().or_else(|| self.header_date(request));
        let to = PublishTarget {
            folder: target.folder.as_deref().map(Path::new),
            name_pattern: target.name_pattern.as_deref(),
            date: date.as_deref(),
            number: Some(request.number),
        };
        let version = request.version.map(|version| version.id);
        publish_export_to(&*self.file_system, source, to, version, content, cancel).map_err(export_failure)
    }

    /// The capture date the app reads for sorting, when the name asks for a date and the EXIF of the export has none.
    /// A JPEG has no other EXIF to read.
    fn header_date(&self, request: &ExportRequest) -> Option<String> {
        let pattern = request.options.target.name_pattern.as_deref()?;
        let path = request.source.as_str();
        if !pattern.contains(DATE_TOKEN) || extension_in(JPEG_EXTENSIONS, get_extension(path)) {
            return None;
        }
        let read = self.dates.as_ref()?.read_exif(path, SourceReadPriority::Viewer);
        let (year, month, day) = read.summary()?.date_taken?.date();
        Some(format!("{year:04}-{month:02}-{day:02}"))
    }

    /// Refuses a target that cannot work before the photo is read.
    fn check_target(&self, request: &ExportRequest) -> Result<(), ExportFailure> {
        let target = &request.options.target;
        if let Some(pattern) = &target.name_pattern
            && !is_name_pattern(pattern)
        {
            return Err(ExportFailure::NamePattern);
        }
        match &target.folder {
            Some(folder) if !is_available_folder(&*self.file_system, Path::new(folder)) => {
                Err(ExportFailure::FolderUnavailable(folder.clone()))
            }
            _ => Ok(()),
        }
    }

    /// A 16-bit export of a look of sensor values, a crop and quarter turns ([`sensor_values_only`]): the samples of the
    /// sensor data are developed, reduced, marked and written with 16 bits. Such a look asks for no lens profile and no
    /// correction of the lens database, so it is the look the renderer would get.
    fn export_deep(
        &self,
        request: &ExportRequest,
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        let path = request.source.as_str();
        stage(ExportStage::Reading);
        check(cancel)?;
        let sidecar = self.sidecar_of(path)?;
        let camera_profile = self.camera_profile_of(&request.edit)?;
        let (linear, decode, image, tag) =
            self.decode_sensor(path, request.edit.noise, camera_profile.is_some(), cancel)?;
        let look = matched(linear, &decode, &image, &request.edit);
        let source = self.bytes_of(path, request.version.is_some())?;
        Self::check_picture(&source, std::slice::from_ref(request))?;
        let options = &request.options;
        let exif = self.exif_of(path, &sidecar, &source, options.keywords_rating, options.keep_location)?;
        drop(source);

        stage(ExportStage::Processing);
        check(cancel)?;
        let mut picture = match &camera_profile {
            None => make_base16(image, &look),
            Some(profile) => {
                let camera = tag
                    .as_ref()
                    .ok_or_else(|| ExportFailure::Decode(CAMERA_SPACE_UNAVAILABLE_MESSAGE.to_owned()))?;
                make_profiled_base16(image, camera, &look, profile)
            }
        }
        .map_err(base_failure)?;
        check(cancel)?;
        let side = request.options.longest_side;
        if let Some((width, height)) = fit_longest_side(picture.width(), picture.height(), side) {
            picture = reduce_rgb16(&picture, width, height).map_err(process_failure)?;
        }
        sharpen16(&mut picture, request.options.sharpening).map_err(process_failure)?;
        if let Some(mark) = &request.options.watermark {
            let overlay = self.overlay_of(mark, (picture.width(), picture.height()), None)?;
            stamp16(&mut picture, &overlay.pixels, mark).map_err(process_failure)?;
        }
        check(cancel)?;
        let (width, height) = (picture.width(), picture.height());
        let content: Box<dyn ExportContent> = if request.options.format == ExportFormat::Png16 {
            Box::new(PngContent::deep(picture, &exif, cancel).map_err(export_failure)?)
        } else {
            Box::new(TiffContent::deep(picture, &exif).map_err(export_failure)?)
        };
        check(cancel)?;

        Ok(Exported {
            path: self.publish(request, &exif, &*content, cancel, stage)?,
            width,
            height,
            bytes: i64::try_from(content.byte_len()).unwrap_or(i64::MAX),
            preview_only: false,
            levels16: Some(true),
            notes: Vec::new(),
        })
    }

    /// The one export that may take the decoded picture for itself.
    fn export_loaded(
        &self,
        request: &ExportRequest,
        loaded: Loaded,
        overlay: &mut Option<Overlay>,
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        let edit = with_camera_match(&request.edit, loaded.base_exposure);
        let look = look_of(&edit, loaded.profile.as_ref(), loaded.lens.as_ref())?;
        let Loaded {
            pixels,
            scale,
            exif,
            preview_only,
            ..
        } = loaded;
        let rendered = self.render(&look, pixels, scale, cancel, stage);
        let with = Finish {
            exif: &exif,
            preview_only,
            overlay,
        };
        self.finish(request, rendered, with, cancel, stage)
    }
}

impl JpegExporter for WicJpegExporter {
    fn can_enlarge(&self) -> bool {
        self.upscaler.as_ref().is_some_and(|upscaler| upscaler.is_installed())
    }

    fn export(
        &self,
        request: &ExportRequest,
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Result<Exported, ExportFailure> {
        self.check_target(request)?;
        if request.options.format == ExportFormat::Dng {
            return self.export_dng(request, cancel, stage);
        }
        if request.options.format == ExportFormat::JpegHdr {
            return self.export_hdr(request, cancel, stage);
        }
        if request.options.format.sixteen() && sensor_values_only(&request.edit) {
            return self.export_deep(request, cancel, stage);
        }
        let loaded = self.load(&request.source, std::slice::from_ref(request), cancel, stage)?;
        self.export_loaded(request, loaded, &mut None, cancel, stage)
    }

    fn export_each(
        &self,
        requests: &[ExportRequest],
        cancel: &CancelToken,
        stage: &dyn Fn(ExportStage),
    ) -> Vec<Result<Exported, ExportFailure>> {
        let Some(path) = requests.first().map(|request| request.source.as_str()) else {
            return Vec::new();
        };
        // One decode serves one photo only, a base from sensor data one set of sensor values only, and a DNG and an HDR
        // JPEG take their own samples.
        if requests.iter().any(|request| {
            request.source != path
                || request.edit.raw.is_on()
                || matches!(request.options.format, ExportFormat::Dng | ExportFormat::JpegHdr)
        }) {
            return requests
                .iter()
                .map(|request| self.export(request, cancel, stage))
                .collect();
        }
        // The requests of one job share their options.
        if let Some(Err(failure)) = requests.first().map(|request| self.check_target(request)) {
            return vec![Err(failure); requests.len()];
        }
        let mut held = match self.load(path, requests, cancel, stage) {
            Ok(loaded) => Some(loaded),
            Err(failure) => return vec![Err(failure); requests.len()],
        };
        let mut share = true;
        let mut overlay = None;
        let mut results = Vec::with_capacity(requests.len());
        for (index, request) in requests.iter().enumerate() {
            let reload = || self.load(path, requests, cancel, stage);
            let loaded = match held.take().map_or_else(reload, Ok) {
                Ok(loaded) => loaded,
                Err(failure) => {
                    results.push(Err(failure));
                    continue;
                }
            };
            let more = index + 1 < requests.len();
            if !(share && more) {
                results.push(self.export_loaded(request, loaded, &mut overlay, cancel, stage));
                continue;
            }
            // Shared, so the renderer copies and the decoded picture stays as it is for the next request.
            let look = match look_of(&request.edit, loaded.profile.as_ref(), loaded.lens.as_ref()) {
                Ok(look) => look,
                Err(failure) => {
                    results.push(Err(failure));
                    held = Some(loaded);
                    continue;
                }
            };
            let mut rendered = self.render(&look, Arc::clone(&loaded.pixels), loaded.scale, cancel, stage);
            // A watermark and the sharpening are painted on a copy of a picture the renderer gave back as it was. It is made here, so that
            // no memory for it reads the photo again, like no memory for a render.
            // An enlarged picture is a new one.
            let paints = request.options.watermark.is_some() || request.options.sharpening != Sharpening::None;
            if paints && request.options.effective_upscale().is_none() {
                rendered = rendered.and_then(|picture| {
                    let side = request.options.longest_side;
                    if Arc::ptr_eq(&picture, &loaded.pixels)
                        && fit_longest_side(picture.width(), picture.height(), side).is_none()
                    {
                        copy_of(&picture).map(Arc::new).map_err(LookError::Pixels)
                    } else {
                        Ok(picture)
                    }
                });
            }
            if matches!(rendered, Err(LookError::Pixels(PixelBufferError::OutOfMemory { .. }))) {
                // No room beside the picture: from here on each request has its own, which may be painted over.
                share = false;
                drop(loaded);
                results
                    .push(reload().and_then(|loaded| self.export_loaded(request, loaded, &mut overlay, cancel, stage)));
                continue;
            }
            let with = Finish {
                exif: &loaded.exif,
                preview_only: loaded.preview_only,
                overlay: &mut overlay,
            };
            results.push(self.finish(request, rendered, with, cancel, stage));
            held = Some(loaded);
        }
        results
    }
}
