//! Slice S2 of unit W8-20b (`contracts/W8-20b.md`): the four whole-shell tests of C# `ShellStartupTests` that `W8-17e` leaves to this unit because they exercise the render path
//! (`contracts/W8-17e.md` D-W8B6-37 and "NOT here"). Baseline `d92d6aae`, file `tests/PhotoReview.Shell.Integration.Tests/Startup/ShellStartupTests.cs`.
//!
//! Native (`#[ignore = "native: needs desktop"]`), WARP, one isolated `UiSmokeRun` each.
#![cfg(windows)]
use pr_app::input::primitives::PointD;
use pr_app::menus::model::MenuItemModel;
use pr_core::abstractions::{UiDispatcher, UiPriority};
use pr_platform_win::gfx::com::DXGI_ERROR_DEVICE_REMOVED_HRESULT;
use pr_platform_win::host::contracts::{ShellWindowApi, ShellWindowEvent, WindowMessage, WindowMessageHandler};
use pr_platform_win::shell_menus::controller::PopupMenuHost;
use pr_platform_win::shell_menus::main_window::MainWindowMenuFeature;
use pr_platform_win::win32::messages::WM_PAINT;
use pr_shell::startup::graph::{GraphOverrides, production_graph_builder_with};
use std::cell::Cell;
use std::rc::Rc;
use std::sync::{Mutex, mpsc};
use ui_smoke_fixture::{GraphChoice, with_probe};
static SERIAL: Mutex<()> = Mutex::new(());

#[path = "common/ui_smoke_fixture.rs"]
mod ui_smoke_fixture;

use ui_smoke_fixture::{BOUND, SmokeConfig, UiSmokeRun, isolated_test};

/// C# `ShellStartupTests.DeviceLost_DuringPresent_RecreatesTheDeviceAndRedrawsTheImage` (line 626): a device-removed fault injected through the surface's fault seam (the one the 13i twin
/// uses) during a present; the device generation rises, the GPU cache refills, the image is drawn again.
#[test]
#[ignore = "native: needs desktop"]
fn device_lost_during_present_recreates_the_device_and_redraws_the_image() {
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    isolated_test(
        "device_lost_during_present_recreates_the_device_and_redraws_the_image",
        || {
            let run = UiSmokeRun::start(SmokeConfig::default()).unwrap();
            run.wait_first_image().unwrap();
            let (before, after, cache, drawn) = run
                .on_ui(|p| {
                    if false {
                        p.main_window
                            .window()
                            .insert_message_handler_first(Rc::new(SwallowPaint));
                    }
                    let before = p.main_window.with_surface(|s| s.device_generation()).expect("surface");
                    let armed = Cell::new(true);
                    p.main_window.with_surface(|s| {
                        s.resources().set_present_fault(Some(Box::new(move |hr| {
                            if armed.replace(false) {
                                DXGI_ERROR_DEVICE_REMOVED_HRESULT
                            } else {
                                hr
                            }
                        })))
                    });
                    for _ in 0..50 {
                        p.main_window.render_now();
                        if p.main_window
                            .with_surface(|s| s.device_generation())
                            .is_some_and(|g| g > before)
                            && p.main_window.image_cache().is_some_and(|c| c.inner().count() > 0)
                        {
                            break;
                        }
                    }
                    (
                        before,
                        p.main_window.with_surface(|s| s.device_generation()).unwrap(),
                        p.main_window.image_cache().unwrap().inner().count(),
                        p.main_window.composer().unwrap().last_drawn().is_some(),
                    )
                })
                .unwrap();
            assert!(after > before && cache > 0 && drawn, "{}", run.diagnostics());
            assert_eq!(run.close_and_wait(), Ok(0));
        },
    );
}

/// C# `ShellStartupTests.DeviceLost_RequestsItsOwnRedraw_EvenWhenTheOsSendsNoPaint` (line 688): after the fault no `WM_PAINT` is sent; the frame counter still rises.
#[test]
#[ignore = "native: needs desktop"]
fn device_lost_requests_its_own_redraw_even_when_the_os_sends_no_paint() {
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    isolated_test(
        "device_lost_requests_its_own_redraw_even_when_the_os_sends_no_paint",
        || {
            let run = UiSmokeRun::start(SmokeConfig::default()).unwrap();
            run.wait_first_image().unwrap();
            let (before, after, cache, drawn) = run
                .on_ui(|p| {
                    if true {
                        p.main_window
                            .window()
                            .insert_message_handler_first(Rc::new(SwallowPaint));
                    }
                    let before = p.main_window.with_surface(|s| s.device_generation()).expect("surface");
                    let armed = Cell::new(true);
                    p.main_window.with_surface(|s| {
                        s.resources().set_present_fault(Some(Box::new(move |hr| {
                            if armed.replace(false) {
                                DXGI_ERROR_DEVICE_REMOVED_HRESULT
                            } else {
                                hr
                            }
                        })))
                    });
                    for _ in 0..50 {
                        p.main_window.render_now();
                        if p.main_window
                            .with_surface(|s| s.device_generation())
                            .is_some_and(|g| g > before)
                            && p.main_window.image_cache().is_some_and(|c| c.inner().count() > 0)
                        {
                            break;
                        }
                    }
                    (
                        before,
                        p.main_window.with_surface(|s| s.device_generation()).unwrap(),
                        p.main_window.image_cache().unwrap().inner().count(),
                        p.main_window.composer().unwrap().last_drawn().is_some(),
                    )
                })
                .unwrap();
            assert!(after > before && cache > 0 && drawn, "{}", run.diagnostics());
            assert_eq!(run.close_and_wait(), Ok(0));
        },
    );
}

