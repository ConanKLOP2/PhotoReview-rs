//! Rust-only, no C# counterpart (workspace plan 1.8): the production source of the workspace thumbnails and the loader
//! over it. Sources in order: a preview already in RAM, the embedded EXIF thumbnail (JPEG), a 320 px box decode.
//! A video is only asked of its [`VideoThumbnailSource`], else drawn as a strip of film; it is never decoded here.

use std::fmt;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use pr_app::coordinators::metadata_index::PreloadGate;
use pr_app::coordinators::thumbnail_loader::{
    Effort, Loaded, MAX_PREVIEW_PIXELS, THUMB_SIDE, Thumb, ThumbEvent, ThumbOrigin, ThumbRequest, ThumbnailLoader,
    ThumbnailSource, crop_pixels, thumbnail_budget, thumbnail_content_rect,
};
use pr_app::coordinators::zoom_detail::BackgroundRunner;
use pr_app::video::{VideoFailure, VideoFrame, VideoInfo, VideoInfoSource, VideoThumbnailSource};
use pr_core::abstractions::{FileStat, FileSystem, SourceReadPriority};
use pr_core::catalog::types::{CatalogEntry, JPEG_EXTENSIONS, extension_in, get_extension, is_video_path};
use pr_core::model::enums::DecoderBackend;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::{DecodeBox, DecodeRequest, DecodedImageView, SourceBytes};
use pr_imaging::decoder_traits::{DecodeError, PlatformImageCodec};
use pr_imaging::embedded_thumbnail::{EmbeddedThumbnailBackend, try_read};
use pr_imaging::pixels::{PixelBuffer, PixelLayout};
use pr_imaging::preload::policy::is_permanent_failure;
use pr_imaging::service::PreviewImage;
use pr_platform_win::video::info::{ShellVideoInfo, ShellWorkers};
use pr_platform_win::video::thumbnail::ShellVideoThumbnails;
use pr_turbojpeg::decoder::FineScaler;

use super::registry::{RegistryError, SharedServices};

/// The preview of a photo, if RAM has it. Must not stat or open the file.
pub type PreviewLookup = Arc<dyn Fn(&str, &FileStat) -> Option<PreviewImage> + Send + Sync>;
/// Decodes into the box of the request.
pub type BoxDecode =
    Arc<dyn Fn(&DecodeRequest, &CancelToken) -> Result<Arc<dyn DecodedImageView>, DecodeError> + Send + Sync>;
/// The whole bytes of a photo, if the source-bytes cache has them.
pub type SourceBytesPeek = Arc<dyn Fn(&str) -> Option<SourceBytes> + Send + Sync>;

/// What [`WorkspaceThumbnailSource`] works with.
pub struct ThumbnailDeps {
    pub fs: Arc<dyn FileSystem>,
    pub embedded: Arc<dyn EmbeddedThumbnailBackend>,
    pub codec: Arc<dyn PlatformImageCodec>,
    pub preview: PreviewLookup,
    pub source_bytes: SourceBytesPeek,
    pub decode: BoxDecode,
    pub scaler: Arc<dyn FineScaler>,
    pub video: Arc<dyn VideoThumbnailSource>,
}

/// The shell's two video sources, over workers that are started at the first video and shared by both.
struct ShellVideo;

fn video_workers() -> Arc<ShellWorkers> {
    Arc::clone(VIDEO_WORKERS.get_or_init(|| Arc::new(ShellWorkers::new())))
}

static VIDEO_WORKERS: OnceLock<Arc<ShellWorkers>> = OnceLock::new();

/// The workers of this module when a video was read on them; never starts them.
pub(crate) fn started_video_workers() -> Option<Arc<ShellWorkers>> {
    VIDEO_WORKERS.get().map(Arc::clone)
}

impl VideoThumbnailSource for ShellVideo {
    fn thumbnail(&self, path: &str, max_side: u32) -> Result<VideoFrame, VideoFailure> {
        ShellVideoThumbnails::new(video_workers()).thumbnail(path, max_side)
    }
}

impl VideoInfoSource for ShellVideo {
    fn info(&self, path: &str) -> Result<VideoInfo, VideoFailure> {
        ShellVideoInfo::new(video_workers()).info(path)
    }
}

/// The production [`VideoInfoSource`], for the metadata index.
pub(crate) fn video_info_source() -> Arc<dyn VideoInfoSource> {
    Arc::new(ShellVideo)
}

