//! Port of `PhotoReview.App.Shared/Composition/MainViewModelCompositionRoot.cs` (98 lines, C# baseline `7eaee2a2`) and of the `AddTransient<MainViewModel>` registration (`SharedServiceRegistration.cs` line 228).
//! One call builds ONE complete `MainViewModel`: a FRESH catalog, generation clock, viewer and compare view model, the SHARED singletons of [`SharedServices`], and the host's UI-thread services. The C# "VM <-> sink cycle by
//! null-initialisation" is gone: coordinators take their sink PER CALL and the presenter's sink reaches the view model through the `PresentationBridge`. UI thread only: the result is `!Send` and NOT wrapped (`graph::build_shared_view_model` wraps it).

use std::rc::Rc;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pr_app::coordinators::bursts::BurstDeps;
use pr_app::coordinators::develop::render_platform_image;
use pr_app::coordinators::metadata::SettingsMetadataWriter;
use pr_app::coordinators::sink_callbacks::PresentationSinkFactory;
use pr_app::coordinators::traits::{IFolderPicker, IPreloadController};
use pr_app::coordinators::zoom_detail::{BackgroundRunner, WakeFn};
use pr_app::misc::explorer::explorer_command;
use pr_app::services::contracts::{ClipboardService, PresentationObserver};
use pr_app::viewmodels::main::{LibraryDeps, MainViewModel};
use pr_core::abstractions::{Clock, DialogService, FileSystem, UiScheduler};
use pr_core::app_paths::AppPaths;
use pr_core::catalog::review_catalog::ReviewCatalog;
use pr_core::catalog::types::CatalogEntry;
use pr_core::edit::export_settings::ExportStore;
use pr_core::edit::preset::PresetStore;
use pr_core::edit::store::EditStore;
use pr_core::library::collections::CollectionStore;
use pr_core::library::index::LibraryStore;
use pr_core::library::kept_view::KeptViewStore;
use pr_core::library::recent_folders::RecentFoldersStore;
use pr_core::library::searches::SearchStore;
use pr_imaging::cache_key::ImageCacheKey;
use pr_imaging::preload::scheduler::{EntriesSnapshotFn, RunHandle, SnapshotVersionFn};

use super::decoders::{denoised_source, libraw_probe, raw_sensor_backend};
use super::registry::{RegistryError, SharedServices};
use super::workspace_thumbnails::create_thumbnail_loader;

/// What the HOST registers for the view model (C# `IUiScheduler`, `IDialogService`, `IFolderPicker`, `IClipboardService`, `IPresentationSinkFactory`, `IPresentationObserver`, the optional `IPreloadController` override). All required except the two `Option`s:
/// a host that gives no folder picker gets a view model without the Move-to/Copy-to picker; a host that gives a preload controller replaces the real scheduler entirely (the real one is NEVER created).
pub struct MainViewModelHost {
    /// C# `IUiScheduler` (`GetRequiredService`): `ImagePresenterDeps::ui_scheduler`, the file-action gate's scheduler. The shell dispatcher.
    pub ui_scheduler: Arc<dyn UiScheduler>,
    /// C# `IDialogService`.
    pub dialog_service: Arc<dyn DialogService>,
    /// C# `IFolderPicker` (`GetService`).
    pub folder_picker: Option<Box<dyn IFolderPicker>>,
    /// C# `IClipboardService` (`GetRequiredService`): there is NO fallback to a real clipboard (SharedServiceRegistrationTests `WithoutAHostClipboard_FailsLoudly`; in Rust the field is
    /// not optional, so the test is unrepresentable).
    pub clipboard: Box<dyn ClipboardService>,
    /// C# `IPresentationSinkFactory`: required.
    pub sink_factory: Box<dyn PresentationSinkFactory>,
    /// C# `IPresentationObserver`: the `on_presented` callback of the sink forwards to it. `NullPresentationObserver` in production.
    pub observer: Rc<dyn PresentationObserver>,
    /// The wake function of the view model's inbox (`MainWindow`'s `view_model_wake(dispatcher)` in production: it works before the window exists).
    pub wake: WakeFn,
    /// C# `GetService<IPreloadController>()`: `Some` = used as is and `preload_scheduler_factory` is not called.
    pub preload_controller: Option<Arc<dyn IPreloadController>>,
    /// Runs the sibling searches, the ownership negotiation and the presenter's waits (`ThreadRunner` in production).
    pub runner: Arc<dyn BackgroundRunner>,
}

