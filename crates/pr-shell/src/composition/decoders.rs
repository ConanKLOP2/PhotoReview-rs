//! Port of `PhotoReview.App.Shared/Composition/DecoderProviders.cs` (84 lines) and `LibRawPreviewFallback.cs` (16), C# baseline `d92d6aae`.
//! The explicit list of decoder providers (no reflection), in the C# registration order: optional Wpf slot, `WicDirect`, `TurboJpeg` and `LibRaw` (the last two only if their probe says available).
//! Providers are LAZY: each closure builds a new decoder when `DefaultImageDecoderFactory` calls it. Pure: no `windows` crate or `unsafe`.
use std::error::Error;
use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use pr_core::abstractions::{FileSystem, NullLog, SourceReadPriority, SourceReader};
use pr_core::catalog::types::get_extension;
use pr_core::edit::blob_store::{BlobKey, BlobStore};
use pr_core::metadata::RawFrame;
use pr_core::model::enums::DecoderBackend;
use pr_core::sync::CancelToken;
use pr_imaging::decode_types::DecodeRequest;
use pr_imaging::decoder_traits::{DecodeError, ImageDecoder, PlatformImageCodec};
use pr_imaging::develop::camera_match::camera_exposure;
use pr_imaging::develop::{ProfileRefusal, ProfileState};
use pr_imaging::factory::DecoderProvider;
use pr_imaging::fallback::FallbackImageDecoder;
use pr_imaging::memory_headroom::MemoryInfoSource;
use pr_imaging::raw_linear::{
    CameraTag, Denoise, DenoisedError, DenoisedSource, HighlightMode, LinearImage, LinearOptions, LinearRawDecoder,
};
use pr_imaging_raw::decoder::{RawDecoder, RawDecoderOptions};
use pr_imaging_raw::dng_opcodes::read_lens_profile;
use pr_imaging_raw::header_source::SourceRawHeaderSource;
use pr_imaging_raw::registry::RawContainerReaderRegistry;
use pr_imaging_raw::{RawFormat, RawHeaderSource, RawPreviewFallback};
use pr_libraw::decoder::{LibRawApi, LibRawDecoder};
use pr_platform_win::wic::base_picture::{BaseError, apply_denoised};
use pr_platform_win::wic::decoder::WicDirectDecoder;
use pr_turbojpeg::decoder::{FineScaler, TurboJpegDecoder, TurboJpegTexts};

use pr_app::coordinators::develop::RawFrames;
use pr_app::coordinators::raw_sensor::RawSensorBackend;
use pr_app::misc::app_log::AppLog;

/// C# `(bool Available, string? Reason)` of a probe. Invariant (both real probes): `available == reason.is_none()`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeResult {
    pub available: bool,
    pub reason: Option<String>,
}

impl ProbeResult {
    /// `(true, null)`.
    pub fn ok() -> Self {
        Self {
            available: true,
            reason: None,
        }
    }

    /// `(false, reason)`.
    pub fn unavailable(reason: impl Into<String>) -> Self {
        Self {
            available: false,
            reason: Some(reason.into()),
        }
    }
}

/// C# `TurboJpegProbe` / `LibRawProbe` delegates. Tests pass closures; production uses [`libraw_probe`] / [`turbojpeg_probe`].
pub type ProbeFn = Arc<dyn Fn() -> ProbeResult + Send + Sync>;

/// `LibRawAvailability.Probe` (run once per process, cached): `pr_libraw::availability::probe()` mapped to a [`ProbeResult`].
pub fn libraw_probe() -> ProbeFn {
    Arc::new(|| {
        let outcome = pr_libraw::availability::probe();
        ProbeResult {
            available: outcome.available,
            reason: outcome.reason.clone(),
        }
    })
}

/// `TurboJpegAvailability.Probe`: `pr_turbojpeg::availability::probe()` mapped to a [`ProbeResult`].
pub fn turbojpeg_probe() -> ProbeFn {
    Arc::new(|| {
        let outcome = pr_turbojpeg::availability::probe();
        ProbeResult {
            available: outcome.available,
            reason: outcome.reason.clone(),
        }
    })
}