/// What stands for a video without a thumbnail: a dark 16:9 picture with the holes of a film strip.
fn film_placeholder() -> Option<PixelBuffer> {
    let mut picture = PixelBuffer::allocate(THUMB_SIDE, THUMB_SIDE * 9 / 16, PixelLayout::Bgr32).ok()?;
    let height = picture.height();
    for y in 0..height {
        let holes = (10..26).contains(&y) || (height - 26..height - 10).contains(&y);
        for (x, pixel) in picture.get_row_mut(y).ok()?.chunks_exact_mut(4).enumerate() {
            let grey = if holes && (8..24).contains(&(x % 32)) {
                0x90
            } else {
                0x28
            };
            pixel.copy_from_slice(&[grey, grey, grey, 255]);
        }
    }
    Some(picture)
}

fn frame_pixels(frame: &VideoFrame) -> Option<PixelBuffer> {
    let width = i32::try_from(frame.width).ok()?;
    let height = i32::try_from(frame.height).ok()?;
    let mut picture = PixelBuffer::allocate(width, height, PixelLayout::Bgr32).ok()?;
    let bytes = picture.bytes_mut().ok()?;
    if bytes.len() != frame.pixels.len() {
        return None;
    }
    bytes.copy_from_slice(&frame.pixels);
    Some(picture)
}

/// The production [`ThumbnailSource`].
pub struct WorkspaceThumbnailSource {
    deps: ThumbnailDeps,
    /// Made once, at the first video that needs it.
    placeholder: OnceLock<Option<Arc<PixelBuffer>>>,
}

impl fmt::Debug for ThumbnailDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ThumbnailDeps").finish_non_exhaustive()
    }
}

impl fmt::Debug for WorkspaceThumbnailSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("WorkspaceThumbnailSource").finish_non_exhaustive()
    }
}

impl WorkspaceThumbnailSource {
    pub fn new(deps: ThumbnailDeps) -> Self {
        Self {
            deps,
            placeholder: OnceLock::new(),
        }
    }

    /// The shell's picture of a video, else the placeholder. A file that could not be read is asked again.
    fn video_thumb(&self, path: &str) -> Result<Arc<PixelBuffer>, Loaded> {
        let picture = match self.deps.video.thumbnail(path, THUMB_SIDE.unsigned_abs()) {
            Ok(frame) => frame_pixels(&frame).and_then(|pixels| self.fit(&Arc::new(pixels))),
            Err(VideoFailure::Unsupported | VideoFailure::Decode) => None,
            Err(VideoFailure::Io | VideoFailure::NoAudio | VideoFailure::NoDevice) => return Err(Loaded::Later),
        };
        picture
            .or_else(|| {
                self.placeholder
                    .get_or_init(|| film_placeholder().map(Arc::new))
                    .clone()
            })
            .ok_or(Loaded::Later)
    }

    /// At most [`THUMB_SIDE`] on the long side; a smaller image is shared, not copied.
    fn fit(&self, pixels: &Arc<PixelBuffer>) -> Option<Arc<PixelBuffer>> {
        let (width, height) = DecodeBox::new(THUMB_SIDE, THUMB_SIDE).fit(pixels.width(), pixels.height());
        if (width, height) == (pixels.width(), pixels.height()) {
            return Some(Arc::clone(pixels));
        }
        self.deps.scaler.resize(pixels, width, height).ok().map(Arc::new)
    }

    fn preview_thumb(&self, path: &str, stat: &FileStat) -> Option<Arc<PixelBuffer>> {
        let image = (self.deps.preview)(path, stat)?;
        if i64::from(image.pixel_width()) * i64::from(image.pixel_height()) > MAX_PREVIEW_PIXELS {
            return None;
        }
        self.fit(image.platform_image().as_pixels()?)
    }

    /// JPEG only. The reader has closed the file when it returns.
    fn embedded_thumb(&self, path: &str) -> Option<Arc<PixelBuffer>> {
        if !extension_in(JPEG_EXTENSIONS, get_extension(path)) {
            return None;
        }
        let image = try_read(Path::new(path), &*self.deps.fs, &*self.deps.embedded, &*self.deps.codec)
            .ok()
            .flatten()?;
        let size = (image.pixel_width(), image.pixel_height());
        let rect = thumbnail_content_rect(size, (image.original_width(), image.original_height()));
        let pixels = image.platform_image().as_pixels()?;
        if rect == (0, 0, size.0, size.1) {
            self.fit(pixels)
        } else {
            self.fit(&Arc::new(crop_pixels(pixels, rect)?))
        }
    }

