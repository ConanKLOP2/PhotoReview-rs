//! Mutation killers for `shell_viewing/composer.rs`, `shell_input/dispatch.rs`, `shell_input/main_window.rs` and
//! `shell_menus/main_window.rs`. Pure logic on fakes: no window, no GUI, no sleeps.
#![cfg(windows)]

#[path = "common/viewing_composer_fixture.rs"]
mod composer_fixture;
#[path = "common/viewing_fakes.rs"]
mod viewing_fakes;

// ---- shell_viewing/composer.rs ----

// `Debug for PresentationComposer` must write something.
#[test]
fn composer_debug_names_the_type() {
    let rig = composer_fixture::Rig::new();
    let text = format!("{:?}", rig.composer);
    assert!(text.starts_with("PresentationComposer"), "{text}");
}
