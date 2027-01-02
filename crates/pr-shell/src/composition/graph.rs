//! The production `GraphBuilder`: `SharedServices` + the view model factory + `DialogServices` over the host services. C# counterparts: `ShellCompositionRoot.Build(host, hub, overrides)` (the graph half) and
//! `AppHost.BuildServices(overrides)`, baseline `7eaee2a2`. `startup/graph.rs` re-exports `GraphOverrides` and `production_graph_builder_with`, so the public paths are
//! `pr_shell::startup::graph::{GraphOverrides, production_graph_builder_with}`.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use pr_app::viewmodels::main::MainViewModel;
use pr_core::abstractions::{Clock, ExplorerOrderProvider, Log, RecycleBin};
use pr_core::app_paths::AppPaths;
use pr_platform_win::host::main_window::core::SharedViewModel;

use super::registry::{DecoderFactoryWrapper, RegistryError, SharedServices};
use crate::startup::graph::{GraphBuilder, GraphInputs};
use crate::startup::secondary_dialogs::DialogServices;

/// The Rust twin of C# `ShellStartupOptions.ServiceOverrides`, restricted to the overrides the integration tests use. `None` = the production service. `csharp_config` is replaceable
/// because the first-run import source must be (a test with its own paths must never reach the real C# file).
#[derive(Default)]
pub struct GraphOverrides {
    /// Replaces `AppPaths::from_environment()` (a test points every file under a temp root).
    pub paths: Option<AppPaths>,
    /// Replaces the process log given in `GraphInputs::log`.
    pub log: Option<Arc<dyn Log>>,
    /// Replaces the real Recycle Bin. A test that moves or deletes files MUST pass one (AGENTS.md: never the user's real bin).
    pub recycle_bin: Option<Arc<dyn RecycleBin>>,
    /// Replaces the Explorer order service (no STA pump thread is started when `Some`).
    pub explorer_order: Option<Arc<dyn ExplorerOrderProvider>>,
    /// Replaces `SystemClock`.
    pub clock: Option<Arc<dyn Clock>>,
    /// Wraps the registry's decoder factory (`ShellStalePreviewTests` decorates `IImageDecoderFactory`).
    pub decoder_wrapper: Option<DecoderFactoryWrapper>,
    /// The C# `config.json` a first run imports (Rust-only). `None` = the environment's source, or NO source when `paths` is replaced.
    pub csharp_config: Option<PathBuf>,
}

impl std::fmt::Debug for GraphOverrides {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("GraphOverrides")
            .field("paths", &self.paths.is_some())
            .field("log", &self.log.is_some())
            .field("recycle_bin", &self.recycle_bin.is_some())
            .field("explorer_order", &self.explorer_order.is_some())
            .field("clock", &self.clock.is_some())
            .field("decoder_wrapper", &self.decoder_wrapper.is_some())
            .field("csharp_config", &self.csharp_config.is_some())
            .finish()
    }
}

/// The first-run import source of the graph `explicit` wins; otherwise replaced paths (a test) mean none, and `environment` is not
/// even asked; otherwise `environment` (`app_paths::csharp_import_source_from_environment`).
pub fn select_import_source(
    paths_overridden: bool,
    explicit: Option<PathBuf>,
    environment: impl FnOnce() -> Option<PathBuf>,
) -> Option<PathBuf> {
    match explicit {
        Some(path) => Some(path),
        None if paths_overridden => None,
        None => environment(),
    }
}

