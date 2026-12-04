//! Port of `PhotoReview.Shell.Win32/Startup/ShellStartup.cs` lines 84-216 (the class summary, `Run`, `Dispose`, `RunLoop`, `RunStartupGuardedAsync`), 360-392 (the second half of
//! `StartupCoreAsync`), 596-628 (`OnForwardedOpen`, `ObserveAsync`) and 630-640 (`LogUnhandledForced`) (baseline `d92d6aae`), and `Program.cs` `Main` (16 lines, the call). Unit W8-17e.
//! Contract: `contracts/W8-17e.md`.
//!
//! [`ShellStartup::run`] is what the Rust `main` (W8-20a) calls: it replaces `App.StartupCoreAsync` with a Win32 message loop and no WPF `Application`. Sequence (perf marks keep the names of the
//! WPF build): `appStartup`; DPI PerMonitorV2; the ambient number culture (P-489); warm the settings parser and the graphics on workers; `ShellLaunch`; dispatcher + `MessageLoop` of the UI thread; everything after that runs as a chain
//! of UI-thread steps (no async): services (`servicesBuilt`), Explorer prefetch, placement prefetch, settings + language on a worker (`settingsFileLoaded`, `languageLoaded`, `settingsLoaded`),
//! instance lock + hand-off (`instanceLock`) [W8-17d, `phase_one.rs`]; early decode only AFTER the lock (`earlyDecodeStarted`), hidden window + cloak + placement before `ShowWindow`
//! (`placementRestoredBeforeShow`, `windowShown`), view model + Direct2D surface (`mainWindowConstructed`), first frame (`firstPresent`, `windowRevealed`), first image; journal reconcile (INV-6) AFTER the
//! lock and AFTER the window is shown, before the loop takes its first input [W8-17e].

use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::time::Instant;

use pr_app::misc::app_log::AppLog;
use pr_app::startup::crash::{LoopFaultCounter, LoopVerdict, UnhandledError, describe_payload, loop_gave_up_message};
use pr_app::startup::early_decode::{self, MarkFn};
use pr_app::startup::forwarded_open::ForwardedOpenRouter;
use pr_app::startup::launch::ShellLaunch;
use pr_app::startup::options::{EXIT_STARTUP_FAILED, MAX_LOOP_FAULTS};
use pr_app::startup::settings_load::{self, LocalizerSettingsTexts, repair_notice};
use pr_app::startup::shutdown::FailureSteps;
use pr_app::startup::ui_hop::ui_hop;
use pr_core::abstractions::{DialogService, Log};
use pr_core::diagnostics::perf::startup_mark;
use pr_core::diagnostics::perf_csv::PerfCsvListener;
use pr_core::io::physical::PhysicalFileSystem;
use pr_l10n::localizer::{Localizer, built_in_english_localizer, set_number_culture};
use pr_platform_win::host::message_loop::MessageLoop;
use pr_platform_win::host::ui_dispatcher::Win32UiDispatcher;
use pr_platform_win::shell_startup::dpi::ensure_per_monitor_v2;
use pr_platform_win::shell_startup::local_time::local_time_parts;
use pr_platform_win::shell_startup::locale::user_number_culture;
use pr_platform_win::shell_startup::warmup::{warm_graphics, warm_settings_parser};
use pr_platform_win::shell_viewing::presentation_sink::ShellPresentationHub;

use super::error::{StartupError, catch_step};
use super::graph::global_log;
use super::options::ShellStartupOptions;
use super::phase_one::PhaseOneOutcome;
use super::shutdown::StateSteps;
use super::state::StartupState;

/// The entry point of the shell (C# `ShellStartup.Run`). A unit type: the state of a run is [`StartupState`].
#[derive(Debug, Clone, Copy)]
pub struct ShellStartup;

