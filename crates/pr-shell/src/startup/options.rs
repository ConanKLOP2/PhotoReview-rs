//! Port of `PhotoReview.Shell.Win32/Startup/ShellStartup.cs` lines 20-82 (`ShellStartupOptions`, baseline `7eaee2a2`).
//!
//! Start-up options: the defaults are the real run, a test replaces one seam at a time and never touches the user's data. The window-free members (`EnvOptions`, constants) are `pr_app::startup::options`; this record adds the seams that name `pr-platform-win` types. Every `Option` seam is
//! `None` in production. The `Action<IServiceCollection>? ServiceOverrides` of the C# is [`ShellStartupOptions::graph_builder`] + [`ShellStartupOptions::services`] (there is no container).

use std::fmt;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use pr_app::startup::early_decode::MarkFn;
use pr_app::startup::options::EnvSource;
use pr_core::abstractions::{Clock, Log};
use pr_core::file_actions::journal::OperationJournal;
use pr_core::file_actions::journal_line::JournalEntry;
use pr_l10n::template::NumberCulture;
use pr_platform_win::host::main_window::MainWindow;
use pr_platform_win::host::main_window::windowing::ShellWindowingSeams;
use pr_platform_win::render::keep_alive::{OpenKeepAliveWork, TickClock};
use pr_platform_win::shell_startup::cloak::SetCloakedFn;
use pr_platform_win::shell_viewing::keep_warm::KeepWarmOptions;

use super::composition_root::ShellServicesOptions;
use super::graph::GraphBuilder;

/// C# `Func<IServiceProvider, Task<IReadOnlyList<JournalEntry>>>? JournalRecovery`: replaces the journal reconcile (tests record the order). Runs on a WORKER thread (hence `Send`), with the
/// pieces the real reconcile uses: the journal, the clock and the log.
pub type JournalRecoveryFn =
    Box<dyn FnOnce(Arc<OperationJournal>, Arc<dyn Clock>, Arc<dyn Log>) -> Vec<JournalEntry> + Send>;

/// C# `Action<ShellMainWindow>? OnMainWindowReady`: called on the UI thread when the main window is built, before the first image is opened.
pub type MainWindowReadyFn = Box<dyn FnOnce(&Rc<MainWindow>)>;

