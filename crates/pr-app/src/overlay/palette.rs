//! Port of `PhotoReview.Shell.Win32/Overlay/DarkPalette.cs` (WP-17): the dark palette of the Direct2D overlay. The values are
//! the `Dark.*` brushes of `PhotoReview.App.WpfWindows/Themes/DarkPalette.xaml` at baseline `d92d6aae` (the XAML is WPF-only
//! and not ported; its brushes are carried in the W8-15b golden input `overlay-palette.json`). Owned by W8-15b; pure.
//!
//! Colours are straight alpha (C# `#AARRGGBB`): `from_argb` maps each 8-bit channel `c` to `c as f32 / 255.0`.
//! `ColorF` is the Shell.Rendering colour (W8-12a, `pr_app::services::render::ColorF`, `Copy`, four f32 channels).

use crate::services::render::ColorF;

/// C# `Table`: every `Dark.*` key with its ARGB value, in C# declaration order (35 rows, keys unique).
/// Duplicate keys are a bug (C# `Dictionary.Add` throws in the static constructor); the test `table_keys_are_unique` guards it.
pub const TABLE: &[(&str, u32)] = &[
    ("Dark.Text", 0xFFE5E5E5),
    ("Dark.TextStrong", 0xFFFFFFFF),
    ("Dark.TextMuted", 0xFF9A9A9A),
    ("Dark.Input", 0xFF252525),
    ("Dark.Panel", 0xFF1E1E1E),
    ("Dark.Border", 0xFF3C3C3C),
    ("Dark.BorderStrong", 0xFF5A5A5A),
    ("Dark.Button", 0xFF2D2D2D),
    ("Dark.ButtonHover", 0xFF383838),
    ("Dark.ButtonPressed", 0xFF444444),
    ("Dark.Accent", 0xFF3A7BD5),
    ("Dark.AccentHover", 0xFF4A8BE5),
    ("Dark.Window", 0xFF171717),
    ("Dark.Backdrop", 0xFF181818),
    ("Dark.Canvas", 0xFF101010),
    ("Dark.Tooltip", 0xFF202020),
    ("Dark.Surface", 0xFF2A2A2A),
    ("Dark.RowAlt", 0xFF242424),
    ("Dark.Overlay", 0xB0181818),
    ("Dark.Selection", 0xFF3A5A80),
    ("Dark.SuccessBackground", 0xFF1E3B24),
    ("Dark.ErrorBackground", 0xFF3B1E1E),
    ("Dark.WindowText", 0xFFF5F5F5),
    ("Dark.TextBright", 0xFFEEEEEE),
    ("Dark.TextSoft", 0xFFCFCFCF),
    ("Dark.TextSecondary", 0xFFBBBBBB),
    ("Dark.TextSubtle", 0xFFAAAAAA),
    ("Dark.TextFaint", 0xFF777777),
    ("Dark.Warning", 0xFFFFC857),
    ("Dark.Caution", 0xFFF0B040),
    ("Dark.ErrorText", 0xFFFF9A9A),
    ("Dark.BorderSubtle", 0xFF3A3A3A),
    ("Dark.BorderToolbar", 0xFF454545),
    ("Dark.GridLine", 0xFF333333),
    ("Dark.ScrollTrack", 0xFF161616),
];

/// C# `FromArgb(uint argb)`: straight alpha. `a = (argb >> 24) / 255`, then `r`, `g`, `b` from bits 16, 8, 0. Each channel is
/// `((argb >> shift) & 0xFF) as f32 / 255.0` (one f32 division, bit-exact with C# `int / 255f`).
pub const fn from_argb(argb: u32) -> ColorF {
    ColorF {
        a: ((argb >> 24) & 0xFF) as f32 / 255.0,
        r: ((argb >> 16) & 0xFF) as f32 / 255.0,
        g: ((argb >> 8) & 0xFF) as f32 / 255.0,
        b: (argb & 0xFF) as f32 / 255.0,
    }
}

/// C# `Get(key)` with the C# exception turned into `None`: exact, ordinal, case-sensitive match on the table of the ACTIVE theme
/// (`crate::theme::active()`; the process default `ClassicDark` is [`TABLE`] itself, so the result is the C# value). No trimming,
/// no case folding. C# throws `KeyNotFoundException` for an unknown key; the port returns `None` and the caller decides (the
/// callers in the overlay pass constant keys, so `None` is a programming error there).
pub fn get(key: &str) -> Option<ColorF> {
    get_in(crate::theme::active(), key)
}

/// [`get`] for an explicit theme instead of the active one.
pub fn get_in(theme: crate::theme::Theme, key: &str) -> Option<ColorF> {
    crate::theme::tables::argb(theme, key).map(from_argb)
}

/// The colour of a key every table has (checked by the test `every_key_exists_in_every_theme_table`); a missing key would be a
/// programming error and gives transparent black rather than a panic.
fn named(key: &str) -> ColorF {
    get(key).unwrap_or_else(|| from_argb(0))
}

/// C# `Overlay` (`Dark.Overlay`, classic `#B0181818`).
pub fn overlay() -> ColorF {
    named("Dark.Overlay")
}
/// C# `TextBright` (`Dark.TextBright`, classic `#EEEEEE`).
pub fn text_bright() -> ColorF {
    named("Dark.TextBright")
}
/// C# `TextSecondary` (`Dark.TextSecondary`, classic `#BBBBBB`).
pub fn text_secondary() -> ColorF {
    named("Dark.TextSecondary")
}
/// C# `Warning` (`Dark.Warning`, classic `#FFC857`).
pub fn warning() -> ColorF {
    named("Dark.Warning")
}
/// C# `Button` (`Dark.Button`, classic `#2D2D2D`).
pub fn button() -> ColorF {
    named("Dark.Button")
}
/// C# `ButtonHover` (`Dark.ButtonHover`, classic `#383838`).
pub fn button_hover() -> ColorF {
    named("Dark.ButtonHover")
}
/// C# `ButtonPressed` (`Dark.ButtonPressed`, classic `#444444`).
pub fn button_pressed() -> ColorF {
    named("Dark.ButtonPressed")
}
/// C# `Tooltip` (`Dark.Tooltip`, classic `#202020`).
pub fn tooltip() -> ColorF {
    named("Dark.Tooltip")
}
/// C# `BorderStrong` (`Dark.BorderStrong`, classic `#5A5A5A`).
pub fn border_strong() -> ColorF {
    named("Dark.BorderStrong")
}

#[cfg(test)]
mod theme_tests {
    use super::*;
    use crate::theme::Theme;

    #[test]
    fn every_key_exists_in_every_theme_table() {
        for theme in Theme::ALL {
            for (key, _) in TABLE {
                assert!(get_in(theme, key).is_some(), "{theme:?} lacks {key}");
            }
        }
    }

    #[test]
    fn classic_get_in_equals_the_classic_table_bit_for_bit() {
        for (key, argb) in TABLE {
            assert_eq!(get_in(Theme::ClassicDark, key), Some(from_argb(*argb)), "{key}");
        }
    }

    #[test]
    fn get_in_differs_between_ios_themes_for_the_window_colour() {
        let light = get_in(Theme::IosLight, "Dark.Window");
        let dark = get_in(Theme::IosDark, "Dark.Window");
        assert_ne!(light, dark);
        assert_eq!(get_in(Theme::IosLight, "Dark.Nope"), None);
    }
}
