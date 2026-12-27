//! Tests of the keyboard half of `ShellInput` (C# `KeyboardInputTests`, baseline `d92d6aae`): decision order of `HandleKeyDown`, command execution.
//!
//! Test kind F: the pure controllers of `pr_app` run for real, the window, the host, the frame clock and the dispatcher are fakes
//! (`common/shell_input_dispatch_fixture.rs`, the Rust twin of `InputTestSupport.cs`); the viewport is the REAL `ViewportController`.
#![cfg(windows)]

#[path = "common/shell_input_dispatch_fixture.rs"]
mod fixture;
#[path = "common/viewing_fakes.rs"]
mod viewing_fakes;

use std::cell::Cell;
use std::rc::Rc;

use fixture::{LogLevel, Rig};
use pr_app::input::feature_keys::FeatureKey;
use pr_app::input::key_id::KeyId;
use pr_app::input::primitives::KeyModifiers;
use pr_app::input::review_command::{ReviewCommand, ReviewCommandType};
use pr_app::input::shortcut_router::WorkspaceKeys;
use pr_platform_win::shell_input::dispatch::Predicate;

fn cmd(kind: ReviewCommandType) -> ReviewCommand {
    ReviewCommand::new(kind)
}

/// A rig whose layout has converged at Fit. The C# rig's `Viewer.PropertyChanged -> InvalidateLayout` re-runs the layout after the first pass
/// (`UpdateFitSize` changes the viewer); the Rust fixture has no change event, so one more pass is requested by hand. Without it the first-pass
/// extent is the unfitted 3000x2000 and an arrow key would pan instead of navigating.
fn fitted_rig() -> Rig {
    let rig = Rig::new();
    rig.viewport.invalidate_layout();
    rig.drain();
    rig
}

fn predicate(f: impl Fn() -> bool + 'static) -> Option<Predicate> {
    Some(Rc::new(f))
}

// ---- key -> command mapping from the settings ----

// C#: KeyboardInputTests.DefaultShortcuts_AreResolvedFromTheVirtualKey_AndReachTheHost
#[test]
fn default_shortcuts_are_resolved_from_the_virtual_key_and_reach_the_host() {
    let cases = [
        (KeyId::RIGHT, ReviewCommandType::Next),
        (KeyId::LEFT, ReviewCommandType::Previous),
        (KeyId::DELETE, ReviewCommandType::Recycle),
        (KeyId::SPACE, ReviewCommandType::Skip),
        (KeyId::F11, ReviewCommandType::Fullscreen),
        (KeyId::C, ReviewCommandType::ToggleCompare),
        (KeyId::HOME, ReviewCommandType::FirstImage),
        (KeyId::END, ReviewCommandType::LastImage),
        (KeyId::PAGE_DOWN, ReviewCommandType::NextFolder),
        (KeyId::PAGE_UP, ReviewCommandType::PreviousFolder),
        (KeyId::I, ReviewCommandType::ToggleInfoOverlay),
        (KeyId::K, ReviewCommandType::ToggleKeepZoom),
        (KeyId::D3, ReviewCommandType::CustomZoom),
        (KeyId::R, ReviewCommandType::Refresh),
    ];
    for (key, expected) in cases {
        let rig = fitted_rig();
        rig.host.current_has_compare_pair.set(true);

        let (handled, _) = rig.key_down(key, false, false);

        assert!(handled, "{key:?}");
        assert_eq!(vec![cmd(expected)], rig.host.commands_snapshot(), "{key:?}");
    }
}

// C#: KeyboardInputTests.ViewportCommands_RunOnTheControllerNotTheHost
#[test]
fn viewport_commands_run_on_the_controller_not_the_host() {
    let rig = Rig::new();
    rig.fit();
    assert!(rig.viewer.borrow().is_fit());

    rig.key_down(KeyId::D1, false, false); // ZoomActualSize
    assert!(!rig.viewer.borrow().is_fit());
    assert!((rig.viewer.borrow().zoom() - 1.0).abs() < 1e-9);
    rig.key_down(KeyId::F, false, false); // ToggleFit
    rig.drain();

    assert!(rig.viewer.borrow().is_fit());
    assert!(rig.host.commands_snapshot().is_empty());
}

