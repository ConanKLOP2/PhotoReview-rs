//! Port of `PhotoReview.Imaging/Caching/PreviewImageService.cs`: state, policy, keys, RAM cache and the cache
//! invalidation epoch (INV-2); `handle.rs` / `decode.rs` hold in-flight de-duplication and decoding, `disk.rs` the disk cache.
//! No async runtime: entry points return a [`handle::PreviewHandle`] at once and the work runs on a thread from the
//! [`DecodeThreadSpawner`]; the caller blocks in `PreviewHandle::wait`. Dropping the [`PreviewImageService`] completes
//! the persist queue (the workers drain it and exit) without waiting.

pub mod decode;
pub mod deps;
pub mod disk;
pub mod handle;

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicI32, AtomicI64, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
#[cfg(test)]
use std::time::Duration;

use pr_core::abstractions::{
    Clock, FileStat, FileSystem, Log, NullLog, PhysicalSourceReader, SourceReader, SystemClock,
};
use pr_core::app_paths::AppPaths;
use pr_core::caching::lru::BoundedLruCache;
use pr_core::catalog::types::{CatalogEntry, is_raw_path};
use pr_core::diagnostics::diag_options::DiagOptions;
use pr_core::diagnostics::metrics::ReviewMetrics;
use pr_core::io::physical::PhysicalFileSystem;
use pr_core::model::enums::DecoderBackend;
use pr_core::settings::perf_options::MAX_IMAGE_CACHE_RAM_PERCENT;
use pr_core::sync::CancelToken;
use pr_core::text::dotnet_path::PathError;

use crate::preload::target::{KeyError, PreloadTarget};
use crate::service::handle::PreviewHandle;

use self::deps::{
    CacheKeyError, DecodeBox, DecodeError, DecodedImageView, DiskCacheStore, ImageCacheKey, ImageDecoder,
    ImageDecoderFactory, ImageSourceKind, InvalidStoreArgument, KeyOptions, PlatformImageCodec, PreloadWindow,
    PreviewCacheError, PreviewPayloadCodec, SourceBytesCache, SourceBytesError, normalize_key_path, ram_budget,
};

/// Locks a service mutex; a poisoned lock is still usable (every critical section here leaves its data consistent:
/// a panic inside one cannot leave a half-written entry behind).
fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

// ---- Constants (C# values; tests pin them) ----------------------------------------------------------------------

/// C# `DefaultOriginalDimensionsCapacity`: entry cap of the original-dimensions cache.
pub const DEFAULT_ORIGINAL_DIMENSIONS_CAPACITY: i32 = 200_000;
/// C# constructor default `capacityBytes` (16 GiB) before the RAM clamp.
pub const DEFAULT_CAPACITY_BYTES: i64 = 16 * 1024 * 1024 * 1024;
/// C# constructor default `diskCacheCapacityBytes` (4 GiB: not the persisted setting).
pub const DEFAULT_DISK_CACHE_CAPACITY_BYTES: i64 = 4 * 1024 * 1024 * 1024;
/// C# `ViewerDecodeSlots`: concurrent viewer decodes (the current image plus one spare).
pub const VIEWER_DECODE_SLOTS: i32 = 2;
/// One MiB, the unit of the "Memory budgets" line (C# `const long mib`).
const MIB: i64 = 1024 * 1024;

// ---- Public types -----------------------------------------------------------------------------------------------

/// A decoded preview, shared between the RAM cache, every waiter and the persist queue (C# reference identity:
/// `Arc::ptr_eq`).
pub type PreviewImage = Arc<dyn DecodedImageView>;

/// What a preview/original request yields. `Clone`: one shared decode delivers the same outcome to every joiner.
pub type PreviewResult = Result<PreviewImage, PreviewError>;

/// C# `Func<bool>` (loading mode, RAW full-decode switch). Read on every key build / request.
pub type BoolSource = Arc<dyn Fn() -> bool + Send + Sync>;
/// C# `Func<DecodeBox> targetDecodeBox`, read on every key build.
pub type DecodeBoxSource = Arc<dyn Fn() -> DecodeBox + Send + Sync>;
/// C# `Func<DecoderBackend> currentBackend`, read on every key build and at construction.
pub type BackendSource = Arc<dyn Fn() -> DecoderBackend + Send + Sync>;
/// A test seam callback (C# `Action?` properties).
pub type TestHook = Arc<dyn Fn() + Send + Sync>;
/// A `CacheCleared` subscriber (C# `event EventHandler? CacheCleared`).
pub type CacheClearedListener = Arc<dyn Fn() + Send + Sync>;

/// Which "source changed" sentence a [`PreviewError::SourceChanged`] carries (C# `UserFacingError.Localized`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceChangePhase {
    /// Preview decode and original decode: catalog key `err.io.sourceChangedDuringDecode`, C# message
    /// `Image source changed during decode: {path}`.
    Decode,
    /// `get_original_dimensions`: catalog key `err.io.sourceChangedReadingDimensions`, C# message
    /// `Image source changed while reading dimensions: {path}`.
    ReadingDimensions,
}

impl SourceChangePhase {
    /// The language-catalog key of the localized sentence (`{path}` = the path as the caller passed it).
    pub const fn catalog_key(self) -> &'static str {
        match self {
            Self::Decode => "err.io.sourceChangedDuringDecode",
            Self::ReadingDimensions => "err.io.sourceChangedReadingDimensions",
        }
    }
}

/// Why a request failed. One variant per C# exception path a caller distinguishes (never collapse them).
/// `Display` is the C# `Exception.Message` (English, for logs); UI text comes from [`Self::catalog_key`] or the inner
/// error.
#[derive(Debug, Clone)]
pub enum PreviewError {
    /// C# `OperationCanceledException`: the caller's token was cancelled (before the decode started, during the start
    /// delay or while waiting for a viewer slot / the original gate). A decoder-internal cancellation is
    /// `Decode(DecodeError::Canceled)`; [`Self::is_canceled`] covers both.
    Canceled,
    /// The cache key could not be built (C# `ImageCacheKey.Create` threw: missing file, bad path). Only from the
    /// path-only entry points (`get_preview_path`, `preload`).
    Key(CacheKeyError),
    /// `Path.GetFullPath` refused the path (`evict_cached_path`).
    InvalidPath(PathError),
    /// The decoder failed; shared by every joiner of one decode. (A broken disk entry is never an error: it is deleted
    /// and the source decoded; see [`Self::DiskEntry`] for the failures that escape.)
    Decode(Arc<DecodeError>),
    /// The source-bytes cache failed to read the source (C# `IOException` / `ArgumentException` from `GetOrRead`).
    SourceBytes(SourceBytesError),
    /// The diagnostic pre-read (`PHOTOREVIEW_RS_DIAG_PREREAD=1`) could not open or read the source.
    Io(Arc<io::Error>),
    /// A disk-cache read failure that is NOT a cache-entry failure (`!PreviewCacheError::is_cache_entry_failure()`:
    /// `OutOfMemory`, C# `InsufficientMemoryException` / `OutOfMemoryException`, and `Canceled`): C# lets the exception
    /// escape `DecodeAndCache` (the entry is kept, the source is NOT decoded). Kept apart from `Canceled` because the
    /// caller's token is not involved.
    DiskEntry(Arc<PreviewCacheError>),
    /// C# localized `IOException`: the source changed between key build and the end of the decode / dimension read
    /// (INV-1: the pixels are never published). `path` is the path the caller passed (not normalized).
    SourceChanged { path: String, phase: SourceChangePhase },
    /// C# `InvalidOperationException("DecodeAndCache never handles RawFullDecode keys; use DecodeOriginalAsync.")`:
    /// a `RawFullDecode` key reached the preview path (a programming error; checked in release builds too).
    RawFullDecodeKey,
    /// A worker thread could not be started (no C# twin: `Task.Run` cannot fail this way).
    Spawn(Arc<io::Error>),
    /// The work panicked (a worker reports a panic as an error; C# a faulted task). The text of the panic.
    Panicked(String),
}

impl PreviewError {
    /// The C# message of [`Self::RawFullDecodeKey`].
    pub const RAW_FULL_DECODE_KEY_MESSAGE: &'static str =
        "DecodeAndCache never handles RawFullDecode keys; use DecodeOriginalAsync.";

    /// C# `catch (OperationCanceledException)`: `Canceled`, `DiskEntry(PreviewCacheError::Canceled)` or
    /// `Decode(DecodeError::Canceled)`.
    pub fn is_canceled(&self) -> bool {
        match self {
            Self::Canceled => true,
            Self::DiskEntry(error) => matches!(**error, PreviewCacheError::Canceled),
            Self::Decode(error) => matches!(**error, DecodeError::Canceled),
            _ => false,
        }
    }

    /// C# `catch (DecoderBusyException)`: `Decode(DecodeError::Busy { .. })`.
    pub fn is_busy(&self) -> bool {
        matches!(self, Self::Decode(error) if matches!(**error, DecodeError::Busy { .. }))
    }

    /// C# `ex is IOException`: `SourceChanged`, `Io`, `SourceBytes(Io)`, `Key(SourceNoLongerExists)`,
    /// `Key(InvalidPath(TooLong))`, and `Decode(e)` when `e.is_io_exception()`. `InvalidPath(TooLong)` is the same C#
    /// `PathTooLongException` (an `IOException`) thrown by `evict_cached_path`'s `Path.GetFullPath`.
    pub fn is_io_exception(&self) -> bool {
        match self {
            Self::SourceChanged { .. } | Self::Io(_) => true,
            Self::SourceBytes(error) => matches!(error, SourceBytesError::Io(_)),
            Self::Key(CacheKeyError::SourceNoLongerExists { .. }) => true,
            Self::Key(CacheKeyError::InvalidPath(PathError::TooLong)) => true,
            Self::InvalidPath(PathError::TooLong) => true,
            Self::Decode(error) => error.is_io_exception(),
            _ => false,
        }
    }

    /// The localized-sentence catalog key and its `{path}` argument (C# `UserFacingError.Localized`), when this error
    /// carries one of its own (`SourceChanged` only; inner errors carry theirs).
    pub fn catalog_key(&self) -> Option<(&'static str, &str)> {
        match self {
            Self::SourceChanged { path, phase } => Some((phase.catalog_key(), path.as_str())),
            _ => None,
        }
    }
}

impl fmt::Display for PreviewError {
    /// C# `Exception.Message`: `Image source changed during decode: {path}`, `Image source changed while reading
    /// dimensions: {path}`, [`Self::RAW_FULL_DECODE_KEY_MESSAGE`], `The operation was canceled.`, else the inner
    /// error's text.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Canceled => f.write_str("The operation was canceled."),
            Self::Key(error) => write!(f, "{error}"),
            Self::InvalidPath(error) => write!(f, "{error}"),
            Self::Decode(error) => write!(f, "{error}"),
            Self::SourceBytes(error) => write!(f, "{error}"),
            Self::Io(error) => write!(f, "{error}"),
            Self::DiskEntry(error) => write!(f, "{error}"),
            Self::SourceChanged {
                path,
                phase: SourceChangePhase::Decode,
            } => write!(f, "Image source changed during decode: {path}"),
            Self::SourceChanged {
                path,
                phase: SourceChangePhase::ReadingDimensions,
            } => write!(f, "Image source changed while reading dimensions: {path}"),
            Self::RawFullDecodeKey => f.write_str(Self::RAW_FULL_DECODE_KEY_MESSAGE),
            Self::Spawn(error) => write!(f, "{error}"),
            Self::Panicked(text) => f.write_str(text),
        }
    }
}

