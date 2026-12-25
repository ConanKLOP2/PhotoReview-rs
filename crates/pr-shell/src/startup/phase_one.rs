//! Port of `PhotoReview.Shell.Win32/Startup/ShellStartup.cs` lines 253-359 (the first half of `StartupCoreAsync`, baseline `7eaee2a2`): services, error log, prefetches, settings and language load, logging switch, forward coalescer and the single-instance lock.
//! Unlike C#, which always prefetches the Explorer order, the prefetch runs only when the sort mode uses that order: the folder load never reads it otherwise, and the query reads every item of the folder in this process and in explorer.exe during the first decode.
//! Rust has no async: the two C# awaits become `startup::ui_hop` hops. EVERY path ends in exactly one call of `done` on the UI thread: `Ok(Proceed)`, `Ok(SecondInstanceExit)` or `Err`.
//! Each step runs under `error::catch_step`, so a panic is an `Err(Panicked)` and never leaves a window-less process holding the mutex.

use pr_app::localization::service::LocalizationService;
use pr_app::misc::app_log::AppLog;
use pr_app::startup::context::StartupTask;
use pr_app::startup::error_log;
use pr_app::startup::forwarded_open::new_forward_coalescer;
use pr_app::startup::instance::{
    HandoffDecision, InstanceGate, handoff_decision, instance_message_text, startup_box_title, try_take_lock,
};
use pr_app::startup::{early_decode, settings_load};
use pr_app::windowing::contracts::WindowPlacementStore;
use pr_core::abstractions::DialogService;
use pr_core::model::{ImageSortMode, uses_explorer_order};
use pr_l10n::localizer::Localizer;
use pr_platform_win::host::main_window::core::{DEFAULT_HEIGHT_DIP, DEFAULT_WIDTH_DIP, PREVIEW_QUALITY_MULTIPLIER};
use pr_platform_win::shell_startup::monitor_probe::Win32MonitorProbe;
use std::path::Path;
use std::rc::Rc;
use std::sync::{Arc, PoisonError};

use pr_app::startup::settings_load::LoadedSettings;
use pr_app::startup::ui_hop::HopLost;

use super::composition_root::{ShellHostServices, ShellServices};
use super::error::{StartupError, catch_step};
use super::graph::{GraphInputs, diag_options, global_log, production_graph_builder};
use super::instance::{ScopeGate, create_scope};
use super::state::StartupState;

/// How the first half ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PhaseOneOutcome {
    /// Go on: this process holds the instance lock (or is a `--smoke` run, which takes none).
    Proceed,
    /// Another instance owns the request: quit with exit code 0 (C# `_exitCode = 0; MessageLoop.Quit(0)`). The caller does the quit.
    SecondInstanceExit,
}

/// The continuation of the first half (UI thread, called exactly once).
pub type PhaseOneDone = Box<dyn FnOnce(Result<PhaseOneOutcome, StartupError>)>;

/// The folder to ask Explorer about early, if the folder load is going to use its answer.
fn folder_to_prefetch(launch_folder: Option<&str>, mode: ImageSortMode) -> Option<&str> {
    launch_folder.filter(|folder| !folder.is_empty() && uses_explorer_order(mode))
}