// New test: C# `ViewerState.ZoomModeChanged -> presenter.SetViewerZoom` reached the zoom detail loader for every zoom the user made; the
// Rust viewer has no event, so ShellInput must tell the host, once per zoom command, after its own borrows are gone.
#[test]
fn zoom_commands_tell_the_host_that_the_zoom_mode_changed_so_the_presenter_can_load_the_original() {
    let rig = Rig::new();
    rig.fit();
    let before = rig.host.zoom_mode_changes.get();

    rig.key_down(KeyId::D1, false, false); // ZoomActualSize
    assert_eq!(before + 1, rig.host.zoom_mode_changes.get(), "D1");

    rig.key_down(KeyId::F, false, false); // ToggleFit
    rig.drain();
    assert!(
        rig.host.zoom_mode_changes.get() >= before + 2,
        "Fit is a zoom mode change too (the loader drops the original at Fit)"
    );
}

// C#: KeyboardInputTests.CustomShortcutFromSettings_IsHonoured_AndRebuildSwapsTheTable
#[test]
fn custom_shortcut_from_settings_is_honoured_and_rebuild_swaps_the_table() {
    let rig = Rig::configured(|s| s.shortcuts.skip = "J".to_owned());
    assert!(rig.key_down(KeyId::J, false, false).0);
    assert_eq!(vec![ReviewCommand::SKIP], rig.host.commands_snapshot());
    rig.host.commands.borrow_mut().clear();
    assert!(!rig.key_down(KeyId::SPACE, false, false).0); // Space is no longer Skip

    rig.update_settings(|s| s.shortcuts.skip = "Q".to_owned());
    let settings = rig.settings.borrow().clone();
    rig.input.rebuild_shortcuts(&settings);
    assert!(rig.key_down(KeyId::Q, false, false).0);
    assert!(!rig.key_down(KeyId::J, false, false).0);
    assert_eq!(vec![ReviewCommand::SKIP], rig.host.commands_snapshot());
}

// C#: KeyboardInputTests.ActionProfileShortcut_RunsThatProfileIndex
#[test]
fn action_profile_shortcut_runs_that_profile_index() {
    let rig = Rig::new();
    let settings = rig.settings.borrow().clone();
    let (index, shortcut) = settings
        .actions
        .iter()
        .enumerate()
        .map(|(i, a)| (i, a.shortcut.clone()))
        .find(|(_, shortcut)| !shortcut.is_empty())
        .expect("a default action with a shortcut");
    let key = pr_app::services::shortcut_key_name::try_parse(Some(&shortcut)).expect("the shortcut parses");

    rig.key_down(key, false, false);

    assert_eq!(vec![ReviewCommand::action(index as i32)], rig.host.commands_snapshot());
}

// C#: KeyboardInputTests.UnboundKey_IsNotHandled_SoWindowsKeepsIt
#[test]
fn unbound_key_is_not_handled_so_windows_keeps_it() {
    let rig = Rig::new();
    let (handled, _) = rig.key_down(KeyId::F9, false, false);
    assert!(!handled);
    assert!(rig.host.commands_snapshot().is_empty());
}

// C#: KeyboardInputTests.NoImages_StillResolvesCommands_ButTheRouterDecides
#[test]
fn no_images_still_resolves_commands_but_the_router_decides() {
    let rig = Rig::new();
    rig.host.has_images.set(false);
    // Fullscreen/OpenFolder/Close need no image; Next: the router returns null without images.
    assert!(rig.key_down(KeyId::F11, false, false).0);
    assert!(!rig.key_down(KeyId::RIGHT, false, false).0);
    assert_eq!(vec![ReviewCommand::FULLSCREEN], rig.host.commands_snapshot());
}