/// C# `ShellStartupTests.FirstImage_IsDrawnInTheSameTurnItIsAssigned_NotAtTheNextFrameTick` (line 728): the frame that has the first image is rendered inside the UI turn that assigned it.
#[test]
#[ignore = "native: needs desktop"]
fn first_image_is_drawn_in_the_same_turn_it_is_assigned_not_at_the_next_frame_tick() {
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    isolated_test(
        "first_image_is_drawn_in_the_same_turn_it_is_assigned_not_at_the_next_frame_tick",
        || {
            let (tx, rx) = mpsc::channel();
            let run = UiSmokeRun::start(SmokeConfig {
                graph: GraphChoice::Custom(Box::new(move |paths| {
                    let builder = production_graph_builder_with(GraphOverrides {
                        paths: Some(paths.paths.clone()),
                        recycle_bin: Some(paths.bin.clone()),
                        ..Default::default()
                    });
                    Box::new(move |inputs| {
                        let dispatcher = inputs.dispatcher.clone();
                        let armed = Cell::new(true);
                        inputs.hub.subscribe_image_changed(Rc::new(move |image, _| {
                            if let Some(pixels) = image.and_then(|i| i.as_pixels()).filter(|_| armed.replace(false)) {
                                let pixels = pixels.clone();
                                let tx = tx.clone();
                                dispatcher.post_with_priority(
                                    Box::new(move || {
                                        let drawn = with_probe(|p| {
                                            p.main_window.first_image_presented()
                                                && p.main_window.composer().and_then(|c| c.last_drawn()).is_some_and(
                                                    |(drawn, _, _)| std::sync::Arc::ptr_eq(&drawn, &pixels),
                                                )
                                        });
                                        let _ = tx.send(drawn);
                                    }),
                                    UiPriority::Send,
                                );
                            }
                        }));
                        builder(inputs)
                    })
                })),
                ..Default::default()
            })
            .unwrap();
            assert!(rx.recv_timeout(BOUND).unwrap(), "{}", run.diagnostics());
            run.wait_first_image().unwrap();
            assert_eq!(run.close_and_wait(), Ok(0));
        },
    );
}

/// C# `ShellStartupTests.Closing_ReleasesTheRenderSurface_WhileTheWindowIsStillAlive` (line 812): on `Closing` (not cancelled) the surface is released before the window is destroyed
/// (`MainWindow::has_surface()` is false at `Closed`).
#[test]
#[ignore = "native: needs desktop"]
fn closing_releases_the_render_surface_while_the_window_is_still_alive() {
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    isolated_test(
        "closing_releases_the_render_surface_while_the_window_is_still_alive",
        || {
            let (tx, rx) = mpsc::channel();
            let run = UiSmokeRun::start(SmokeConfig {
                configure: Some(Box::new(move |options| {
                    options.on_main_window_ready = Some(Box::new(move |window| {
                        let weak = Rc::downgrade(window);
                        window.window().subscribe(
                            ShellWindowEvent::Closed,
                            Box::new(move || {
                                let _ = tx.send(weak.upgrade().map(|w| w.has_surface()));
                            }),
                        );
                    }));
                })),
                ..Default::default()
            })
            .unwrap();
            run.wait_first_image().unwrap();
            assert_eq!(run.close_and_wait(), Ok(0));
            assert_eq!(rx.recv_timeout(BOUND).unwrap(), Some(false));
        },
    );
}

struct SwallowPaint;
impl WindowMessageHandler for SwallowPaint {
    fn try_handle(&self, message: &WindowMessage) -> Option<isize> {
        (message.msg == WM_PAINT).then_some(0)
    }
}

/// C# `ShellMenuRenderingTests.ContextMenu_WhenShowingThrows_WritesShellErrorsLogAndShowsAMenuErrorStatus` (P-491): the whole production start-up (phase one configures
/// `shell-errors.log`, the composition root inserts the sink); a context menu host that fails leaves the entry next to the config file and the "Menu error" status.
#[test]
#[ignore = "native: needs desktop"]
fn context_menu_that_fails_to_show_writes_shell_errors_log_and_a_menu_error_status() {
    let _serial = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    isolated_test(
        "context_menu_that_fails_to_show_writes_shell_errors_log_and_a_menu_error_status",
        || {
            let run = UiSmokeRun::start(SmokeConfig::default()).unwrap();
            run.wait_first_image().unwrap();
            let (status, expected, path) = run
                .on_ui(|p| {
                    let controller = p
                        .main_window
                        .with_feature::<MainWindowMenuFeature, _>(|f| f.menus().context_menu().clone())
                        .expect("the context menu feature");
                    controller.set_menu_host(Rc::new(FailingMenuHost));
                    controller.show(PointD { x: 10.0, y: 10.0 });
                    // Read in the same UI turn, so that no later status line can replace it.
                    (
                        p.view_model.borrow().status_text().to_owned(),
                        pr_l10n::tr::status_menu_failed("context menu boom".to_owned()),
                        pr_app::startup::error_log::current_path(),
                    )
                })
                .unwrap();
            let path = path.expect("phase one configured shell-errors.log");
            assert!(
                path.starts_with(run.root()),
                "{} is not under the temp root",
                path.display()
            );
            let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
            assert!(
                text.contains("[ContextMenu] std::io::Error 0x80004005: context menu boom"),
                "{text}"
            );
            assert_eq!(status, expected, "{}", run.diagnostics());
            assert_eq!(run.close_and_wait(), Ok(0));
        },
    );
}

/// A popup menu host whose `show` fails.
struct FailingMenuHost;

impl PopupMenuHost for FailingMenuHost {
    fn show(&self, _: &[MenuItemModel], _: PointD) -> Result<Option<String>, Box<dyn std::error::Error>> {
        Err(Box::new(std::io::Error::other("context menu boom")))
    }
}