impl StartupState {
    /// C# lines 253-299, then (through the hop) 300-359. In order, on the UI thread unless said otherwise:
    ///
    /// 1. Services (255-260): build `ShellServices`, then the graph (an `Err` is `StartupError::Graph`); bind the dialog services (the first bind wins); `mark("servicesBuilt")`.
    /// 2. Error log (262-264), placement prefetch (273-277; none for smoke).
    /// 3. Log switch (281) and localization mode (282-283).
    /// 4. Settings worker (284-299, `Task.Run`): a named thread loads settings and language (Rust-only: with a source, a first run imports the C# `config.json` read-only) and sends the result through `ui_hop`. `after_file_loaded` (C# 291-294) starts the early-decode preparation when `launch.initial_file` is `Some`; the task is stored in the `early_decode` slot so the UI thread finds it after the hop. Every continuation captures a `Weak<StartupState>` (upgrade failure = the run is over).
    /// 5. The continuation (`on_settings_loaded`) runs on the UI thread when the worker sent its result.
    ///
    /// `start_phase_one` is `pub` because the integration tests (separate crate) call it. `done` receives the outcome of the whole half.
    pub fn start_phase_one(self: &Rc<Self>, done: PhaseOneDone) {
        let prepared = catch_step(|| {
            let owner = Rc::downgrade(&self.main);
            let services_options = std::mem::take(&mut self.options.borrow_mut().services);
            let services = Rc::new(ShellServices::build(
                ShellHostServices {
                    dispatcher: self.dispatcher.clone(),
                    message_loop: Some(self.message_loop.clone()),
                    owner_window: Rc::new(move || {
                        let window = owner.upgrade().and_then(|slot| slot.borrow().clone());
                        window.map_or(0, |window| window.hwnd())
                    }),
                },
                self.hub.clone(),
                global_log(),
                services_options,
            ));
            // Keep the host services available to failure cleanup even if the graph builder fails.
            *self.services.borrow_mut() = Some(services.clone());
            let builder = self
                .options
                .borrow_mut()
                .graph_builder
                .take()
                .unwrap_or_else(production_graph_builder);
            let graph = builder(GraphInputs {
                services: services.clone(),
                dispatcher: self.dispatcher.clone(),
                message_loop: self.message_loop.clone(),
                hub: self.hub.clone(),
                log: global_log(),
                mark: self.mark.clone(),
            })
            .map_err(|e| StartupError::Graph(e.to_string()))?;
            services.bind_dialog_services(graph.dialog_services.clone());
            let store = graph.settings_store.clone();
            let localization = graph.localization.clone();
            let previews = graph.previews.clone();
            let log = graph.log.clone();
            let config_file = graph.config_file.clone();
            let csharp_config = graph.csharp_config.clone();
            let placement_file = graph.window_placement_file.clone();
            *self.graph.borrow_mut() = Some(graph);
            (self.mark)("servicesBuilt");
            error_log::configure(Some(
                config_file
                    .parent()
                    .unwrap_or_else(|| Path::new(""))
                    .join(error_log::FILE_NAME),
            ));
            if !self.launch.smoke {
                let handle = self.placement_store.prefetch(&placement_file.to_string_lossy());
                *self.placement_load.lock().unwrap_or_else(PoisonError::into_inner) = Some(handle);
            }
            let diag = diag_options();
            store.subscribe_changed(Box::new(move |settings| {
                AppLog::global().set_enabled(settings_load::logging_enabled(settings, &diag));
                Ok(())
            }));
            localization
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .set_mode(LocalizationService::parse_mode(&self.args));
            Ok((store, csharp_config, localization, previews, log))
        });
        let (store, csharp_config, localization, previews, log) = match prepared {
            Ok(parts) => parts,
            Err(error) => {
                done(Err(error));
                return;
            }
        };
        let weak = Rc::downgrade(self);
        let sender = pr_app::startup::ui_hop::ui_hop(self.ui.clone(), move |result| {
            if let Some(state) = weak.upgrade() {
                state.on_settings_loaded(result, done);
            }
        });
        let placement = self.placement_load.clone();
        let early = self.early_decode.clone();
        let initial = self.launch.initial_file.is_some();
        let mark = self.mark.clone();
        // If spawning fails the captured sender drops and posts HopLost; no UI-thread join.
        let _worker = std::thread::Builder::new()
            .name("PhotoReview.SettingsLoad".into())
            .spawn(move || {
                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    settings_load::load_settings_and_language(
                        &store,
                        csharp_config.as_deref(),
                        &localization,
                        &*mark,
                        &|_| {
                            if initial {
                                let handle = placement.lock().unwrap_or_else(PoisonError::into_inner).take();
                                let previews = previews.clone();
                                let log = log.clone();
                                let task = StartupTask::spawn("PhotoReview.EarlyDecodePlan", move || {
                                    let placement = handle.and_then(pr_app::windowing::contracts::PrefetchHandle::join);
                                    early_decode::prepare_early_decode(
                                        placement.as_ref(),
                                        previews,
                                        &Win32MonitorProbe,
                                        DEFAULT_WIDTH_DIP,
                                        DEFAULT_HEIGHT_DIP,
                                        PREVIEW_QUALITY_MULTIPLIER,
                                        &*log,
                                    )
                                });
                                *early.lock().unwrap_or_else(PoisonError::into_inner) = Some(task);
                            }
                        },
                    )
                }))
                .unwrap_or_else(|payload| {
                    Err(settings_load::StartupLoadError::Worker(
                        pr_core::abstractions::panic_message(payload.as_ref()),
                    ))
                });
                sender.send(result);
            });
    }

    /// C# lines 300-359 after `await settingsLoad`. `Err(HopLost)` is `StartupError::Worker`, `Ok(Err(e))` is `StartupError::Settings(e)`. Then, in order:
    ///
    /// 1. Apply the loaded settings (mark `settingsLoaded`); keep the held-back import entries for phase two.
    /// 2. Logging (307-316; the C# `Context` of 300-303 has no reader and is not built) and the forward coalescer (329-330, also for smoke).
    /// 3. Instance lock (331-354): smoke takes none. The mode comes from the settings just read, BEFORE any lock. `Ok(true)` -> step 4; `Ok(false)` -> the hand-off: a worker forwards the request to the owner (blocks up to 1.5 s), then `done(Ok(SecondInstanceExit))`, with a message box when `handoff_decision` says so. The scope stays in the state (the shutdown disposes it).
    /// 4. `mark("instanceLock")` when a lock is held.
    /// 5. Explorer-order prefetch (C# 266-271, non-blocking), also for smoke, then `done(Ok(Proceed))`. C# starts it before the settings load and unconditionally; here a launch that only forwards its file, or fails, never queries Explorer, and neither does a sort mode that decides the order itself (`uses_explorer_order`, the test the folder load applies; a setting changed in between just makes the load run its own query). It stays before `done`: phase two's `open_initial` consumes it.
    ///
    /// Panics in any step are `StartupError::Panicked` through `catch_step`.
    pub(super) fn on_settings_loaded(
        self: &Rc<Self>,
        result: Result<Result<LoadedSettings, pr_app::startup::settings_load::StartupLoadError>, HopLost>,
        done: PhaseOneDone,
    ) {
        let step = catch_step(|| {
            let loaded = result.map_err(|e| StartupError::Worker(e.to_string()))??;
            let (localization, log, explorer) = {
                let graph = self.graph.borrow();
                let graph = graph
                    .as_ref()
                    .ok_or_else(|| StartupError::Graph("Startup graph is unavailable.".into()))?;
                (
                    graph.localization.clone(),
                    graph.log.clone(),
                    graph.explorer_order.clone(),
                )
            };
            settings_load::apply_loaded_settings(&localization, &loaded, &*self.mark);
            *self.settings.borrow_mut() = Some(loaded.settings.clone());
            *self.held_back_import.borrow_mut() = loaded.held_back.clone();
            let diag = diag_options();
            AppLog::global().set_enabled(settings_load::logging_enabled(&loaded.settings, &diag));
            let (startup, diag_line) = settings_load::startup_log_lines(&self.args, &diag);
            if AppLog::global().enabled() {
                AppLog::global().info(&startup);
            }
            if let Some(line) = diag_line {
                AppLog::global().write_forced(|| AppLog::global().error(&line, None));
            }
            let coalescer = new_forward_coalescer(self.ui.clone(), log.clone());
            *self.coalescer.borrow_mut() = Some(coalescer.clone());
            if !self.launch.smoke {
                let prefix = self.options.borrow().instance_name_prefix.clone();
                let scope = create_scope(loaded.settings.instance_mode, coalescer, log.clone(), &prefix)?;
                *self.instance.borrow_mut() = Some(scope.clone());
                let gate = Arc::new(ScopeGate::new(scope, log));
                if !try_take_lock(&*gate, self.launch.launch_folder.as_deref())? {
                    return Ok(Some(gate));
                }
                (self.mark)("instanceLock");
            }
            let mode = loaded.settings.image_sort_mode_or_default();
            if let Some(folder) = folder_to_prefetch(self.launch.launch_folder.as_deref(), mode) {
                explorer.prefetch(Path::new(folder), pr_app::startup::options::EXPLORER_PREFETCH_TIMEOUT);
            }
            Ok(None)
        });
        let gate = match step {
            Err(error) => {
                done(Err(error));
                return;
            }
            Ok(None) => {
                done(Ok(PhaseOneOutcome::Proceed));
                return;
            }
            Ok(Some(gate)) => gate,
        };
        let mode = gate.mode();
        let weak = Rc::downgrade(self);
        let sender = pr_app::startup::ui_hop::ui_hop(
            self.ui.clone(),
            move |result: Result<Result<bool, pr_app::startup::instance::InstanceStartError>, HopLost>| {
                if let Some(state) = weak.upgrade() {
                    let outcome = catch_step(|| {
                        let forwarded = result.map_err(|e| StartupError::Worker(e.to_string()))??;
                        if let HandoffDecision::ExitWithMessage(kind) = handoff_decision(forwarded, mode) {
                            let service = state
                                .services
                                .borrow()
                                .as_ref()
                                .map(|s| s.dialog_service.clone())
                                .ok_or_else(|| StartupError::Graph("Startup services are unavailable.".into()))?;
                            let loc = Localizer::current();
                            service.show_message(&startup_box_title(&loc), &instance_message_text(kind, &loc));
                        }
                        Ok(PhaseOneOutcome::SecondInstanceExit)
                    });
                    done(outcome);
                }
            },
        );
        let folder = self.launch.launch_folder.clone();
        let paths = self.launch.existing_paths().to_vec();
        let _worker = std::thread::Builder::new()
            .name("PhotoReview.Handoff".into())
            .spawn(move || {
                // An unwinding worker drops the sender, producing HopLost on the UI thread.
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    gate.forward_to_owner(folder.as_deref(), &paths)
                }));
                if let Ok(result) = outcome {
                    sender.send(result);
                }
            });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pr_core::model::serde_ext::LenientEnum;

    #[test]
    fn folder_to_prefetch_without_a_folder_is_none_in_every_mode() {
        for &mode in ImageSortMode::MEMBERS {
            assert_eq!(folder_to_prefetch(None, mode), None, "{mode:?}");
            assert_eq!(folder_to_prefetch(Some(""), mode), None, "{mode:?}");
        }
    }

    #[test]
    fn folder_to_prefetch_is_the_folder_only_for_modes_that_use_explorer_order() {
        let folder = r"C:\photos";
        for mode in [
            ImageSortMode::Default,
            ImageSortMode::NameAscending,
            ImageSortMode::NameDescending,
        ] {
            assert_eq!(folder_to_prefetch(Some(folder), mode), None, "{mode:?}");
        }
        for mode in [
            ImageSortMode::Name,
            ImageSortMode::SizeDescending,
            ImageSortMode::SizeAscending,
        ] {
            assert_eq!(folder_to_prefetch(Some(folder), mode), Some(folder), "{mode:?}");
        }
        for &mode in ImageSortMode::MEMBERS {
            assert_eq!(
                folder_to_prefetch(Some(folder), mode).is_some(),
                uses_explorer_order(mode),
                "{mode:?}"
            );
        }
    }
}