impl std::error::Error for PreviewError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Key(error) => Some(error),
            Self::InvalidPath(error) => Some(error),
            Self::Decode(error) => Some(&**error),
            Self::SourceBytes(error) => Some(error),
            Self::Io(error) | Self::Spawn(error) => Some(&**error),
            Self::DiskEntry(error) => Some(&**error),
            Self::Canceled | Self::SourceChanged { .. } | Self::RawFullDecodeKey | Self::Panicked(_) => None,
        }
    }
}

/// Construction failures (C# `ArgumentNullException` / `ArgumentOutOfRangeException` / `ArgumentException`).
#[derive(Debug)]
pub enum PreviewServiceBuildError {
    /// Neither `decoder` nor `decoder_factory` was given. C# then builds `new WicDirectDecoder(codec, reader)`; that type
    /// lives in `pr_platform_win`, so the composition root passes it explicitly.
    NoDecoder,
    /// `original_dimensions_capacity <= 0` (C# `BoundedLruCache` constructor, parameter `capacity`).
    OriginalDimensionsCapacity(i32),
    /// The resolved RAM capacity was `<= 0` (only reachable through a `ram_budget` defect; C# `BoundedLruCache`).
    Capacity(i64),
    /// The disk-cache directory is blank (C# `DiskCacheStore` constructor, `ArgumentException`).
    DiskDirectory(InvalidStoreArgument),
    /// A persist worker or the startup-cleanup thread could not be started (no C# twin).
    Spawn(io::Error),
}

impl fmt::Display for PreviewServiceBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDecoder => f.write_str(
                "PreviewImageService needs a decoder or a decoder factory (the platform default is wired by the composition root).",
            ),
            Self::OriginalDimensionsCapacity(capacity) => write!(
                f,
                "Capacity must be positive. (Parameter 'originalDimensionsCapacity') Actual value was {capacity}."
            ),
            Self::Capacity(capacity) => {
                write!(f, "Capacity must be positive. (Parameter 'capacityBytes') Actual value was {capacity}.")
            }
            Self::DiskDirectory(error) => write!(f, "{error}"),
            Self::Spawn(error) => write!(f, "A preview-service background thread could not be started: {error}"),
        }
    }
}

impl std::error::Error for PreviewServiceBuildError {}

/// What a thread started by [`DecodeThreadSpawner`] does (C# `Task.Run` vs `TaskCreationOptions.LongRunning` +
/// `ThreadPriority.AboveNormal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum DecodeThreadKind {
    /// A preload/compare decode (`get_preview`): C# `Task.Run` on the thread pool, normal priority. The preload
    /// scheduler's own loads start no thread (they run on its worker).
    Preview,
    /// A viewer decode (`get_viewer_preview`): C# dedicated thread, `AboveNormal` priority.
    Viewer,
    /// A full-resolution original decode (`decode_original`): C# dedicated thread, `AboveNormal` priority.
    Original,
    /// One of the [`disk::PERSIST_WORKER_COUNT`] persist workers (process lifetime).
    PersistWorker,
    /// The one-shot startup cleanup (legacy files + stale temp files).
    StartupCleanup,
}

/// Starts work on another thread. The default ([`StdThreadSpawner`]) spawns one named `std::thread` per job and changes
/// no priority; `pr_platform_win` supplies one that raises `Viewer`/`Original` threads to above-normal priority
/// (`SetThreadPriority`, the C# `Thread.CurrentThread.Priority = AboveNormal`), and the App may run `Preview` jobs on a
/// bounded pool. `Err` = the thread could not be started; the job was not run and is dropped.
pub trait DecodeThreadSpawner: Send + Sync {
    fn spawn(&self, kind: DecodeThreadKind, job: Box<dyn FnOnce() + Send + 'static>) -> io::Result<()>;
}

/// Default [`DecodeThreadSpawner`]: `std::thread::Builder` with the names `PhotoReviewRs.PreviewDecode`,
/// `.ViewerDecode`, `.OriginalDecode`, `.PreviewPersist`, `.PreviewCacheCleanup`; the join handle is dropped (detached).
#[derive(Debug, Default, Clone, Copy)]
pub struct StdThreadSpawner;

impl DecodeThreadSpawner for StdThreadSpawner {
    fn spawn(&self, kind: DecodeThreadKind, job: Box<dyn FnOnce() + Send + 'static>) -> io::Result<()> {
        let name = match kind {
            DecodeThreadKind::Preview => "PhotoReviewRs.PreviewDecode",
            DecodeThreadKind::Viewer => "PhotoReviewRs.ViewerDecode",
            DecodeThreadKind::Original => "PhotoReviewRs.OriginalDecode",
            DecodeThreadKind::PersistWorker => "PhotoReviewRs.PreviewPersist",
            DecodeThreadKind::StartupCleanup => "PhotoReviewRs.PreviewCacheCleanup",
        };
        // The join handle is dropped: the thread is detached (C# `Task.Run` / a dedicated thread nobody joins).
        std::thread::Builder::new().name(name.to_owned()).spawn(job).map(drop)
    }
}

/// Constructor arguments (C# constructor parameters plus the statics the C# class reaches directly). Build with
/// [`PreviewServiceConfig::new`] (the required arguments, everything else at the C# default) and set the public fields.
pub struct PreviewServiceConfig {
    /// C# `metrics` (required).
    pub metrics: Arc<ReviewMetrics>,
    /// C# `isOriginalLoadingMode` (required).
    pub is_original_loading_mode: BoolSource,
    /// C# `targetDecodeBox` (required); for the width-only overload use [`PreviewServiceConfig::width_only`].
    pub target_decode_box: DecodeBoxSource,
    /// C# `platformCodec` (required): pixels <-> the platform image the presenter shows.
    pub platform_codec: Arc<dyn PlatformImageCodec>,
    /// The JPEG payload codec of the `.pv4` entries (C# static `WicImageEncoder` / `WicCacheImageReader`).
    pub payload_codec: Arc<dyn PreviewPayloadCodec>,
    /// C# `capacityBytes` (default [`DEFAULT_CAPACITY_BYTES`]); clamped by [`resolve_capacity`].
    pub capacity_bytes: i64,
    /// C# `diskCacheDirectory`; `None` = `AppPaths::from_environment().preview_cache_dir` (the Rust app's own
    /// `%LOCALAPPDATA%\PhotoReviewRs\cache`, never the C# app's `PhotoReview\cache`).
    pub disk_cache_directory: Option<PathBuf>,
    /// C# `diskCacheCapacityBytes` (default [`DEFAULT_DISK_CACHE_CAPACITY_BYTES`]); `<= 0` turns the disk cache off.
    pub disk_cache_capacity_bytes: i64,
    /// C# `disableDiskCacheOverride`: `Some(_)` wins over the capacity and the diagnostic variable.
    pub disable_disk_cache_override: Option<bool>,
    /// C# `decoder`: used for every backend when `decoder_factory` is `None`.
    pub decoder: Option<Arc<dyn ImageDecoder>>,
    /// C# `log`; `None` = `NullLog`.
    pub log: Option<Arc<dyn Log>>,
    /// C# `currentBackend`; `None` = always `DecoderBackend::Wpf`.
    pub current_backend: Option<BackendSource>,
    /// C# `decoderFactory`: when set, decoders come from it per requested backend (built once each, cached here too).
    pub decoder_factory: Option<Arc<dyn ImageDecoderFactory>>,
    /// C# `sourceBytesCache`.
    pub source_bytes_cache: Option<Arc<SourceBytesCache>>,
    /// C# `originalDimensionsCapacity` (C# `int`, default [`DEFAULT_ORIGINAL_DIMENSIONS_CAPACITY`]).
    pub original_dimensions_capacity: i32,
    /// C# `cacheRamPercent`.
    pub cache_ram_percent: Option<i32>,
    /// C# `preloadWindow`; `None` = `PreloadWindow::DEFAULT` (only used with a percent).
    pub preload_window: Option<PreloadWindow>,
    /// C# `sourceReader`; `None` = `PhysicalSourceReader`.
    pub source_reader: Option<Arc<dyn SourceReader>>,
    /// C# `rawFullDecoder`.
    pub raw_full_decoder: Option<Arc<dyn ImageDecoder>>,
    /// C# `isRawFullDecodeEnabled`; `None` = always false.
    pub is_raw_full_decode_enabled: Option<BoolSource>,
    /// Physical RAM in bytes (C# `RamBudgetPolicy.GetPhysicalMemoryBytes()`, called by the C# constructor itself; the
    /// composition root passes `ram_budget::get_physical_memory_bytes(..)`). `<= 0` = unknown. Default `0`.
    pub physical_memory_bytes: i64,
    /// The source stat seam for keys and `matches_current_source` (C# `FileInfo`); `None` = `PhysicalFileSystem`.
    pub file_system: Option<Arc<dyn FileSystem>>,
    /// Diagnostic switches (C# reads `PHOTOREVIEW_DIAG_DISABLE_DISKCACHE` once in the constructor and
    /// `PHOTOREVIEW_DIAG_PREREAD` on every decode; D4: the Rust names are `PHOTOREVIEW_RS_DIAG_*`). `None` =
    /// `DiagOptions::current()` read once at construction.
    pub diag: Option<Arc<DiagOptions>>,
    /// Clock of the disk store and of the stale-temp sweep (C# `DateTime.UtcNow`); `None` = `SystemClock`.
    pub clock: Option<Arc<dyn Clock>>,
    /// Thread starter; `None` = [`StdThreadSpawner`].
    pub spawner: Option<Arc<dyn DecodeThreadSpawner>>,
    /// Observes an attempted disk-entry read before opening the file. Unset in normal composition.
    #[doc(hidden)]
    pub before_disk_read_for_tests: Option<TestHook>,
    /// Test seam (no C# twin): the clock that times the holder of the original decode slot
    /// ([`handle::ORIGINAL_HOLDER_HANG_LIMIT`]). `None` = monotonic time; unset in normal composition.
    #[doc(hidden)]
    pub original_gate_clock: Option<handle::GateClock>,
}

impl fmt::Debug for PreviewServiceConfig {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreviewServiceConfig")
            .field("capacity_bytes", &self.capacity_bytes)
            .field("disk_cache_directory", &self.disk_cache_directory)
            .field("disk_cache_capacity_bytes", &self.disk_cache_capacity_bytes)
            .finish_non_exhaustive()
    }
}

impl PreviewServiceConfig {
    /// The required arguments; every other field takes its C# default (see each field).
    pub fn new(
        metrics: Arc<ReviewMetrics>,
        is_original_loading_mode: BoolSource,
        target_decode_box: DecodeBoxSource,
        platform_codec: Arc<dyn PlatformImageCodec>,
        payload_codec: Arc<dyn PreviewPayloadCodec>,
    ) -> Self {
        Self {
            metrics,
            is_original_loading_mode,
            target_decode_box,
            platform_codec,
            payload_codec,
            capacity_bytes: DEFAULT_CAPACITY_BYTES,
            disk_cache_directory: None,
            disk_cache_capacity_bytes: DEFAULT_DISK_CACHE_CAPACITY_BYTES,
            disable_disk_cache_override: None,
            decoder: None,
            log: None,
            current_backend: None,
            decoder_factory: None,
            source_bytes_cache: None,
            original_dimensions_capacity: DEFAULT_ORIGINAL_DIMENSIONS_CAPACITY,
            cache_ram_percent: None,
            preload_window: None,
            source_reader: None,
            raw_full_decoder: None,
            is_raw_full_decode_enabled: None,
            physical_memory_bytes: 0,
            file_system: None,
            diag: None,
            clock: None,
            spawner: None,
            before_disk_read_for_tests: None,
            original_gate_clock: None,
        }
    }