/// C# `ShellStartupOptions`.
pub struct ShellStartupOptions {
    /// C# `InstanceNamePrefix` (NE-6): env `PHOTOREVIEW_RS_INSTANCE_PREFIX` or `pr_core::identity::INSTANCE_PREFIX`.
    pub instance_name_prefix: String,
    /// C# `SetCloaked`: the DWM cloak seam; `None` = `try_set_cloaked`.
    pub set_cloaked: Option<SetCloakedFn>,
    /// C# `Windowing`: the F11 / monitor / DWM seams of the main window; `None` = real Win32.
    pub windowing: Option<ShellWindowingSeams>,
    /// C# `KeepWarm`: keep-warm options; `None` = environment (`PHOTOREVIEW_RS_GPU_KEEPWARM*`), enabled by default.
    pub keep_warm: Option<KeepWarmOptions>,
    /// C# `FrameLogPath`: the frame log file (tests); `None` = environment `PHOTOREVIEW_RS_FRAME_LOG`.
    pub frame_log_path: Option<PathBuf>,
    /// C# `KeepWarmWork`: the keep-warm work (tests: no real GPU); `None` = a private offscreen device on the real GPU.
    pub keep_warm_work: Option<OpenKeepAliveWork>,
    /// C# `KeepWarmTimestamp`: the clock of the keep-warm policy; `None` = the monotonic clock.
    pub keep_warm_timestamp: Option<TickClock>,
    /// C# `ServiceOverrides`, first half: builds the service graph; `None` = `graph::production_graph_builder()`.
    pub graph_builder: Option<GraphBuilder>,
    /// C# `ServiceOverrides`, second half: the replaceable parts of the host services (dialogs, pickers).
    pub services: ShellServicesOptions,
    /// C# `Mark`: the start-up mark sink; `None` = `pr_core::diagnostics::perf::startup_mark`. `Send + Sync`: workers mark too.
    pub mark: Option<MarkFn>,
    /// C# `PreferWarp`: WARP instead of the GPU (env `PHOTOREVIEW_RS_WARP=1`, RDP, tests).
    pub prefer_warp: bool,
    /// C# `Activate`: take the focus when the window is shown (smoke: never). Default `true`.
    pub activate: bool,
    /// C# `WarmGraphics`: warm the graphics on a worker from the start of the process (off with `PHOTOREVIEW_RS_NOWARM=1`).
    pub warm_graphics: bool,
    /// C# `InstallProcessHooks`: the process-wide panic hook (AppDomain/Task handlers). In-process tests turn it off. Default `true`.
    pub install_process_hooks: bool,
    /// C# `StartPerfListener`: the CSV perf listener of `PHOTOREVIEW_RS_PERF_TRACE`. Default `true`.
    pub start_perf_listener: bool,
    /// Rust-only: load `appearance.json` and make the resolved theme active before the first window is created (`pr_platform_win::appearance::load_and_apply`).
    /// Default `true`; in-process tests that must keep the classic palette turn it off.
    pub apply_appearance: bool,
    /// Rust-only (W4): read `workspace.json` next to `config.json` and write it back on changes. Default `true`;
    /// in-process tests turn it off.
    pub load_workspace: bool,
    /// Rust-only: offer the second screen and reopen it when it was left open. Default `true`; off for in-process tests
    /// (a smoke run never does).
    pub load_second_screen: bool,
    /// The number format published as the ambient culture (`pr_l10n::localizer::set_number_culture`), the twin of C# `CultureInfo.CurrentCulture`; `None` = the
    /// Windows user locale (`shell_startup::locale::user_number_culture`). Tests pin one so their texts do not depend on the machine.
    pub number_culture: Option<NumberCulture>,
    /// C# `JournalRecovery`: replaces the journal reconcile; `None` = `pr_core::file_actions::startup_recovery::spawn`.
    pub journal_recovery: Option<JournalRecoveryFn>,
    /// C# `OnMainWindowReady`.
    pub on_main_window_ready: Option<MainWindowReadyFn>,
    /// C# `SmokeTimeout`: the longest a `--smoke` run waits for its frame. Default `DEFAULT_SMOKE_TIMEOUT` (30 s).
    pub smoke_timeout: Duration,
}

impl fmt::Debug for ShellStartupOptions {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ShellStartupOptions")
            .field("instance_name_prefix", &self.instance_name_prefix)
            .field("prefer_warp", &self.prefer_warp)
            .field("activate", &self.activate)
            .field("warm_graphics", &self.warm_graphics)
            .field("smoke_timeout", &self.smoke_timeout)
            .finish_non_exhaustive()
    }
}

impl ShellStartupOptions {
    /// The C# property initialisers with the environment read through `env` (`EnvOptions::from_env`): the three env-driven members from there, `activate`, `install_process_hooks`,
    /// `start_perf_listener` = `true`, every seam `None`, `services` = `ShellServicesOptions::default()`, `smoke_timeout` = `DEFAULT_SMOKE_TIMEOUT`.
    pub fn from_env(env: &dyn EnvSource) -> Self {
        let env = pr_app::startup::options::EnvOptions::from_env(env);
        Self {
            instance_name_prefix: env.instance_name_prefix,
            prefer_warp: env.prefer_warp,
            warm_graphics: env.warm_graphics,
            activate: true,
            install_process_hooks: true,
            start_perf_listener: true,
            apply_appearance: true,
            load_workspace: true,
            load_second_screen: true,
            number_culture: None,
            smoke_timeout: pr_app::startup::options::DEFAULT_SMOKE_TIMEOUT,
            set_cloaked: None,
            windowing: None,
            keep_warm: None,
            frame_log_path: None,
            keep_warm_work: None,
            keep_warm_timestamp: None,
            graph_builder: None,
            services: ShellServicesOptions::default(),
            mark: None,
            journal_recovery: None,
            on_main_window_ready: None,
        }
    }
}

impl Default for ShellStartupOptions {
    /// `from_env(&ProcessEnv)`: the real run.
    fn default() -> Self {
        Self::from_env(&pr_app::startup::options::ProcessEnv)
    }
}