    /// `Err` says whether to remember the failure ([`Loaded::Nothing`]) or ask again ([`Loaded::Later`]): only what
    /// preload also calls permanent is remembered.
    fn decoded_thumb(&self, path: &str, cancel: &CancelToken) -> Result<Arc<PixelBuffer>, Loaded> {
        let mut request = DecodeRequest::with_box(path, DecodeBox::new(THUMB_SIDE, THUMB_SIDE))
            .with_priority(SourceReadPriority::Preload);
        request.bytes = (self.deps.source_bytes)(path);
        let image = (self.deps.decode)(&request, cancel).map_err(|error| {
            if is_permanent_failure(&error) {
                Loaded::Nothing
            } else {
                Loaded::Later
            }
        })?;
        // The file decoded: what can still fail is memory for the scaled copy.
        image
            .platform_image()
            .as_pixels()
            .and_then(|pixels| self.fit(pixels))
            .ok_or(Loaded::Later)
    }
}

impl ThumbnailSource for WorkspaceThumbnailSource {
    fn load(&self, request: &ThumbRequest, effort: Effort, cancel: &CancelToken) -> Loaded {
        if cancel.is_canceled() {
            return Loaded::Later;
        }
        let path = request.path.as_str();
        let stat = match request.stat {
            Some(stat) => stat,
            None if effort == Effort::Preview => return Loaded::Nothing,
            // A failed stat does not tell a missing file from a share that dropped.
            None => match self.deps.fs.get_file_stat(Path::new(path)) {
                Some(stat) => stat,
                None => return Loaded::Later,
            },
        };
        let thumb = |pixels, origin| {
            Loaded::Thumb(Thumb {
                pixels,
                stat: Some(stat),
                origin,
            })
        };
        // Rust-only: before any key, header or decode of the photo sources. The shell may read a lot of the file, so it
        // counts as the full effort.
        if is_video_path(path) {
            if effort != Effort::Full {
                return Loaded::Nothing;
            }
            return match self.video_thumb(path) {
                Ok(pixels) => thumb(pixels, ThumbOrigin::Decoded),
                Err(failure) => failure,
            };
        }
        if let Some(pixels) = self.preview_thumb(path, &stat) {
            return thumb(pixels, ThumbOrigin::Preview);
        }
        if effort == Effort::Preview {
            return Loaded::Nothing;
        }
        if let Some(pixels) = self.embedded_thumb(path) {
            return thumb(pixels, ThumbOrigin::Embedded);
        }
        if effort == Effort::Cheap {
            return Loaded::Nothing;
        }
        if cancel.is_canceled() {
            return Loaded::Later;
        }
        match self.decoded_thumb(path, cancel) {
            Ok(pixels) => thumb(pixels, ThumbOrigin::Decoded),
            Err(failure) => failure,
        }
    }
}

/// A paused thumbnail loader over the shared services. Resolving it builds the preview service and the decoder factory:
/// call it only after the settings are loaded. `report` is called on worker threads.
pub fn create_thumbnail_loader(
    services: &SharedServices,
    gate: Arc<dyn PreloadGate>,
    runner: Arc<dyn BackgroundRunner>,
    report: impl Fn(ThumbEvent) + Send + Sync + 'static,
) -> Result<ThumbnailLoader, RegistryError> {
    let previews = services.preview_service()?;
    let preview: PreviewLookup = Arc::new(move |path: &str, stat: &FileStat| -> Option<PreviewImage> {
        let mut entry = CatalogEntry::new(path).ok()?;
        entry.length = Some(i64::try_from(stat.length).ok()?);
        entry.last_write_utc = Some(stat.last_write_utc);
        let key = previews.get_current_cache_key_for_entry(&entry).ok()?;
        previews.try_get_cached_preview(&key)
    });
    let cache = services.source_bytes_policy()?.cache().cloned();
    let source_bytes: SourceBytesPeek =
        Arc::new(move |path: &str| -> Option<SourceBytes> { cache.as_ref()?.peek_file(Path::new(path)) });
    let factory = services.decoder_factory()?;
    let store = services.settings_store();
    let decode: BoxDecode = Arc::new(move |request: &DecodeRequest, cancel: &CancelToken| {
        factory
            .create(store.current().decoder_backend.unwrap_or(DecoderBackend::Wpf))
            .decode_observing(request, cancel)
    });
    let deps = services.decoder_deps();
    let source = WorkspaceThumbnailSource::new(ThumbnailDeps {
        fs: services.file_system(),
        embedded: Arc::clone(&services.platform().embedded_thumbnails),
        codec: deps.codec,
        preview,
        source_bytes,
        decode,
        scaler: deps.fine_scaler,
        video: Arc::new(ShellVideo),
    });
    ThumbnailLoader::new(
        Arc::new(source),
        gate,
        runner,
        thumbnail_budget(services.physical_memory_bytes()),
        report,
    )
    .map_err(|error| RegistryError {
        service: "thumbnail_loader",
        message: error.to_string(),
    })
}