    /// C# private `WidthOnly(targetDecodeWidth)`: `DecodeBox::new(target_decode_width(), 0)` on every read (height
    /// unconstrained). The width-only C# constructor overload is `new(.., width_only(f), ..)`.
    pub fn width_only(target_decode_width: Arc<dyn Fn() -> i32 + Send + Sync>) -> DecodeBoxSource {
        Arc::new(move || DecodeBox::new(target_decode_width(), 0))
    }
}

/// The in-flight load key (C# `(ImageCacheKey Key, long Epoch)`).
pub type LoadKey = (ImageCacheKey, i64);

/// Shared state (the C# instance fields). The types of the in-flight/gate and disk-cache fields live in `handle.rs` /
/// `disk.rs`.
pub(crate) struct ServiceInner {
    // ---- configuration ----
    pub(crate) metrics: Arc<ReviewMetrics>,
    pub(crate) is_original_loading_mode: BoolSource,
    pub(crate) target_decode_box: DecodeBoxSource,
    pub(crate) current_backend: BackendSource,
    pub(crate) platform_codec: Arc<dyn PlatformImageCodec>,
    pub(crate) payload_codec: Arc<dyn PreviewPayloadCodec>,
    pub(crate) log: Arc<dyn Log>,
    pub(crate) fs: Arc<dyn FileSystem>,
    pub(crate) source_reader: Arc<dyn SourceReader>,
    pub(crate) source_bytes_cache: Option<Arc<SourceBytesCache>>,
    pub(crate) diag: Arc<DiagOptions>,
    pub(crate) clock: Arc<dyn Clock>,
    pub(crate) spawner: Arc<dyn DecodeThreadSpawner>,
    pub(crate) before_disk_read_for_tests: Option<TestHook>,
    /// Effective (post-clamp) RAM budget, C# `CapacityBytes`.
    pub(crate) capacity_bytes: i64,
    // ---- decoders ----
    /// C# `_decoder`: `decoder` or `decoder_factory.create(current_backend())` (called once at construction).
    pub(crate) decoder: Arc<dyn ImageDecoder>,
    pub(crate) decoder_factory: Option<Arc<dyn ImageDecoderFactory>>,
    /// C# `_decodersByBackend` (only used with a factory).
    pub(crate) decoders_by_backend: Mutex<HashMap<DecoderBackend, Arc<dyn ImageDecoder>>>,
    pub(crate) raw_full_decoder: Option<Arc<dyn ImageDecoder>>,
    pub(crate) is_raw_full_decode_enabled: BoolSource,
    // ---- RAM cache and epoch (INV-2) ----
    /// C# `_cache`: size of an entry = `estimated_bytes()`.
    pub(crate) cache: BoundedLruCache<ImageCacheKey, PreviewImage>,
    /// C# `_originalDimensions` (entry-count LRU: each entry has size 1).
    pub(crate) original_dimensions: BoundedLruCache<ImageCacheKey, (i32, i32)>,
    /// C# `_cacheLifecycleGate`: makes "epoch still current -> set" atomic against "bump -> clear" and holds
    /// `evict_cached_path`'s removal + callback. Never held across a decode or file I/O.
    pub(crate) lifecycle_gate: Mutex<()>,
    /// C# `long _cacheEpoch` (`AtomicI64`, wrapping increments, written only under `lifecycle_gate`).
    pub(crate) cache_epoch: AtomicI64,
    /// C# `CacheCleared` subscribers, in subscription order.
    pub(crate) cache_cleared: Mutex<Vec<(u64, CacheClearedListener)>>,
    pub(crate) next_listener_id: AtomicU64,
    // ---- in-flight and viewer/original gates ----
    /// C# `_previewLoads`.
    pub(crate) in_flight: Mutex<HashMap<LoadKey, Arc<handle::LoadCell>>>,
    /// C# `_viewerSlots` ([`VIEWER_DECODE_SLOTS`] tokens).
    pub(crate) viewer_slots: handle::SlotGate,
    /// C# `_activeViewerDecodes`.
    pub(crate) active_viewer_decodes: AtomicI32,
    /// C# `_originalDecodeGate` (1 token); Rust: waiters give up on a hung holder.
    pub(crate) original_gate: handle::HolderGate,
    // ---- disk cache ----
    pub(crate) disk_directory: PathBuf,
    /// C# `_disableDiskCache` (resolved once).
    pub(crate) disable_disk_cache: bool,
    pub(crate) disk_store: DiskCacheStore,
    pub(crate) persist: disk::PersistState,
}

/// C# `PreviewImageService` (also C# `IPreloadTarget`; the trait impl delegates to the inherent methods).
/// `Send + Sync`; every method takes `&self`.
pub struct PreviewImageService {
    pub(crate) inner: Arc<ServiceInner>,
}

impl fmt::Debug for PreviewImageService {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PreviewImageService")
            .field("capacity_bytes", &self.inner.capacity_bytes)
            .field("disk_directory", &self.inner.disk_directory)
            .field("disable_disk_cache", &self.inner.disable_disk_cache)
            .finish_non_exhaustive()
    }
}

/// Unsubscribes its [`CacheClearedListener`] when dropped (C# `event -=`).
#[must_use = "dropping the subscription unsubscribes at once"]
pub struct CacheClearedSubscription {
    inner: std::sync::Weak<ServiceInner>,
    id: u64,
}

impl fmt::Debug for CacheClearedSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CacheClearedSubscription")
            .field("id", &self.id)
            .finish()
    }
}

impl Drop for CacheClearedSubscription {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            lock(&inner.cache_cleared).retain(|(id, _)| *id != self.id);
        }
    }
}

impl PreviewImageService {
    /// C# constructor (both overloads). Order (C#): codec/reader/raw decoder/metrics/sources; disk directory (default
    /// see [`PreviewServiceConfig::disk_cache_directory`]); log; the disk store (`*.pv4`, the disk capacity, the log,
    /// the clock); `disable_disk_cache`; the decoder (`decoder`, else `factory.create(current_backend())`,
    /// else [`PreviewServiceBuildError::NoDecoder`]); the original-dimensions cache; [`resolve_capacity`] with
    /// `source_bytes_cache.capacity_bytes()`, then ONE `log.info(line)`; the RAM cache; then it starts the persist
    /// workers and the startup cleanup (`ServiceInner::start_background`, disk.rs).
    pub fn new(config: PreviewServiceConfig) -> Result<Self, PreviewServiceBuildError> {
        let PreviewServiceConfig {
            metrics,
            is_original_loading_mode,
            target_decode_box,
            platform_codec,
            payload_codec,
            capacity_bytes,
            disk_cache_directory,
            disk_cache_capacity_bytes,
            disable_disk_cache_override,
            decoder,
            log,
            current_backend,
            decoder_factory,
            source_bytes_cache,
            original_dimensions_capacity,
            cache_ram_percent,
            preload_window,
            source_reader,
            raw_full_decoder,
            is_raw_full_decode_enabled,
            physical_memory_bytes,
            file_system,
            diag,
            clock,
            spawner,
            before_disk_read_for_tests,
            original_gate_clock,
        } = config;

        // C# order: codec, reader, raw decoder, metrics, sources (required ones are non-`Option` fields).
        let source_reader = source_reader.unwrap_or_else(|| Arc::new(PhysicalSourceReader));
        let is_raw_full_decode_enabled = is_raw_full_decode_enabled.unwrap_or_else(|| Arc::new(|| false));
        let current_backend: BackendSource = current_backend.unwrap_or_else(|| Arc::new(|| DecoderBackend::Wpf));
        // The Rust app's own cache directory, never the C# app's `%LOCALAPPDATA%\PhotoReview\cache`.
        let disk_directory = disk_cache_directory.unwrap_or_else(|| AppPaths::from_environment().preview_cache_dir);
        let log: Arc<dyn Log> = log.unwrap_or_else(|| Arc::new(NullLog));
        let clock: Arc<dyn Clock> = clock.unwrap_or_else(|| Arc::new(SystemClock));
        // perf(cache) v4: single-file entries, no ".meta" companion. Creates no file (the first write creates the dir).
        let disk_store = DiskCacheStore::new(
            disk_directory.clone(),
            "*.pv4",
            disk_cache_capacity_bytes,
            Some(log.clone()),
            Some(clock.clone()),
        )
        .map_err(PreviewServiceBuildError::DiskDirectory)?
        // A full cache is trimmed 5% under its quota, so that not every persisted preview scans it again.
        .with_prune_headroom(disk_cache_capacity_bytes / 20);
        // Resolved ONCE; the decode and persist paths only read the stored bool.
        let diag = diag.unwrap_or_else(DiagOptions::current);
        let disable_disk_cache =
            disable_disk_cache_override.unwrap_or(disk_cache_capacity_bytes <= 0 || diag.disable_disk_cache);
        // C# `_decoder = decoder ?? (factory?.Create(currentBackend()) ?? new WicDirectDecoder(..))`: the WIC default
        // lives in the composition root (this crate is OS-free).
        let decoder: Arc<dyn ImageDecoder> = match (decoder, &decoder_factory) {
            (Some(decoder), _) => decoder,
            (None, Some(factory)) => factory.create(current_backend()),
            (None, None) => return Err(PreviewServiceBuildError::NoDecoder),
        };
        let original_dimensions = BoundedLruCache::new(i64::from(original_dimensions_capacity), |_| 1)
            .map_err(|_| PreviewServiceBuildError::OriginalDimensionsCapacity(original_dimensions_capacity))?;
        // Clamp to the user's share of physical RAM (or half of it without a percent), log what is in effect.
        let (capacity, budget_line) = resolve_capacity(
            capacity_bytes,
            cache_ram_percent,
            physical_memory_bytes,
            source_bytes_cache.as_ref().map(|cache| cache.capacity_bytes()),
            preload_window,
        );
        log.info(&budget_line);
        let cache = BoundedLruCache::new(capacity, |image: &PreviewImage| image.estimated_bytes())
            .map_err(|_| PreviewServiceBuildError::Capacity(capacity))?;

        let inner = Arc::new(ServiceInner {
            metrics,
            is_original_loading_mode,
            target_decode_box,
            current_backend,
            platform_codec,
            payload_codec,
            log,
            fs: file_system.unwrap_or_else(|| Arc::new(PhysicalFileSystem)),
            source_reader,
            source_bytes_cache,
            diag,
            clock,
            spawner: spawner.unwrap_or_else(|| Arc::new(StdThreadSpawner)),
            before_disk_read_for_tests,
            capacity_bytes: capacity,
            decoder,
            decoder_factory,
            decoders_by_backend: Mutex::new(HashMap::new()),
            raw_full_decoder,
            is_raw_full_decode_enabled,
            cache,
            original_dimensions,
            lifecycle_gate: Mutex::new(()),
            cache_epoch: AtomicI64::new(0),
            cache_cleared: Mutex::new(Vec::new()),
            next_listener_id: AtomicU64::new(0),
            in_flight: Mutex::new(HashMap::new()),
            viewer_slots: handle::SlotGate::new(VIEWER_DECODE_SLOTS),
            active_viewer_decodes: AtomicI32::new(0),
            original_gate: handle::HolderGate::new(original_gate_clock.unwrap_or_else(handle::monotonic_clock)),
            disk_directory,
            disable_disk_cache,
            disk_store,
            persist: disk::PersistState::new(),
        });
        // The persist workers and the startup cleanup.
        if let Err(error) = inner.start_background() {
            // Workers that did start drain the (empty) queue and exit instead of holding the state forever.
            inner.persist.complete();
            return Err(PreviewServiceBuildError::Spawn(error));
        }
        Ok(Self { inner })
    }

