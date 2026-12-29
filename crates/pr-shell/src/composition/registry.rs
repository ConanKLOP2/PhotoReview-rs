//! Port of `PhotoReview.App.Shared/Composition/SharedServiceRegistration.cs` (243 lines, C# baseline `d92d6aae`) minus the transient view-model block (`main_view_model`), and of `PhotoReview.App/Composition/AppHost.cs` (folded in: `graph::production_graph_builder_with`).
//! No DI container: [`SharedServices`] is a cheap `Clone + Send + Sync` handle (`Arc`) with ONE accessor per C# `AddSingleton`. Each accessor builds its service on FIRST CALL and caches it (C# singletons are lazy; start-up cost and the order of settings reads depend on that): nothing is built by [`SharedServices::build`].
//! The transient C# registrations (`ViewerState`, `CompareViewModel`, `ReviewCatalog`, `GenerationClock`, `MainViewModel`) are `!Send` or per-view-model and live in `main_view_model::create_main_view_model`; the test `shared_registrations_are_all_mapped` pins the map.
use std::error::Error;
use std::fmt;
use std::sync::{Arc, Mutex, OnceLock};

use pr_app::coordinators::develop::StoreEditSource;
use pr_app::coordinators::lens_lookup::{LensAnswers, LensBackend};
use pr_app::coordinators::metadata_index::{ExifReaders, PhotoMetadataSource};
use pr_app::coordinators::traits::IMoveOverride;
use pr_app::misc::file_hash::FileHashService;
use pr_app::presenters::settings::load::SharedLocalization;
use pr_app::services::preview_state::PreviewStateContext;
use pr_app::services::viewport_size_source::ViewportSizeSource;
use pr_core::abstractions::{
    Clock, DisplayClock, ExplorerOrderProvider, FileSystem, KeyNameValidator, LiveOperationRegistry, Log, MemoryProbe,
    NaturalComparer, RecycleBin, SourceReader,
};
use pr_core::app_paths::AppPaths;
use pr_core::catalog::types::{JPEG_EXTENSIONS, LatestExplorerSnapshot, extension_in, get_extension};
use pr_core::diagnostics::metrics::ReviewMetrics;
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::recovery_retry::RecoveryRetryService;
use pr_core::file_actions::service::{CarrySidecars, FileActionService};
use pr_core::file_actions::undo::UndoService;
use pr_core::lens::LensStore;
use pr_core::session::store::SessionStore;
use pr_core::session::writer::SessionWriter;
use pr_core::settings::metadata_settings::MetadataSettingsFile;
use pr_core::settings::perf_options;
use pr_core::settings::store::SettingsStore;
use pr_imaging::cache::source_bytes::{SourceBytesCache, SourceBytesCachePolicy};
use pr_imaging::cache::thumbnails::ThumbnailCache;
use pr_imaging::decode_types::SourceBytes;
use pr_imaging::decoder_traits::{ImageDecoder, ImageDecoderFactory};
use pr_imaging::metadata_reader::{ExifRead, JpegHeaderExifReader, exif_from_jpeg_bytes};
use pr_imaging::preload::scheduler::{EntriesSnapshotFn, PreloadScheduler, SnapshotVersionFn};
use pr_imaging::service::PreviewImageService;

use super::ai::production_upscaler;
use super::contracts::SharedServiceOptions;
use super::decoders::{DecoderDeps, denoised_source, linear_decoder, raw_frames};
use super::exporter::{WicJpegExporter, full_raw_decode};
use super::merger::{WicMerger, trim_previews};
use super::platform::PlatformServices;
use super::reduced_picture::ReducedPictures;

/// The WebP/HEIC and RAW routing around every decoder of the app; `webp` decodes what the routing takes for WebP/HEIC.
pub(super) fn routing_decorator(
    deps: DecoderDeps,
    webp: Arc<dyn ImageDecoder>,
    webp_heic_enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    raw_enabled: Arc<dyn Fn() -> bool + Send + Sync>,
    source_bytes_cache: Option<Arc<SourceBytesCache>>,
) -> pr_imaging::factory::DecoderDecorator {
    let codecs: Arc<dyn Fn() -> pr_imaging::webp_heic::WicCodecSupport + Send + Sync> =
        Arc::new(|| pr_platform_win::wic::availability::current().clone());
    Arc::new(move |_backend, standard| {
        let texts: Arc<dyn pr_imaging::webp_heic::WebpHeicTexts> = Arc::new(super::texts::LocalizedTexts);
        let standard: Arc<dyn ImageDecoder> = Arc::new(pr_imaging::webp_heic::WebpHeicRoutingDecoder::new(
            standard,
            Arc::clone(&webp),
            Arc::clone(&webp_heic_enabled),
            Arc::clone(&codecs),
            texts,
            None,
        ));
        let raw = super::factories::create_raw_decoder(Arc::clone(&standard), source_bytes_cache.clone(), &deps);
        let raw_texts: Arc<dyn pr_imaging_raw::routing::RawRoutingTexts> = Arc::new(super::texts::LocalizedTexts);
        let routed: Arc<dyn ImageDecoder> = Arc::new(pr_imaging_raw::routing::FormatRoutingDecoder::new(
            standard,
            Arc::new(raw),
            Arc::clone(&raw_enabled),
            raw_texts,
        ));
        routed
    })
}

/// The header readers of EXIF: no source-bytes cache, so a read evicts nothing.
pub(super) fn exif_readers(deps: &DecoderDeps) -> ExifReaders {
    let wic = Arc::new(pr_platform_win::wic::decoder::WicDirectDecoder::new(
        Arc::clone(&deps.codec),
        Some(Arc::clone(&deps.source_reader)),
        Arc::clone(&deps.memory_info),
    ));
    let standard: Arc<dyn ImageDecoder> = wic.clone();
    ExifReaders {
        jpeg: Arc::new(JpegHeaderExifReader::new(Arc::clone(&deps.source_reader))),
        raw: Arc::new(super::factories::create_raw_decoder(standard, None, deps)),
        other: wic,
    }
}

/// The Rust form of C# `AppHost.BuildServices(Action<IServiceCollection> overrides)` for ONE decoder-related override the integration tests use: receives the factory the registry built and returns the one to share.
pub type DecoderFactoryWrapper =
    Arc<dyn Fn(Arc<dyn ImageDecoderFactory>) -> Arc<dyn ImageDecoderFactory> + Send + Sync>;