impl std::fmt::Debug for MainViewModelHost {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MainViewModelHost").finish_non_exhaustive()
    }
}

/// The catalog entries the preload scheduler reads, published by the UI thread. The `ReviewCatalog` is owned by value by `MainViewModel` and is `!Sync`, while the scheduler's `EntriesSnapshotFn` / `SnapshotVersionFn`
/// must be `Send + Sync`; so the closures read this feed and the view model publishes into it ([`CatalogFeed::publish_if_changed`]) right before every preload kick. Cloning shares the cell.
#[derive(Clone)]
pub struct CatalogFeed {
    state: Arc<Mutex<FeedState>>,
}

struct FeedState {
    /// `ReviewCatalog::structural_version` of the published list; `-1` before the first publication.
    version: i32,
    /// The published list; the `Arc` identity is stable until the version changes (the scheduler's whole-folder estimate cache keys on it).
    entries: Arc<[CatalogEntry]>,
}

impl std::fmt::Debug for CatalogFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CatalogFeed").finish_non_exhaustive()
    }
}

impl CatalogFeed {
    /// An empty feed (version `-1`, no entries).
    pub fn new() -> Self {
        Self {
            state: Arc::new(Mutex::new(FeedState {
                version: -1,
                entries: Arc::from([]),
            })),
        }
    }

    /// UI thread. `catalog.structural_version() == published version` -> nothing (no copy, same `Arc`); else `entries = catalog.shared_snapshot()` and the new version.
    pub fn publish_if_changed(&self, catalog: &ReviewCatalog) {
        let mut state = self.state.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if state.version != catalog.structural_version() {
            state.entries = catalog.shared_snapshot();
            state.version = catalog.structural_version();
        }
    }

    /// The `EntriesSnapshotFn` the scheduler factory takes: `Ok(published list)` (a poisoned lock is recovered).
    pub fn entries_fn(&self) -> EntriesSnapshotFn {
        let feed = self.clone();
        Arc::new(move || {
            Ok(feed
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .entries
                .clone())
        })
    }

    /// The `SnapshotVersionFn` the scheduler factory takes: `Ok(published version)`.
    pub fn version_fn(&self) -> SnapshotVersionFn {
        let feed = self.clone();
        Arc::new(move || {
            Ok(feed
                .state
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .version)
        })
    }
}

impl Default for CatalogFeed {
    fn default() -> Self {
        Self::new()
    }
}

/// The production `IPreloadController` (C# `PreloadControllerAdapter(() => preloadScheduler)` over the real `PreloadScheduler`), plus the feed. Every method forwards to the
/// adapter; the current catalog is published through `catalog_changed` immediately before each preload kick.
/// `dispose` disposes the scheduler (the main window calls it at close).
pub struct FeedPreloadController {
    scheduler: Arc<pr_imaging::preload::scheduler::PreloadScheduler>,
    feed: CatalogFeed,
}

impl std::fmt::Debug for FeedPreloadController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FeedPreloadController").finish_non_exhaustive()
    }
}

impl FeedPreloadController {
    /// Wraps an already built scheduler (the one `preload_scheduler_factory(feed.entries_fn(), feed.version_fn())` returned).
    pub fn new(scheduler: Arc<pr_imaging::preload::scheduler::PreloadScheduler>, feed: CatalogFeed) -> Self {
        Self { scheduler, feed }
    }
}

impl IPreloadController for FeedPreloadController {
    fn catalog_changed(&self, catalog: &ReviewCatalog) {
        self.feed.publish_if_changed(catalog);
    }

    fn preload_around(&self, center: i32) -> RunHandle {
        self.scheduler.preload_around(center)
    }

    fn try_consume_preloaded_key(&self, key: &ImageCacheKey) -> bool {
        self.scheduler.try_consume_preloaded_key(key)
    }

    fn cancel(&self) {
        self.scheduler.cancel();
    }

    fn remove_preloaded_keys_for_path(&self, normalized_path: &str) {
        self.scheduler.remove_preloaded_keys_for_path(normalized_path);
    }