    /// C# `CapacityBytes`: the effective (post-clamp) RAM budget.
    pub fn capacity_bytes(&self) -> i64 {
        self.inner.capacity_bytes
    }

    /// Rust-only: lowers the RAM preview cache to `limit` bytes (never above [`Self::capacity_bytes`]); `None` restores
    /// the startup capacity. Returns the evicted previews so that the caller can free them off its thread. The cache
    /// epoch is unchanged and no `CacheCleared` is raised.
    pub fn set_ram_limit(&self, limit: Option<i64>) -> Vec<PreviewImage> {
        let capacity = self.inner.capacity_bytes;
        self.inner
            .cache
            .set_capacity(limit.map_or(capacity, |limit| limit.min(capacity)))
    }

    /// The capacity of the RAM preview cache in force: [`Self::capacity_bytes`] unless [`Self::set_ram_limit`] lowered it.
    pub fn ram_limit(&self) -> i64 {
        self.inner.cache.capacity()
    }

    /// Rust-only (P-521): drops every RAM preview whose path is not in `keep` (compared with the key's own
    /// normalization; a path that cannot be normalized keeps nothing). Returns the dropped previews so that the caller
    /// can free them off its thread. The disk cache, the source bytes and the original dimensions are left alone; the
    /// cache epoch is unchanged and no `CacheCleared` is raised.
    pub fn retain_cached_paths(&self, keep: &[String]) -> Vec<PreviewImage> {
        let keep: HashSet<String> = keep.iter().filter_map(|path| normalize_key_path(path).ok()).collect();
        let _gate = lock(&self.inner.lifecycle_gate);
        self.inner.cache.take_where(|key| !keep.contains(key.path()))
    }

    /// C# `DiskDirectory`.
    pub fn disk_directory(&self) -> &Path {
        &self.inner.disk_directory
    }

    /// C# `DiskStore`.
    pub fn disk_store(&self) -> &DiskCacheStore {
        &self.inner.disk_store
    }

    /// C# `CacheCount` (also `IPreloadTarget.CacheCount`).
    pub fn cache_count(&self) -> usize {
        self.inner.cache.count()
    }

    /// C# `CacheBytes` (also `IPreloadTarget.CacheBytes`).
    pub fn cache_bytes(&self) -> i64 {
        self.inner.cache.current_size()
    }

    /// C# `IsOriginalLoadingMode()`: calls the configured source.
    pub fn is_original_loading_mode(&self) -> bool {
        (self.inner.is_original_loading_mode)()
    }

    /// C# `ActiveViewerDecodes` (also `IPreloadTarget.ActiveViewerDecodes`): viewer decodes running right now.
    pub fn active_viewer_decodes(&self) -> i32 {
        self.inner.active_viewer_decodes.load(Ordering::SeqCst)
    }

    /// C# `GetCurrentCacheKey(string path)`: `get_current_cache_key_for_box(path, (target_decode_box)())`.
    pub fn get_current_cache_key(&self, path: &str) -> Result<ImageCacheKey, CacheKeyError> {
        // C# evaluation order: the box is the argument of the box overload, so it is read first (even in Original mode).
        let target_box = (self.inner.target_decode_box)();
        self.get_current_cache_key_for_box(path, target_box)
    }

    /// C# `GetCurrentCacheKey(string path, DecodeBox targetBox)`: reads the loading mode ONCE; Original =>
    /// box `UNBOUNDED` and `is_original = true` (the given box is ignored); options: orientation applied, the CURRENT
    /// backend (one call), source kind [`source_kind_for`]`(path)`. One stat through the file system.
    pub fn get_current_cache_key_for_box(
        &self,
        path: &str,
        target_box: DecodeBox,
    ) -> Result<ImageCacheKey, CacheKeyError> {
        let is_original = self.is_original_loading_mode();
        let source_kind = source_kind_for(path);
        let target_box = if is_original { DecodeBox::UNBOUNDED } else { target_box };
        // The backend is an argument of `Create`: it is read even when the key then fails (missing file).
        let options = KeyOptions {
            orientation_applied: true,
            backend: (self.inner.current_backend)(),
            source_kind,
        };
        ImageCacheKey::create(self.inner.fs.as_ref(), path, is_original, target_box, options)
    }

    /// C# `GetCurrentCacheKey(CatalogEntry entry)` (also `IPreloadTarget`): as above with the entry overload
    /// (`ImageCacheKey::create_for_entry`, no stat when the entry has length and write time); the box is read from the
    /// source only when NOT in Original mode (C# evaluation order: mode, kind, then box).
    pub fn get_current_cache_key_for_entry(&self, entry: &CatalogEntry) -> Result<ImageCacheKey, CacheKeyError> {
        let is_original = self.is_original_loading_mode();
        let source_kind = source_kind_for(entry.path());
        let target_box = if is_original {
            DecodeBox::UNBOUNDED
        } else {
            (self.inner.target_decode_box)()
        };
        let options = KeyOptions {
            orientation_applied: true,
            backend: (self.inner.current_backend)(),
            source_kind,
        };
        ImageCacheKey::create_for_entry(self.inner.fs.as_ref(), entry, is_original, target_box, options)
    }

    /// C# `TryGetCachedPreview(string path, out image)` (also `IPreloadTarget.TryGetCachedPreview(string)`): builds the
    /// current key; ANY key failure (missing file, bad path) is a quiet miss (`None`), like the C# `catch (IOException)`
    /// / `catch (UnauthorizedAccessException)`. A hit makes the entry most recently used.
    pub fn try_get_cached_preview_path(&self, path: &str) -> Option<PreviewImage> {
        // DIVERGENCE: every `CacheKeyError` is a miss, including the ones C# lets escape as
        // `ArgumentException`: a blank path (empty or only spaces) and a path with a NUL or another character
        // `Path.GetFullPath` / `new FileInfo` rejects (`CacheKeyError::InvalidPath(PathError::Argument)`).
        let key = self.get_current_cache_key(path).ok()?;
        self.try_get_cached_preview(&key)
    }

    /// Rust-only: [`Self::try_get_cached_preview_path`] without changing the eviction order (the metadata index).
    pub fn peek_cached_preview_path(&self, path: &str) -> Option<PreviewImage> {
        self.inner.cache.peek(&self.get_current_cache_key(path).ok()?)
    }

    /// C# `TryGetCachedPreview(ImageCacheKey key, out image)`: RAM cache only; no metrics.
    pub fn try_get_cached_preview(&self, key: &ImageCacheKey) -> Option<PreviewImage> {
        self.inner.cache.try_get(key)
    }

    /// C# `IPreloadTarget.CachedPreviewBytes(key)`: `estimated_bytes()` of the cached preview, `None` when not cached.
    pub fn cached_preview_bytes(&self, key: &ImageCacheKey) -> Option<i64> {
        self.try_get_cached_preview(key).map(|image| image.estimated_bytes())
    }

    /// C# `HasInflightPreview(key)`: a load for `(key, current epoch)` is registered.
    pub fn has_inflight_preview(&self, key: &ImageCacheKey) -> bool {
        let load_key: LoadKey = (key.clone(), self.inner.current_epoch());
        lock(&self.inner.in_flight).contains_key(&load_key)
    }

    /// C# `EvictCachedPath(path, alsoInvalidate)`: normalizes with the key's own normalization (`normalize_key_path`,
    /// full path + `ToUpperInvariant`; a bad path is `Err(InvalidPath)` BEFORE anything is evicted), evicts the
    /// source-bytes cache for `path` (as given; an error is `Err(SourceBytes)` and stops here, like the C# exception),
    /// then under the lifecycle gate removes every RAM and original-dimensions entry whose key path equals the normalized path (ORDINAL) and
    /// calls `also_invalidate(normalized)`. NO epoch bump. `also_invalidate` runs under a non-reentrant
    /// mutex: it must not call back into this service.
    pub fn evict_cached_path(&self, path: &str, also_invalidate: Option<&dyn Fn(&str)>) -> Result<(), PreviewError> {
        // Trap 1: the key's own normalization (full path + ToUpperInvariant), never a local `to_uppercase`.
        let normalized = normalize_key_path(path).map_err(PreviewError::InvalidPath)?;
        // A moved/deleted file must not keep its raw bytes in RAM (per path, no global bump). C# passes `path` as given.
        if let Some(source_bytes) = &self.inner.source_bytes_cache {
            source_bytes.evict(Path::new(path)).map_err(PreviewError::SourceBytes)?;
        }
        // No epoch bump: bumping would also drop every OTHER path's in-flight decode.
        let _gate = lock(&self.inner.lifecycle_gate);
        self.inner.cache.remove_where(|key| key.path() == normalized);
        self.inner
            .original_dimensions
            .remove_where(|key| key.path() == normalized);
        if let Some(also_invalidate) = also_invalidate {
            also_invalidate(&normalized);
        }
        Ok(())
    }

    /// Rust-only (R7b): the file at `path` was rewritten without touching its pixels (XMP inside a JPEG). Its source
    /// bytes are dropped (they hold the old XMP); previews and dimensions of the stat `before` move to the stat `after`,
    /// so nothing is decoded again; other stats of the path are dropped. Returns how many previews moved. The disk cache
    /// is left alone: its files are named by the stat, so the old one is never read for the new file.
    /// `also_invalidate` is as in [`Self::evict_cached_path`].
    ///
    /// # Errors
    /// As [`Self::evict_cached_path`].
    pub fn restat_cached_path(
        &self,
        path: &str,
        before: FileStat,
        after: FileStat,
        also_invalidate: Option<&dyn Fn(&str)>,
    ) -> Result<usize, PreviewError> {
        let normalized = normalize_key_path(path).map_err(PreviewError::InvalidPath)?;
        if let Some(source_bytes) = &self.inner.source_bytes_cache {
            source_bytes.evict(Path::new(path)).map_err(PreviewError::SourceBytes)?;
        }
        let identity = |stat: FileStat| {
            (
                i64::try_from(stat.length).unwrap_or(i64::MAX),
                stat.last_write_utc.ticks(),
            )
        };
        let (old, new) = (identity(before), identity(after));
        let of = |key: &ImageCacheKey| (key.length(), key.last_write_utc_ticks());
        let moved_key = |key: &ImageCacheKey| {
            (key.path() == normalized && of(key) == old).then(|| key.with_source_stat(new.0, new.1))
        };
        let stale = |key: &ImageCacheKey| key.path() == normalized && of(key) != new;
        let _gate = lock(&self.inner.lifecycle_gate);
        let moved = self.inner.cache.rekey(moved_key);
        self.inner.original_dimensions.rekey(moved_key);
        self.inner.cache.remove_where(stale);
        self.inner.original_dimensions.remove_where(stale);
        if let Some(also_invalidate) = also_invalidate {
            also_invalidate(&normalized);
        }
        Ok(moved)
    }

    /// C# `CacheCleared += handler` (INV-2): `listener` runs on the thread that called [`Self::clear_cache`],
    /// after the RAM cache and the original dimensions were cleared, outside every service lock.
    pub fn subscribe_cache_cleared(&self, listener: CacheClearedListener) -> CacheClearedSubscription {
        let id = self.inner.next_listener_id.fetch_add(1, Ordering::SeqCst);
        lock(&self.inner.cache_cleared).push((id, listener));
        CacheClearedSubscription {
            inner: Arc::downgrade(&self.inner),
            id,
        }
    }