/// C# `Func<Func<CatalogEntry[]>, Func<int>, PreloadScheduler>` (registration 42): `(entries snapshot, structural version)` -> a NEW scheduler built from the settings read NOW
/// (worker count, memory load limit, preload window, `full_folder_ram_threshold = preview_service.capacity_bytes()`).
pub type PreloadSchedulerFactory =
    Arc<dyn Fn(EntriesSnapshotFn, SnapshotVersionFn) -> Result<Arc<PreloadScheduler>, RegistryError> + Send + Sync>;

/// A lazily built service could not be created. A retained factory may also outlive its graph. Constructor errors include a blank cache directory or a thread that cannot start; the C#
/// container threw the same from `GetRequiredService`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RegistryError {
    /// The accessor name (`"preview_service"`).
    pub service: &'static str,
    /// The text of the underlying error.
    pub message: String,
}

impl fmt::Display for RegistryError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} could not be created: {}", self.service, self.message)
    }
}

impl Error for RegistryError {}

/// Everything [`SharedServices`] needs from outside (the arguments of `AddPhotoReviewShared` and the "overrides" a test adds after it). No hidden defaults: the graph builder fills it.
#[derive(Clone)]
pub struct SharedServiceInputs {
    /// C# `SharedServiceOptions` (09a): the platform codec, the optional Wpf provider (`None` on the Win32 host, NE-8) and the reserved thumbnail decoder.
    pub options: SharedServiceOptions,
    /// C# `IAppPaths`: `AppPaths::from_environment()` in production (`%LOCALAPPDATA%\PhotoReviewRs`, `PHOTOREVIEW_RS_DATA_ROOT`); a test passes a temp-root `AppPaths::new(..)`.
    pub paths: AppPaths,
    /// C# `ILog`: the process log (`GlobalLog`) in production.
    pub log: Arc<dyn Log>,
    /// C# `IClock`: `SystemClock` in production.
    pub clock: Arc<dyn Clock>,
    /// C# `ISourceReader`: `PhysicalSourceReader` in production; only the benchmark CLI replaces it.
    pub source_reader: Arc<dyn SourceReader>,
    /// The OS seams.
    pub platform: PlatformServices,
    /// Test seam: wraps the registry's `IImageDecoderFactory` (`GraphOverrides::decoder_wrapper`). `None` = the factory as built.
    pub decoder_wrapper: Option<DecoderFactoryWrapper>,
    /// C# `IMoveOverride`: `None` in production = files are moved for real; `Some` reaches `FileActionService` and `UndoService` through `into_move_override`.
    pub move_override: Option<Arc<dyn IMoveOverride>>,
}

impl fmt::Debug for SharedServiceInputs {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedServiceInputs").finish_non_exhaustive()
    }
}

/// Preload decode workers for this machine: the shipped default is lowered to the logical processor count (never below
/// 4, so reads of a slow disk still overlap); any other value is the user's choice and is kept.
fn preload_workers(setting: i32, processors: usize) -> i32 {
    if setting != perf_options::PRELOAD_WORKER_COUNT {
        return setting;
    }
    i32::try_from(processors.max(4)).map_or(setting, |limit| setting.min(limit))
}

/// A lazily built singleton that does NOT remember a failure: a build that returns `Err` leaves the cell empty, so the next call builds again (MS DI `AddSingleton`
/// does not cache a throwing factory either; a `OnceLock<Result<..>>` would keep a transient error, such as a thread that could not start, for the whole session).
/// Builds are serialised, so a success is built once; different cells use different locks and the build graph is acyclic.
struct RetryCell<T> {
    value: OnceLock<T>,
    building: Mutex<()>,
}

impl<T: Clone> RetryCell<T> {
    const fn new() -> Self {
        Self {
            value: OnceLock::new(),
            building: Mutex::new(()),
        }
    }

    fn get_or_try_init<E>(&self, build: impl FnOnce() -> Result<T, E>) -> Result<T, E> {
        if let Some(value) = self.value.get() {
            return Ok(value.clone());
        }
        let _building = self.building.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if let Some(value) = self.value.get() {
            return Ok(value.clone());
        }
        let built = build()?;
        Ok(self.value.get_or_init(|| built).clone())
    }
}

#[cfg(test)]
mod retry_cell_tests {
    use super::RetryCell;
    use std::cell::Cell;

    #[test]
    fn a_failed_build_is_not_remembered_and_the_next_call_builds_again() {
        let cell: RetryCell<u32> = RetryCell::new();
        let calls = Cell::new(0);
        let first: Result<u32, &str> = cell.get_or_try_init(|| {
            calls.set(calls.get() + 1);
            Err("transient")
        });
        assert_eq!(first, Err("transient"));
        let second: Result<u32, &str> = cell.get_or_try_init(|| {
            calls.set(calls.get() + 1);
            Ok(7)
        });
        assert_eq!(second, Ok(7));
        assert_eq!(calls.get(), 2);
    }

    #[test]
    fn a_successful_build_is_cached() {
        let cell: RetryCell<u32> = RetryCell::new();
        assert_eq!(cell.get_or_try_init(|| Ok::<_, ()>(1)), Ok(1));
        assert_eq!(cell.get_or_try_init(|| Ok::<_, ()>(2)), Ok(1));
    }
}

struct Inner {
    inputs: SharedServiceInputs,
    file_system: OnceLock<Arc<dyn FileSystem>>,
    settings_store: OnceLock<Arc<SettingsStore>>,
    key_names: OnceLock<Arc<dyn KeyNameValidator>>,
    session_store: OnceLock<Arc<SessionStore>>,
    session_writer: RetryCell<Arc<SessionWriter>>,
    localization: OnceLock<SharedLocalization>,
    journal: OnceLock<Arc<OperationJournal>>,
    file_action_service: OnceLock<Arc<FileActionService>>,
    undo_service: OnceLock<Arc<Mutex<UndoService>>>,
    recovery_retry: OnceLock<Arc<RecoveryRetryService>>,
    file_hash_service: RetryCell<Arc<FileHashService>>,
    metrics: OnceLock<Arc<ReviewMetrics>>,
    explorer_snapshot: OnceLock<Arc<LatestExplorerSnapshot>>,
    viewport_size_source: OnceLock<Arc<ViewportSizeSource>>,
    physical_memory_bytes: OnceLock<i64>,
    decoder_factory: RetryCell<Arc<dyn ImageDecoderFactory>>,
    thumbnail_cache: RetryCell<Arc<ThumbnailCache>>,
    source_bytes_policy: RetryCell<Arc<SourceBytesCachePolicy>>,
    preview_state: OnceLock<PreviewStateContext>,
    preview_service: RetryCell<Arc<PreviewImageService>>,
    preload_scheduler_factory: OnceLock<PreloadSchedulerFactory>,
    lens_store: OnceLock<Arc<LensStore>>,
}