// ---- modifiers ----

// C#: KeyboardInputTests.Modifiers_AreReadFromTheEnvironment_ShiftForcesThePicker_CtrlRequiredForUndo
#[test]
fn modifiers_are_read_from_the_environment_shift_forces_the_picker_ctrl_required_for_undo() {
    let rig = Rig::new();

    rig.modifiers.set(KeyModifiers::SHIFT);
    rig.key_down(KeyId::M, false, false);
    rig.modifiers.set(KeyModifiers::NONE);
    rig.key_down(KeyId::M, false, false);
    rig.key_down(KeyId::Z, false, false); // Undo needs Ctrl
    rig.modifiers.set(KeyModifiers::CONTROL);
    rig.key_down(KeyId::Z, false, false);

    assert_eq!(
        vec![
            ReviewCommand::move_to_folder(true),
            ReviewCommand::move_to_folder(false),
            ReviewCommand::UNDO
        ],
        rig.host.commands_snapshot()
    );
}

// ---- auto-repeat ----

// C#: KeyboardInputTests.AutoRepeat_IsDroppedForFileActions_ButKeptForNavigationAndZoom
#[test]
fn auto_repeat_is_dropped_for_file_actions_but_kept_for_navigation_and_zoom() {
    let rig = fitted_rig();

    let recycle = rig.key_down(KeyId::DELETE, true, false);
    let next = rig.key_down(KeyId::RIGHT, true, false);
    let fullscreen = rig.key_down(KeyId::F11, true, false);
    let info = rig.key_down(KeyId::I, true, false);

    assert!(recycle.0); // the key is still swallowed
    assert!(next.0);
    assert!(fullscreen.0);
    assert!(info.0);
    assert_eq!(vec![ReviewCommand::NEXT], rig.host.commands_snapshot());
}

// C#: KeyboardInputTests.FirstPress_OfAFileAction_Runs
#[test]
fn first_press_of_a_file_action_runs() {
    let rig = Rig::new();
    rig.key_down(KeyId::DELETE, false, false);
    rig.key_down(KeyId::DELETE, true, false);
    assert_eq!(vec![ReviewCommand::RECYCLE], rig.host.commands_snapshot());
}

// Rust-only: the keys of the features.
#[test]
fn a_feature_key_that_is_on_reaches_the_host_and_only_the_video_steps_repeat() {
    for (key, feature, runs) in [
        (KeyId::OEM_PERIOD, FeatureKey::VideoForward, 2),
        (KeyId::SPACE, FeatureKey::VideoPlay, 1),
    ] {
        let rig = Rig::new();
        rig.host.features.set([feature].into_iter().collect());

        assert!(rig.key_down(key, false, false).0, "{feature:?}");
        assert!(rig.key_down(key, true, false).0, "{feature:?}");

        assert_eq!(
            vec![ReviewCommand::feature(feature); runs],
            rig.host.commands_snapshot(),
            "{feature:?}"
        );
    }
}

// Rust-only.
#[test]
fn a_held_escape_that_stopped_a_slideshow_does_not_close_the_window() {
    let rig = Rig::new();
    rig.host.features.set([FeatureKey::SlideStop].into_iter().collect());
    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    rig.host.features.set(Default::default());

    assert!(rig.key_down(KeyId::ESCAPE, true, false).0);

    assert_eq!(
        vec![ReviewCommand::feature(FeatureKey::SlideStop)],
        rig.host.commands_snapshot()
    );
}

// ---- Esc ----

// C#: KeyboardInputTests.Escape_ExitsFullscreen_ElseClosesTheWindow
#[test]
fn escape_exits_fullscreen_else_closes_the_window() {
    let rig = Rig::new();
    rig.key_down(KeyId::ESCAPE, false, false);
    rig.host.is_fullscreen.set(true);
    rig.key_down(KeyId::ESCAPE, false, false);

    assert_eq!(
        vec![ReviewCommand::CLOSE, ReviewCommand::EXIT_FULLSCREEN],
        rig.host.commands_snapshot()
    );
}