    /// C# `ClearCache()`: under the lifecycle gate bump the epoch (wrapping) and clear the RAM cache; then clear the
    /// original dimensions; then raise `CacheCleared` (snapshot of the subscribers, called in subscription order).
    pub fn clear_cache(&self) {
        {
            let _gate = lock(&self.inner.lifecycle_gate);
            self.inner.bump_epoch_under_gate();
            self.inner.cache.clear();
        }
        self.inner.original_dimensions.clear();
        // Snapshot, then call with no lock held: a listener may clear again or unsubscribe.
        let listeners: Vec<CacheClearedListener> = lock(&self.inner.cache_cleared)
            .iter()
            .map(|(_, listener)| listener.clone())
            .collect();
        for listener in listeners {
            listener();
        }
    }

    /// C# `ClearSourceBytesCache()`.
    pub fn clear_source_bytes_cache(&self) {
        if let Some(source_bytes) = &self.inner.source_bytes_cache {
            source_bytes.clear();
        }
    }

    /// C# `TryGetKnownOriginalDimensions(currentKey, out dimensions)`: lookup under
    /// `ImageCacheKey::create_original(current_key)`; never touches the file.
    pub fn try_get_known_original_dimensions(&self, current_key: &ImageCacheKey) -> Option<(i32, i32)> {
        self.inner
            .original_dimensions
            .try_get(&ImageCacheKey::create_original(current_key))
    }

    /// C# `IsRawFullDecodeRequest(path)`: a RAW full decoder is configured AND enabled now AND the extension is RAW.
    pub fn is_raw_full_decode_request(&self, path: &str) -> bool {
        // C# `&&` short-circuit: the enabled source is read only when a RAW full decoder exists.
        self.inner.raw_full_decoder.is_some() && (self.inner.is_raw_full_decode_enabled)() && is_raw_path(path)
    }
}

impl Drop for PreviewImageService {
    /// No C# twin (the C# singleton is never disposed): completes the persist queue so the workers drain what is queued
    /// and exit (`disk::PersistState::complete`), without waiting for them.
    fn drop(&mut self) {
        self.inner.persist.complete();
    }
}

impl ServiceInner {
    /// C# `Volatile.Read(ref _cacheEpoch)`.
    pub(crate) fn current_epoch(&self) -> i64 {
        self.cache_epoch.load(Ordering::SeqCst)
    }

    /// C# `_cacheEpoch++` (D3: wrapping). The caller holds `lifecycle_gate`: the epoch is written only under it.
    pub(crate) fn bump_epoch_under_gate(&self) {
        let next = self.cache_epoch.load(Ordering::SeqCst).wrapping_add(1);
        self.cache_epoch.store(next, Ordering::SeqCst);
    }

    /// C# `lock (_cacheLifecycleGate) if (cacheEpoch == _cacheEpoch) _cache.Set(key, image)`: publishes only while the
    /// epoch the load started under is still current. Returns whether it was stored.
    pub(crate) fn publish_if_current(&self, key: ImageCacheKey, image: PreviewImage, cache_epoch: i64) -> bool {
        // INV-2: the compare and the set are atomic against `clear_cache`'s bump + clear.
        let _gate = lock(&self.lifecycle_gate);
        if cache_epoch != self.current_epoch() {
            return false;
        }
        self.cache.set(key, image);
        true
    }
}

/// C# `SourceKindFor(path)`: `ImageSourceKind::RAW_PREVIEW` when `pr_core::catalog::types::is_raw_path(path)`, else
/// `STANDARD`.
pub fn source_kind_for(path: &str) -> u8 {
    if is_raw_path(path) {
        ImageSourceKind::RAW_PREVIEW
    } else {
        ImageSourceKind::STANDARD
    }
}

/// C# internal static `ResolveCapacity(requestedBytes, ramPercent, physicalBytes, sourceBytesCapacity, out logLine,
/// preloadWindow)`: the effective preview-cache capacity and the start-up "Memory budgets" line.
/// Text, integer division by MiB and the branch order are byte-identical to C# (golden `preview-budget-line`):
///
/// * percent given AND `physical_bytes > 0`: `percent = clamp_cache_percent(requested, physical, window)`,
///   `capacity = preview_bytes_for_percent(percent, physical, source, window)` (cannot fail: physical > 0);
///   `Memory budgets: preview cache {capacity/MiB} MiB; cache share {percent}% of {physical/MiB} MiB physical RAM =
///   {bytes_for_percent(percent, physical)/MiB} MiB for preview + source-bytes{clamp}{source}.` where `{clamp}` is
///   ` (requested {requested}% clamped to {percent}%; allowed {minimum_cache_percent(physical, window)}-90%)` only
///   when the percent changed;
/// * otherwise: `clamped = max(1, clamp_preview_to_physical_memory(requested, physical, source))`;
///   `Memory budgets: preview cache {clamped/MiB} MiB` + (` (physical RAM unknown: byte budget used)` when
///   `physical <= 0`) + (` (clamped from {requested/MiB} MiB to 50% of physical RAM)` when `clamped != requested`) +
///   `{source}` + `.`;
///
/// `{source}` = `, source-bytes cache off` for `None`, else `, source-bytes cache {source/MiB} MiB`; `source` = the
/// capacity or 0. `window` `None` = `PreloadWindow::DEFAULT`. Division truncates toward zero (C# `long /`).
pub fn resolve_capacity(
    requested_bytes: i64,
    ram_percent: Option<i32>,
    physical_bytes: i64,
    source_bytes_capacity: Option<i64>,
    preload_window: Option<PreloadWindow>,
) -> (i64, String) {
    let source = source_bytes_capacity.unwrap_or(0);
    // Trap 8: `None` prints "off", `Some(0)` prints "0 MiB".
    let source_part = match source_bytes_capacity {
        None => ", source-bytes cache off".to_owned(),
        Some(_) => format!(", source-bytes cache {} MiB", source / MIB),
    };
    if let Some(requested_percent) = ram_percent
        && physical_bytes > 0
    {
        // The percent floor follows the configured preload window.
        let window = preload_window.unwrap_or(PreloadWindow::DEFAULT);
        let percent = ram_budget::clamp_cache_percent(requested_percent, physical_bytes, window);
        // Cannot fail (physical > 0); an impossible error takes the byte branch instead of panicking.
        if let Ok(capacity) = ram_budget::preview_bytes_for_percent(percent, physical_bytes, source, window) {
            let clamp_part = if percent != requested_percent {
                format!(
                    " (requested {requested_percent}% clamped to {percent}%; allowed {}-{MAX_IMAGE_CACHE_RAM_PERCENT}%)",
                    ram_budget::minimum_cache_percent(physical_bytes, window)
                )
            } else {
                String::new()
            };
            let line = format!(
                "Memory budgets: preview cache {} MiB; cache share {percent}% of {} MiB physical RAM = {} MiB for preview + source-bytes{clamp_part}{source_part}.",
                capacity / MIB,
                physical_bytes / MIB,
                ram_budget::bytes_for_percent(percent, physical_bytes) / MIB
            );
            return (capacity, line);
        }
    }

    let clamped = ram_budget::clamp_preview_to_physical_memory(requested_bytes, physical_bytes, source).max(1);
    let reason = if physical_bytes <= 0 {
        " (physical RAM unknown: byte budget used)"
    } else {
        ""
    };
    let clamp_part = if clamped != requested_bytes {
        format!(" (clamped from {} MiB to 50% of physical RAM)", requested_bytes / MIB)
    } else {
        String::new()
    };
    let line = format!(
        "Memory budgets: preview cache {} MiB{reason}{clamp_part}{source_part}.",
        clamped / MIB
    );
    (clamped, line)
}

/// White-box tests: the epoch (INV-2) and the in-flight table are `pub(crate)`, so integration tests cannot
/// reach them. The public-API twins live in `tests/preview_service_state.rs`.
#[cfg(test)]
mod white_box_tests {
    use super::*;
    use crate::decode_types::{DecodeRequest, DecodedImage, DecodedImageOptions, ImageInfo, PixelLease, PlatformImage};
    use crate::pixels::{PixelBuffer, PixelLayout};
    use pr_core::abstractions::NullLog;
    use pr_test_support::TempRoot;

    /// Decoder that is never asked to decode: the white-box tests build keys and publish images only.
    #[derive(Debug)]
    struct NullDecoder;

    impl ImageDecoder for NullDecoder {
        fn decode(&self, _request: &DecodeRequest) -> Result<Arc<dyn DecodedImageView>, DecodeError> {
            Err(DecodeError::InvalidOperation {
                message: "NullDecoder was asked to decode".to_owned(),
            })
        }

        fn read_info(&self, _path: &str) -> Result<ImageInfo, DecodeError> {
            Err(DecodeError::InvalidOperation {
                message: "NullDecoder was asked to read info".to_owned(),
            })
        }
    }

    #[derive(Debug)]
    struct NullCodec;

    impl PlatformImageCodec for NullCodec {
        fn name(&self) -> &'static str {
            "null"
        }

        fn image_from_pixels(&self, _pixels: PixelBuffer) -> Result<PlatformImage, DecodeError> {
            Err(DecodeError::InvalidOperation {
                message: "NullCodec".to_owned(),
            })
        }