/// `<directory of the running exe>\Languages` (C# `AppContext.BaseDirectory\Languages`). When `current_exe` fails the directory of `argv[0]` is used and a warning is
/// logged; with neither, the relative `Languages` is kept (the shipped catalogs then fall back to the built-in English).
pub fn shipped_languages_dir(
    current_exe: std::io::Result<std::path::PathBuf>,
    argv0: Option<std::ffi::OsString>,
    log: &dyn pr_core::abstractions::Log,
) -> std::path::PathBuf {
    let parent_of = |path: &std::path::Path| {
        path.parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .map(std::path::Path::to_path_buf)
    };
    let base = match current_exe {
        Ok(path) => parent_of(&path),
        Err(error) => {
            log.warn(&format!(
                "current_exe failed ({error}); the shipped languages are looked up next to argv[0]"
            ));
            argv0.and_then(|arg| parent_of(std::path::Path::new(&arg)))
        }
    };
    base.unwrap_or_default().join("Languages")
}

/// C# `AddPhotoReviewShared`: the singletons of the shared service graph. `Clone` shares the cells.
#[derive(Clone)]
pub struct SharedServices {
    inner: Arc<Inner>,
}

impl fmt::Debug for SharedServices {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("SharedServices").finish_non_exhaustive()
    }
}

impl SharedServices {
    /// Stores the inputs. Builds NOTHING, reads no file, starts no thread (C# `AddPhotoReviewShared` only registered; the `ArgumentNullException` checks of `options`, `Codec` and
    /// `ThumbnailDecoder` have no Rust form: the types cannot be null).
    pub fn build(inputs: SharedServiceInputs) -> SharedServices {
        SharedServices {
            inner: Arc::new(Inner {
                inputs,
                file_system: OnceLock::new(),
                settings_store: OnceLock::new(),
                key_names: OnceLock::new(),
                session_store: OnceLock::new(),
                session_writer: RetryCell::new(),
                localization: OnceLock::new(),
                journal: OnceLock::new(),
                file_action_service: OnceLock::new(),
                undo_service: OnceLock::new(),
                recovery_retry: OnceLock::new(),
                file_hash_service: RetryCell::new(),
                metrics: OnceLock::new(),
                explorer_snapshot: OnceLock::new(),
                viewport_size_source: OnceLock::new(),
                physical_memory_bytes: OnceLock::new(),
                decoder_factory: RetryCell::new(),
                thumbnail_cache: RetryCell::new(),
                source_bytes_policy: RetryCell::new(),
                preview_state: OnceLock::new(),
                preview_service: RetryCell::new(),
                preload_scheduler_factory: OnceLock::new(),
                lens_store: OnceLock::new(),
            }),
        }
    }

    // ---- 1. core abstractions ----

    /// `IAppPaths`: the value of `inputs.paths`.
    pub fn paths(&self) -> &AppPaths {
        &self.inner.inputs.paths
    }

    /// `IFileSystem`: `CountingFileSystem::new(Arc::new(PhysicalFileSystem), counter)` where `counter` is a `StatCounter` closure calling `metrics().record_stat()` (the
    /// C# `CountingFileSystem(new PhysicalFileSystem(), ReviewMetrics)`: metadata queries are counted for the diagnostics and benchmark reports).
    pub fn file_system(&self) -> Arc<dyn FileSystem> {
        Arc::clone(self.inner.file_system.get_or_init(|| {
            let counter: Arc<dyn pr_core::io::counting::StatCounter> = Arc::new({
                let metrics = self.metrics();
                move || metrics.record_stat()
            });
            Arc::new(pr_core::io::counting::CountingFileSystem::new(
                Arc::new(pr_core::io::physical::PhysicalFileSystem),
                counter,
            ))
        }))
    }

    /// `ISourceReader`: `inputs.source_reader`.
    pub fn source_reader(&self) -> Arc<dyn SourceReader> {
        Arc::clone(&self.inner.inputs.source_reader)
    }

    /// `IClock`: `inputs.clock`.
    pub fn clock(&self) -> Arc<dyn Clock> {
        Arc::clone(&self.inner.inputs.clock)
    }

    /// `ILog`: `inputs.log` (the process-wide instance: the registry NEVER owns the log's life).
    pub fn log(&self) -> Arc<dyn Log> {
        Arc::clone(&self.inner.inputs.log)
    }

    // ---- 2. settings and session ----

    /// `SettingsStore`: `SettingsStore::new(paths.clone(), file_system(), log(), clock(), Arc::new(LocalizedTexts))` `.with_startup_error_callback(AppLog::error_forced adapter)`
    /// `.with_key_name_validator(key_names())`. `current()` is the defaults until the start-up calls `load`.
    pub fn settings_store(&self) -> Arc<SettingsStore> {
        Arc::clone(self.inner.settings_store.get_or_init(|| {
            Arc::new(
                SettingsStore::new(
                    self.paths().clone(),
                    self.file_system(),
                    self.log(),
                    self.clock(),
                    Arc::new(super::texts::LocalizedTexts),
                )
                .with_startup_error_callback(Box::new(|message, error| {
                    pr_app::misc::app_log::AppLog::global().error_forced(message, error);
                }))
                .with_key_name_validator(self.key_names()),
            )
        }))
    }

    /// `IKeyNameValidator`: `Arc::new(pr_app::services::shortcut_key_name::KeyIdNameValidator)`.
    pub fn key_names(&self) -> Arc<dyn KeyNameValidator> {
        Arc::clone(
            self.inner
                .key_names
                .get_or_init(|| Arc::new(pr_app::services::shortcut_key_name::KeyIdNameValidator)),
        )
    }