// C#: KeyboardInputTests.Escape_ClosesTheToolsPopupFirst_ThenCancelsADuplicateCheck_BeforeAnythingElse
#[test]
fn escape_closes_the_tools_popup_first_then_cancels_a_duplicate_check_before_anything_else() {
    let rig = Rig::new();
    let popup = Rc::new(Cell::new(true));
    let popup_for_interceptor = Rc::clone(&popup);
    rig.input.set_escape_interceptor(predicate(move || {
        let was = popup_for_interceptor.get();
        popup_for_interceptor.set(false);
        was
    }));
    rig.host.duplicate_check_running.set(true);
    rig.host.is_fullscreen.set(true);

    assert!(rig.key_down(KeyId::ESCAPE, false, false).0); // closes the popup, leaves the duplicate check alone
    assert!(rig.host.duplicate_check_running.get());
    assert!(rig.key_down(KeyId::ESCAPE, false, false).0); // cancels the hashing
    assert!(!rig.host.duplicate_check_running.get());
    assert!(rig.host.commands_snapshot().is_empty());
    assert!(rig.key_down(KeyId::ESCAPE, false, false).0); // leaves fullscreen
    assert_eq!(vec![ReviewCommand::EXIT_FULLSCREEN], rig.host.commands_snapshot());
}

// Rust-only (E6).
#[test]
fn escape_cancels_a_running_export_before_leaving_fullscreen_or_closing() {
    let rig = Rig::new();
    rig.host.export_running.set(true);
    rig.host.is_fullscreen.set(true);

    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    assert!(!rig.host.export_running.get());
    assert!(rig.host.commands_snapshot().is_empty());
    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    assert_eq!(vec![ReviewCommand::EXIT_FULLSCREEN], rig.host.commands_snapshot());
}

// Rust-only (multi-select).
#[test]
fn escape_stops_a_running_batch_before_leaving_fullscreen() {
    let rig = Rig::new();
    rig.host.batch_running.set(true);
    rig.host.is_fullscreen.set(true);

    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    assert!(rig.key_down(KeyId::ESCAPE, true, false).0);
    rig.drain();
    assert!(!rig.host.batch_running.get());
    assert!(rig.host.commands_snapshot().is_empty());

    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    rig.drain();
    assert_eq!(vec![ReviewCommand::EXIT_FULLSCREEN], rig.host.commands_snapshot());
}

// Rust-only (W10).
#[test]
fn escape_cancels_a_slider_drag_before_leaving_fullscreen() {
    let rig = Rig::new();
    rig.host.edit_drag_running.set(true);
    rig.host.is_fullscreen.set(true);

    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    rig.drain();
    assert!(!rig.host.edit_drag_running.get());
    assert!(rig.host.commands_snapshot().is_empty());
    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    rig.drain();
    assert_eq!(vec![ReviewCommand::EXIT_FULLSCREEN], rig.host.commands_snapshot());
}

// Rust-only (W10).
#[test]
fn a_held_escape_that_cancelled_a_drag_does_nothing_more() {
    let rig = Rig::new();
    rig.host.edit_drag_running.set(true);

    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    assert!(rig.key_down(KeyId::ESCAPE, true, false).0);
    rig.drain();
    assert!(rig.host.commands_snapshot().is_empty());
}

// Rust-only: the Esc that cancelled an export or a duplicate check is used up while it is held.
#[test]
fn a_held_escape_that_cancelled_an_export_does_nothing_more() {
    let rig = Rig::new();
    rig.host.export_running.set(true);
    rig.host.is_fullscreen.set(true);

    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    assert!(rig.key_down(KeyId::ESCAPE, true, false).0);
    assert!(rig.key_down(KeyId::ESCAPE, true, false).0);
    rig.drain();
    assert!(rig.host.commands_snapshot().is_empty());

    // A new press works as before.
    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    rig.drain();
    assert_eq!(vec![ReviewCommand::EXIT_FULLSCREEN], rig.host.commands_snapshot());
}

