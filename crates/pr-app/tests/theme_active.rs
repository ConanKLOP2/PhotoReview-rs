//! Rust-only: the process-wide active theme. ONE test function, in its own test binary, because it changes global state.

use pr_app::overlay::palette;
use pr_app::theme::{
    self, FixedSystemTheme, MotionKind, Theme, ThemeChoice, apply_choice, current_choice, generation,
    reresolve_for_system_change, set_active,
};

#[test]
fn active_theme_drives_palette_and_metrics_and_restores_the_default() {
    // The process default is ClassicDark with the C# values.
    assert_eq!(theme::active(), Theme::ClassicDark);
    assert_eq!(current_choice(), ThemeChoice::ClassicDark);
    let classic_overlay = palette::overlay();
    assert_eq!(classic_overlay, palette::from_argb(0xB018_1818));
    assert_eq!(palette::text_bright(), palette::from_argb(0xFFEE_EEEE));
    assert_eq!(theme::metrics().motion, MotionKind::Classic);

    let g0 = generation();
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let counter = std::sync::Arc::clone(&calls);
    let subscription = theme::on_changed(move || {
        counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    });
    set_active(Theme::ClassicDark);
    assert_eq!(generation(), g0, "no change, no bump");
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        0,
        "no change, no notification"
    );

    let applied = apply_choice(ThemeChoice::IosAuto, &FixedSystemTheme(Some(false)));
    assert_eq!(
        (applied, theme::active(), current_choice()),
        (Theme::IosDark, Theme::IosDark, ThemeChoice::IosAuto)
    );
    assert_ne!(generation(), g0);
    assert_eq!(
        calls.load(std::sync::atomic::Ordering::SeqCst),
        1,
        "one notification per change"
    );
    assert_eq!(
        palette::get("Dark.Window"),
        palette::get_in(Theme::IosDark, "Dark.Window")
    );
    assert_eq!(palette::button(), palette::from_argb(0xFF2C_2C2E));
    assert_eq!(theme::metrics().motion, MotionKind::Ios);

    // The system flips: Auto follows, a fixed choice does not.
    assert_eq!(
        reresolve_for_system_change(&FixedSystemTheme(Some(true))),
        Some(Theme::IosLight)
    );
    assert_eq!(palette::text_bright(), palette::from_argb(0xFF00_0000));
    assert_eq!(
        reresolve_for_system_change(&FixedSystemTheme(Some(true))),
        None,
        "already light"
    );
    apply_choice(ThemeChoice::IosDark, &FixedSystemTheme(Some(true)));
    assert_eq!(reresolve_for_system_change(&FixedSystemTheme(Some(true))), None);
    assert_eq!(theme::active(), Theme::IosDark);

    // A dropped subscription is not called any more.
    drop(subscription);
    assert_eq!(theme::changed_handler_count(), 0);
    let before = calls.load(std::sync::atomic::Ordering::SeqCst);
    set_active(Theme::IosLight);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), before);

    // Back to the default: every colour is the C# one again.
    apply_choice(ThemeChoice::ClassicDark, &FixedSystemTheme(None));
    assert_eq!(theme::active(), Theme::ClassicDark);
    for (key, argb) in palette::TABLE {
        assert_eq!(palette::get(key), Some(palette::from_argb(*argb)), "{key}");
    }
    assert_eq!(palette::overlay(), classic_overlay);
}