impl ShellStartup {
    /// C# `Run(args, options)` + `RunLoop()`: runs until the main window closes and returns the process exit code (`0` normal, `EXIT_STARTUP_FAILED` (1) when the start-up failed or the loop faulted
    /// `MAX_LOOP_FAULTS` times, `EXIT_SMOKE_TIMEOUT` (7) for a smoke run without a frame, the forced code of a smoke close). Call it on the process's MAIN thread: it owns the dispatcher and the loop.
    /// Never panics. In order:
    ///
    /// 1. `ShellLaunch::parse(args, &PhysicalFileSystem, &*global_log())` (C# `Run`, before the object exists); `options` as given (`ShellStartupOptions::default()` is the real run).
    /// 2. `process_start = Instant::now()` (the entry of `RunLoop`, C# `Stopwatch.GetTimestamp()`); perf listener: `options.start_perf_listener` -> `PerfCsvListener::try_start_from_environment(Some(version),
    ///    &|| local_time_parts())` (`shell_startup::local_time`), stored in the state; `mark("appStartup")` (mark = `options.mark` or `startup_mark`).
    /// 3. `ensure_per_monitor_v2(None)`; `set_number_culture(options.number_culture` or `user_number_culture())` before any thread that formats a text exists (C# `CultureInfo.CurrentCulture`; read
    ///    once, a later change of the Windows regional settings needs a restart, P-489); `warm_settings_parser(Arc<LocalizerSettingsTexts of the built-in English localizer>, mark)`; `warm_graphics(mark)` only when `options.warm_graphics`. The join
    ///    handles are dropped (fire and forget, C# `_ =`).
    /// 4. `Win32UiDispatcher::new(global_log())` and `MessageLoop::new(Rc::new(dispatcher.clone()))`: an `Err(HostError)` BEFORE the loop exists is logged `AppLog::error_forced("Startup failed", ..)` and the
    ///    run returns `EXIT_STARTUP_FAILED` (no box: nothing can show one yet; the C# `Main` crashed).
    /// 5. `router = ForwardedOpenRouter::new()` + `attach_to_current_thread()` (D-W8B6-15 e); `hub = Rc::new(ShellPresentationHub::new())`; `StartupState::new(..)`.
    /// 6. `install_process_hooks(..)` when `options.install_process_hooks`, run BEFORE the warm-up threads of step 3 (see there).
    /// 7. The FIRST step is posted, not run inline (C# `dispatcher.Post(() => _ = RunStartupGuardedAsync())`): `ui_hop(ui, |_| state.begin())` and `send(())`.
    /// 8. The loop (C# lines 175-194): `loop { match catch_unwind(AssertUnwindSafe(|| message_loop.run())) { Ok(Ok(code)) => { exit_code = code; break }, Ok(Err(HostError)) => log forced + `exit_code =
    ///    EXIT_STARTUP_FAILED`, break, Err(payload) => { log_unhandled_forced("UI loop exception", payload); if counter.record(MAX_LOOP_FAULTS) == GiveUp { exit_code = EXIT_STARTUP_FAILED; break } } } }`.
    ///    The `catch_unwind` around `run` is THE ONE panic catch of the UI thread (D-W8B6-25).
    /// 9. `forced_exit` (when set) replaces the exit code; `run_shutdown(&mut StateSteps::new(state.clone()))`; then `dispatcher.shutdown()` (C# `using var dispatcher`: LAST, so late posts of workers are dropped, D-W8B6-T9); return the code. Every `ui_hop` continuation of the run captures a `Weak<StartupState>` (an undelivered hop must not keep the state, and through it the dispatcher, alive after `run` returns).
    pub fn run<S: AsRef<str>>(args: &[S], options: ShellStartupOptions) -> i32 {
        let log = global_log();
        let launch = ShellLaunch::parse(args, &PhysicalFileSystem, &*log);
        let args: Vec<String> = args.iter().map(|arg| arg.as_ref().to_owned()).collect();
        let mut options = options;
        let process_start = Instant::now();
        let perf = if options.start_perf_listener {
            PerfCsvListener::try_start_from_environment(Some(env!("CARGO_PKG_VERSION")), &local_time_parts)
        } else {
            None
        };
        let mark: MarkFn = options.mark.take().unwrap_or_else(|| Arc::new(startup_mark));
        mark("appStartup");
        ensure_per_monitor_v2(None);
        // Before the warm-up threads start (review L1): a panic in a warm-up thread must reach the hook, not the default one (GUI subsystem: nobody sees that).
        if options.install_process_hooks {
            install_process_hooks(log.clone());
        }
        // C# `CultureInfo.CurrentCulture` (P-489): published before any worker, window or dialog formats a number. Display only: files are written invariant.
        set_number_culture(options.number_culture.take().unwrap_or_else(user_number_culture));
        let warm_mark = mark.clone();
        drop(warm_settings_parser(
            Arc::new(LocalizerSettingsTexts::new(built_in_english_localizer())),
            Box::new(move |phase| warm_mark(phase)),
        ));
        if options.warm_graphics {
            let warm_mark = mark.clone();
            drop(warm_graphics(Box::new(move |phase| warm_mark(phase))));
        }

        // Rust-only: the saved appearance (default: iOS, following Windows) is active before the first window and the first overlay exist.
        if options.apply_appearance {
            let _ = pr_platform_win::appearance::load_and_apply(&pr_core::app_paths::AppPaths::from_environment());
        }

        let dispatcher = match Win32UiDispatcher::new(log.clone()) {
            Ok(dispatcher) => dispatcher,
            Err(error) => {
                AppLog::global().error_forced("Startup failed", &error);
                return EXIT_STARTUP_FAILED;
            }
        };
        let message_loop = match MessageLoop::new(Rc::new(dispatcher.clone())) {
            Ok(message_loop) => Rc::new(message_loop),
            Err(error) => {
                AppLog::global().error_forced("Startup failed", &error);
                dispatcher.shutdown();
                return EXIT_STARTUP_FAILED;
            }
        };
        let router = ForwardedOpenRouter::new();
        router.attach_to_current_thread();
        let hub = Rc::new(ShellPresentationHub::new());
        let state = StartupState::new(
            args,
            launch,
            options,
            mark,
            process_start,
            dispatcher.clone(),
            message_loop.clone(),
            hub,
            router,
        );
        *state.perf.borrow_mut() = perf;

        // The first step is posted, not run inline: the work starts once the loop pumps (C# dispatcher.Post).
        let weak = Rc::downgrade(&state);
        ui_hop::<()>(state.ui.clone(), move |_| {
            if let Some(state) = weak.upgrade() {
                state.begin();
            }
        })
        .send(());

        let mut counter = LoopFaultCounter::new();
        let mut exit_code;
        loop {
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| message_loop.run())) {
                Ok(Ok(code)) => {
                    exit_code = code;
                    break;
                }
                Ok(Err(error)) => {
                    AppLog::global().error_forced("UI loop exception", &error);
                    exit_code = EXIT_STARTUP_FAILED;
                    break;
                }
                Err(payload) => {
                    log_unhandled_forced("UI loop exception", payload.as_ref());
                    if counter.record(MAX_LOOP_FAULTS) == LoopVerdict::GiveUp {
                        exit_code = EXIT_STARTUP_FAILED;
                        // UI finding 41 (Rust-only): the process is about to leave; say why instead of vanishing. A box that cannot
                        // be shown must not block the exit (as in `run_fail_startup`).
                        let message =
                            loop_gave_up_message(counter.faults(), &AppLog::global().file_path().display().to_string());
                        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                            StateSteps::new(state.clone()).show_failure_box(&message);
                        }));
                        break;
                    }
                }
            }
        }
        if let Some(forced) = state.forced_exit.get() {
            exit_code = forced;
        }

        pr_app::startup::shutdown::run_shutdown(&mut StateSteps::new(state.clone()));
        // Last (C# using var dispatcher): late posts of workers are dropped, not run.
        dispatcher.shutdown();
        drop(state);
        exit_code
    }
}