        fn to_pixels<'a>(&self, _platform_image: &'a PlatformImage) -> Result<PixelLease<'a>, DecodeError> {
            Err(DecodeError::InvalidOperation {
                message: "NullCodec".to_owned(),
            })
        }
    }

    #[derive(Debug)]
    struct NullPayloadCodec;

    impl PreviewPayloadCodec for NullPayloadCodec {
        fn encode_jpeg(&self, _pixels: &PixelBuffer, _quality: i32, _out: &mut dyn io::Write) -> io::Result<()> {
            Err(io::Error::other("NullPayloadCodec"))
        }

        fn decode_jpeg(
            &self,
            _payload: &[u8],
            _layout: PixelLayout,
            _expected_width: i32,
            _expected_height: i32,
        ) -> Result<PixelBuffer, PreviewCacheError> {
            Err(PreviewCacheError::InvalidData("NullPayloadCodec".to_owned()))
        }
    }

    fn service(root: &TempRoot) -> PreviewImageService {
        let mut config = PreviewServiceConfig::new(
            Arc::new(ReviewMetrics::new()),
            Arc::new(|| false),
            Arc::new(|| DecodeBox::new(512, 512)),
            Arc::new(NullCodec),
            Arc::new(NullPayloadCodec),
        );
        config.capacity_bytes = 64 * 1024 * 1024;
        config.disk_cache_directory = Some(root.path().to_path_buf());
        config.disable_disk_cache_override = Some(true);
        config.decoder = Some(Arc::new(NullDecoder));
        config.physical_memory_bytes = 32 * 1024 * 1024 * 1024;
        config.log = Some(Arc::new(NullLog));
        PreviewImageService::new(config).expect("the service builds")
    }

    fn source(root: &TempRoot) -> String {
        let path = root.join("a.jpg");
        std::fs::write(&path, [1u8, 2, 3, 4]).expect("write source file");
        path.to_string_lossy().into_owned()
    }

    fn image() -> PreviewImage {
        let pixels = PixelBuffer::allocate(4, 4, PixelLayout::Bgr32).expect("test buffer");
        let options = DecodedImageOptions {
            downscaled: false,
            orientation: 1,
            actual_backend: DecoderBackend::Wpf,
            original_width: 0,
            original_height: 0,
            exif: None,
            is_degraded_fallback: false,
        };
        let image = DecodedImage::new(PlatformImage::Pixels(Arc::new(pixels)), 4, 4, 64, options).expect("test image");
        Arc::new(image)
    }

    // Regression : an earlier decode publishes/removes its registration after this caller's
    // optimistic RAM miss but before it acquires the in-flight lock.
    #[test]
    fn completed_preview_between_ram_miss_and_registration_is_reused() {
        let root = TempRoot::new("preview-registration-published");
        let path = source(&root);
        let service = service(&root);
        let key = service.get_current_cache_key(&path).expect("key");
        assert!(service.inner.cache.try_get(&key).is_none());
        let published = image();
        assert!(
            service
                .inner
                .publish_if_current(key.clone(), Arc::clone(&published), service.inner.current_epoch())
        );
        let handle =
            service
                .inner
                .get_preview_after_cache_miss(&path, &key, false, Duration::ZERO, &CancelToken::none());
        let actual = handle
            .wait_timeout(Duration::from_secs(5))
            .expect("bounded result")
            .expect("cached image");
        assert!(Arc::ptr_eq(&actual, &published));
        let metrics = service.inner.metrics.snapshot();
        assert_eq!(metrics.cache_hits, 1);
        assert_eq!(metrics.cache_misses, 0);
        assert_eq!(metrics.source_reads, 0);
        assert!(!service.has_inflight_preview(&key));
    }

    // Rust-only: INV-2, a publish that started under the epoch before clear_cache is refused, the current epoch publishes.
    #[test]
    fn clear_cache_bumps_the_epoch_so_publish_if_current_refuses_the_old_epoch() {
        let root = TempRoot::new("preview-white-box-epoch");
        let path = source(&root);
        let service = service(&root);
        let key = service.get_current_cache_key(&path).expect("key");
        let old_epoch = service.inner.current_epoch();

        service.clear_cache();

        assert!(!service.inner.publish_if_current(key.clone(), image(), old_epoch));
        assert_eq!(service.cache_count(), 0);
        let current = service.inner.current_epoch();
        assert!(service.inner.publish_if_current(key, image(), current));
        assert_eq!(service.cache_count(), 1);
    }

    // Rust-only: INV-2, evicting one path never bumps the epoch, so no other path's in-flight decode is dropped.
    #[test]
    fn evict_cached_path_does_not_bump_the_epoch() {
        let root = TempRoot::new("preview-white-box-evict-epoch");
        let path = source(&root);
        let service = service(&root);
        let before = service.inner.current_epoch();

        service.evict_cached_path(&path, None).expect("evict");

        assert_eq!(service.inner.current_epoch(), before);
    }

    // Rust-only: an in-flight load is registered under (key, epoch); after a clear the old epoch no longer counts.
    #[test]
    fn has_inflight_preview_is_keyed_by_the_current_epoch() {
        let root = TempRoot::new("preview-white-box-inflight");
        let path = source(&root);
        let service = service(&root);
        let key = service.get_current_cache_key(&path).expect("key");
        let epoch = service.inner.current_epoch();
        let cell = Arc::new(handle::LoadCell::new());
        service
            .inner
            .in_flight
            .lock()
            .expect("in-flight table")
            .insert((key.clone(), epoch), cell);
        assert!(service.has_inflight_preview(&key));

        service.clear_cache();

        assert!(!service.has_inflight_preview(&key));
    }

    // ---- the cache seeded white-box with a local `DecodedImageView` ----

    /// A cached preview whose `estimated_bytes` is chosen by the test.
    struct FakeImage {
        platform: PlatformImage,
        bytes: i64,
    }

    impl DecodedImageView for FakeImage {
        fn pixel_width(&self) -> i32 {
            4
        }
        fn pixel_height(&self) -> i32 {
            4
        }
        fn downscaled(&self) -> bool {
            false
        }
        fn orientation(&self) -> i32 {
            1
        }
        fn estimated_bytes(&self) -> i64 {
            self.bytes
        }
        fn platform_image(&self) -> &PlatformImage {
            &self.platform
        }
    }

    fn fake(bytes: i64) -> PreviewImage {
        let pixels = PixelBuffer::allocate(4, 4, PixelLayout::Bgr32).expect("test buffer");
        Arc::new(FakeImage {
            platform: PlatformImage::Pixels(Arc::new(pixels)),
            bytes,
        })
    }

    fn file(root: &TempRoot, name: &str) -> String {
        let path = root.join(name);
        std::fs::write(&path, [1u8, 2, 3, 4]).expect("write source file");
        path.to_string_lossy().into_owned()
    }

    fn publish(service: &PreviewImageService, key: &ImageCacheKey, image: &PreviewImage) {
        let epoch = service.inner.current_epoch();
        assert!(service.inner.publish_if_current(key.clone(), image.clone(), epoch));
    }

    // C# `CacheCount` / `CacheBytes` / `TryGetCachedPreview` x2 / `IPreloadTarget.CachedPreviewBytes` over a seeded cache.
    #[test]
    fn seeded_cache_reports_count_bytes_and_hits() {
        let root = TempRoot::new("preview-white-box-reads");
        let path_a = file(&root, "a.jpg");
        let path_b = file(&root, "b.jpg");
        let service = service(&root);
        let key_a = service.get_current_cache_key(&path_a).expect("key a");
        let key_b = service.get_current_cache_key(&path_b).expect("key b");
        let other_box = service
            .get_current_cache_key_for_box(&path_a, DecodeBox::new(300, 200))
            .expect("key a, other box");
        let image_a = fake(100);
        let image_b = fake(250);
        assert_eq!(service.cache_count(), 0);
        assert_eq!(service.cache_bytes(), 0);

        publish(&service, &key_a, &image_a);
        publish(&service, &key_b, &image_b);

        assert_eq!(service.cache_count(), 2);
        assert_eq!(service.cache_bytes(), 350);
        let hit = service.try_get_cached_preview(&key_a).expect("a is cached");
        assert!(Arc::ptr_eq(&hit, &image_a));
        let hit = service
            .try_get_cached_preview_path(&path_b)
            .expect("b is cached by path");
        assert!(Arc::ptr_eq(&hit, &image_b));
        assert_eq!(service.cached_preview_bytes(&key_a), Some(100));
        assert_eq!(service.cached_preview_bytes(&key_b), Some(250));
        assert!(service.try_get_cached_preview(&other_box).is_none());
        assert_eq!(service.cached_preview_bytes(&other_box), None);
    }

    // C# `EvictCachedPath`: only the evicted path's entries go (every box), the callback gets the normalized path once,
    // the epoch and other paths' original dimensions are kept; the evicted path's dimensions are removed.
    #[test]
    fn evict_cached_path_removes_only_that_paths_entries_and_calls_back() {
        let root = TempRoot::new("preview-white-box-evict");
        let path_a = file(&root, "a.jpg");
        let path_b = file(&root, "b.jpg");
        let service = service(&root);
        let key_a = service.get_current_cache_key(&path_a).expect("key a");
        let key_a_small = service
            .get_current_cache_key_for_box(&path_a, DecodeBox::new(128, 128))
            .expect("key a, small box");
        let key_b = service.get_current_cache_key(&path_b).expect("key b");
        let image_b = fake(70);
        publish(&service, &key_a, &fake(10));
        publish(&service, &key_a_small, &fake(20));
        publish(&service, &key_b, &image_b);
        service
            .inner
            .original_dimensions
            .set(ImageCacheKey::create_original(&key_a), (6000, 4000));
        service
            .inner
            .original_dimensions
            .set(ImageCacheKey::create_original(&key_b), (3000, 2000));
        let epoch = service.inner.current_epoch();
        let seen = Mutex::new(Vec::<String>::new());
        let callback = |normalized: &str| lock(&seen).push(normalized.to_owned());

        service
            .evict_cached_path(&path_a.to_lowercase(), Some(&callback))
            .expect("evict");

        assert_eq!(service.cache_count(), 1);
        assert_eq!(service.cache_bytes(), 70);
        assert!(service.try_get_cached_preview(&key_a).is_none());
        assert!(service.try_get_cached_preview(&key_a_small).is_none());
        let kept = service.try_get_cached_preview(&key_b).expect("b is kept");
        assert!(Arc::ptr_eq(&kept, &image_b));
        assert_eq!(*lock(&seen), vec![key_a.path().to_owned()]);
        assert_eq!(service.inner.current_epoch(), epoch);
        assert_eq!(service.try_get_known_original_dimensions(&key_a), None);
        assert_eq!(service.try_get_known_original_dimensions(&key_b), Some((3000, 2000)));
    }

    // C#: PreviewImageServiceGapTests2.EvictCachedPath_DropsOnlyThatPathsOriginalDimensions
    #[test]
    fn evict_cached_path_drops_only_that_paths_original_dimensions() {
        let root = TempRoot::new("preview-evict-original-dimensions");
        let path_a = root.join("dim-a.jpg");
        let path_b = root.join("dim-b.jpg");
        std::fs::write(&path_a, [1u8, 2, 3]).expect("write image a");
        std::fs::write(&path_b, [1u8, 2, 3, 4]).expect("write image b");
        let path_a = path_a.to_string_lossy().into_owned();
        let path_b = path_b.to_string_lossy().into_owned();
        let service = service(&root);
        let key_a = service.get_current_cache_key(&path_a).expect("key a");
        let key_b = service.get_current_cache_key(&path_b).expect("key b");
        service
            .inner
            .original_dimensions
            .set(ImageCacheKey::create_original(&key_a), (6000, 4000));
        service
            .inner
            .original_dimensions
            .set(ImageCacheKey::create_original(&key_b), (3000, 2000));

        service.evict_cached_path(&path_a, None).expect("evict a");

        assert_eq!(None, service.try_get_known_original_dimensions(&key_a));
        assert_eq!(Some((3000, 2000)), service.try_get_known_original_dimensions(&key_b));
    }

    // C# `TryGetKnownOriginalDimensions`: looked up under `ImageCacheKey.CreateOriginal(currentKey)`; cleared by
    // `ClearCache`.
    #[test]
    fn known_original_dimensions_are_read_under_the_original_key() {
        let root = TempRoot::new("preview-white-box-dims");
        let path_a = file(&root, "a.jpg");
        let path_b = file(&root, "b.jpg");
        let service = service(&root);
        let key_a = service.get_current_cache_key(&path_a).expect("key a");
        let key_b = service.get_current_cache_key(&path_b).expect("key b");
        assert_eq!(service.try_get_known_original_dimensions(&key_a), None);

        service
            .inner
            .original_dimensions
            .set(ImageCacheKey::create_original(&key_a), (6000, 4000));

        assert_eq!(service.try_get_known_original_dimensions(&key_a), Some((6000, 4000)));
        assert_eq!(service.try_get_known_original_dimensions(&key_b), None);
        service.clear_cache();
        assert_eq!(service.try_get_known_original_dimensions(&key_a), None);
    }

    // INV-2 with a local image: publish under the current epoch stores, every clear bumps by one and empties the cache,
    // an old epoch is refused, and the epoch wraps at `i64::MAX`.
    #[test]
    fn publish_if_current_and_clear_cache_follow_the_epoch() {
        let root = TempRoot::new("preview-white-box-epoch-fake");
        let path = file(&root, "a.jpg");
        let service = service(&root);
        let key = service.get_current_cache_key(&path).expect("key");
        assert_eq!(service.inner.current_epoch(), 0);

        assert!(service.inner.publish_if_current(key.clone(), fake(40), 0));
        assert_eq!(service.cache_count(), 1);
        assert_eq!(service.cache_bytes(), 40);
        assert!(!service.inner.publish_if_current(key.clone(), fake(40), 1));
        assert!(!service.inner.publish_if_current(key.clone(), fake(40), -1));

        service.clear_cache();
        assert_eq!(service.inner.current_epoch(), 1);
        assert_eq!(service.cache_count(), 0);
        assert_eq!(service.cache_bytes(), 0);
        assert!(!service.inner.publish_if_current(key.clone(), fake(40), 0));
        assert_eq!(service.cache_count(), 0);

        service.clear_cache();
        assert_eq!(service.inner.current_epoch(), 2);
        assert!(service.inner.publish_if_current(key, fake(40), 2));
        assert_eq!(service.cache_count(), 1);

        service.inner.cache_epoch.store(i64::MAX, Ordering::SeqCst);
        service.clear_cache();
        assert_eq!(service.inner.current_epoch(), i64::MIN);
        assert_eq!(service.cache_count(), 0);
    }

    // C# `ActiveViewerDecodes` reads the counter the decode path maintains.
    #[test]
    fn active_viewer_decodes_reads_the_counter() {
        let root = TempRoot::new("preview-white-box-active");
        let service = service(&root);
        service.inner.active_viewer_decodes.store(3, Ordering::SeqCst);
        assert_eq!(service.active_viewer_decodes(), 3);
    }

    /// How long a gated action is given to (wrongly) run while the test holds the lifecycle gate.
    const GATE_PROBE: Duration = Duration::from_millis(500);

    /// Runs `action` on a helper thread and returns the channel its result arrives on, once the helper is running.
    fn on_helper<T: Send + 'static>(action: impl FnOnce() -> T + Send + 'static) -> std::sync::mpsc::Receiver<T> {
        let (sender, receiver) = std::sync::mpsc::channel();
        let (started_sender, started) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = started_sender.send(());
            let _ = sender.send(action());
        });
        started
            .recv_timeout(Duration::from_secs(10))
            .expect("the helper thread started");
        receiver
    }

    // INV-2: the epoch compare of `publish_if_current` happens under the lifecycle gate. A publisher that started under
    // epoch 0 and reaches the gate while a clear holds it must see the bumped epoch afterwards and refuse (a compare
    // before taking the gate, or no gate at all, would store the stale image).
    #[test]
    fn publish_if_current_compares_the_epoch_under_the_lifecycle_gate() {
        let root = TempRoot::new("preview-white-box-publish-gate");
        let path = file(&root, "a.jpg");
        let service = Arc::new(service(&root));
        let key = service.get_current_cache_key(&path).expect("key");
        let gate = lock(&service.inner.lifecycle_gate);
        let worker = service.clone();
        let published = on_helper(move || worker.inner.publish_if_current(key, fake(10), 0));

        // Time for the publisher to reach the gate (a compare before the gate has seen epoch 0 by then).
        assert!(
            published.recv_timeout(GATE_PROBE).is_err(),
            "publish ran without the gate"
        );
        // What `clear_cache` does under the gate.
        service.inner.bump_epoch_under_gate();
        service.inner.cache.clear();
        drop(gate);

        let stored = published
            .recv_timeout(Duration::from_secs(10))
            .expect("publish returned");
        assert!(!stored, "a publish of the old epoch was stored after the clear");
        assert_eq!(service.cache_count(), 0);
    }

    // INV-2: `clear_cache` bumps the epoch and empties the RAM cache only under the lifecycle gate.
    #[test]
    fn clear_cache_bumps_and_clears_under_the_lifecycle_gate() {
        let root = TempRoot::new("preview-white-box-clear-gate");
        let path = file(&root, "a.jpg");
        let service = Arc::new(service(&root));
        let key = service.get_current_cache_key(&path).expect("key");
        publish(&service, &key, &fake(10));
        let gate = lock(&service.inner.lifecycle_gate);
        let worker = service.clone();
        let cleared = on_helper(move || worker.clear_cache());

        assert!(
            cleared.recv_timeout(GATE_PROBE).is_err(),
            "clear_cache ran without the gate"
        );
        assert_eq!(service.inner.current_epoch(), 0);
        assert_eq!(service.cache_count(), 1);
        drop(gate);

        cleared
            .recv_timeout(Duration::from_secs(10))
            .expect("clear_cache returned");
        assert_eq!(service.inner.current_epoch(), 1);
        assert_eq!(service.cache_count(), 0);
    }

    // C# `EvictCachedPath`: the removal and the `alsoInvalidate` callback run inside the lifecycle lock.
    #[test]
    fn evict_cached_path_removes_and_calls_back_under_the_lifecycle_gate() {
        let root = TempRoot::new("preview-white-box-evict-gate");
        let path = file(&root, "a.jpg");
        let service = Arc::new(service(&root));
        let key = service.get_current_cache_key(&path).expect("key");
        publish(&service, &key, &fake(10));
        let calls = Arc::new(AtomicI32::new(0));
        let gate = lock(&service.inner.lifecycle_gate);
        let worker = service.clone();
        let counter = calls.clone();
        let evicted = on_helper(move || {
            let callback = |_: &str| {
                counter.fetch_add(1, Ordering::SeqCst);
            };
            worker.evict_cached_path(&path, Some(&callback)).is_ok()
        });

        assert!(evicted.recv_timeout(GATE_PROBE).is_err(), "evict ran without the gate");
        assert_eq!(service.cache_count(), 1);
        assert_eq!(calls.load(Ordering::SeqCst), 0);
        drop(gate);

        assert!(evicted.recv_timeout(Duration::from_secs(10)).expect("evict returned"));
        assert_eq!(service.cache_count(), 0);
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }

    // Semantics 12 (no C# twin): dropping the service completes the persist queue, so the persist workers drain it, exit
    // and release the shared state. Without the `complete()` the workers would block in `pop` forever and keep it alive.
    #[test]
    fn dropping_the_service_completes_the_persist_queue_so_the_workers_release_the_state() {
        let root = TempRoot::new("preview-white-box-drop");
        let service = service(&root);
        let state = Arc::downgrade(&service.inner);

        drop(service);

        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while state.upgrade().is_some() && std::time::Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            state.upgrade().is_none(),
            "the persist workers still hold the service state 10 s after the drop"
        );
    }
}