    /// `SessionStore`: `SessionStore::new(paths(), file_system(), Some(counter))` `.with_log(log())` where `counter` is a `SessionWriteCounter` closure calling
    /// `metrics().record_session_write()`. Starts the sweep thread of the store (its own contract).
    pub fn session_store(&self) -> Arc<SessionStore> {
        Arc::clone(self.inner.session_store.get_or_init(|| {
            let metrics = self.metrics();
            let counter: Arc<dyn pr_core::session::store::SessionWriteCounter> =
                Arc::new(move || metrics.record_session_write());
            Arc::new(SessionStore::new(self.paths(), self.file_system(), Some(counter)).with_log(self.log()))
        }))
    }

    /// `SessionWriter`: `SessionWriter::new(session_store(), Some(log()), None, None)`; `Err` only for an invalid debounce (impossible with the defaults).
    pub fn session_writer(&self) -> Result<Arc<SessionWriter>, RegistryError> {
        self.inner.session_writer.get_or_try_init(|| {
            SessionWriter::new(self.session_store(), Some(self.log()), None, None)
                .map(Arc::new)
                .map_err(|error| RegistryError {
                    service: "session_writer",
                    message: error.to_string(),
                })
        })
    }

    /// `LocalizationService`: `Arc::new(Mutex::new(LocalizationService::new(Arc::new(PhysicalFileSystem), LocalizationPaths { shipped_dir, user_languages_dir },
    /// platform().installed_ui_culture.clone(), platform().cultures.clone(), log())))` over a PLAIN file system on purpose (catalog reads must not count in the read budgets, ADR 0006).
    /// `shipped_dir` = `<directory of the running exe>\Languages` (C# `AppContext.BaseDirectory\Languages`), `user_languages_dir` = `<directory of paths().config_file>\Languages`.
    pub fn localization(&self) -> SharedLocalization {
        Arc::clone(self.inner.localization.get_or_init(|| {
            Arc::new(Mutex::new(pr_app::localization::service::LocalizationService::new(
                Arc::new(pr_core::io::physical::PhysicalFileSystem),
                pr_app::localization::service::LocalizationPaths {
                    shipped_dir: shipped_languages_dir(
                        std::env::current_exe(),
                        std::env::args_os().next(),
                        self.log().as_ref(),
                    ),
                    user_languages_dir: self
                        .paths()
                        .config_file
                        .parent()
                        .unwrap_or_else(|| std::path::Path::new(""))
                        .join("Languages"),
                },
                self.platform().installed_ui_culture.clone(),
                Arc::clone(&self.platform().cultures),
                self.log(),
            )))
        }))
    }

    // ---- 3. journal and file actions ----

    /// `OperationJournal::with_options(..)` with `durability` read from `settings_store().current().journal_durability` at EVERY write, `live_operations`, `compaction_files: PhysicalJournalCompactionFiles`, log and texts.
    pub fn journal(&self) -> Arc<OperationJournal> {
        Arc::clone(self.inner.journal.get_or_init(|| {
            let store = self.settings_store();
            Arc::new(OperationJournal::with_options(
                self.paths(),
                self.file_system(),
                self.clock(),
                pr_core::file_actions::journal::OperationJournalOptions {
                    durability: Some(Arc::new(move || store.current().journal_durability)),
                    live_operations: Some(self.live_operations()),
                    compaction_files: Some(Arc::new(
                        pr_core::io::journal_compaction_files::PhysicalJournalCompactionFiles,
                    )),
                    log: Some(self.log()),
                    texts: Some(Arc::new(super::texts::LocalizedTexts)),
                    // The startup reconcile asks the bin before it confirms a Recycle whose source is gone.
                    recycle_bin: Some(self.recycle_bin()),
                    ..Default::default()
                },
            ))
        }))
    }

    /// Rust-only (R4c): the sidecar switch, `carrySidecars` of `metadata-settings.json`, read from the disk at every use
    /// (on without the file, off for a file that cannot be understood: see `metadata_settings`).
    fn carry_sidecars(&self) -> CarrySidecars {
        let file_system = self.file_system();
        let path = self.paths().metadata_settings_file();
        Arc::new(move || MetadataSettingsFile::load(&*file_system, &path).settings.carry_sidecars)
    }

    /// `FileActionService`: `FileActionService::new(journal(), file_system(), clock(), recycle_bin())` `.with_texts(LocalizedTexts)` `.with_carry_sidecars(carry_sidecars())` and, when `inputs.move_override` is
    /// `Some`, `.with_move_override(into_move_override(over))`.
    pub fn file_action_service(&self) -> Arc<FileActionService> {
        Arc::clone(self.inner.file_action_service.get_or_init(|| {
            let mut service =
                FileActionService::new(self.journal(), self.file_system(), self.clock(), self.recycle_bin())
                    .with_texts(Arc::new(super::texts::LocalizedTexts))
                    .with_carry_sidecars(self.carry_sidecars());
            if let Some(over) = self.inner.inputs.move_override.clone() {
                service = service.with_move_override(pr_app::coordinators::traits::into_move_override(over));
            }
            Arc::new(service)
        }))
    }

    /// `UndoService`: `UndoService::new(journal(), file_system(), recycle_bin(), Arc::new(LocalizedTexts))` `.with_gate(file_action_service())` (INV-4: one gate for file
    /// actions and undo) and the same move override; wrapped as `Arc<Mutex<UndoService>>` (the shape of `MainViewModelDeps::undo_service` and `FileActionDeps::undo_service`).
    pub fn undo_service(&self) -> Arc<Mutex<UndoService>> {
        Arc::clone(self.inner.undo_service.get_or_init(|| {
            let mut service = UndoService::new(
                self.journal(),
                self.file_system(),
                self.recycle_bin(),
                Arc::new(super::texts::LocalizedTexts),
            )
            .with_gate(self.file_action_service());
            if let Some(over) = self.inner.inputs.move_override.clone() {
                service = service.with_move_override(pr_app::coordinators::traits::into_move_override(over));
            }
            Arc::new(Mutex::new(service))
        }))
    }