/// C# `AppDomain.CurrentDomain.UnhandledException` (lines 320-321): `std::panic::set_hook` chained to the previous hook, which writes `AppLog::global().error_forced("Unhandled panic", &UnhandledError(info
/// text))` (payload text through `describe_payload`, plus the location) BEFORE calling the previous hook. Forced = written even when logging is off, flushed (R2-F-12: this is a crash report). A hook that
/// panics itself is guarded (`catch_unwind`: "a broken logger must not turn a handled error into another one", C# `LogUnhandledForced`). `UnobservedTaskException` (line 322-326) has no Rust twin: a
/// worker's panic is caught and reported at its own thread (R0003), recorded as a `Different` row (D-W8B6-25). Called ONCE per process; a second call is a no-op (`OnceLock`).
pub fn install_process_hooks(log: Arc<dyn Log>) {
    static INSTALLED: OnceLock<()> = OnceLock::new();
    if INSTALLED.set(()).is_err() {
        return;
    }
    // `log` is kept for the signature; the hook writes through `AppLog::global()` (review L1).
    let _ = log;
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let mut text = describe_payload(info.payload());
        if let Some(location) = info.location() {
            text = format!("{text} at {location}");
        }
        // A broken logger must not turn a handled error into another one.
        let _ = std::panic::catch_unwind(|| {
            AppLog::global().error_forced("Unhandled panic", &UnhandledError(text));
        });
        previous(info);
    }));
}