// ---- PreloadTarget adapter ------------------------------------------------

/// C# `IPreloadTarget` implemented by `PreviewImageService`: an ADAPTER over the inherent methods, not a pure
/// delegation (the trait is blocking and maps errors by kind, see `preview_error_to_decode_error`). Where a trait
/// method and an inherent method share a name the call is written `PreviewImageService::name(self, ..)`, so the
/// inherent body is always the one called.
impl PreloadTarget for PreviewImageService {
    /// C# `TryGetCachedPreview(string path)`: `try_get_cached_preview_path(path).is_some()`.
    fn try_get_cached_preview_for_path(&self, path: &str) -> bool {
        self.try_get_cached_preview_path(path).is_some()
    }

    /// C# `TryGetCachedPreview(ImageCacheKey key)`: `try_get_cached_preview(key).is_some()`.
    fn try_get_cached_preview(&self, key: &ImageCacheKey) -> bool {
        PreviewImageService::try_get_cached_preview(self, key).is_some()
    }

    /// C# `PreloadAsync(path, ct)` awaited: a cancelled token is `Err(DecodeError::Canceled)` before any work; otherwise
    /// `get_preview_path(path).wait()` (the token is NOT passed on, as C# `GetPreviewAsync(path)`) with a new load run
    /// on this preload worker thread (`preload_on_this_thread`), `Ok(_) -> Ok(())`,
    /// and each error mapped by kind (`preview_error_to_decode_error`).
    fn preload(&self, path: &str, cancel: &CancelToken) -> Result<(), DecodeError> {
        if cancel.is_canceled() {
            return Err(DecodeError::Canceled);
        }
        let handle = match self.get_current_cache_key(path) {
            Ok(key) => self.inner.preload_on_this_thread(path, &key),
            Err(error) => PreviewHandle::ready(Err(PreviewError::Key(error))),
        };
        match handle.wait() {
            Ok(_) => Ok(()),
            Err(error) => Err(preview_error_to_decode_error(&error)),
        }
    }

    /// C# `GetCurrentCacheKey(string path)`.
    fn get_current_cache_key_for_path(&self, path: &str) -> Result<ImageCacheKey, KeyError> {
        PreviewImageService::get_current_cache_key(self, path).map_err(KeyError::from)
    }

    /// C# `GetCurrentCacheKey(CatalogEntry entry)`.
    fn get_current_cache_key(&self, entry: &CatalogEntry) -> Result<ImageCacheKey, KeyError> {
        self.get_current_cache_key_for_entry(entry).map_err(KeyError::from)
    }

    /// C# `CacheCount`: `cache_count() as i32`, saturating.
    fn cache_count(&self) -> i32 {
        i32::try_from(PreviewImageService::cache_count(self)).unwrap_or(i32::MAX)
    }

    /// C# `CacheBytes`.
    fn cache_bytes(&self) -> i64 {
        PreviewImageService::cache_bytes(self)
    }

    /// C# `ActiveViewerDecodes`.
    fn active_viewer_decodes(&self) -> i32 {
        PreviewImageService::active_viewer_decodes(self)
    }

    /// C# `CachedPreviewBytes(key)`.
    fn cached_preview_bytes(&self, key: &ImageCacheKey) -> Option<i64> {
        PreviewImageService::cached_preview_bytes(self, key)
    }

    /// C# `HasDiskCachedPreview(key)`.
    fn has_disk_cached_preview(&self, key: &ImageCacheKey) -> bool {
        PreviewImageService::has_disk_cached_preview(self, key)
    }
}

/// Rebuilds a [`DecodeError`] variant by variant (`DecodeError` is not `Clone`: it holds an `io::Error`). A
/// `WithSourceBytes` wrapper is peeled ([`DecodeError::kind`]): a preload never needs the attached bytes. `Io(e)` becomes
/// `io::Error::new(e.kind(), e.to_string())`.
fn rebuild_decode_error(error: &DecodeError) -> DecodeError {
    let mut rebuilt = rebuild_decode_error_kind(error.kind());
    if error.is_transient() {
        rebuilt = rebuilt.transient();
    }
    // The UI sentence (C# `Exception.Data`) survives the rebuild for every variant.
    match error.user_text() {
        Some(text) => rebuilt.with_user_text(Arc::clone(text)),
        None => rebuilt,
    }
}

