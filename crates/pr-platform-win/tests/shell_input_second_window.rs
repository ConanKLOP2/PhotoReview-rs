//! Rust-only: the key port of the second window (`MainWindowInput::key_port_for_second`), over the fixture of `shell_input_surface.rs`.
#![cfg(windows)]

#[path = "../../pr-app/tests/file_action_fakes/mod.rs"]
mod file_action_fakes;
#[path = "common/shell_input_dispatch_fixture.rs"]
mod fixture;
#[path = "common/input_feature_fixture.rs"]
mod input_feature_fixture;
mod support {
    #[path = "../../../pr-app/tests/support/main_env.rs"]
    pub mod main_env;
    #[path = "../../../pr-app/tests/support/presenter_fakes.rs"]
    pub mod presenter_fakes;
    #[path = "../../../pr-app/tests/support/preview_fakes.rs"]
    pub mod preview_fakes;
}
#[path = "common/viewing_fakes.rs"]
mod viewing_fakes;

use std::panic::{AssertUnwindSafe, catch_unwind};

use input_feature_fixture::FeatureRig;
use pr_app::input::key_id::KeyId;
use pr_app::input::review_command::ReviewCommand;
use pr_platform_win::shell_input::main_window::{KeyOrigin, SecondKeyPolicy};

fn is_fullscreen(rig: &FeatureRig) -> bool {
    rig.viewer.borrow().is_fullscreen()
}

#[test]
fn second_window_key_asks_the_policy_and_a_main_key_does_not() {
    let rig = FeatureRig::new();
    let second = rig.input.key_port_for_second();

    assert!(second.handle_key_down(KeyId::F11, false, false, 0));
    assert!(is_fullscreen(&rig), "Pass reaches the view model");
    assert_eq!(*rig.services.second_asked.borrow(), [ReviewCommand::FULLSCREEN]);
    assert_eq!(rig.input.key_origin(), KeyOrigin::Main);

    assert!(
        rig.input
            .input()
            .key_port()
            .handle_key_down(KeyId::F11, false, false, 0)
    );
    assert!(!is_fullscreen(&rig));
    assert_eq!(rig.services.second_asked.borrow().len(), 1);
    assert!(rig.services.second_applied.borrow().is_empty());
}

#[test]
fn a_command_the_policy_keeps_does_not_reach_the_view_model() {
    for policy in [
        SecondKeyPolicy::CloseSecond,
        SecondKeyPolicy::ToggleSecondFullScreen,
        SecondKeyPolicy::Refuse,
    ] {
        let rig = FeatureRig::new();
        rig.services.second_policy.set(policy);
        let second = rig.input.key_port_for_second();

        assert!(second.handle_key_down(KeyId::F11, false, false, 0), "{policy:?}");
        assert!(second.handle_key_down(KeyId::ESCAPE, false, false, 0), "{policy:?}");

        assert!(!is_fullscreen(&rig), "{policy:?}");
        assert_eq!(rig.services.closes.get(), 0, "{policy:?}");
        assert_eq!(*rig.services.second_applied.borrow(), [policy, policy]);
    }
}

#[test]
fn escape_in_the_second_window_never_closes_the_application() {
    let rig = FeatureRig::new();
    let second = rig.input.key_port_for_second();

    assert!(second.handle_key_down(KeyId::ESCAPE, false, false, 0));

    assert_eq!(*rig.services.second_asked.borrow(), [ReviewCommand::CLOSE]);
    assert_eq!(rig.services.closes.get(), 0, "the default policy is Pass");

    assert!(
        rig.input
            .input()
            .key_port()
            .handle_key_down(KeyId::ESCAPE, false, false, 0)
    );
    assert_eq!(rig.services.closes.get(), 1, "the same key in the main window");
}

#[test]
fn a_disabled_main_window_refuses_every_key_of_the_second() {
    let rig = FeatureRig::new();
    rig.services.second_allowed.set(false);
    let calls = rig.services.vm_calls.get();
    let second = rig.input.key_port_for_second();

    assert!(!second.handle_key_down(KeyId::F11, false, false, 0));

    assert_eq!(rig.services.vm_calls.get(), calls);
    assert!(!is_fullscreen(&rig));
    assert!(rig.services.second_asked.borrow().is_empty());
}

#[test]
fn the_key_origin_is_restored_after_a_panic() {
    let rig = FeatureRig::new();
    let second = rig.input.key_port_for_second();
    rig.services.view_model_panics.set(true);

    let outcome = catch_unwind(AssertUnwindSafe(|| second.handle_key_down(KeyId::F11, false, false, 0)));

    assert!(outcome.is_err());
    assert_eq!(rig.input.key_origin(), KeyOrigin::Main);
}