/// The two probes of `Create`.
#[derive(Clone)]
pub struct DecoderProbes {
    pub libraw: ProbeFn,
    pub turbojpeg: ProbeFn,
}

impl fmt::Debug for DecoderProbes {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecoderProbes").finish_non_exhaustive()
    }
}

impl DecoderProbes {
    /// The real probes ([`libraw_probe`], [`turbojpeg_probe`]).
    pub fn production() -> Self {
        Self {
            libraw: libraw_probe(),
            turbojpeg: turbojpeg_probe(),
        }
    }
}

/// The C# `new InvalidOperationException(the reason, or "<Name> probe failed." when absent)` that `logForcedError` receives.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeFailure(pub String);

impl fmt::Display for ProbeFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for ProbeFailure {}

/// C# `Action<string, Exception> logForcedError` + `Action<string> logInfo` (production: `AppLog.ErrorForced`, `AppLog.Info`).
pub trait CompositionLog: Send + Sync {
    /// Records an error even while logging is off (`AppLog.ErrorForced`).
    fn error_forced(&self, message: &str, error: &(dyn Error + 'static));
    /// Info level: visible only with diagnostics on (`AppLog.Info`).
    fn info(&self, message: &str);
}

/// Production [`CompositionLog`] over `pr_app::misc::app_log::AppLog::global()`.
#[derive(Debug, Default, Clone, Copy)]
pub struct AppLogCompositionLog;

impl CompositionLog for AppLogCompositionLog {
    fn error_forced(&self, message: &str, error: &(dyn Error + 'static)) {
        AppLog::global().error_forced(message, error);
    }

    fn info(&self, message: &str) {
        AppLog::global().info(message);
    }
}

/// Everything the decoder constructors need. C# passes `sourceReader` + `codec` and the decoders reach the OS themselves; the
/// Rust decoders take their native seams by constructor, so the host (W8-09b / `ShellCompositionRoot`) supplies them once.
#[derive(Clone)]
pub struct DecoderDeps {
    /// Seam shared with every decoder built here (INV-8: shared-read opens).
    pub source_reader: Arc<dyn SourceReader>,
    /// C-02 platform codec every decoder hands its pixels to.
    pub codec: Arc<dyn PlatformImageCodec>,
    /// Memory probe of the decoder output guards (C# `MemoryInfo` default `MemoryHeadroom.ReadGcMemoryInfo`).
    pub memory_info: Arc<dyn MemoryInfoSource>,
    /// LibRaw library: production `Arc::new(pr_libraw::decoder::NativeLibRaw)`.
    pub libraw_api: Arc<dyn LibRawApi>,
    /// TurboJPEG fine-scale step (adapter over `pr_platform_win::wic::scaler::resize`).
    pub fine_scaler: Arc<dyn FineScaler>,
    /// TurboJPEG UI sentences (D41: `pr-turbojpeg` has no `pr-l10n` dependency).
    pub turbojpeg_texts: Arc<dyn TurboJpegTexts>,
}

impl fmt::Debug for DecoderDeps {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecoderDeps")
            .field("codec", &self.codec.name())
            .finish_non_exhaustive()
    }
}

/// Rust-only: the LibRaw decoder of 16-bit linear sensor data, which also reads the lens profile of a DNG.
pub fn linear_decoder(deps: &DecoderDeps) -> Arc<dyn LinearRawDecoder> {
    Arc::new(ProfiledLinear {
        sensor: LibRawDecoder::new(
            Arc::clone(&deps.codec),
            Arc::clone(&deps.libraw_api),
            Arc::clone(&deps.memory_info),
        )
        .with_shared_file_read(),
        source_reader: Arc::clone(&deps.source_reader),
        codec: Arc::clone(&deps.codec),
        camera_jpeg: RawDecoder::with_options(
            // TurboJPEG refuses a preview with an embedded ICC profile (an Adobe RGB camera); WIC converts it to sRGB.
            Arc::new(FallbackImageDecoder::new(
                Arc::new(TurboJpegDecoder::native(
                    Arc::clone(&deps.codec),
                    Arc::clone(&deps.fine_scaler),
                    Arc::clone(&deps.memory_info),
                    Arc::clone(&deps.turbojpeg_texts),
                )),
                DecoderBackend::TurboJpeg,
                Arc::new(WicDirectDecoder::new(
                    Arc::clone(&deps.codec),
                    None,
                    Arc::clone(&deps.memory_info),
                )),
                Arc::new(NullLog),
                None,
            )),
            // No RAW preview fallback: only an embedded JPEG is a camera match.
            RawDecoderOptions {
                source_reader: Some(Arc::clone(&deps.source_reader)),
                ..RawDecoderOptions::default()
            },
        ),
    })
}

/// Rust-only: the frame of a RAW: the orientation its container says and the size LibRaw develops it to. `None` for a
/// format without a container reader and for a file either cannot read.
pub fn raw_frames(deps: &DecoderDeps) -> RawFrames {
    let sizes = LibRawDecoder::new(
        Arc::clone(&deps.codec),
        Arc::clone(&deps.libraw_api),
        Arc::clone(&deps.memory_info),
    )
    .with_shared_file_read();
    let source_reader = Arc::clone(&deps.source_reader);
    let readers = RawContainerReaderRegistry::new();
    Box::new(move |photo| {
        let mut source =
            SourceRawHeaderSource::open(Path::new(photo), source_reader.as_ref(), SourceReadPriority::Viewer).ok()?;
        let head = i32::try_from(source.length().min(64)).ok()?;
        let head = source.read(0, head).ok()?.to_vec();
        let reader = readers.find_reader(&head, get_extension(photo))?;
        let info = reader.read(&mut source, &CancelToken::none()).ok()?;
        let size = sizes.read_info(photo).ok()?;
        Some(RawFrame {
            orientation: info.orientation,
            width: size.width(),
            height: size.height(),
        })
    })
}

/// See [`linear_decoder`].
struct ProfiledLinear {
    sensor: LibRawDecoder,
    source_reader: Arc<dyn SourceReader>,
    /// The embedded JPEG of a RAW, for the camera match.
    camera_jpeg: RawDecoder,
    codec: Arc<dyn PlatformImageCodec>,
}

impl LinearRawDecoder for ProfiledLinear {
    fn decode_linear(
        &self,
        request: &DecodeRequest,
        highlight: HighlightMode,
        cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        self.sensor.decode_linear(request, highlight, cancel)
    }

    fn decode_linear_with(
        &self,
        request: &DecodeRequest,
        options: LinearOptions,
        cancel: &CancelToken,
    ) -> Result<LinearImage, DecodeError> {
        self.sensor.decode_linear_with(request, options, cancel)
    }

    fn decode_camera(
        &self,
        request: &DecodeRequest,
        highlight: HighlightMode,
        cancel: &CancelToken,
    ) -> Result<(LinearImage, CameraTag), DecodeError> {
        self.sensor.decode_camera(request, highlight, cancel)
    }

    fn camera_exposure(&self, request: &DecodeRequest, image: &LinearImage) -> Option<i32> {
        // Unbounded, so that the largest preview is taken: a box would pick the smallest one that covers it.
        let preview = DecodeRequest::new(&request.path, 0).with_priority(request.priority);
        match self.camera_jpeg.decode(&preview) {
            Ok(decoded) => {
                let lease = self.codec.to_pixels(decoded.platform_image()).ok()?;
                lease.pixels().map(|jpeg| camera_exposure(image, jpeg))
            }
            Err(error) => {
                let detail = error.message();
                AppLog::global().info(&format!("No camera match for a RAW: {detail}"));
                // Kept as no match only when the file itself gives none.
                FallbackImageDecoder::is_fallbackable(&error).then_some(0)
            }
        }
    }

    fn lens_profile(&self, request: &DecodeRequest, width: i32, height: i32) -> ProfileState {
        let dng = request
            .path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("dng"));
        if !dng {
            return ProfileState::None;
        }
        match SourceRawHeaderSource::open(&request.path, self.source_reader.as_ref(), request.priority) {
            Ok(mut source) => read_lens_profile(&mut source, width, height),
            Err(_) => ProfileState::Refused(ProfileRefusal::Unreadable),
        }
    }
}

/// Rust-only: the denoised pictures of the RAWs in the blob store.
struct StoredDenoised(BlobStore);

impl DenoisedSource for StoredDenoised {
    fn mix(
        &self,
        noise: Denoise,
        image: &mut LinearImage,
        highlight: HighlightMode,
        cancel: &CancelToken,
    ) -> Result<(), DenoisedError> {
        apply_denoised(&self.0, noise.base, image, highlight, noise.strength, cancel).map_err(|error| match error {
            BaseError::Canceled => DenoisedError::Canceled,
            other => DenoisedError::Unusable(other.to_string()),
        })
    }

