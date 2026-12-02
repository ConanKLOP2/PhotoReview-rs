//! Rust-only: a system refresh that was reading Windows while a fixed choice was applied must not overwrite that choice. ONE test function,
//! in its own test binary, because it changes the process-wide theme.

use std::sync::mpsc;

use pr_app::theme::{
    self, FixedSystemTheme, SystemThemeSource, Theme, ThemeChoice, apply_choice, current_choice,
    reresolve_for_system_change,
};

/// Reports that the refresh reached the system read, then waits until the test lets it go.
struct BlockingSource {
    entered: mpsc::Sender<()>,
    release: std::sync::Mutex<mpsc::Receiver<()>>,
}

impl SystemThemeSource for BlockingSource {
    fn apps_use_light_theme(&self) -> Option<bool> {
        let _ = self.entered.send(());
        let _ = self.release.lock().map(|release| release.recv());
        Some(true)
    }
}

#[test]
fn a_system_refresh_cannot_overwrite_a_fixed_choice_applied_while_it_was_reading_windows() {
    apply_choice(ThemeChoice::IosAuto, &FixedSystemTheme(Some(false)));
    assert_eq!(theme::active(), Theme::IosDark);

    let (entered_tx, entered_rx) = mpsc::channel();
    let (release_tx, release_rx) = mpsc::channel();
    let source = BlockingSource {
        entered: entered_tx,
        release: std::sync::Mutex::new(release_rx),
    };
    let refresh = std::thread::spawn(move || reresolve_for_system_change(&source));

    // The refresh passed its IosAuto check and is inside the system read; now the user picks the fixed IosDark (the stale read says light).
    entered_rx.recv().expect("the refresh reaches the system read");
    apply_choice(ThemeChoice::IosDark, &FixedSystemTheme(Some(false)));
    release_tx.send(()).expect("release the refresh");

    assert_eq!(
        refresh.join().expect("refresh thread"),
        None,
        "the stale refresh is dropped"
    );
    assert_eq!(current_choice(), ThemeChoice::IosDark);
    assert_eq!(theme::active(), Theme::IosDark);

    apply_choice(ThemeChoice::ClassicDark, &FixedSystemTheme(None));
}
