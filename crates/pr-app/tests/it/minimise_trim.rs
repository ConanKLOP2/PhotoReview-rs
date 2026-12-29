//! What a long minimise drops from the preview RAM cache (P-521). Rust-only, no C# counterpart.

use std::io;
use std::sync::Arc;

use pr_app::viewmodels::main::SecondScreenStore;
use pr_core::model::RawPairMode;
use pr_core::settings::second_screen::SecondScreenSettings;

use crate::support;
use support::main_env::{EnvOptions, MainEnv};

const NAMES: [&str; 8] = ["a.jpg", "b.jpg", "c.jpg", "d.jpg", "e.jpg", "f.jpg", "g.jpg", "h.jpg"];

/// A folder of `names` with a preload window of 2 forward and 1 back, every photo shown once, back on the first.
fn browsed(names: &[&str]) -> (MainEnv, Vec<String>) {
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| {
            settings.preload_forward_count = 2;
            settings.preload_backward_count = 1;
        }),
        ..EnvOptions::default()
    });
    let (folder, files) = env.images("trim", names);
    env.open(&folder);
    for _ in 1..names.len() {
        env.vm.next();
        env.settle();
    }
    env.vm.first();
    env.settle();
    assert_eq!(
        cached(&env, &files).len(),
        names.len(),
        "the test needs every preview in RAM"
    );
    (env, files)
}

fn cached(env: &MainEnv, files: &[String]) -> Vec<String> {
    files
        .iter()
        .filter(|path| env.preview_service.peek_cached_preview_path(path).is_some())
        .map(|path| MainEnv::leaf(path))
        .collect()
}

fn go_to(env: &mut MainEnv, index: usize) {
    for _ in 0..index {
        env.vm.next();
        env.settle();
    }
}

#[test]
fn trim_keeps_the_current_photo_and_the_preload_window_only() {
    let (mut env, files) = browsed(&NAMES);
    go_to(&mut env, 3);
    env.preload.clear_events();

    assert!(env.vm.trim_for_minimise());
    env.settle();

    assert_eq!(cached(&env, &files), ["c.jpg", "d.jpg", "e.jpg", "f.jpg"]);
    assert_eq!(env.preload.events(), ["suspend"]);
    assert_eq!(env.vm.current_index(), 3);
}

#[test]
fn a_dropped_photo_is_shown_again_after_the_trim() {
    let (mut env, files) = browsed(&NAMES);
    assert!(env.vm.trim_for_minimise());
    env.preload.clear_events();

    env.vm.preload_after_trim();
    env.vm.last();
    env.settle();

    assert_eq!(env.preload.preload_centers().first(), Some(&0));
    assert!(env.vm.current_image().is_some());
    assert!(env.preview_service.peek_cached_preview_path(&files[7]).is_some());
}

#[test]
fn trim_keeps_both_compare_photos() {
    // The RAW partner of a capture pair is not a list entry of its own: only the Compare view names it.
    let mut env = MainEnv::with_options(EnvOptions {
        settings: Box::new(|settings| {
            settings.raw_pair_mode = RawPairMode::PreferJpeg;
            settings.raw_support_enabled = true;
        }),
        ..EnvOptions::default()
    });
    let (folder, files) = env.images("trim_pair", &["a.jpg", "a.cr2", "b.jpg", "b.cr2"]);
    env.open(&folder);
    env.vm.toggle_compare();
    env.settle();
    assert!(env.vm.compare().is_visible());
    assert_eq!(env.vm.compare().right_path(), Some(files[1].as_str()));

    assert!(env.vm.trim_for_minimise());

    assert_eq!(cached(&env, &files), ["a.jpg", "a.cr2"]);
}

#[test]
fn trim_keeps_every_survey_photo() {
    let (mut env, files) = browsed(&NAMES);
    env.vm.open_survey();
    env.settle();
    let cells: Vec<String> = env
        .vm
        .survey()
        .cells()
        .iter()
        .map(|cell| MainEnv::leaf(cell.path()))
        .collect();
    assert_eq!(
        cells,
        ["a.jpg", "b.jpg", "c.jpg", "d.jpg"],
        "one more than the preload window"
    );

    assert!(env.vm.trim_for_minimise());

    assert_eq!(cached(&env, &files), cells);
}

struct OpenWindow;

impl SecondScreenStore for OpenWindow {
    fn load(&self) -> SecondScreenSettings {
        SecondScreenSettings {
            open: true,
            ..SecondScreenSettings::default()
        }
    }

    fn save(&self, _value: &SecondScreenSettings) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn nothing_is_trimmed_while_the_second_window_is_open() {
    let (mut env, files) = browsed(&NAMES);
    env.vm.set_second_screen_store(Arc::new(OpenWindow));
    env.vm.start_second_screen();
    env.settle();
    env.preload.clear_events();

    assert!(!env.vm.trim_for_minimise());

    assert_eq!(cached(&env, &files).len(), NAMES.len());
    assert!(env.preload.events().is_empty());
}