/// The production builder with `overrides` applied (C# `ShellCompositionRoot.Build(host, hub, overrides)` + `AppHost.BuildServices`). The returned closure runs on the UI thread, once: it resolves log, import source, paths and clock
/// from the overrides, builds `PlatformServices::production` (an overridden adapter is NOT created: no Explorer pump thread, no real Recycle Bin facade), then `SharedServices::build`, then the `StartupGraph`;
/// `view_model` is a factory the window step calls after loaded settings have been applied. An `Err` becomes `StartupError::Graph(text)`. Nothing here reads `%LOCALAPPDATA%` when `overrides.paths` is `Some`.
pub fn production_graph_builder_with(overrides: GraphOverrides) -> GraphBuilder {
    Box::new(move |inputs| {
        use super::adapters::LazyPrewarmPreviews;
        use super::contracts::SharedServiceOptions;
        use super::platform::{PlatformOverrides, PlatformServices};
        use super::registry::SharedServiceInputs;
        use crate::startup::{error::StartupError, graph::StartupGraph};
        use pr_core::abstractions::{PhysicalSourceReader, SystemClock};
        use pr_imaging::pixel_memory::PixelBufferImageCodec;

        let log = overrides.log.unwrap_or_else(|| inputs.log.clone());
        let csharp_config = select_import_source(
            overrides.paths.is_some(),
            overrides.csharp_config,
            pr_core::app_paths::csharp_import_source_from_environment,
        );
        let paths = overrides.paths.unwrap_or_else(AppPaths::from_environment);
        let clock = overrides.clock.unwrap_or_else(|| Arc::new(SystemClock));
        let platform = PlatformServices::production(
            log.clone(),
            PlatformOverrides {
                recycle_bin: overrides.recycle_bin,
                explorer_order: overrides.explorer_order,
            },
        )?;
        let codec = PixelBufferImageCodec::shared();
        let thumbnail_codec = codec.clone();
        let memory = platform.memory_info.clone();
        let services = SharedServices::build(SharedServiceInputs {
            options: SharedServiceOptions {
                codec,
                wpf_fallback_decoder: None,
                thumbnail_decoder: Arc::new(move || {
                    Arc::new(pr_platform_win::wic::decoder::WicDirectDecoder::new(
                        thumbnail_codec.clone(),
                        None,
                        memory.clone(),
                    ))
                }),
            },
            paths: paths.clone(),
            log: log.clone(),
            clock: clock.clone(),
            source_reader: Arc::new(PhysicalSourceReader),
            platform,
            decoder_wrapper: overrides.decoder_wrapper,
            move_override: None,
        });
        let lazy_services = services.clone();
        Ok(StartupGraph {
            log,
            config_file: paths.config_file,
            csharp_config,
            window_placement_file: paths.window_placement_file,
            explorer_order: services.explorer_order(),
            settings_store: services.settings_store(),
            localization: services.localization(),
            previews: Arc::new(LazyPrewarmPreviews::new(services.clone())),
            size_source: services.viewport_size_source(),
            display_clock: services.display_clock(),
            view_model: Box::new(move || {
                build_shared_view_model(&lazy_services, &inputs).map_err(|error| StartupError::Graph(error.to_string()))
            }),
            journal: services.journal(),
            clock,
            session_writer: services.session_writer().ok(),
            dialog_services: dialog_services_of(&services),
        })
    })
}

/// C# `MainViewModelCompositionRoot.Create` + the shell's registrations, wrapped as the `Rc<RefCell<MainViewModel>>` the window shares (`SharedViewModel`), built from a `MainViewModelHost` of the shell's UI-thread services.
/// The `Arc::new(SharedDialogService(..))` line carries `#[allow(clippy::arc_with_non_send_sync)]` (justification in `adapters.rs`).
pub fn build_shared_view_model(
    services: &SharedServices,
    inputs: &GraphInputs,
) -> Result<SharedViewModel, RegistryError> {
    use super::{
        adapters::{SharedClipboard, SharedDialogService, Win32SinkFactoryAdapter},
        main_view_model::{MainViewModelHost, connect_rating, create_main_view_model},
    };
    use pr_app::coordinators::zoom_detail::ThreadRunner;
    use pr_app::services::contracts::NullPresentationObserver;
    use pr_platform_win::host::main_window::lifecycle::view_model_wake;
    use std::cell::RefCell;
    // The dialog facade is confined to the UI thread, like the C# host service.
    #[allow(clippy::arc_with_non_send_sync)]
    let dialog_service = Arc::new(SharedDialogService(inputs.services.dialog_service.clone()));
    let host = MainViewModelHost {
        ui_scheduler: inputs.services.ui_scheduler.clone(),
        dialog_service,
        folder_picker: Some(inputs.services.new_folder_picker()),
        clipboard: Box::new(SharedClipboard(inputs.services.clipboard.clone())),
        sink_factory: Box::new(Win32SinkFactoryAdapter(inputs.services.sink_factory.clone())),
        observer: Rc::new(NullPresentationObserver),
        wake: view_model_wake(inputs.dispatcher.clone()),
        preload_controller: None,
        runner: Arc::new(ThreadRunner),
    };
    let mut view_model = create_main_view_model(services, host)?;
    connect_rating(&mut view_model, services);
    connect_ai(&mut view_model, services);
    super::analysis::connect_analysis(&mut view_model, services);
    connect_assistant(&mut view_model, services);
    connect_stored_views(&mut view_model, services);
    super::features::connect_features(&mut view_model, services);
    Ok(Rc::new(RefCell::new(view_model)))
}