    fn profile_bytes(&self, key: BlobKey) -> Result<Vec<u8>, String> {
        self.0.get_profile(key).map_err(|error| error.to_string())
    }
}

/// The reader of the denoised pictures kept in `folder`; reads nothing until a photo has one.
pub fn denoised_source(file_system: Arc<dyn FileSystem>, folder: PathBuf) -> Arc<dyn DenoisedSource> {
    Arc::new(StoredDenoised(BlobStore::new(file_system, folder)))
}

/// Rust-only: what "develop from sensor data" needs; without LibRaw it carries the reason of the probe.
pub fn raw_sensor_backend(deps: &DecoderDeps, libraw: &ProbeFn, denoised: Arc<dyn DenoisedSource>) -> RawSensorBackend {
    let probed = libraw();
    RawSensorBackend {
        decoder: linear_decoder(deps),
        memory: Arc::clone(&deps.memory_info),
        denoised: Some(denoised),
        unavailable: (!probed.available).then(|| probed.reason.unwrap_or_default()),
    }
}

/// C# `DecoderProviders.Create(sourceReader, codec, wpfDecoder, isLibRawNeeded)` (public overload): real probes, real log.
/// `wpf_decoder` = the host's Wpf provider (`None` on the Win32 host: no Wpf entry in the list). `is_libraw_needed` = "RAW
/// support is on or the LibRaw backend is selected" (`None` = needed).
pub fn create_decoder_providers(
    deps: &DecoderDeps,
    wpf_decoder: Option<DecoderProvider>,
    is_libraw_needed: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
) -> Vec<(DecoderBackend, DecoderProvider)> {
    create_decoder_providers_with(
        deps,
        wpf_decoder,
        is_libraw_needed,
        &DecoderProbes::production(),
        &AppLogCompositionLog,
    )
}

/// C# internal `Create(..., libRawProbe, turboJpegProbe, logForcedError, logInfo)`. Order: Wpf (if given), `WicDirect`, then `TurboJpeg` and `LibRaw`, each probed ONCE and pushed only when available.
/// An unavailable backend is logged with `log.error_forced` (a `None` reason prints as an empty string, like C#); for LibRaw `log.info` instead when `is_libraw_needed` returns false (called only on the unavailable path).
pub fn create_decoder_providers_with(
    deps: &DecoderDeps,
    wpf_decoder: Option<DecoderProvider>,
    is_libraw_needed: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
    probes: &DecoderProbes,
    log: &dyn CompositionLog,
) -> Vec<(DecoderBackend, DecoderProvider)> {
    let mut providers: Vec<(DecoderBackend, DecoderProvider)> = Vec::new();
    if let Some(wpf) = wpf_decoder {
        providers.push((DecoderBackend::Wpf, wpf));
    }
    {
        let codec = Arc::clone(&deps.codec);
        let source_reader = Arc::clone(&deps.source_reader);
        let memory_info = Arc::clone(&deps.memory_info);
        providers.push((
            DecoderBackend::WicDirect,
            Arc::new(move || -> Arc<dyn ImageDecoder> {
                Arc::new(WicDirectDecoder::new(
                    Arc::clone(&codec),
                    Some(Arc::clone(&source_reader)),
                    Arc::clone(&memory_info),
                ))
            }),
        ));
    }

    let turbojpeg = (probes.turbojpeg)();
    if turbojpeg.available {
        let codec = Arc::clone(&deps.codec);
        let scaler = Arc::clone(&deps.fine_scaler);
        let memory_info = Arc::clone(&deps.memory_info);
        let texts = Arc::clone(&deps.turbojpeg_texts);
        providers.push((
            DecoderBackend::TurboJpeg,
            Arc::new(move || -> Arc<dyn ImageDecoder> {
                Arc::new(TurboJpegDecoder::native(
                    Arc::clone(&codec),
                    Arc::clone(&scaler),
                    Arc::clone(&memory_info),
                    Arc::clone(&texts),
                ))
            }),
        ));
    } else {
        let reason = turbojpeg.reason.as_deref();
        log.error_forced(
            &format!(
                "TurboJPEG decoder backend is not available and will not be registered: {}",
                reason.unwrap_or_default()
            ),
            &ProbeFailure(reason.unwrap_or("TurboJPEG probe failed.").to_owned()),
        );
    }

    let libraw = (probes.libraw)();
    if libraw.available {
        let codec = Arc::clone(&deps.codec);
        let api = Arc::clone(&deps.libraw_api);
        let memory_info = Arc::clone(&deps.memory_info);
        providers.push((
            DecoderBackend::LibRaw,
            Arc::new(move || -> Arc<dyn ImageDecoder> {
                Arc::new(
                    LibRawDecoder::new(Arc::clone(&codec), Arc::clone(&api), Arc::clone(&memory_info))
                        .with_shared_file_read(),
                )
            }),
        ));
    } else {
        let reason = libraw.reason.as_deref();
        // C# `isLibRawNeeded?.Invoke() ?? true`: evaluated only on the unavailable path, absent = needed.
        let needed = is_libraw_needed.as_ref().is_none_or(|needed| needed());
        if needed {
            log.error_forced(
                &format!(
                    "LibRaw decoder backend is not available and will not be registered: {}",
                    reason.unwrap_or_default()
                ),
                &ProbeFailure(reason.unwrap_or("LibRaw probe failed.").to_owned()),
            );
        } else {
            log.info(&format!(
                "LibRaw decoder backend is not available (RAW support is off, so it is not needed): {}",
                reason.unwrap_or_default()
            ));
        }
    }
    providers
}

/// C# `LibRawPreviewFallback : IRawPreviewFallback`: adapts LibRaw's thumbnail extractor to the RAW container preview contract.
/// Holds the LibRaw library (C# calls the static `LibRawDecoder.ReadJpegThumbnail`).
#[derive(Clone)]
pub struct LibRawPreviewFallback {
    api: Arc<dyn LibRawApi>,
    memory_info: Arc<dyn MemoryInfoSource>,
}

impl fmt::Debug for LibRawPreviewFallback {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("LibRawPreviewFallback").finish_non_exhaustive()
    }
}

impl LibRawPreviewFallback {
    pub fn new(api: Arc<dyn LibRawApi>, memory_info: Arc<dyn MemoryInfoSource>) -> Self {
        Self { api, memory_info }
    }
}

impl RawPreviewFallback for LibRawPreviewFallback {
    /// `format != Orf` => `DecodeError::NotSupported` ("LibRaw thumbnail fallback is not enabled for {format:?}.") BEFORE the path is opened; `Orf` =>
    /// `pr_libraw::decoder::read_jpeg_thumbnail_admitted(..)` unchanged. The trait carries no cancel token (the RAW decoder is not cancellable, as in C#).
    fn read_jpeg_thumbnail(&self, path: &str, format: RawFormat) -> Result<Vec<u8>, DecodeError> {
        if format != RawFormat::Orf {
            return Err(DecodeError::NotSupported {
                message: format!("LibRaw thumbnail fallback is not enabled for {format:?}."),
                user_text: None,
                inner_hresult: None,
            });
        }
        pr_libraw::decoder::read_jpeg_thumbnail_admitted(&*self.api, path, &CancelToken::none(), &*self.memory_info)
    }
}