    fn clear_preloaded_keys(&self) {
        self.scheduler.clear_preloaded_keys();
    }

    fn is_idle(&self) -> bool {
        self.scheduler.is_idle()
    }

    fn notify_navigation(&self, index: i32) {
        self.scheduler.notify_navigation(index);
    }

    fn set_low_resource(&self, on: bool) {
        self.scheduler.set_low_resource(on);
    }

    fn set_window_only(&self, on: bool) {
        self.scheduler.set_window_only(on);
    }

    fn suspend_for_trim(&self) {
        self.scheduler.suspend();
    }

    fn resume_after_trim(&self) {
        self.scheduler.resume();
    }

    fn travel_direction(&self) -> i32 {
        self.scheduler.travel_direction()
    }

    fn get_viewer_decode_delay(&self) -> Duration {
        self.scheduler.get_viewer_decode_delay()
    }

    fn dispose(&self) {
        self.scheduler.dispose();
    }
}

/// C# `MainViewModelCompositionRoot.Create(sp)`, in this order: (1) catalog bound to the current (UI) thread (ADR 0005), generation clock, viewer, bridge, settings, texts, format, inbox; (2) the preload controller:
/// `host.preload_controller` when `Some` (no feed, no scheduler), else a `CatalogFeed` + `services.preload_scheduler_factory()` wrapped in `FeedPreloadController`; (3) the sink via `host.sink_factory.create(..)` forwarding to the bridge;
/// (4) `ImagePresenter`; (5) `FolderLoadCoordinator`; (6) `FileActionController`, `DuplicateCleanupController`, `FileActionGate`, `SiblingFolderNavigator`; (7) `MainViewModel::new` with `reset_caches_action: None` (the C# root did not pass it) and `external_editor: None`.
/// The `Err` is a `RegistryError` of a lazily built service (preview service, thumbnail cache, session writer, file hash service, scheduler).
pub fn create_main_view_model(
    services: &SharedServices,
    host: MainViewModelHost,
) -> Result<MainViewModel, RegistryError> {
    use super::{adapters::LocalizedFormat, texts::LocalizedTexts};
    use pr_app::coordinators::{
        duplicate_cleanup::{DuplicateCleanupController, DuplicateCleanupDeps},
        file_action_gate::FileActionGate,
        file_actions::recycle::{FileActionController, FileActionDeps},
        folder_load::state::{FolderLoadCoordinator, FolderLoadDeps},
        presenter::{ImagePresenter, ImagePresenterDeps},
        sibling_navigator::SiblingFolderNavigator,
        sink_callbacks::MainViewModelSinkCallbacks,
        traits::FileActionServiceExecutor,
        zoom_detail::CompletionInbox,
    };
    use pr_app::viewmodels::{
        compare::CompareViewModel,
        main::{
            FormatContextSource, MainEvent, MainViewModelDeps, MainWorkerPort, PresentationBridge, SettingsSource,
            ViewerHandle, remember_move_copy_folder,
        },
        viewer_state::ViewerState,
    };
    use pr_core::catalog::generation::GenerationClock;

    let mut catalog = ReviewCatalog::new();
    catalog.bind_to_current_thread();
    let clock = Arc::new(GenerationClock::default());
    let viewer = ViewerHandle::new(ViewerState::new());
    let bridge = PresentationBridge::new(viewer.clone());
    let settings = SettingsSource::new(services.settings_store());
    let texts = Arc::new(LocalizedTexts);
    let format = Arc::new(LocalizedFormat::new());
    let inbox = CompletionInbox::new(host.wake.clone());
    // Rust-only (L5): the scheduler is also the gate the metadata index yields to.
    let mut index_gate = None;
    let preload = match host.preload_controller {
        Some(controller) => controller,
        None => {
            let feed = CatalogFeed::new();
            let scheduler = (services.preload_scheduler_factory())(feed.entries_fn(), feed.version_fn())?;
            index_gate = Some(Arc::clone(&scheduler));
            Arc::new(FeedPreloadController::new(scheduler, feed)) as Arc<dyn IPreloadController>
        }
    };
    let image_bridge = bridge.clone();
    let status_bridge = bridge.clone();
    let initial_bridge = bridge.clone();
    let zoom_bridge = bridge.clone();
    let viewport = services.viewport_size_source();
    let store = services.settings_store();
    let observer = host.observer;
    let sink = host.sink_factory.create(MainViewModelSinkCallbacks {
        set_current_image: Box::new(move |_, is_file_change, change| {
            image_bridge.on_set_current_image(change, is_file_change);
        }),
        set_status_text: Box::new(move |_| status_bridge.on_set_status_text()),
        apply_initial_view_mode: Box::new(move || {
            initial_bridge.apply_initial_view(viewport.viewport_size(), &store.current());
        }),
        on_presented: Box::new(move |path| observer.on_presented(path)),
        take_viewer_zoom_change: Box::new(move || zoom_bridge.take_viewer_zoom_change()),
    });
    let mut compare = None;
    format.with_context(&mut |context| compare = Some(CompareViewModel::new(context)));
    let compare = compare.ok_or_else(|| RegistryError {
        service: "compare_view_model",
        message: "format context unavailable".to_owned(),
    })?;
    let preview = services.preview_service()?;
    let thumbnails = services.thumbnail_cache()?;
    let hash = services.file_hash_service()?;
    let writer = services.session_writer()?;
    let fs = services.file_system();
    let metrics = services.metrics();
    let log = services.log();
    let presenter = ImagePresenter::new(
        ImagePresenterDeps {
            clock: clock.clone(),
            preview_service: preview.clone(),
            thumbnail_cache: thumbnails.clone(),
            preload: preload.clone(),
            hasher: hash.clone(),
            metrics: metrics.clone(),
            session_store: Some(services.session_store()),
            session_writer: Some(writer.clone()),
            sink,
            file_system: Some(fs.clone()),
            on_presented_hook: None,
            ui_scheduler: Some(host.ui_scheduler.clone()),
            busy_retry_delay: None,
            runner: Some(host.runner.clone()),
            stat_worker: Some(pr_platform_win::thread_priority::navigation_stat_worker().clone()),
            wake: host.wake,
            indicator_delay: None,
        },
        compare,
    );
    let folder_coordinator = FolderLoadCoordinator::new(FolderLoadDeps {
        clock: clock.clone(),
        explorer_order: services.explorer_order(),
        file_system: fs.clone(),
        session_store: services.session_store(),
        settings_store: services.settings_store(),
        session_writer: Some(writer.clone()),
        latest_explorer: Some(services.explorer_snapshot()),
        worker: Arc::new(MainWorkerPort::new(
            host.runner.clone(),
            inbox.clone(),
            MainEvent::FolderLoad,
        )),
        log: log.clone(),
        perf: None,
    });
    let actions = Arc::new(FileActionServiceExecutor::new(services.file_action_service()));
    let undo = services.undo_service();
    let action_settings = settings.clone();
    let remember_settings = settings.clone();
    let remember_log = log.clone();
    let file_action_controller = FileActionController::new(FileActionDeps {
        clock: clock.clone(),
        file_actions: Some(actions.clone()),
        undo_service: Some(undo.clone()),
        dialog_service: Some(host.dialog_service.clone()),
        preload_controller: Some(preload.clone()),
        natural_comparer: services.natural_comparer(),
        get_settings: Box::new(move || action_settings.current()),
        file_system: Some(fs.clone()),
        remember_folder: Some(Box::new(move |operation, folder| {
            remember_move_copy_folder(&remember_settings, remember_log.as_ref(), operation, folder);
        })),
        worker: Arc::new(MainWorkerPort::new(
            host.runner.clone(),
            inbox.clone(),
            MainEvent::FileAction,
        )),
        texts: texts.clone(),
        log: log.clone(),
    });
    let duplicate_controller = DuplicateCleanupController::new(DuplicateCleanupDeps {
        clock: clock.clone(),
        file_actions: Some(actions),
        hash_service: Some(hash),
        file_system: fs.clone(),
        dialog_service: Some(host.dialog_service.clone()),
        preload_controller: Some(preload.clone()),
        thumbnail_cache: Some(thumbnails),
        preview_service: Some(preview.clone()),
        clear_disk_caches: None,
        worker: Arc::new(MainWorkerPort::new(
            host.runner.clone(),
            inbox.clone(),
            MainEvent::Duplicate,
        )),
        texts: texts.clone(),
        log: log.clone(),
    });
    let raw_settings = settings.clone();
    let webp_settings = settings.clone();
    let sibling_navigator = Arc::new(SiblingFolderNavigator::new(
        clock.clone(),
        fs.clone(),
        Some(Arc::new(move || raw_settings.current().raw_support_enabled)),
        Some(Arc::new(move || webp_settings.current().webp_heic_support_enabled)),
    ));
    let cell_runner = Arc::clone(&host.runner);
    let mut view_model = MainViewModel::new(MainViewModelDeps {
        catalog,
        clock,
        folder_coordinator,
        presenter,
        viewer,
        bridge,
        settings,
        file_system: fs,
        file_action_controller,
        file_action_gate: FileActionGate::new(host.ui_scheduler),
        sibling_navigator,
        duplicate_controller,
        dialog_service: host.dialog_service,
        session_writer: writer,
        undo_service: undo,
        preview_service: preview,
        preload_controller: Some(preload),
        reset_caches_action: None,
        metrics,
        folder_picker: host.folder_picker,
        clipboard: Some(host.clipboard),
        external_editor: None,
        texts,
        format,
        inbox,
        runner: host.runner,
        log,
    });
    view_model.set_collection_store(Arc::new(CollectionStore::new(
        services.file_system(),
        services.paths().collections_file(),
    )));
    // Rust-only: "Keep sort and filter for every folder".
    view_model.set_kept_view_store(Arc::new(KeptViewStore::new(
        services.file_system(),
        services.paths().kept_view_file(),
    )));
    // Rust-only: "Recent folders". One small read, and only when the file is there.
    view_model.set_recent_store(Arc::new(RecentFoldersStore::new(
        services.file_system(),
        services.paths().recent_folders_file(),
    )));
    // Rust-only: read when the saved filters panel is first shown, not here.
    let searches = Arc::new(SearchStore::new(
        services.file_system(),
        services.paths().searches_file(),
    ));
    view_model.set_search_store(Arc::clone(&searches));
    // Rust-only (E3): edited photos are shown with their edit. Without `edits.json` this costs one stat per folder.
    view_model.set_develop(services.edit_source()?, Arc::new(render_platform_image));
    // Rust-only: the lens database is read when a photo with its switch on, or the lens panel, first asks.
    view_model.set_lens_database(services.lens_backend());
    // Rust-only: nothing is decoded until a RAW is developed from its sensor data.
    view_model.set_raw_sensor(raw_sensor_backend(
        &services.decoder_deps(),
        &libraw_probe(),
        denoised_source(services.file_system(), services.paths().edit_blobs_dir()),
    ));
    // Rust-only (E5): read when edit mode opens, not here.
    view_model.set_preset_store(Arc::new(PresetStore::new(
        services.file_system(),
        services.paths().presets_file(),
    )));
    // Rust-only: the versions of the edits, kept in `edits.json`.
    view_model.set_version_store(Arc::new(EditStore::new(
        services.file_system(),
        services.paths().edits_file(),
    )));
    // Rust-only (E6): Ctrl+E and the "Export" menu.
    view_model.set_exporter(services.jpeg_exporter()?);
    // Rust-only: "Show in Explorer" and "Open export folder".
    view_model.set_explorer_opener(Box::new(|arguments: &str| {
        explorer_command(arguments).spawn().map(drop)
    }));
    // Rust-only (E4): the last export options and presets, read once a photo is on screen.
    view_model.set_export_store(Arc::new(ExportStore::new(
        services.file_system(),
        services.paths().export_file(),
    )));
    // Rust-only: "Blend exposures" of the workspace.
    view_model.set_merger(services.merger()?);
    if let Some(gate) = index_gate {
        let metadata = services.metadata_source()?;
        view_model.set_metadata_index(metadata.clone(), gate.clone());
        // Rust-only: the photos taken in a row. Nothing is read until "Find bursts".
        view_model.set_bursts(BurstDeps {
            source: metadata.clone(),
            gate: gate.clone(),
            runner: Arc::new(pr_platform_win::thread_priority::LowPriorityRunner),
        });
        // Rust-only: the library folders. Nothing is read until their panel is shown. Their index also follows the
        // moves, renames, undos and written values of this window, over the same store.
        view_model.set_library(LibraryDeps {
            file_system: services.file_system(),
            source: metadata,
            gate: gate.clone(),
            store: Arc::new(LibraryStore::new(
                services.file_system(),
                services.log(),
                services.paths().library_file(),
                services.paths().library_index_dir(),
            )),
            edits: Arc::new(EditStore::new(services.file_system(), services.paths().edits_file())),
            collections: Arc::new(CollectionStore::new(
                services.file_system(),
                services.paths().collections_file(),
            )),
            searches,
            clock: services.clock(),
            scan_runner: Arc::new(pr_platform_win::thread_priority::LowPriorityRunner),
        });
        // Rust-only (W7): the thumbnails of the workspace cells. Nothing is made until a cell is on screen.
        let shared = services.clone();
        view_model.set_thumbnails(Box::new(move |report| {
            create_thumbnail_loader(&shared, gate, cell_runner, report)
                .map_err(|error| {
                    shared
                        .log()
                        .error("The thumbnail loader could not be created", Some(&error))
                })
                .ok()
        }));
    }
    Ok(view_model)
}