    /// `RecoveryRetryService`: `factories::create_recovery_retry_service(journal(), file_system(), clock(), recycle_bin(), settings_store(), Arc::new(LocalizedTexts),
    /// Some(file_action_service() as the FileActionGate))` (the retry shares the app's INV-4 gate).
    pub fn recovery_retry(&self) -> Arc<RecoveryRetryService> {
        Arc::clone(self.inner.recovery_retry.get_or_init(|| {
            let actions = self.file_action_service();
            Arc::new(
                super::factories::create_recovery_retry_service(
                    self.journal(),
                    self.file_system(),
                    self.clock(),
                    self.recycle_bin(),
                    self.settings_store(),
                    Arc::new(super::texts::LocalizedTexts),
                    Some(self.file_action_service()),
                )
                // Rust-only (R4b): Recovery follows the sidecar switch of the file actions.
                .with_carry_sidecars(Arc::new(move || actions.carries_sidecars())),
            )
        }))
    }

    /// `FileHashService`: `FileHashService::with_seams(source_bytes_policy()?.cache().cloned(), file_system(), source_reader(), Arc::new(LocalizedTexts))` `.with_sha256(CngSha256Provider)`;
    /// `Err` for `InvalidCapacity` (impossible) and for a `source_bytes_policy` error.
    pub fn file_hash_service(&self) -> Result<Arc<FileHashService>, RegistryError> {
        self.inner.file_hash_service.get_or_try_init(|| {
            FileHashService::with_seams(
                self.source_bytes_policy()?.cache().cloned(),
                self.file_system(),
                self.source_reader(),
                Arc::new(super::texts::LocalizedTexts),
            )
            .map(|service| {
                // Windows CNG, the implementation behind C# `SHA256`.
                Arc::new(service.with_sha256(Arc::new(pr_platform_win::cng_sha256::CngSha256Provider)))
            })
            .map_err(|error| RegistryError {
                service: "file_hash_service",
                message: error.to_string(),
            })
        })
    }

    // ---- 4. diagnostics ----

    /// `ReviewMetrics`: `Arc::new(ReviewMetrics::new())`.
    pub fn metrics(&self) -> Arc<ReviewMetrics> {
        Arc::clone(self.inner.metrics.get_or_init(|| Arc::new(ReviewMetrics::new())))
    }

    /// `LatestExplorerSnapshot`: `Arc::new(LatestExplorerSnapshot::new())`.
    pub fn explorer_snapshot(&self) -> Arc<LatestExplorerSnapshot> {
        Arc::clone(
            self.inner
                .explorer_snapshot
                .get_or_init(|| Arc::new(LatestExplorerSnapshot::new())),
        )
    }

    // ---- 5. platform services ----

    /// `IExplorerOrderProvider`: `platform().explorer_order`.
    pub fn explorer_order(&self) -> Arc<dyn ExplorerOrderProvider> {
        Arc::clone(&self.inner.inputs.platform.explorer_order)
    }

    /// `IRecycleBin`: `platform().recycle_bin`.
    pub fn recycle_bin(&self) -> Arc<dyn RecycleBin> {
        Arc::clone(&self.inner.inputs.platform.recycle_bin)
    }

    /// `ILiveOperationRegistry`: `platform().live_operations`.
    pub fn live_operations(&self) -> Arc<dyn LiveOperationRegistry> {
        Arc::clone(&self.inner.inputs.platform.live_operations)
    }

    /// `IMemoryProbe`: `platform().memory_probe`.
    pub fn memory_probe(&self) -> Arc<dyn MemoryProbe> {
        Arc::clone(&self.inner.inputs.platform.memory_probe)
    }

    /// `INaturalComparer`: `platform().natural_comparer`.
    pub fn natural_comparer(&self) -> Arc<dyn NaturalComparer> {
        Arc::clone(&self.inner.inputs.platform.natural_comparer)
    }

    /// `IDisplayClock`: `platform().display_clock`.
    pub fn display_clock(&self) -> Arc<dyn DisplayClock> {
        Arc::clone(&self.inner.inputs.platform.display_clock)
    }

    /// `ViewportSizeSource`: `Arc::new(ViewportSizeSource::new())` (`viewport_size()` is `(0, 0)` until the window installs its accessor).
    pub fn viewport_size_source(&self) -> Arc<ViewportSizeSource> {
        Arc::clone(
            self.inner
                .viewport_size_source
                .get_or_init(|| Arc::new(ViewportSizeSource::new())),
        )
    }

    /// The OS seams (`PlatformServices`), for the few consumers outside the registry (`DialogServices`, the benchmark session factory).
    pub fn platform(&self) -> &PlatformServices {
        &self.inner.inputs.platform
    }

    /// `ram_budget::get_physical_memory_bytes(&*platform().physical_memory)`, read ONCE and cached (C# `RamBudgetPolicy.GetPhysicalMemoryBytes()` at each use; the value cannot change).
    pub fn physical_memory_bytes(&self) -> i64 {
        *self.inner.physical_memory_bytes.get_or_init(|| {
            pr_imaging::ram_budget::get_physical_memory_bytes(&*self.inner.inputs.platform.physical_memory)
        })
    }

    // ---- 6. imaging and decoding ----

    /// The `DecoderDeps`: `{ source_reader(), codec: options.codec, memory_info: platform().memory_info, libraw_api: platform().libraw_api, fine_scaler: platform().fine_scaler,
    /// turbojpeg_texts: Arc::new(LocalizedTexts) }`.
    pub fn decoder_deps(&self) -> DecoderDeps {
        DecoderDeps {
            source_reader: self.source_reader(),
            codec: Arc::clone(&self.inner.inputs.options.codec),
            memory_info: Arc::clone(&self.platform().memory_info),
            libraw_api: Arc::clone(&self.platform().libraw_api),
            fine_scaler: Arc::clone(&self.platform().fine_scaler),
            turbojpeg_texts: Arc::new(super::texts::LocalizedTexts),
        }
    }