fn rebuild_decode_error_kind(error: &DecodeError) -> DecodeError {
    match error {
        DecodeError::Busy { message } => DecodeError::Busy {
            message: message.clone(),
        },
        DecodeError::MemoryAdmission { message } => DecodeError::MemoryAdmission {
            message: message.clone(),
        },
        DecodeError::MissingCodec { message, user_text } => DecodeError::MissingCodec {
            message: message.clone(),
            user_text: user_text.clone(),
        },
        DecodeError::FileNotFound { message } => DecodeError::FileNotFound {
            message: message.clone(),
        },
        DecodeError::DirectoryNotFound { message } => DecodeError::DirectoryNotFound {
            message: message.clone(),
        },
        DecodeError::Canceled => DecodeError::Canceled,
        DecodeError::OutOfMemory { message } => DecodeError::OutOfMemory {
            message: message.clone(),
        },
        DecodeError::NotSupported {
            message,
            user_text,
            inner_hresult,
        } => DecodeError::NotSupported {
            message: message.clone(),
            user_text: user_text.clone(),
            inner_hresult: *inner_hresult,
        },
        DecodeError::InvalidCast { message } => DecodeError::InvalidCast {
            message: message.clone(),
        },
        DecodeError::Overflow { message } => DecodeError::Overflow {
            message: message.clone(),
        },
        DecodeError::Format { message } => DecodeError::Format {
            message: message.clone(),
        },
        DecodeError::InvalidData { message } => DecodeError::InvalidData {
            message: message.clone(),
        },
        DecodeError::Com { hresult, message } => DecodeError::Com {
            hresult: *hresult,
            message: message.clone(),
        },
        DecodeError::DllNotFound { message } => DecodeError::DllNotFound {
            message: message.clone(),
        },
        DecodeError::BadImageFormat { message } => DecodeError::BadImageFormat {
            message: message.clone(),
        },
        DecodeError::EntryPointNotFound { message } => DecodeError::EntryPointNotFound {
            message: message.clone(),
        },
        DecodeError::InvalidOperation { message } => DecodeError::InvalidOperation {
            message: message.clone(),
        },
        DecodeError::InvalidArgument { message } => DecodeError::InvalidArgument {
            message: message.clone(),
        },
        DecodeError::Disposed { message } => DecodeError::Disposed {
            message: message.clone(),
        },
        DecodeError::Io(io_error) => DecodeError::Io(io::Error::new(io_error.kind(), io_error.to_string())),
        DecodeError::Other { message } => DecodeError::Other {
            message: message.clone(),
        },
        // `kind()` never returns the wrapper; the arm keeps the match total without a panic path.
        wrapped @ (DecodeError::WithSourceBytes { .. }
        | DecodeError::Localized { .. }
        | DecodeError::Transient { .. }) => DecodeError::Other {
            message: wrapped.message(),
        },
    }
}

/// Maps the service's [`PreviewError`] to the blocking trait's [`DecodeError`] by kind, so the scheduler's catch arms
/// (`Busy`, `Canceled`, `MissingCodec`, `Io`, anything else) still match:
/// `is_canceled()` -> `Canceled`; `is_busy()` -> `Busy` (same message); `Decode(d)` -> the same variant and message;
/// every other `is_io_exception()` error -> `Io` with the `Display` text; `RawFullDecodeKey` -> `InvalidOperation`;
/// argument errors -> `InvalidArgument`; `DiskEntry(OutOfMemory)` -> `OutOfMemory`; the rest -> `Other` (their message).
fn preview_error_to_decode_error(error: &PreviewError) -> DecodeError {
    if error.is_canceled() {
        return DecodeError::Canceled;
    }
    let message = error.to_string();
    if error.is_busy() {
        return DecodeError::Busy { message };
    }
    match error {
        PreviewError::Decode(inner) => rebuild_decode_error(inner),
        PreviewError::RawFullDecodeKey => DecodeError::InvalidOperation { message },
        PreviewError::DiskEntry(inner) => match &**inner {
            PreviewCacheError::OutOfMemory(_) => DecodeError::OutOfMemory { message },
            _ => DecodeError::Other { message },
        },
        _ if error.is_io_exception() => {
            let kind = match error {
                PreviewError::Io(inner) => inner.kind(),
                PreviewError::SourceBytes(inner) => inner.io_kind().unwrap_or(io::ErrorKind::Other),
                PreviewError::Key(CacheKeyError::SourceNoLongerExists { .. }) => io::ErrorKind::NotFound,
                _ => io::ErrorKind::Other,
            };
            DecodeError::Io(io::Error::new(kind, message))
        }
        PreviewError::Key(CacheKeyError::InvalidPath(PathError::Argument))
        | PreviewError::InvalidPath(PathError::Argument)
        | PreviewError::SourceBytes(_) => DecodeError::InvalidArgument { message },
        _ => DecodeError::Other { message },
    }
}

#[cfg(test)]
mod preload_adapter_tests {
    use super::*;

    // No C# twin: `DecodeError` is not `Clone`, so the adapter rebuilds it; kind and message must survive.
    #[test]
    fn rebuild_decode_error_keeps_variant_and_message() {
        let busy = rebuild_decode_error(&DecodeError::busy_with("queue full"));
        assert!(matches!(&busy, DecodeError::Busy { message } if message == "queue full"));
        let canceled = rebuild_decode_error(&DecodeError::Canceled);
        assert!(matches!(canceled, DecodeError::Canceled));
        let missing = rebuild_decode_error(&DecodeError::missing_codec_with("no codec"));
        assert!(matches!(&missing, DecodeError::MissingCodec { message, .. } if message == "no codec"));
        let io_error = rebuild_decode_error(&DecodeError::Io(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "denied",
        )));
        assert!(
            matches!(&io_error, DecodeError::Io(e) if e.kind() == io::ErrorKind::PermissionDenied && e.to_string() == "denied")
        );
    }

    fn mapped(error: PreviewError) -> DecodeError {
        preview_error_to_decode_error(&error)
    }

    // No C# twin (the C# adapter lets the exception escape unchanged): the scheduler's catch arms are chosen by kind, so
    // each family of `PreviewError` must land on the `DecodeError` variant the matching C# catch would see.
    #[test]
    fn preview_error_mapping_canceled_forms_are_canceled() {
        assert!(matches!(mapped(PreviewError::Canceled), DecodeError::Canceled));
        assert!(matches!(
            mapped(PreviewError::Decode(Arc::new(DecodeError::Canceled))),
            DecodeError::Canceled
        ));
        assert!(matches!(
            mapped(PreviewError::DiskEntry(Arc::new(PreviewCacheError::Canceled))),
            DecodeError::Canceled
        ));
    }

    #[test]
    fn preview_error_mapping_busy_keeps_message() {
        let mapped = mapped(PreviewError::Decode(Arc::new(DecodeError::busy_with("queue full"))));
        assert!(matches!(&mapped, DecodeError::Busy { message } if message == "queue full"));
    }

    #[test]
    fn preview_error_mapping_decode_variants_are_preserved() {
        let missing = mapped(PreviewError::Decode(Arc::new(DecodeError::missing_codec_with(
            "no codec",
        ))));
        assert!(matches!(&missing, DecodeError::MissingCodec { message, .. } if message == "no codec"));
        let not_found = mapped(PreviewError::Decode(Arc::new(DecodeError::FileNotFound {
            message: "gone".to_owned(),
        })));
        assert!(matches!(&not_found, DecodeError::FileNotFound { message } if message == "gone"));
        let format = mapped(PreviewError::Decode(Arc::new(DecodeError::Format {
            message: "bad".to_owned(),
        })));
        assert!(matches!(&format, DecodeError::Format { message } if message == "bad"));
        let wrapped = mapped(PreviewError::Decode(Arc::new(DecodeError::WithSourceBytes {
            error: Box::new(DecodeError::InvalidData {
                message: "corrupt".to_owned(),
            }),
            bytes: crate::decode_types::DecodeFailureSourceBytes::none(),
        })));
        assert!(matches!(&wrapped, DecodeError::InvalidData { message } if message == "corrupt"));
    }

    #[test]
    fn preview_error_mapping_io_family_is_io_with_kind() {
        let io_error = mapped(PreviewError::Io(Arc::new(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "denied",
        ))));
        assert!(
            matches!(&io_error, DecodeError::Io(e) if e.kind() == io::ErrorKind::PermissionDenied && e.to_string() == "denied")
        );
        let changed = mapped(PreviewError::SourceChanged {
            path: "a.jpg".to_owned(),
            phase: SourceChangePhase::Decode,
        });
        assert!(matches!(&changed, DecodeError::Io(e) if e.to_string() == "Image source changed during decode: a.jpg"));
        let gone = mapped(PreviewError::Key(CacheKeyError::SourceNoLongerExists {
            full_name: "a.jpg".to_owned(),
        }));
        assert!(matches!(&gone, DecodeError::Io(e) if e.kind() == io::ErrorKind::NotFound));
        let too_long = mapped(PreviewError::InvalidPath(PathError::TooLong));
        assert!(matches!(&too_long, DecodeError::Io(_)));
        let key_too_long = mapped(PreviewError::Key(CacheKeyError::InvalidPath(PathError::TooLong)));
        assert!(matches!(&key_too_long, DecodeError::Io(_)));
        let bytes_io = mapped(PreviewError::SourceBytes(SourceBytesError::Io(Arc::new(
            io::Error::new(io::ErrorKind::UnexpectedEof, "eof"),
        ))));
        assert!(matches!(&bytes_io, DecodeError::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof));
    }

    #[test]
    fn preview_error_mapping_argument_and_other_families() {
        let blank = mapped(PreviewError::Key(CacheKeyError::InvalidPath(PathError::Argument)));
        assert!(matches!(&blank, DecodeError::InvalidArgument { .. }));
        let blank_path = mapped(PreviewError::InvalidPath(PathError::Argument));
        assert!(matches!(&blank_path, DecodeError::InvalidArgument { .. }));
        let bytes_arg = mapped(PreviewError::SourceBytes(SourceBytesError::Argument {
            param_name: "path",
        }));
        assert!(matches!(&bytes_arg, DecodeError::InvalidArgument { message } if message.contains("path")));
        let raw = mapped(PreviewError::RawFullDecodeKey);
        assert!(
            matches!(&raw, DecodeError::InvalidOperation { message } if message == PreviewError::RAW_FULL_DECODE_KEY_MESSAGE)
        );
        let oom = mapped(PreviewError::DiskEntry(Arc::new(PreviewCacheError::OutOfMemory(
            "no memory".to_owned(),
        ))));
        assert!(matches!(&oom, DecodeError::OutOfMemory { message } if message.contains("no memory")));
        let other_disk = mapped(PreviewError::DiskEntry(Arc::new(PreviewCacheError::InvalidData(
            "x".to_owned(),
        ))));
        assert!(matches!(&other_disk, DecodeError::Other { .. }));
        let panicked = mapped(PreviewError::Panicked("boom".to_owned()));
        assert!(matches!(&panicked, DecodeError::Other { message } if message.contains("boom")));
        let spawn = mapped(PreviewError::Spawn(Arc::new(io::Error::other("no thread"))));
        assert!(matches!(&spawn, DecodeError::Other { .. }));
    }

    // No C# twin: every variant survives the rebuild with its message (DecodeError is not Clone).
    #[test]
    fn rebuild_decode_error_covers_every_variant() {
        let m = || "m".to_owned();
        for error in [
            DecodeError::MemoryAdmission { message: m() },
            DecodeError::DirectoryNotFound { message: m() },
            DecodeError::OutOfMemory { message: m() },
            DecodeError::NotSupported {
                message: m(),
                user_text: None,
                inner_hresult: Some(-5),
            },
            DecodeError::InvalidCast { message: m() },
            DecodeError::Overflow { message: m() },
            DecodeError::Com {
                hresult: -5,
                message: m(),
            },
            DecodeError::DllNotFound { message: m() },
            DecodeError::BadImageFormat { message: m() },
            DecodeError::EntryPointNotFound { message: m() },
            DecodeError::InvalidOperation { message: m() },
            DecodeError::InvalidArgument { message: m() },
            DecodeError::Disposed { message: m() },
            DecodeError::Other { message: m() },
        ] {
            let rebuilt = rebuild_decode_error(&error);
            assert_eq!(
                std::mem::discriminant(&rebuilt),
                std::mem::discriminant(&error),
                "{error:?}"
            );
            assert_eq!(rebuilt.to_string(), error.to_string());
        }
        let com = rebuild_decode_error(&DecodeError::Com {
            hresult: -5,
            message: m(),
        });
        assert!(matches!(com, DecodeError::Com { hresult: -5, .. }));
    }
}