/// Rust-only: "Keep sort and filter for every folder" and "Recent folders". One small read each, and only when the file
/// is there. The window needs them before the first key; building the view model alone does not read them.
fn connect_stored_views(view_model: &mut MainViewModel, services: &SharedServices) {
    use pr_core::library::{kept_view::KeptViewStore, recent_folders::RecentFoldersStore};

    view_model.set_kept_view_store(Arc::new(KeptViewStore::new(
        services.file_system(),
        services.paths().kept_view_file(),
    )));
    view_model.set_recent_store(Arc::new(RecentFoldersStore::new(
        services.file_system(),
        services.paths().recent_folders_file(),
    )));
}

/// Rust-only: assistant access to chosen folders. The settings file is read on a worker, here and each time its panel
/// comes on screen.
fn connect_assistant(view_model: &mut MainViewModel, services: &SharedServices) {
    use pr_app::viewmodels::main::{AssistantDeps, FileAssistantStore};
    use pr_core::library::assistant_log::AssistantLog;

    // The server lies beside the app.
    let server_exe = std::env::current_exe()
        .ok()
        .and_then(|app| app.parent().map(|folder| folder.join("PhotoReviewMcp.exe")))
        .filter(|server| server.is_file())
        .and_then(|server| server.to_str().map(str::to_owned));
    view_model.set_assistant(AssistantDeps {
        store: Arc::new(FileAssistantStore {
            file_system: services.file_system(),
            path: services.paths().mcp_settings_file(),
        }),
        log: Arc::new(AssistantLog::new(
            services.file_system(),
            services.paths().assistant_changes_dir(),
        )),
        server_exe,
    });
    view_model.read_assistant_settings();
}

/// Rust-only: the local AI tools. Nothing is read, fetched or started until a click. Without them the app works as
/// before, so what fails here is only logged.
fn connect_ai(view_model: &mut MainViewModel, services: &SharedServices) {
    use super::ai::WorkerAiEngine;
    use pr_app::coordinators::ai::{AI_STATE_FILE, AiStateStore};
    use pr_app::misc::app_log::AppLog;
    use pr_app::viewmodels::main::AiDeps;
    use pr_core::ai::models::ModelStore;
    use pr_core::edit::blob_store::BlobStore;
    use pr_platform_win::http::{WinHttpModelTransport, WindowsDiskSpace};

    let folder_of = |path: PathBuf| path.parent().map(Path::to_path_buf);
    // The worker lies beside the app; the models beside the edits.
    let (Some(app_folder), Some(data_folder)) = (
        std::env::current_exe().ok().and_then(folder_of),
        folder_of(services.paths().edits_file()),
    ) else {
        return;
    };
    let engine = match WorkerAiEngine::production(app_folder, data_folder.clone()) {
        Ok(engine) => engine,
        Err(error) => {
            AppLog::global().error("The AI tools are not available", Some(&error));
            return;
        }
    };
    let store = match ModelStore::new(&data_folder, engine.store().models().to_vec()) {
        Ok(store) => store,
        Err(error) => {
            AppLog::global().error("The AI tools are not available", Some(&error));
            return;
        }
    };
    // One engine, so that faces and the other AI tools share the worker process.
    let engine = Arc::new(engine);
    view_model.set_face_engine(engine.clone());
    view_model.set_ai(AiDeps {
        engine,
        state: AiStateStore::new(services.file_system(), data_folder.join(AI_STATE_FILE)),
        store: Arc::new(store),
        blobs: Arc::new(BlobStore::new(
            services.file_system(),
            services.paths().edit_blobs_dir(),
        )),
        transport: Arc::new(WinHttpModelTransport),
        space: Arc::new(WindowsDiskSpace),
    });
}