/// Rust-only (R5b): connects rating, flag and label to `view_model`. The switch is off until `metadata-settings.json` has
/// been read on a worker; the writer reads the same file at every use.
pub fn connect_rating(view_model: &mut MainViewModel, services: &SharedServices) {
    let metadata = Arc::new(metadata_writer(
        services.file_system(),
        services.clock(),
        services.paths(),
    ));
    view_model.set_metadata_writer(metadata.clone(), false);
    view_model.set_rating_store(metadata);
}

fn metadata_writer(
    file_system: Arc<dyn FileSystem>,
    clock: Arc<dyn Clock>,
    paths: &AppPaths,
) -> SettingsMetadataWriter {
    SettingsMetadataWriter::new(
        file_system,
        Arc::new(pr_platform_win::file_replacer::WindowsFileReplacer),
        clock,
        paths.metadata_settings_file(),
        paths.xmp_backup_dir(),
    )
    .with_lock(paths.metadata_write_lock_file())
    // A JPEG in the cloud is not downloaded to judge a conditional text.
    .with_cloud_check(super::cloud_files::cloud_only)
}

#[cfg(all(test, windows))]
mod tests {
    use std::io::Write;
    use std::os::windows::fs::OpenOptionsExt;

    use pr_app::coordinators::metadata::{MetadataFailure, MetadataWriter};
    use pr_core::abstractions::SystemClock;
    use pr_core::io::physical::PhysicalFileSystem;
    use pr_core::metadata::{SidecarError, TextEdit, TextField, XmpChange};
    use pr_test_support::TempRoot;

