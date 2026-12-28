//! Port of `ShellStartup.cs` lines 394-461 (`CreateMainWindow`, baseline `d92d6aae`) plus the `ViewportFactory` that the C# `ShellMainWindow` constructor built itself and the `AttachOverlay` call.
//!
//! Order is behaviour (perf/startup-first-image): the surface is never seen unpainted and the window is never seen at 1200x800 and then jumping to its placement: cloak from the moment the HWND exists, placement applied while hidden, THEN `ShowWindow`, then the view model and the Direct2D surface, then the first frame NOW so the cloak is lifted after the first present.

use super::forward_target::MainWindowForwardTarget;
use super::overlay_vm::MainWindowOverlayViewModel;
use pr_app::startup::forwarded_open::ForwardedOpenHandler;
use pr_core::instance::ownership::FolderOwnership;
use pr_core::io::physical::PhysicalFileSystem;
use pr_l10n::localizer::Localizer;
use pr_platform_win::host::contracts::{ShellWindowApi, ShellWindowEvent};
use pr_platform_win::host::frame_clock::TimerFrameClock;
use pr_platform_win::host::main_window::core::{
    DEFAULT_HEIGHT_DIP, DEFAULT_WIDTH_DIP, MainWindowDeps, MainWindowOptions, UiLocalPoster,
};
use pr_platform_win::host::message_loop::MessageLoop;
use pr_platform_win::host::shell_window::{ShellWindow, ShellWindowOptions};
use pr_platform_win::render::text::renderer::DWriteTextRenderer;
use pr_platform_win::shell_input::main_window::{MainWindowInputFeature, create_viewport_input_hooks};
use pr_platform_win::shell_menus::popup_host::NativePopupMenuHost;
use pr_platform_win::shell_overlay::main_window::{MainWindowOverlay, OverlayDeps, WindowUiWake};
use pr_platform_win::shell_overlay::native::Win32OverlayOs;
use pr_platform_win::shell_startup::cloak::{StartupCloak, StartupCloakOptions};
use pr_platform_win::shell_startup::placement::{
    NativeWindowPlacement, ShellPlacementSaver, apply_before_show, show_command_for,
};
use pr_platform_win::shell_viewing::keep_warm::KeepWarmRegistration;
use pr_platform_win::shell_viewing::viewport_controller::{ViewportController, ViewportControllerOptions};
use std::rc::Rc;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use pr_core::abstractions::DisplayClock;
use pr_platform_win::host::main_window::MainWindow;
use pr_platform_win::host::main_window::core::ViewportFactory;

use super::error::StartupError;
use super::state::StartupState;

/// The `ViewportFactory` of the C# constructor (`CreateViewportOptions(window, displayClock)` of `ShellMainWindow.Input.cs` + `new ViewportController(..)`). `scroll_bar_thickness` MUST stay at its default.
pub fn build_viewport_factory(display_clock: Arc<dyn DisplayClock>) -> ViewportFactory {
    Box::new(move |cb| {
        let hooks = create_viewport_input_hooks(cb.window.clone());
        let options = ViewportControllerOptions {
            drag_metrics_pixels: hooks.drag_metrics_pixels,
            cursor_screen_pixel: hooks.cursor_screen_pixel,
            display_clock: Some(display_clock),
            ..Default::default()
        };
        ViewportController::new(
            cb.window,
            Rc::new(cb.poster),
            cb.frame_clock,
            cb.content,
            cb.update_fit_size,
            options,
        )
    })
}