#[test]
fn a_held_escape_that_cancelled_a_duplicate_check_does_not_close_the_window() {
    let rig = Rig::new();
    rig.host.duplicate_check_running.set(true);

    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    assert!(rig.key_down(KeyId::ESCAPE, true, false).0);
    rig.drain();
    assert!(rig.host.commands_snapshot().is_empty());

    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    rig.drain();
    assert_eq!(vec![ReviewCommand::CLOSE], rig.host.commands_snapshot());
}

// Only an Esc that was used is swallowed: one that left full screen keeps repeating (C#).
#[test]
fn an_unused_held_escape_still_repeats() {
    let rig = Rig::new();
    rig.host.is_fullscreen.set(true);

    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    rig.drain();
    rig.host.is_fullscreen.set(false);
    assert!(rig.key_down(KeyId::ESCAPE, true, false).0);
    rig.drain();

    assert_eq!(
        vec![ReviewCommand::EXIT_FULLSCREEN, ReviewCommand::CLOSE],
        rig.host.commands_snapshot()
    );
}

// C#: KeyboardInputTests.EscapeInterceptors_AreNotConsultedForOtherKeys
#[test]
fn escape_interceptors_are_not_consulted_for_other_keys() {
    let rig = fitted_rig();
    let calls = Rc::new(Cell::new(0_u32));
    let calls_for_interceptor = Rc::clone(&calls);
    rig.input.set_escape_interceptor(predicate(move || {
        calls_for_interceptor.set(calls_for_interceptor.get() + 1);
        true
    }));
    rig.host.duplicate_check_running.set(true);

    rig.key_down(KeyId::RIGHT, false, false);

    assert_eq!(0, calls.get());
    assert!(rig.host.duplicate_check_running.get());
    assert_eq!(vec![ReviewCommand::NEXT], rig.host.commands_snapshot());
}

// ---- focus: Space/Enter belong to a button ----

// C#: KeyboardInputTests.SpaceAndEnter_BelongToAFocusedButton_ButOtherKeysStillWork
#[test]
fn space_and_enter_belong_to_a_focused_button_but_other_keys_still_work() {
    for key in [KeyId::SPACE, KeyId::ENTER] {
        let rig = fitted_rig();
        rig.input.set_activation_key_owned(predicate(|| true));

        assert!(!rig.key_down(key, false, false).0, "{key:?}");
        assert!(rig.key_down(KeyId::RIGHT, false, false).0, "{key:?}");
        rig.input.set_activation_key_owned(predicate(|| false));
        rig.key_down(KeyId::SPACE, false, false);

        assert_eq!(
            vec![ReviewCommand::NEXT, ReviewCommand::SKIP],
            rig.host.commands_snapshot(),
            "{key:?}"
        );
    }
}

// ---- system keys ----

// C#: KeyboardInputTests.SysKeyDown_ResolvesThroughTheSystemKey_AndAltF4IsLeftToWindows
#[test]
fn sys_key_down_resolves_through_the_system_key_and_alt_f4_is_left_to_windows() {
    let rig = Rig::configured(|s| s.shortcuts.fullscreen = "F10".to_owned());
    rig.modifiers.set(KeyModifiers::ALT);

    assert!(!rig.key_down(KeyId::F4, false, true).0); // Alt+F4: DefWindowProc closes the window
    assert!(rig.key_down(KeyId::F10, false, true).0);
    assert_eq!(vec![ReviewCommand::FULLSCREEN], rig.host.commands_snapshot());
}

