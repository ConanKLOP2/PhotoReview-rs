//! `recovery_presentation::rgb_in`: ClassicDark keeps the C# tone colours, the iOS themes use their own system colours.

use pr_app::presenters::recovery_filter::RecoveryTone;
use pr_app::presenters::recovery_presentation::{rgb, rgb_in};
use pr_app::theme::Theme;

const TONES: [RecoveryTone; 5] = [
    RecoveryTone::Good,
    RecoveryTone::Info,
    RecoveryTone::Warn,
    RecoveryTone::Bad,
    RecoveryTone::Neutral,
];

#[test]
fn classic_dark_is_exactly_the_csharp_rgb() {
    for tone in TONES {
        assert_eq!(rgb_in(Theme::ClassicDark, tone), rgb(tone));
    }
}

#[test]
fn ios_themes_differ_from_classic_for_every_tone() {
    for theme in [Theme::IosLight, Theme::IosDark] {
        for tone in TONES {
            assert_ne!(rgb_in(theme, tone), rgb(tone), "{theme:?} {tone:?}");
        }
    }
    assert_ne!(
        rgb_in(Theme::IosLight, RecoveryTone::Good),
        rgb_in(Theme::IosDark, RecoveryTone::Good)
    );
}