/// C# `LogUnhandledForced(message, exceptionObject)` (lines 630-640): `AppLog::global().error_forced(message, &UnhandledError(describe_payload(payload)))`, with a panic of the logger itself swallowed.
pub fn log_unhandled_forced(message: &str, payload: &(dyn std::any::Any + Send)) {
    let text = describe_payload(payload);
    let _ = std::panic::catch_unwind(|| {
        AppLog::global().error_forced(message, &UnhandledError(text));
    });
}

/// P-343: waits for a [`StartupTask`](pr_app::startup::context::StartupTask) and answers its result; a task that gave none (its thread could not be started or panicked) is written to `log` at
/// info level (not an error: the callers carry on without the optional result, e.g. no early-decode plan). Behaviour is otherwise the same as `task.join()`.
#[doc(hidden)]
pub fn join_logged<T: Send + 'static>(
    task: pr_app::startup::context::StartupTask<T>,
    what: &str,
    log: &dyn Log,
) -> Option<T> {
    let result = task.join();
    if result.is_none() {
        log.info(&format!(
            "Startup task ({what}) did not produce a result (its thread could not be started or panicked); continuing without it"
        ));
    }
    result
}

impl StartupState {
    /// C# `RunStartupGuardedAsync()` (lines 205-216) as the posted first step: `start_phase_one(done)` where `done = move |result| state.after_phase_one(result)`, wrapped in `catch_step` (a panic or an
    /// `Err` is `fail_startup`).
    pub(super) fn begin(self: &Rc<Self>) {
        let weak = Rc::downgrade(self);
        let step = catch_step(|| {
            self.start_phase_one(Box::new(move |result| {
                if let Some(state) = weak.upgrade() {
                    state.after_phase_one(result);
                }
            }));
            Ok(())
        });
        if let Err(error) = step {
            self.fail_startup(&error);
        }
    }

    /// The seam between the halves of `StartupCoreAsync`: `Ok(Proceed)` -> `catch_step(|| self.phase_two())`, an `Err` of it -> `fail_startup`; `Ok(SecondInstanceExit)` -> `exit_code.set(0)` and
    /// `MessageLoop::quit(0)` (C# lines 350-352); `Err(e)` -> `fail_startup(&e)`.
    pub(super) fn after_phase_one(self: &Rc<Self>, result: Result<PhaseOneOutcome, StartupError>) {
        match result {
            Err(error) => self.fail_startup(&error),
            Ok(PhaseOneOutcome::Proceed) => {
                if let Err(error) = catch_step(|| self.phase_two()) {
                    self.fail_startup(&error);
                }
            }
            Ok(PhaseOneOutcome::SecondInstanceExit) => {
                self.exit_code.set(0);
                MessageLoop::quit(0);
            }
        }
    }