// C#: KeyboardInputTests.SysKeyDown_WithAnArrow_DoesNotPan
#[test]
fn sys_key_down_with_an_arrow_does_not_pan() {
    let rig = Rig::new();
    rig.key_down(KeyId::D1, false, false);
    rig.modifiers.set(KeyModifiers::ALT);
    let before = rig.viewport.horizontal_offset();

    rig.key_down(KeyId::RIGHT, false, true);

    assert_eq!(before, rig.viewport.horizontal_offset());
}

// ---- arrow pan ----

// C#: KeyboardInputTests.ArrowPan_StepIsAPercentOfTheShorterViewportSide_SameOnBothAxes
#[test]
fn arrow_pan_step_is_a_percent_of_the_shorter_viewport_side_same_on_both_axes() {
    for (percent, step) in [(10, 59.0), (25, 147.5), (100, 590.0)] {
        let rig = Rig::configured(move |s| {
            s.arrow_pan_step_percent = percent;
            s.kinetic_pan_enabled = false;
        });
        rig.key_down(KeyId::D1, false, false);
        rig.drain();
        assert_eq!(
            (990.0, 590.0),
            (rig.viewport.viewport_width(), rig.viewport.viewport_height()),
            "{percent}"
        );

        let (x0, y0) = rig.offsets();

        assert!(rig.key_down(KeyId::RIGHT, false, false).0, "{percent}");
        assert!(
            (rig.viewport.horizontal_offset() - (x0 + step)).abs() < 1e-6,
            "{percent}"
        );
        assert!(rig.key_down(KeyId::DOWN, false, false).0, "{percent}");
        assert!((rig.viewport.vertical_offset() - (y0 + step)).abs() < 1e-6, "{percent}");
        assert!(rig.key_down(KeyId::LEFT, false, false).0, "{percent}");
        assert!((rig.viewport.horizontal_offset() - x0).abs() < 1e-6, "{percent}");
        assert!(rig.key_down(KeyId::UP, false, false).0, "{percent}");
        assert!((rig.viewport.vertical_offset() - y0).abs() < 1e-6, "{percent}");
        assert!(rig.host.commands_snapshot().is_empty(), "{percent}");
    }
}

// C#: KeyboardInputTests.ArrowKeys_AtFit_NavigateInsteadOfPanning
#[test]
fn arrow_keys_at_fit_navigate_instead_of_panning() {
    let rig = Rig::new();
    rig.fit();
    rig.key_down(KeyId::RIGHT, false, false);
    rig.key_down(KeyId::LEFT, false, false);
    assert_eq!(
        vec![ReviewCommand::NEXT, ReviewCommand::PREVIOUS],
        rig.host.commands_snapshot()
    );
}

// C#: KeyboardInputTests.ArrowKey_WithAModifier_OrWhileComparing_DoesNotPan
#[test]
fn arrow_key_with_a_modifier_or_while_comparing_does_not_pan() {
    let rig = Rig::configured(|s| s.kinetic_pan_enabled = false);
    rig.key_down(KeyId::D1, false, false);
    rig.drain();
    let x0 = rig.viewport.horizontal_offset();

    rig.modifiers.set(KeyModifiers::CONTROL);
    rig.key_down(KeyId::RIGHT, false, false);
    rig.modifiers.set(KeyModifiers::NONE);
    rig.host.is_compare_visible.set(true);
    rig.key_down(KeyId::RIGHT, false, false);

    assert_eq!(x0, rig.viewport.horizontal_offset());
}

// C#: KeyboardInputTests.KineticArrowPan_StartsAGlide_AndAnyOtherKeyStopsIt
#[test]
fn kinetic_arrow_pan_starts_a_glide_and_any_other_key_stops_it() {
    let rig = Rig::configured(|s| s.kinetic_pan_enabled = true);
    rig.key_down(KeyId::D1, false, false);
    rig.drain();
    let x0 = rig.viewport.horizontal_offset();

    rig.key_down(KeyId::RIGHT, false, false);
    assert_eq!(1, rig.clock.subscriber_count()); // one frame hook for the glide

    rig.timestamp.set(0);
    rig.clock.tick(0.0);
    rig.timestamp.set(rig.timestamp.get() + 160_000);
    rig.clock.tick(16.0);
    rig.drain();
    assert!(rig.viewport.horizontal_offset() > x0);

    rig.key_down(KeyId::F9, false, false); // any key stops the glide
    assert_eq!(0, rig.clock.subscriber_count());
}