/// A fresh identity for a `DWriteTextRenderer` (the layout caches key on it): a process-wide `AtomicU64` counter starting at 1.
pub fn next_text_renderer_id() -> u64 {
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

impl StartupState {
    /// C# `CreateMainWindow(...)` (lines 394-461) on the UI thread, in this order; any `Err` is a start-up failure:
    ///
    /// 1. Frame clock (400-402): `TimerFrameClock` over the display clock, added to the message loop.
    /// 2. Window (403-405) and its `Closed` subscription (406-410): `close_secondary_windows()` (idempotent fallback for a forced destroy that skipped `Closing`), then `MessageLoop::quit(0)`.
    /// 3. Cloak (414-415), placement before show (416-425; smoke: none) and show (427-428); marks `placementRestoredBeforeShow`, `windowShown`.
    /// 4. View model (430-437): folder ownership and instance label. `ShellNoticeSink.Attach` is NOT ported.
    /// 5. Options and `MainWindow::new` (439-444); the window overwrites `prefer_warp` of the keep-warm registration. `ShellInputEnvironment` is NOT inserted (the input falls back to the Win32 default).
    /// 6. `window.subscribe_closing(..)` registered AFTER `MainWindow::new` (so it runs after the window's own closing handler) (445-448). Secondary windows must close while the shell HWND is alive: destroying the owner first would stop the modal dialog's loop from ever seeing its `WM_CLOSE` and swallow `WM_QUIT`.
    /// 7. Forwarded-open handler (449), renderer (450), overlay (451: the HUD is there from the first frame).
    /// 8. `mark("mainWindowConstructed")`; first frame NOW (455): `main.render_now()`; smoke -> `arm_smoke_exit` (`smoke.rs`).
    pub(super) fn create_main_window(self: &Rc<Self>) -> Result<(), StartupError> {
        let smoke = self.launch.smoke;
        let activate = self.options.borrow().activate && !smoke;
        let (display_clock, placement_file, size_source, log) = {
            let graph = self.graph.borrow();
            let graph = graph
                .as_ref()
                .ok_or_else(|| StartupError::Graph("Startup graph is unavailable.".into()))?;
            (
                graph.display_clock.clone(),
                graph.window_placement_file.clone(),
                graph.size_source.clone(),
                graph.log.clone(),
            )
        };
        let services = self
            .services
            .borrow()
            .clone()
            .ok_or_else(|| StartupError::Graph("Shell services are unavailable.".into()))?;
        let clock = Rc::new(TimerFrameClock::create(Some(display_clock.clone()), 0)?);
        *self.frame_clock.borrow_mut() = Some(clock.clone());
        self.message_loop.add_frame_clock(clock.clone());
        let window = Rc::new(ShellWindow::create(
            ShellWindowOptions {
                title: Localizer::current().get("app.title"),
                width_dip: DEFAULT_WIDTH_DIP,
                height_dip: DEFAULT_HEIGHT_DIP,
                size_is_outer: true,
                ..Default::default()
            },
            clock.clone(),
        )?);
        let weak = Rc::downgrade(self);
        window.subscribe(
            ShellWindowEvent::Closed,
            Box::new(move || {
                if let Some(state) = weak.upgrade() {
                    state.close_secondary_windows();
                }
                MessageLoop::quit(0);
            }),
        );
        let mark = self.mark.clone();
        let set_cloaked = self.options.borrow_mut().set_cloaked.take();
        let cloak = Rc::new(StartupCloak::new(
            self.ui.clone(),
            StartupCloakOptions {
                on_revealed: Some(Arc::new(move || mark("windowRevealed"))),
                set_cloaked,
                log: Some(log.clone()),
                ..Default::default()
            },
        ));
        *self.cloak.borrow_mut() = Some(cloak.clone());
        cloak.hide(window.hwnd());
        let state = if smoke {
            None
        } else {
            let data = pr_app::startup::placement_read::read_saved_placement(
                &*self.placement_store,
                &PhysicalFileSystem,
                &placement_file.to_string_lossy(),
                &*log,
            );
            let state = apply_before_show(
                window.hwnd(),
                data.as_ref(),
                &|data| self.placement_store.is_visible(data),
                &NativeWindowPlacement,
                Some(&*log),
            );
            if state.is_some() {
                (self.mark)("placementRestoredBeforeShow");
            }
            state
        };
        window.show_command(show_command_for(state, activate));
        (self.mark)("windowShown");
        // resolve the one-shot factory only after settings and ShowWindow.
        // Extract it before calling user/composition code: no state borrow spans construction.
        let factory = {
            let mut graph = self.graph.borrow_mut();
            let graph = graph
                .as_mut()
                .ok_or_else(|| StartupError::Graph("Startup graph is unavailable.".into()))?;
            std::mem::replace(
                &mut graph.view_model,
                Box::new(|| {
                    Err(StartupError::Graph(
                        "The view model factory was already consumed.".into(),
                    ))
                }),
            )
        };
        let view_model = factory()?;
        let instance = if smoke {
            None
        } else {
            self.instance
                .borrow()
                .clone()
                .map(|scope| scope as Arc<dyn FolderOwnership>)
        };
        view_model.borrow_mut().set_folder_ownership(instance);
        self.connect_workspace(&view_model);
        if let Some(label) = super::graph::diag_options().instance_label.clone() {
            view_model.borrow_mut().set_instance_label(Some(label));
        }
        let mut extensions = services.window_service_extensions();
        let options = {
            let mut options = self.options.borrow_mut();
            extensions.insert(KeepWarmRegistration {
                frame_log_path: options.frame_log_path.take(),
                keep_warm: options.keep_warm.take(),
                prefer_warp: options.prefer_warp,
                work: options.keep_warm_work.take(),
                timestamp: options.keep_warm_timestamp.take(),
            });
            MainWindowOptions {
                prefer_warp: options.prefer_warp,
                placement_file: (!smoke).then_some(placement_file),
                activate,
                windowing: options.windowing.take(),
                extensions,
            }
        };
        let mark = self.mark.clone();
        let main = Rc::new(MainWindow::new(MainWindowDeps {
            window: window.clone(),
            dispatcher: self.dispatcher.clone(),
            frame_clock: clock,
            view_model,
            size_source,
            hub: self.hub.clone(),
            cloak,
            placement: Rc::new(ShellPlacementSaver::new(
                self.placement_store.clone(),
                Rc::new(NativeWindowPlacement),
                log.clone(),
            )),
            log: log.clone(),
            mark: Some(Box::new(move |name| mark(name))),
            viewport_factory: build_viewport_factory(display_clock),
            options,
        }));
        *self.main.borrow_mut() = Some(main.clone());
        let weak = Rc::downgrade(self);
        window.subscribe_closing(Box::new(move |event| {
            if !event.cancel {
                if let Some(state) = weak.upgrade() {
                    state.close_secondary_windows();
                }
            }
        }));
        self.router.set_handler(Rc::new(ForwardedOpenHandler::new(
            Rc::new(MainWindowForwardTarget::new(Rc::downgrade(&self.main))),
            log,
        )));
        main.attach_renderer(None)?;
        self.attach_overlay(&main)?;
        self.register_workspace_frame(&main)?;
        self.register_second_screen(&main);
        self.register_video(&main);
        (self.mark)("mainWindowConstructed");
        main.render_now();
        if smoke {
            self.arm_smoke_exit(&main);
        }
        Ok(())
    }

    /// C# `AttachOverlay(services, frameClock)` as the caller of `MainWindowOverlay::attach`: builds the `OverlayDeps` and registers the result with `main.add_feature`. A `TextError` is `StartupError::Overlay` (the C# constructor threw and the start-up failed). The popup menu host is the SECOND one, with its own owner closure. The Fit closure is mandatory: without it the Fit button does nothing.
    pub(super) fn attach_overlay(self: &Rc<Self>, main: &Rc<MainWindow>) -> Result<(), StartupError> {
        let (settings_store, log) = {
            let graph = self.graph.borrow();
            let graph = graph
                .as_ref()
                .ok_or_else(|| StartupError::Graph("Startup graph is unavailable.".into()))?;
            (graph.settings_store.clone(), graph.log.clone())
        };
        let clock = self
            .frame_clock
            .borrow()
            .clone()
            .ok_or_else(|| StartupError::Overlay("The frame clock is unavailable.".into()))?;
        let text = Rc::new(
            DWriteTextRenderer::new(None, &pr_l10n::loader::current_ui_culture().name, 256)
                .map_err(|error| StartupError::Overlay(error.to_string()))?,
        );
        let owner_slot = Rc::downgrade(&self.main);
        let menus = NativePopupMenuHost::new(Box::new(move || {
            let window = owner_slot.upgrade().and_then(|slot| slot.borrow().clone());
            window.map_or(0, |window| window.hwnd())
        }))
        .with_log(log.clone());
        let fit_slot = Rc::downgrade(&self.main);
        let overlay = MainWindowOverlay::attach(OverlayDeps {
            window: main.image_window(),
            clock,
            view_model: Rc::new(MainWindowOverlayViewModel::new(
                main.view_model().clone(),
                &self.main,
                log.clone(),
            )),
            text,
            text_renderer_id: next_text_renderer_id(),
            texts: Localizer::current(),
            menus: Some(Rc::new(menus)),
            settings_store: Some(settings_store),
            poster: Rc::new(UiLocalPoster::new(self.dispatcher.clone())),
            wake: Arc::new(WindowUiWake::new(self.dispatcher.clone(), None)),
            fit: Box::new(move || {
                let window = fit_slot.upgrade().and_then(|slot| slot.borrow().clone());
                if let Some(window) = window {
                    window.with_feature::<MainWindowInputFeature, _>(|feature| feature.input().input().apply_fit());
                }
            }),
            tooltip_factory: None,
            os: Rc::new(Win32OverlayOs),
            log,
        });
        main.add_feature(overlay);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::startup::{
        composition_root::{ShellHostServices, ShellServices, ShellServicesOptions},
        graph::{GraphInputs, GraphOverrides, production_graph_builder_with},
        options::ShellStartupOptions,
    };
    use pr_app::startup::{forwarded_open::ForwardedOpenRouter, launch::ShellLaunch};
    use pr_app::windowing::contracts::{WindowPlacementData, WindowPlacementStore};
    use pr_core::{abstractions::NullLog, app_paths::AppPaths};
    use pr_platform_win::host::ui_dispatcher::Win32UiDispatcher;
    use pr_platform_win::shell_startup::placement::WindowPlacementNative;
    use pr_platform_win::shell_viewing::presentation_sink::ShellPresentationHub;
    use pr_test_support::{FakeFileSystem, FakeRecycleBin, TempRoot};
    use std::{
        sync::{Mutex, mpsc},
        time::{Duration, Instant},
    };

    fn on_ui(body: impl FnOnce() + Send + 'static) {
        let (tx, rx) = mpsc::channel();
        let thread = std::thread::spawn(move || {
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(body));
            tx.send(result).unwrap();
        });
        let result = rx
            .recv_timeout(Duration::from_secs(60))
            .expect("bounded window construction");
        thread.join().unwrap();
        if let Err(error) = result {
            std::panic::resume_unwind(error);
        }
    }

    fn with_startup(saved: Option<WindowPlacementData>, body: impl FnOnce(&Rc<MainWindow>, &[String])) {
        let root = TempRoot::new("startup-window-part-a");
        let log = Arc::new(NullLog);
        let dispatcher = Win32UiDispatcher::new(log.clone()).unwrap();
        let message_loop = Rc::new(MessageLoop::new(Rc::new(dispatcher.clone())).unwrap());
        let hub = Rc::new(ShellPresentationHub::new());
        let marks = Arc::new(Mutex::new(Vec::<String>::new()));
        let recorded = marks.clone();
        let mark: pr_app::startup::early_decode::MarkFn =
            Arc::new(move |name| recorded.lock().unwrap().push(name.into()));
        let cloak_marks = marks.clone();
        let options = ShellStartupOptions {
            prefer_warp: true,
            activate: false,
            warm_graphics: false,
            install_process_hooks: false,
            start_perf_listener: false,
            apply_appearance: false,
            load_workspace: false,
            load_second_screen: false,
            set_cloaked: Some(Arc::new(move |hwnd, cloaked| {
                if cloaked {
                    assert!(!pr_platform_win::win32::api::user32::is_window_visible(hwnd));
                }
                cloak_marks
                    .lock()
                    .unwrap()
                    .push(if cloaked { "cloakHidden" } else { "cloakRevealed" }.into());
                true
            })),
            ..Default::default()
        };
        let state = StartupState::new(
            vec![],
            ShellLaunch::parse::<&str>(&[], &FakeFileSystem::new(), &NullLog),
            options,
            mark.clone(),
            Instant::now(),
            dispatcher.clone(),
            message_loop.clone(),
            hub.clone(),
            ForwardedOpenRouter::new(),
        );
        let services = Rc::new(ShellServices::build(
            ShellHostServices {
                dispatcher: dispatcher.clone(),
                owner_window: Rc::new(|| 0),
                message_loop: Some(message_loop.clone()),
            },
            hub.clone(),
            log.clone(),
            ShellServicesOptions::default(),
        ));
        let paths = AppPaths::new(root.path(), Some(&root.path().to_string_lossy()), true);
        let builder = production_graph_builder_with(GraphOverrides {
            paths: Some(paths),
            recycle_bin: Some(Arc::new(FakeRecycleBin::new(Arc::new(FakeFileSystem::new())))),
            ..Default::default()
        });
        let graph = builder(GraphInputs {
            services: services.clone(),
            dispatcher: dispatcher.clone(),
            message_loop,
            hub,
            log,
            mark,
        })
        .unwrap();
        if let Some(saved) = saved {
            state
                .placement_store
                .save(&graph.window_placement_file.to_string_lossy(), &saved)
                .unwrap();
        }
        services.bind_dialog_services(graph.dialog_services.clone());
        *state.services.borrow_mut() = Some(services);
        *state.graph.borrow_mut() = Some(graph);
        state.create_main_window().unwrap();
        let main = state.main.borrow().clone().unwrap();
        let snapshot = marks.lock().unwrap().clone();
        body(&main, &snapshot);
        state.main.borrow_mut().take();
        // Expire the state's weak callbacks before the window is disposed.
        drop(state);
        main.dispose();
        drop(main);
        dispatcher.shutdown();
    }

    #[test]
    fn text_renderer_ids_are_nonzero_and_unique_across_threads() {
        // new: cache identities must never alias between renderer instances.
        let threads: Vec<_> = (0..4)
            .map(|_| std::thread::spawn(|| (0..64).map(|_| next_text_renderer_id()).collect::<Vec<_>>()))
            .collect();
        let ids: Vec<_> = threads.into_iter().flat_map(|thread| thread.join().unwrap()).collect();
        assert!(ids.iter().all(|id| *id != 0));
        assert_eq!(ids.iter().collect::<std::collections::HashSet<_>>().len(), ids.len());
    }

    fn placement(show_command: i32) -> WindowPlacementData {
        WindowPlacementData {
            length: 44,
            flags: 0,
            show_command,
            min_x: -1,
            min_y: -1,
            max_x: -1,
            max_y: -1,
            normal_left: 120,
            normal_top: 90,
            normal_right: 920,
            normal_bottom: 590,
        }
    }

    #[test]
    #[ignore = "native: needs desktop and WARP; startup window creation"]
    fn startup_cloak_is_requested_while_the_window_is_not_yet_visible() {
        // C# ShellStartupTests.Startup_CloakIsRequestedWhileTheWindowIsNotYetVisible.
        on_ui(|| {
            with_startup(None, |main, marks| {
                let index = |name: &str| marks.iter().position(|mark| mark == name).unwrap();
                assert!(index("cloakHidden") < index("windowShown"));
                assert!(index("windowShown") < index("mainWindowConstructed"));
                assert!(index("mainWindowConstructed") < index("windowRevealed"));
                assert!(main.has_surface());
                assert!(main.with_feature::<MainWindowOverlay, _>(|_| ()).is_some());
            });
        });
    }

    #[test]
    #[ignore = "native: needs desktop and WARP; saved placement"]
    fn startup_saved_placement_is_applied_before_the_window_is_shown() {
        // C# ShellStartupTests.Startup_SavedPlacement_IsAppliedBeforeTheWindowIsShown.
        on_ui(|| {
            with_startup(Some(placement(1)), |main, marks| {
                let before = marks
                    .iter()
                    .position(|mark| mark == "placementRestoredBeforeShow")
                    .unwrap();
                let shown = marks.iter().position(|mark| mark == "windowShown").unwrap();
                assert!(before < shown);
                let data = NativeWindowPlacement.try_get(main.hwnd()).unwrap();
                assert_eq!(
                    (data.normal_left, data.normal_top, data.normal_right, data.normal_bottom),
                    (120, 90, 920, 590)
                );
            });
        });
    }

    #[test]
    #[ignore = "native: needs desktop and WARP; maximized placement"]
    fn startup_saved_maximized_placement_reopens_maximized() {
        // C# ShellStartupTests.Startup_SavedMaximizedPlacement_ReopensMaximized.
        on_ui(|| {
            with_startup(Some(placement(3)), |main, _| {
                assert_eq!(NativeWindowPlacement.try_get(main.hwnd()).unwrap().show_command, 3);
            });
        });
    }
    #[test]
    #[ignore = "native: needs desktop and WARP; default outer size"]
    fn startup_without_saved_placement_opens_at_the_wpf_outer_size() {
        // C# ShellStartupTests.Startup_WithoutSavedPlacement_OpensAtTheWpfOuterSize.
        on_ui(|| {
            with_startup(None, |main, _| {
                let rect = pr_platform_win::win32::api::user32::get_window_rect(main.hwnd()).unwrap();
                let scale = main.window().dpi_scale();
                assert!((f64::from(rect.right - rect.left) - DEFAULT_WIDTH_DIP * scale).abs() <= 1.0);
                assert!((f64::from(rect.bottom - rect.top) - DEFAULT_HEIGHT_DIP * scale).abs() <= 1.0);
            });
        });
    }

    /// C# `OnMenuFailed = ex => ReportMenuFailed("ToolsMenu", ex)`: the production overlay view model on a real window writes `shell-errors.log` and
    /// sets the "Menu error" status; with the window gone the file entry is still written. `error_log::configure` is process-wide: this is the only test of this
    /// binary that may configure it.
    #[test]
    #[ignore = "native: needs desktop and WARP; Tools menu failure on a real window"]
    fn tools_menu_failure_on_a_real_window_writes_shell_errors_log_and_a_menu_error_status() {
        use pr_app::startup::error_log;
        use pr_platform_win::shell_overlay::main_window::OverlayViewModel;
        on_ui(|| {
            let root = TempRoot::new("p491-tools-menu");
            let file = root.path().join(error_log::FILE_NAME);
            error_log::configure(Some(file.clone()));
            let read = file;
            with_startup(None, move |main, _| {
                let slot = Rc::new(std::cell::RefCell::new(Some(main.clone())));
                let vm = MainWindowOverlayViewModel::new(main.view_model().clone(), &slot, Arc::new(NullLog));
                vm.report_menu_failed("ToolsMenu", &std::io::Error::other("tools boom"));
                assert_eq!(
                    main.view_model().borrow().status_text(),
                    pr_l10n::tr::status_menu_failed("tools boom".to_owned())
                );
                // Rust-only: the menu failure and the action failure have the error look.
                assert!(main.view_model().borrow().overlay_model().status_is_error);
                vm.report_action_failed("Zoom", "zoom boom");
                assert_eq!(
                    main.view_model().borrow().status_text(),
                    pr_l10n::tr::status_action_failed("Zoom", "zoom boom".to_owned())
                );
                assert!(main.view_model().borrow().overlay_model().status_is_error);
                let text = std::fs::read_to_string(&read).expect("shell-errors.log was written");
                assert!(
                    text.contains("[ToolsMenu] std::io::Error 0x80004005: tools boom"),
                    "{text}"
                );
                slot.borrow_mut().take();
                vm.report_menu_failed("ToolsMenu", &std::io::Error::other("no window boom"));
                let text = std::fs::read_to_string(&read).unwrap();
                assert!(
                    text.contains("[ToolsMenu] std::io::Error 0x80004005: no window boom"),
                    "{text}"
                );
            });
            error_log::configure(None);
        });
    }
}