    /// C# lines 360-392 (the second half of `StartupCoreAsync`), UI thread, in order:
    ///
    /// 1. **Early decode** (361-364): when the early-decode slot holds a task AND `launch.initial_file` is `Some`: spawn a worker (`PhotoReview.EarlyDecodeStart`) that `join`s the task and runs
    ///    `early_decode::start_early_decode(plan, &graph.size_source, &settings, file, &mark)`. Only HERE, after the lock: a refused second launch never decodes (it returned from phase one).
    /// 2. **Window** (366-367): [`create_main_window`](Self::create_main_window)`?`; `options.on_main_window_ready.take()` is called with `&main` (an `&Rc<MainWindow>`, D-W8B6-52) (UI thread).
    /// 3. **Open the first path** (370-372): `main.open_initial(launch.initial_path(), launch.initial_file.is_some())`. The C# observed the returned task (`"Open initial path failed"`); the Rust call is
    ///    synchronous and infallible, the view model reports its own failures.
    /// 4. **Forwarded request that arrived while starting** (374-381): `router.take_pending()` -> `router.on_forwarded_open(path)` once.
    /// 5. **Journal** (383-386): `start_journal_recovery()` unless smoke.
    /// 6. **Repair notice** (388-391): `settings_load::repair_notice(&store, &LocalizerSettingsTexts::new(Localizer::current()))` -> `services.dialog_service.show_message(app_title, text)` (modal
    ///    information box, once; a valid config shows nothing).
    /// 7. **First-run import consent** (Rust-only, P-490; not for `--smoke`): when the import held entries back, `settings_load::offer_held_back_import` asks the
    ///    import question (Yes/No, default No) over the main window and saves them on Yes.
    pub(super) fn phase_two(self: &Rc<Self>) -> Result<(), StartupError> {
        // 1. Early decode, only after the instance lock.
        let task = self
            .early_decode
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take();
        let settings = self.settings.borrow().clone();
        let size_source = self.graph.borrow().as_ref().map(|graph| graph.size_source.clone());
        let log = self.graph.borrow().as_ref().map(|graph| graph.log.clone());
        if let (Some(task), Some(file), Some(settings), Some(size_source)) =
            (task, self.launch.initial_file.clone(), settings, size_source)
        {
            let mark = self.mark.clone();
            let log: Arc<dyn Log> = log.unwrap_or_else(|| Arc::new(pr_core::abstractions::NullLog));
            let _worker = std::thread::Builder::new()
                .name("PhotoReview.EarlyDecodeStart".into())
                .spawn(move || {
                    let plan = join_logged(task, "early decode plan", &*log).flatten();
                    let _ = early_decode::start_early_decode(plan, &size_source, &settings, &file, &*mark);
                });
        }

        // 2. The window.
        self.create_main_window()?;
        let main = self
            .main
            .borrow()
            .clone()
            .ok_or_else(|| StartupError::Graph("The main window was not created.".into()))?;
        let ready = self.options.borrow_mut().on_main_window_ready.take();
        if let Some(ready) = ready {
            ready(&main);
        }

        // 3. The first path.
        main.open_initial(self.launch.initial_path(), self.launch.initial_file.is_some());
        // UI finding 44 (Rust-only): arguments were given but none exists; say so instead of a blank window.
        if let Some(missing) = self.launch.first_missing_argument() {
            let changes = main.view_model().borrow_mut().show_launch_path_missing(missing);
            main.apply_changes(&changes);
        }

        // 4. A forwarded request that arrived while starting.
        if let Some(path) = self.router.take_pending() {
            self.router.on_forwarded_open(path);
        }

        // 5. The journal, after the window is shown.
        if !self.launch.smoke {
            self.start_journal_recovery();
        }

        // 6. The repair notice.
        let parts = {
            let graph = self.graph.borrow();
            let services = self.services.borrow();
            graph
                .as_ref()
                .zip(services.as_ref())
                .map(|(graph, services)| (graph.settings_store.clone(), services.dialog_service.clone()))
        };
        if let Some((store, dialogs)) = parts {
            let localizer = Localizer::current();
            if let Some(text) = repair_notice(&store, &LocalizerSettingsTexts::new(localizer.clone())) {
                dialogs.show_message(&localizer.get("app.title"), &text);
            }
            // 7. What the first-run import held back (nobody can answer a smoke run; it stays held back).
            let held_back = self.held_back_import.borrow_mut().take();
            if let Some(held_back) = held_back.filter(|_| !self.launch.smoke) {
                settings_load::offer_held_back_import(&store, &*dialogs, localizer.code(), &held_back, &*global_log());
            }
        }
        Ok(())
    }

    /// C# `FailStartup(ex)`: `run_fail_startup(&mut StateSteps::new(self.clone()), error)`.
    pub(super) fn fail_startup(self: &Rc<Self>, error: &StartupError) {
        pr_app::startup::shutdown::run_fail_startup(&mut StateSteps::new(self.clone()), error);
    }
}