// C#: KeyboardInputTests.ZoomChange_AndDeactivation_StopTheGlide
#[test]
fn zoom_change_and_deactivation_stop_the_glide() {
    let rig = Rig::configured(|s| s.kinetic_pan_enabled = true);
    rig.key_down(KeyId::D1, false, false);
    rig.drain();
    rig.key_down(KeyId::RIGHT, false, false);
    assert_eq!(1, rig.clock.subscriber_count());

    rig.window.raise_deactivated();
    assert_eq!(0, rig.clock.subscriber_count());

    rig.key_down(KeyId::RIGHT, false, false);
    assert_eq!(1, rig.clock.subscriber_count());
    // The Rust viewer has no change event: the main window forwards a zoom-mode change to `on_zoom_mode_changed` (see its doc).
    let _ = rig.viewer.borrow_mut().set_zoom(2.0);
    rig.input.on_zoom_mode_changed();
    assert_eq!(0, rig.clock.subscriber_count());
}

// ---- command failure ----

// C#: KeyboardInputTests.ACommandThatThrows_IsReportedNotCrashed
#[test]
fn a_command_that_throws_is_reported_not_crashed() {
    let rig = Rig::new();
    *rig.host.execute_failure.borrow_mut() = Some("boom".to_owned());

    let (handled, _) = rig.key_down(KeyId::DELETE, false, false);

    assert!(handled);
    assert_eq!(vec!["failed:Recycle:boom".to_owned()], rig.host.log_snapshot());
    assert!(rig.log.contains(LogLevel::Error, "Command Recycle failed"));
}

// ---- rating keys (Rust-only, R5a) ----

#[test]
fn rating_keys_reach_the_host_only_while_it_says_rating_is_on_and_never_repeat() {
    let rig = fitted_rig();
    let (handled, _) = rig.key_down(KeyId::D5, false, false);
    assert!(!handled);
    assert!(rig.host.commands_snapshot().is_empty());

    rig.host.rating_enabled.set(true);
    let (handled, _) = rig.key_down(KeyId::D5, false, false);
    assert!(handled);
    let (held, _) = rig.key_down(KeyId::D5, true, false);

    assert!(held, "a held key is swallowed");
    let commands = rig.host.commands_snapshot();
    assert_eq!(commands.len(), 1);
    assert_eq!(commands[0].kind, ReviewCommandType::SetRating);
    assert_eq!(commands[0].action_index, 5);
}

// ---- edit mode (Rust-only, E4) ----

#[test]
fn arrows_do_not_pan_in_edit_mode_while_zoomed() {
    let rig = fitted_rig();
    rig.key_down(KeyId::D1, false, false); // ZoomActualSize
    rig.drain();
    rig.host.edit_mode.set(true);
    let before = rig.offsets();

    assert!(rig.key_down(KeyId::UP, false, false).0);
    assert!(rig.key_down(KeyId::DOWN, false, false).0);
    assert!(rig.key_down(KeyId::LEFT, false, false).0);
    rig.drain();

    assert_eq!(rig.offsets(), before);
    assert_eq!(
        vec![
            ReviewCommand::edit_select(-1),
            ReviewCommand::edit_select(1),
            ReviewCommand::PREVIOUS
        ],
        rig.host.commands_snapshot()
    );
}