/// The 14 fields of `DialogServices` from the registry, filled HERE (`StartupGraph::dialog_services` is the seam that exists). `update_checker` is the inert factory replacing the C# presenter's default checker fallback;
/// `benchmark_sessions` is `production_session_factory(..)` over the shared codec, a WIC decoder factory and the real Recycle Bin.
pub fn dialog_services_of(services: &SharedServices) -> Rc<DialogServices> {
    use super::{adapters::LazyDecoderFactory, texts::LocalizedTexts};
    use pr_app::{
        coordinators::zoom_detail::ThreadRunner,
        presenters::benchmark::{BenchmarkSessionDeps, production_session_factory},
    };
    use pr_imaging::pixel_memory::PixelBufferImageCodec;
    let platform = services.platform();
    let codec = PixelBufferImageCodec::shared();
    let memory = platform.memory_info.clone();
    let bin = services.recycle_bin();
    let physical_memory_bytes = services.physical_memory_bytes();
    Rc::new(DialogServices {
        settings_store: Some(services.settings_store()),
        localization: Some(services.localization()),
        // The Rust feed URL is not verified yet: the checker is built without a feed URL (`None`), so a manual check
        // fails without any network access or download URL; never register the C# feed here.
        update_checker: Some(super::update_http::update_checker()),
        decoder_factory: Some(Arc::new(LazyDecoderFactory::new(services.clone()))),
        journal: Some(services.journal()),
        recovery_retry: Some(services.recovery_retry()),
        file_system: services.file_system(),
        metrics: Some(services.metrics()),
        explorer_snapshot: Some(services.explorer_snapshot()),
        settings_texts: Arc::new(LocalizedTexts),
        shell_integration: platform.shell_integration.clone(),
        physical_memory_bytes,
        runner: Arc::new(ThreadRunner),
        benchmark_sessions: production_session_factory(BenchmarkSessionDeps {
            platform_codec: codec.clone(),
            payload_codec: platform.payload_codec.clone(),
            decoder_factory: Arc::new(move || {
                Arc::new(pr_platform_win::wic::decoder::WicDirectDecoder::new(
                    codec.clone(),
                    None,
                    memory.clone(),
                ))
            }),
            real_recycle_bin: Arc::new(move || bin.clone()),
            physical_memory_bytes,
            memory_probe: Some(platform.memory_probe.clone()),
            scratch_parent: None,
        }),
    })
}

#[cfg(test)]
mod tests {
    //! Rust-only: the guard that keeps a graph with replaced paths away from the real C# config.
    use super::select_import_source;
    use std::path::PathBuf;

    fn not_asked() -> Option<PathBuf> {
        panic!("the environment must not be asked")
    }

    #[test]
    fn select_import_source_explicit_wins_without_asking_the_environment() {
        for paths_overridden in [false, true] {
            let explicit = Some(PathBuf::from("explicit.json"));
            assert_eq!(
                select_import_source(paths_overridden, explicit.clone(), not_asked),
                explicit
            );
        }
    }

    #[test]
    fn select_import_source_replaced_paths_have_no_source_and_never_ask_the_environment() {
        assert_eq!(select_import_source(true, None, not_asked), None);
    }

    #[test]
    fn select_import_source_default_paths_take_the_environment_source() {
        let found = Some(PathBuf::from("environment.json"));
        assert_eq!(select_import_source(false, None, || found.clone()), found);
        assert_eq!(select_import_source(false, None, || None), None);
    }
}