    /// `IImageDecoderFactory`, then `inputs.decoder_wrapper` when `Some`. `wpf` is evaluated ONCE here (production passes `None`); the provider list, the WebP/HEIC routing and the RAW decoder come from `decoders` and `factories`;
    /// `is_libraw_needed` = `raw_support_enabled || decoder_backend == Some(DecoderBackend::LibRaw)` read at call time.
    /// Resolving it builds `source_bytes_policy`, which reads the settings: call it only after they are loaded.
    pub fn decoder_factory(&self) -> Result<Arc<dyn ImageDecoderFactory>, RegistryError> {
        self.inner.decoder_factory.get_or_try_init(|| {
            let deps = self.decoder_deps();
            let options = self.inner.inputs.options.clone();
            let wpf = options.wpf_fallback_decoder.as_ref().map(|provider| provider());
            let webp = super::factories::create_webp_heic_decoder(&deps, wpf, Some(self.log()), Some(self.metrics()));
            let source_bytes_cache = self.source_bytes_policy()?.cache().cloned();
            let store = self.settings_store();
            let enabled: Arc<dyn Fn() -> bool + Send + Sync> =
                Arc::new(move || store.current().webp_heic_support_enabled);
            let raw_setting_store = self.settings_store();
            let is_libraw_needed: Arc<dyn Fn() -> bool + Send + Sync> = Arc::new(move || {
                let settings = raw_setting_store.current();
                settings.raw_support_enabled
                    || settings.decoder_backend == Some(pr_core::model::enums::DecoderBackend::LibRaw)
            });
            let providers = super::decoders::create_decoder_providers(
                &deps,
                options.wpf_fallback_decoder.clone(),
                Some(is_libraw_needed),
            );
            // The store, not `self.clone()`: a clone of the registry inside a closure that the registry itself stores (`decoder_factory`) is an `Arc` cycle that keeps the whole graph
            // (Explorer pump thread, preview persist workers) alive after the shutdown.
            let raw_enabled_store = self.settings_store();
            let raw_enabled: Arc<dyn Fn() -> bool + Send + Sync> =
                Arc::new(move || raw_enabled_store.current().raw_support_enabled);
            let decoder_decorator = routing_decorator(deps, webp, enabled, raw_enabled, source_bytes_cache);
            let factory = pr_imaging::factory::DefaultImageDecoderFactory::new(
                providers,
                pr_imaging::factory::DecoderFactoryOptions {
                    log: Some(self.log()),
                    metrics: Some(self.metrics()),
                    decoder_decorator: Some(decoder_decorator),
                    wpf_decoder_factory: options.wpf_fallback_decoder,
                },
            )
            .map_err(|error| RegistryError {
                service: "decoder_factory",
                message: error.to_string(),
            })?;
            let factory: Arc<dyn ImageDecoderFactory> = Arc::new(factory);
            Ok(self
                .inner
                .inputs
                .decoder_wrapper
                .as_ref()
                .map_or(factory.clone(), |wrap| wrap(factory)))
        })
    }

    /// `ThumbnailCache` over the platform codec, cache image reader, embedded backend and file system, with the thumbnail cache directory of `paths()`.
    pub fn thumbnail_cache(&self) -> Result<Arc<ThumbnailCache>, RegistryError> {
        self.inner.thumbnail_cache.get_or_try_init(|| {
            let services = pr_imaging::cache::thumbnails::ThumbnailCacheServices {
                platform_codec: Arc::clone(&self.inner.inputs.options.codec),
                cache_image_reader: Arc::clone(&self.platform().cache_image_reader),
                embedded_backend: Arc::clone(&self.platform().embedded_thumbnails),
                fs: self.file_system(),
            };
            let options =
                pr_imaging::cache::thumbnails::ThumbnailCacheOptions::new(self.paths().thumbnail_cache_dir.clone());
            ThumbnailCache::new(
                services,
                pr_imaging::cache::thumbnails::ThumbnailCacheOptions {
                    log: self.log(),
                    clock: self.clock(),
                    ..options
                },
            )
            .map(Arc::new)
            .map_err(|error| RegistryError {
                service: "thumbnail_cache",
                message: error.to_string(),
            })
        })
    }

    /// `SourceBytesCachePolicy` from `settings_store().current()`: `use_source_bytes_cache == false` -> `new(None)`; a RAM share that leaves `bytes <= 0` -> `log().warn("Source-bytes cache disabled: the RAM cache share leaves no room beyond the preview preload window.")`
    /// and `new(None)`; else a `SourceBytesCache` of `bytes`.
    pub fn source_bytes_policy(&self) -> Result<Arc<SourceBytesCachePolicy>, RegistryError> {
        self.inner.source_bytes_policy.get_or_try_init(|| {
            let settings = self.settings_store().current();
            let cache = if !settings.use_source_bytes_cache { None } else {
                let window = pr_imaging::preload_order::PreloadWindow::from_settings(&settings);
                let bytes = pr_imaging::ram_budget::source_bytes_for_percent(settings.source_bytes_capacity_bytes,
                    settings.image_cache_ram_percent, self.physical_memory_bytes(), window);
                if bytes <= 0 { self.log().warn("Source-bytes cache disabled: the RAM cache share leaves no room beyond the preview preload window."); None }
                else { Some(Arc::new(pr_imaging::cache::source_bytes::SourceBytesCache::new(bytes, self.physical_memory_bytes(), Some(self.source_reader()))
                    .map_err(|error| RegistryError { service: "source_bytes_policy", message: error.to_string() })?
                    .with_texts(Arc::new(super::texts::LocalizedTexts)))) }
            };
            Ok(Arc::new(SourceBytesCachePolicy::new(cache)))
        })
    }

    /// `PreviewStateContext::new()` whose three closures (loading mode is `Original`, `target_decode_box` of the viewport source, the settings backend) are replaced by the ones of `preview_service()`. Cloning shares the closures.
    /// They are installed the first time `preview_service()` runs (C# `PreviewImageService` factory), so a test that reads the context before it sees the C# defaults.
    pub fn preview_state(&self) -> PreviewStateContext {
        self.inner
            .preview_state
            .get()
            .cloned()
            .unwrap_or_else(PreviewStateContext::new)
    }