#[test]
fn a_held_bracket_repeats_but_a_held_e_does_not() {
    let rig = fitted_rig();
    rig.host.edit_mode.set(true);

    let bracket = rig.key_down(KeyId::OEM_CLOSE_BRACKETS, true, false);
    let toggle = rig.key_down(KeyId::E, true, false);

    assert!(bracket.0);
    assert!(toggle.0, "a held key is swallowed");
    assert_eq!(vec![ReviewCommand::edit_adjust(1, false)], rig.host.commands_snapshot());
}

#[test]
fn a_held_escape_that_closed_edit_mode_does_not_close_the_window() {
    let rig = fitted_rig();
    rig.host.edit_mode.set(true);
    assert!(rig.key_down(KeyId::ESCAPE, false, false).0);
    rig.drain();
    rig.host.edit_mode.set(false);

    assert!(rig.key_down(KeyId::ESCAPE, true, false).0, "the repeat is swallowed");
    rig.drain();
    assert_eq!(vec![ReviewCommand::TOGGLE_EDIT], rig.host.commands_snapshot());

    rig.key_down(KeyId::ESCAPE, false, false);
    rig.drain();
    assert_eq!(
        vec![ReviewCommand::TOGGLE_EDIT, ReviewCommand::CLOSE],
        rig.host.commands_snapshot()
    );
}

// ---- the workspace layout (Rust-only, W4) ----

#[test]
fn in_the_grid_arrows_move_the_selection_and_zoom_keys_leave_the_photo_alone() {
    let rig = fitted_rig();
    rig.host.workspace.set(WorkspaceKeys::Grid);
    rig.fit();

    rig.key_down(KeyId::RIGHT, false, false);
    rig.key_down(KeyId::D1, false, false); // ZoomActualSize

    assert_eq!(
        rig.host
            .commands_snapshot()
            .iter()
            .map(|command| command.kind)
            .collect::<Vec<_>>(),
        [ReviewCommandType::GridMove]
    );
    assert!(rig.viewer.borrow().is_fit());
}

#[test]
fn a_file_key_on_a_hidden_grid_cell_only_reveals_it() {
    let rig = fitted_rig();
    rig.host.workspace.set(WorkspaceKeys::Grid);
    rig.host.selection_hidden.set(true);

    let (handled, _) = rig.key_down(KeyId::DELETE, false, false);

    assert!(handled);
    assert_eq!(rig.host.reveals.get(), 1);
    assert!(rig.host.commands_snapshot().is_empty());

    rig.host.selection_hidden.set(false);
    rig.key_down(KeyId::DELETE, false, false);
    assert_eq!(vec![cmd(ReviewCommandType::Recycle)], rig.host.commands_snapshot());
}

#[test]
fn with_a_selection_only_a_key_for_the_current_photo_waits_for_its_cell() {
    let rig = fitted_rig();
    rig.host.workspace.set(WorkspaceKeys::Grid);
    rig.host.selection_hidden.set(true);
    rig.host.several_selected.set(true);
    rig.host.survey_cells.set(Some(0));

    // The survey mark is set on the current photo alone, which is not seen.
    let (handled, _) = rig.key_down(KeyId::S, false, false);
    assert!(handled);
    assert_eq!(rig.host.reveals.get(), 1);
    assert!(rig.host.commands_snapshot().is_empty());

    rig.key_down(KeyId::DELETE, false, false);
    assert_eq!(rig.host.reveals.get(), 1);
    assert_eq!(vec![cmd(ReviewCommandType::Recycle)], rig.host.commands_snapshot());
}

#[test]
fn a_held_escape_stays_used_up_in_the_workspace() {
    let rig = fitted_rig();
    rig.host.workspace.set(WorkspaceKeys::Loupe);

    rig.key_down(KeyId::ESCAPE, false, false);
    rig.host.workspace.set(WorkspaceKeys::Off);
    let (handled, _) = rig.key_down(KeyId::ESCAPE, true, false);

    assert!(handled);
    assert_eq!(
        vec![cmd(ReviewCommandType::WorkspaceEscape)],
        rig.host.commands_snapshot()
    );
}