    use super::*;

    #[test]
    fn the_app_does_not_open_a_jpeg_in_the_cloud_to_judge_a_text() {
        let root = TempRoot::new("shell-cloud-jpeg");
        let paths = AppPaths::new(root.path(), None, true);
        let settings = paths.metadata_settings_file();
        std::fs::create_dir_all(settings.parent().expect("a folder")).expect("folder");
        std::fs::write(&settings, br#"{"version":1,"ratingEnabled":true}"#).expect("settings");
        let photo = root.join("a.cr3");
        std::fs::write(&photo, b"x").expect("photo");
        // A JPEG without a text, marked offline.
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .attributes(0x1000)
            .open(root.join("a.jpg"))
            .expect("create")
            .write_all(&[
                0xFF, 0xD8, 0xFF, 0xC0, 0, 11, 8, 0, 1, 0, 1, 1, 1, 0x11, 0, 0xFF, 0xDA, 0, 8, 1, 1, 0, 0, 63, 0, 7,
                0xFF, 0xD9,
            ])
            .expect("jpeg");
        let writer = metadata_writer(Arc::new(PhysicalFileSystem), Arc::new(SystemClock), &paths);
        let change = XmpChange::Text(TextEdit {
            set: vec![(TextField::Title, vec!["N".to_owned()])],
            only_if: vec![(TextField::Title, Vec::new())],
        });

        let result = writer.write(&photo.to_string_lossy(), &change, None);

        assert!(
            matches!(result, Err(MetadataFailure::Sidecar(SidecarError::HeldBack))),
            "{result:?}"
        );
        assert!(!root.join("a.xmp").exists());
    }
}