    /// `PreviewImageService::new(PreviewServiceConfig {..})` over the codecs, caches and settings, with `s = settings_store().current()` read ONCE (the capacity, percent and window apply after a restart); the RAW full decoder exists only when LibRaw is available,
    /// and `is_raw_full_decode_enabled` is live (`raw_support_enabled && raw_full_decode == OnZoom`). Resolving it reads the settings: call it only after they are loaded.
    pub fn preview_service(&self) -> Result<Arc<PreviewImageService>, RegistryError> {
        self.inner.preview_service.get_or_try_init(|| {
            let settings = self.settings_store().current();
            let preview_state = PreviewStateContext {
                is_original_loading_mode: Arc::new({
                    let store = self.settings_store();
                    move || store.current().loading_mode == Some(pr_core::model::enums::LoadingMode::Original)
                }),
                target_decode_box: Arc::new({
                    let viewport = self.viewport_size_source();
                    move || viewport.target_decode_box()
                }),
                current_backend: Arc::new({
                    let store = self.settings_store();
                    move || {
                        store
                            .current()
                            .decoder_backend
                            .unwrap_or(pr_core::model::enums::DecoderBackend::Wpf)
                    }
                }),
            };
            let _ = self.inner.preview_state.set(preview_state.clone());
            let mut config = pr_imaging::service::PreviewServiceConfig::new(
                self.metrics(),
                Arc::clone(&preview_state.is_original_loading_mode),
                Arc::clone(&preview_state.target_decode_box),
                Arc::clone(&self.inner.inputs.options.codec),
                Arc::clone(&self.platform().payload_codec),
            );
            config.capacity_bytes = settings.image_cache_capacity_bytes;
            config.disk_cache_directory = Some(self.paths().preview_cache_dir.clone());
            config.decoder_factory = Some(self.decoder_factory()?);
            config.current_backend = Some(Arc::clone(&preview_state.current_backend));
            config.log = Some(self.log());
            config.source_bytes_cache = self.source_bytes_policy()?.cache().cloned();
            config.cache_ram_percent = Some(settings.image_cache_ram_percent);
            config.preload_window = Some(pr_imaging::preload_order::PreloadWindow::from_settings(&settings));
            config.source_reader = Some(self.source_reader());
            config.physical_memory_bytes = self.physical_memory_bytes();
            config.file_system = Some(self.file_system());
            config.clock = Some(self.clock());
            // C# raises the viewer and original decode threads to AboveNormal.
            config.spawner = Some(Arc::new(pr_platform_win::thread_priority::PriorityThreadSpawner));
            let raw_enabled_store = self.settings_store();
            if pr_libraw::availability::probe().available {
                pr_libraw::decoder::LibRawDecoder::set_full_decode_log(self.log());
                config.raw_full_decoder = Some(Arc::new(
                    pr_libraw::decoder::LibRawDecoder::new(
                        Arc::clone(&self.inner.inputs.options.codec),
                        Arc::clone(&self.platform().libraw_api),
                        Arc::clone(&self.platform().memory_info),
                    )
                    .with_shared_file_read(),
                ));
            }
            config.is_raw_full_decode_enabled = Some(Arc::new(move || {
                let current = raw_enabled_store.current();
                current.raw_support_enabled && current.raw_full_decode == pr_core::model::enums::RawFullDecode::OnZoom
            }));
            PreviewImageService::new(config)
                .map(Arc::new)
                .map_err(|error| RegistryError {
                    service: "preview_service",
                    message: error.to_string(),
                })
        })
    }

    /// Rust-only (plan PR E3): the edits of `edits.json`, matched against the cached source bytes when there are any.
    /// A new value per call (one per window).
    pub fn edit_source(&self) -> Result<Arc<StoreEditSource>, RegistryError> {
        let frames = raw_frames(&self.decoder_deps());
        Ok(Arc::new(self.new_edit_source()?.with_raw_frames(frames)))
    }

    fn new_edit_source(&self) -> Result<StoreEditSource, RegistryError> {
        let source_bytes = self.source_bytes_policy()?.cache().cloned();
        let cached = Box::new(move |photo: &str| -> Option<SourceBytes> {
            source_bytes.as_ref()?.peek_file(std::path::Path::new(photo))
        });
        let source = StoreEditSource::new(self.file_system(), self.paths().edits_file(), cached);
        // Windows CNG, as in `file_hash_service`.
        Ok(source.with_sha256(Arc::new(pr_platform_win::cng_sha256::CngSha256Provider)))
    }

    /// Rust-only: reduced pictures of photos with their saved edits, made as [`Self::jpeg_exporter`] makes them, over
    /// edits it cannot change. Resolving it builds the preview service: call it only after the settings are loaded. A
    /// new value per call.
    pub fn reduced_pictures(&self) -> Result<Arc<ReducedPictures>, RegistryError> {
        Ok(Arc::new(ReducedPictures::new(
            self.jpeg_exporter()?,
            self.new_edit_source()?.read_only(),
        )))
    }

    /// Rust-only (plan PR E6): the JPEG exporter. It decodes with `WicDirect` (which converts to sRGB) and, for a RAW
    /// with full decode on, through the preview service. Resolving it builds the preview service: call it only after the
    /// settings are loaded. A new value per call (one per window).
    pub fn jpeg_exporter(&self) -> Result<Arc<WicJpegExporter>, RegistryError> {
        let decoder = self
            .decoder_factory()?
            .create(pr_core::model::enums::DecoderBackend::WicDirect);
        let source_bytes = self.source_bytes_policy()?.cache().cloned();
        let cached = Box::new(move |photo: &str| -> Option<SourceBytes> {
            source_bytes.as_ref()?.peek_file(std::path::Path::new(photo))
        });
        let exporter = WicJpegExporter::new(
            self.file_system(),
            decoder,
            full_raw_decode(self.preview_service()?),
            cached,
        )
        .with_linear(linear_decoder(&self.decoder_deps()))
        .with_denoised(denoised_source(self.file_system(), self.paths().edit_blobs_dir()))
        .with_lens(Arc::new(LensAnswers::new(self.lens_backend())))
        .with_capture_dates(Arc::new(self.exif_readers()));
        // The worker lies beside the app; the models beside the edits.
        let app_folder = std::env::current_exe()
            .ok()
            .and_then(|app| app.parent().map(std::path::Path::to_path_buf));
        let data_folder = self.paths().edits_file().parent().map(std::path::Path::to_path_buf);
        let upscaler = app_folder
            .zip(data_folder)
            .and_then(|(app, data)| production_upscaler(app, data));
        Ok(Arc::new(match upscaler {
            Some(upscaler) => exporter.with_upscaler(upscaler),
            None => exporter,
        }))
    }

    /// Rust-only: what a window and an exporter need to ask the lens database. The database is one for the process and
    /// is `Lensfun\db` in the folder of the program, beside `Languages`; it is read on the first question.
    pub fn lens_backend(&self) -> LensBackend {
        let store = self.inner.lens_store.get_or_init(|| {
            let languages =
                shipped_languages_dir(std::env::current_exe(), std::env::args_os().next(), self.log().as_ref());
            Arc::new(LensStore::new(languages.with_file_name("Lensfun").join("db")))
        });
        LensBackend {
            store: Arc::clone(store),
            exif: Arc::new(self.exif_readers()),
            file_system: self.file_system(),
            log: self.log(),
        }
    }

    /// See [`exif_readers`].
    fn exif_readers(&self) -> ExifReaders {
        exif_readers(&self.decoder_deps())
    }

    /// Rust-only: the exposure blend, the panorama and the HDR merge. It decodes like [`Self::jpeg_exporter`] and lowers
    /// the RAM preview cache while it runs. Resolving it builds the preview service: call it only after the settings are
    /// loaded. A new value per call.
    pub fn merger(&self) -> Result<Arc<WicMerger>, RegistryError> {
        let decoder = self
            .decoder_factory()?
            .create(pr_core::model::enums::DecoderBackend::WicDirect);
        let source_bytes = self.source_bytes_policy()?.cache().cloned();
        let cached = Box::new(move |photo: &str| -> Option<SourceBytes> {
            source_bytes.as_ref()?.peek_file(std::path::Path::new(photo))
        });
        let previews = self.preview_service()?;
        let full_raw_previews = Arc::clone(&previews);
        let merger = WicMerger::new(
            self.file_system(),
            decoder,
            full_raw_decode(Arc::clone(&previews)),
            cached,
            Arc::clone(&self.platform().memory_info),
        )
        .with_full_raw_check(Box::new(move |photo: &str| {
            full_raw_previews.is_raw_full_decode_request(photo)
        }))
        .with_cache_trim(trim_previews(previews))
        .with_linear(linear_decoder(&self.decoder_deps()))
        .with_raw_exif(self.exif_readers().raw);
        Ok(Arc::new(merger))
    }

    /// Rust-only (plan PR L4): the source of the library metadata index. It takes EXIF from the preview cache or the
    /// cached source bytes when they have it, else reads the header of the photo. Resolving it builds the preview
    /// service: call it only after the settings are loaded. A new value per call (one per window index).
    pub fn metadata_source(&self) -> Result<Arc<PhotoMetadataSource>, RegistryError> {
        let previews = self.preview_service()?;
        let source_bytes = self.source_bytes_policy()?.cache().cloned();
        let cached = Box::new(move |photo: &str| {
            if let Some(summary) = previews
                .peek_cached_preview_path(photo)
                .and_then(|image| image.exif().cloned())
            {
                return Some(ExifRead::Found(summary));
            }
            if !extension_in(JPEG_EXTENSIONS, get_extension(photo)) {
                return None;
            }
            let bytes = source_bytes.as_ref()?.peek_file(std::path::Path::new(photo))?;
            Some(exif_from_jpeg_bytes(&bytes))
        });
        let readers = self.exif_readers();
        let file_system = self.file_system();
        let settings_path = self.paths().metadata_settings_file();
        let names_file_system = Arc::clone(&file_system);
        let label_names = Arc::new(move || {
            MetadataSettingsFile::load(&*names_file_system, &settings_path)
                .settings
                .label_names
        });
        Ok(Arc::new(
            PhotoMetadataSource::new(file_system, label_names, cached, readers)
                .with_videos(super::workspace_thumbnails::video_info_source()),
        ))
    }

    /// The scheduler factory (see [`PreloadSchedulerFactory`]). Each call builds `PreloadScheduler::with_thresholds(..)` from the preview service, metrics, memory probe and `s = settings_store().current()` read at THAT call
    /// (`full_folder_ram_threshold_bytes` = `preview_service.capacity_bytes()`), with the source-bytes prefetch of `factories::create_source_prefetch` when the policy has a cache.
    pub fn preload_scheduler_factory(&self) -> PreloadSchedulerFactory {
        Arc::clone(self.inner.preload_scheduler_factory.get_or_init(|| {
            // Inner caches this factory: a strong capture would retain the entire graph forever.
            let weak = Arc::downgrade(&self.inner);
            Arc::new(move |entries, version| {
                let inner = weak.upgrade().ok_or_else(|| RegistryError {
                    service: "preload_scheduler_factory",
                    message: "shared service graph has been dropped".to_owned(),
                })?;
                let shared = SharedServices { inner };
                let settings = shared.settings_store().current();
                let service = shared.preview_service()?;
                let workers = std::thread::available_parallelism()
                    .map_or(settings.preload_worker_count, |processors| {
                        preload_workers(settings.preload_worker_count, processors.get())
                    });
                let thresholds = pr_imaging::preload::scheduler::ThresholdOptions {
                    full_folder_ram_threshold_bytes: service.capacity_bytes(),
                    memory_load_limit: settings.preload_memory_load_limit,
                    worker_count_override: Some(workers),
                    window: Some(pr_imaging::preload_order::PreloadWindow::from_settings(&settings)),
                };
                let policy = shared.source_bytes_policy()?;
                let mut deps = pr_imaging::preload::scheduler::PreloadSchedulerDeps {
                    log: Some(shared.log()),
                    snapshot_version: Some(version),
                    ..Default::default()
                };
                if let Some(cache) = policy.cache() {
                    let store = shared.settings_store();
                    let enabled: Arc<dyn Fn() -> bool + Send + Sync> =
                        Arc::new(move || store.current().webp_heic_support_enabled);
                    let codecs: Arc<dyn Fn() -> pr_imaging::webp_heic::WicCodecSupport + Send + Sync> =
                        Arc::new(|| pr_platform_win::wic::availability::current().clone());
                    deps.prefetch_source_bytes = Some(super::factories::create_source_prefetch(
                        Arc::clone(cache),
                        enabled,
                        codecs,
                    ));
                }
                Ok(Arc::new(PreloadScheduler::with_thresholds(
                    service,
                    shared.metrics(),
                    entries,
                    shared.memory_probe(),
                    thresholds,
                    deps,
                )))
            }) as PreloadSchedulerFactory
        }))
    }
}

#[cfg(test)]
mod preload_workers_tests {
    use super::preload_workers;

    #[test]
    fn only_the_shipped_default_is_lowered_to_the_processor_count_with_a_floor_of_four() {
        for (setting, processors, expected) in [
            (8, 2, 4),
            (8, 4, 4),
            (8, 6, 6),
            (8, 8, 8),
            (8, 32, 8),
            (3, 2, 3),
            (12, 4, 12),
            (0, 4, 0),
        ] {
            assert_eq!(
                preload_workers(setting, processors),
                expected,
                "setting {setting}, processors {processors}"
            );
        }
    }
}
