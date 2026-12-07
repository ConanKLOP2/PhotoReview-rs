//! The colour tables of the themes: every `Dark.*` key of `overlay::palette::TABLE` (same names, same order) for each theme, plus, in the iOS
//! tables only, the keys of [`IOS_ONLY_KEYS`] after them (`palette::get_in` gives `None` for them in `ClassicDark`, so the caller passes today's
//! classic literal as the fallback and the classic golden `overlay-palette.json` stays bit-identical).
//! `ClassicDark` is `palette::TABLE` itself, untouched. The iOS tables map each key to a role of the iOS system palette:
//!
//! | role | IosLight | IosDark |
//! |---|---|---|
//! | systemBackground | #FFFFFF | #000000 |
//! | secondary / grouped background | #F2F2F7 | #1C1C1E |
//! | tertiary fill | #E5E5EA | #2C2C2E |
//! | label | #000000 | #FFFFFF |
//! | secondaryLabel (darkened in light for 4.5:1) | #636366 | #98989F |
//! | disabled label | #8A8A8E | #98989F |
//! | separator | #C6C6C8 | #38383A |
//! | field border (3:1 on the window) | #8E8E93 | #636366 |
//! | accent (systemBlue) | #007AFF | #0A84FF |
//! | destructive / success / warning | #FF3B30 / #34C759 / #FF9500 | #FF453A / #30D158 / #FF9F0A |
//! | error text / warning text (`Dark.ErrorText`, `Dark.Warning`) | #D70015 / #9A4600 | #FF6961 / #FF9F0A |
//!
//! The light text colours are darker than Apple's system values on purpose (WCAG 1.4.3, UI review 2026-12-07, P-494).
//!
//! The image canvas (`Dark.Canvas`) stays near-black in every theme: photos are judged on dark. `Dark.Overlay` is the translucent
//! material of the panels that float over the photo.

use super::Theme;
use crate::overlay::palette::TABLE as CLASSIC;

/// A palette: `(key, #AARRGGBB)` rows.
pub type Table = &'static [(&'static str, u32)];

/// The keys only the iOS tables have (appended after the classic keys, in this order). `ClassicDark` has none of them: callers fall back to the
/// classic literal they used before.
pub const IOS_ONLY_KEYS: &[&str] = &[
    "Dark.ScrollThumb",
    "Dark.ScrollThumbHover",
    "Dark.CompareSelected",
    "Dark.CompareUnselected",
    "Dark.CompareCanvas",
    "Dark.MenuSeparator",
    "Dark.Shadow",
    "Dark.TextDisabled",
    "Dark.FieldBorder",
];

/// The table of `theme`.
pub const fn table(theme: Theme) -> Table {
    match theme {
        Theme::ClassicDark => CLASSIC,
        Theme::IosLight => IOS_LIGHT,
        Theme::IosDark => IOS_DARK,
    }
}

/// The `#AARRGGBB` of `key` in `theme`, `None` for an unknown key (exact, ordinal, case-sensitive match).
pub fn argb(theme: Theme, key: &str) -> Option<u32> {
    table(theme).iter().find(|(name, _)| *name == key).map(|(_, v)| *v)
}

/// iOS light: white and grouped-grey chrome, black labels, systemBlue accent.
pub const IOS_LIGHT: Table = &[
    ("Dark.Text", 0xFF000000),
    ("Dark.TextStrong", 0xFF000000),
    ("Dark.TextMuted", 0xFF636366),
    ("Dark.Input", 0xFFFFFFFF),
    ("Dark.Panel", 0xFFF2F2F7),
    ("Dark.Border", 0xFFC6C6C8),
    ("Dark.BorderStrong", 0xFFAEAEB2),
    ("Dark.Button", 0xFFE5E5EA),
    ("Dark.ButtonHover", 0xFFD1D1D6),
    ("Dark.ButtonPressed", 0xFFC7C7CC),
    ("Dark.Accent", 0xFF007AFF),
    ("Dark.AccentHover", 0xFF0066D6),
    ("Dark.Window", 0xFFFFFFFF),
    ("Dark.Backdrop", 0xFFF2F2F7),
    ("Dark.Canvas", 0xFF101010),
    ("Dark.Tooltip", 0xFFF2F2F7),
    ("Dark.Surface", 0xFFE5E5EA),
    ("Dark.RowAlt", 0xFFF7F7FA),
    ("Dark.Overlay", 0xE6F2F2F7),
    ("Dark.Selection", 0xFFCCE4FF),
    ("Dark.SuccessBackground", 0xFFE3F7E8),
    ("Dark.ErrorBackground", 0xFFFFE5E3),
    ("Dark.WindowText", 0xFF000000),
    ("Dark.TextBright", 0xFF000000),
    ("Dark.TextSoft", 0xFF3C3C43),
    ("Dark.TextSecondary", 0xFF636366),
    ("Dark.TextSubtle", 0xFF636366),
    ("Dark.TextFaint", 0xFFAEAEB2),
    ("Dark.Warning", 0xFF9A4600),
    ("Dark.Caution", 0xFFE68A00),
    ("Dark.ErrorText", 0xFFD70015),
    ("Dark.BorderSubtle", 0xFFD1D1D6),
    ("Dark.BorderToolbar", 0xFFC6C6C8),
    ("Dark.GridLine", 0xFFE5E5EA),
    ("Dark.ScrollTrack", 0xFFF2F2F7),
    ("Dark.ScrollThumb", 0xFFC7C7CC),
    ("Dark.ScrollThumbHover", 0xFFAEAEB2),
    ("Dark.CompareSelected", 0xFF007AFF),
    ("Dark.CompareUnselected", 0xFFC6C6C8),
    ("Dark.CompareCanvas", 0xFFF2F2F7),
    ("Dark.MenuSeparator", 0xFFC6C6C8),
    ("Dark.Shadow", 0xFF1C1C1E),
    ("Dark.TextDisabled", 0xFF8A8A8E),
    ("Dark.FieldBorder", 0xFF8E8E93),
];

/// iOS dark: true-black background, elevated grey groups, white labels, brighter systemBlue accent.
pub const IOS_DARK: Table = &[
    ("Dark.Text", 0xFFFFFFFF),
    ("Dark.TextStrong", 0xFFFFFFFF),
    ("Dark.TextMuted", 0xFF98989F),
    ("Dark.Input", 0xFF1C1C1E),
    ("Dark.Panel", 0xFF1C1C1E),
    ("Dark.Border", 0xFF38383A),
    ("Dark.BorderStrong", 0xFF48484A),
    ("Dark.Button", 0xFF2C2C2E),
    ("Dark.ButtonHover", 0xFF3A3A3C),
    ("Dark.ButtonPressed", 0xFF48484A),
    ("Dark.Accent", 0xFF0A84FF),
    ("Dark.AccentHover", 0xFF409CFF),
    ("Dark.Window", 0xFF000000),
    ("Dark.Backdrop", 0xFF000000),
    ("Dark.Canvas", 0xFF101010),
    ("Dark.Tooltip", 0xFF2C2C2E),
    ("Dark.Surface", 0xFF2C2C2E),
    ("Dark.RowAlt", 0xFF151517),
    ("Dark.Overlay", 0xB31C1C1E),
    ("Dark.Selection", 0xFF0A3A66),
    ("Dark.SuccessBackground", 0xFF0F3A1C),
    ("Dark.ErrorBackground", 0xFF3D1513),
    ("Dark.WindowText", 0xFFFFFFFF),
    ("Dark.TextBright", 0xFFFFFFFF),
    ("Dark.TextSoft", 0xFFD1D1D6),
    ("Dark.TextSecondary", 0xFF98989F),
    ("Dark.TextSubtle", 0xFF8E8E93),
    ("Dark.TextFaint", 0xFF636366),
    ("Dark.Warning", 0xFFFF9F0A),
    ("Dark.Caution", 0xFFFFB340),
    ("Dark.ErrorText", 0xFFFF6961),
    ("Dark.BorderSubtle", 0xFF2C2C2E),
    ("Dark.BorderToolbar", 0xFF48484A),
    ("Dark.GridLine", 0xFF2C2C2E),
    ("Dark.ScrollTrack", 0xFF0A0A0B),
    ("Dark.ScrollThumb", 0xFF48484A),
    ("Dark.ScrollThumbHover", 0xFF636366),
    ("Dark.CompareSelected", 0xFF0A84FF),
    ("Dark.CompareUnselected", 0xFF48484A),
    ("Dark.CompareCanvas", 0xFF000000),
    ("Dark.MenuSeparator", 0xFF38383A),
    ("Dark.Shadow", 0xFF000000),
    ("Dark.TextDisabled", 0xFF98989F),
    ("Dark.FieldBorder", 0xFF636366),
];

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_classic_key_exists_in_every_theme_table_in_the_same_order() {
        let classic: Vec<&str> = CLASSIC.iter().map(|(k, _)| *k).collect();
        for theme in Theme::ALL {
            let keys: Vec<&str> = table(theme).iter().map(|(k, _)| *k).collect();
            assert_eq!(keys[..classic.len()], classic[..], "{theme:?}");
            let extra: &[&str] = if theme == Theme::ClassicDark {
                &[]
            } else {
                IOS_ONLY_KEYS
            };
            assert_eq!(keys[classic.len()..], *extra, "{theme:?} extra keys");
            for key in &classic {
                assert!(argb(theme, key).is_some(), "{theme:?} lacks {key}");
            }
        }
    }

    #[test]
    fn ios_only_keys_exist_in_ios_tables_and_never_in_classic() {
        for key in IOS_ONLY_KEYS {
            assert_eq!(argb(Theme::ClassicDark, key), None, "{key}");
            assert!(argb(Theme::IosLight, key).is_some(), "{key}");
            assert!(argb(Theme::IosDark, key).is_some(), "{key}");
        }
    }

    #[test]
    fn classic_table_is_the_palette_table_itself() {
        assert_eq!(table(Theme::ClassicDark), CLASSIC);
    }

    #[test]
    fn unknown_key_is_none_and_match_is_case_sensitive() {
        assert_eq!(argb(Theme::IosDark, "Dark.Nope"), None);
        assert_eq!(argb(Theme::IosDark, "dark.text"), None);
    }

    #[test]
    fn ios_palettes_use_the_system_colours() {
        assert_eq!(argb(Theme::IosLight, "Dark.Accent"), Some(0xFF007AFF));
        assert_eq!(argb(Theme::IosDark, "Dark.Accent"), Some(0xFF0A84FF));
        assert_eq!(argb(Theme::IosLight, "Dark.Window"), Some(0xFFFFFFFF));
        assert_eq!(argb(Theme::IosDark, "Dark.Window"), Some(0xFF000000));
        assert_eq!(argb(Theme::IosLight, "Dark.Panel"), Some(0xFFF2F2F7));
        assert_eq!(argb(Theme::IosDark, "Dark.Panel"), Some(0xFF1C1C1E));
        assert_eq!(argb(Theme::IosLight, "Dark.Border"), Some(0xFFC6C6C8));
        assert_eq!(argb(Theme::IosDark, "Dark.Border"), Some(0xFF38383A));
    }

    #[test]
    fn the_image_canvas_stays_near_black_in_every_theme() {
        for theme in Theme::ALL {
            let v = argb(theme, "Dark.Canvas").unwrap_or(0xFFFF_FFFF);
            assert_eq!(v, 0xFF10_1010, "{theme:?}");
        }
    }

    #[test]
    fn light_chrome_is_light_and_dark_chrome_is_dark() {
        let luma = |argb: u32| ((argb >> 16) & 0xFF) + ((argb >> 8) & 0xFF) + (argb & 0xFF);
        let light = |k| luma(argb(Theme::IosLight, k).unwrap_or(0));
        let dark = |k| luma(argb(Theme::IosDark, k).unwrap_or(0xFFFF_FFFF));
        for key in ["Dark.Window", "Dark.Panel", "Dark.Input", "Dark.Button"] {
            assert!(light(key) > 600, "{key} light");
            assert!(dark(key) < 150, "{key} dark");
        }
        // Text contrasts with its chrome.
        assert!(light("Dark.Text") < 100 && dark("Dark.Text") > 700);
    }

    #[test]
    fn keys_are_unique_in_every_table() {
        for theme in Theme::ALL {
            let mut keys: Vec<&str> = table(theme).iter().map(|(k, _)| *k).collect();
            keys.sort_unstable();
            let n = keys.len();
            keys.dedup();
            assert_eq!(keys.len(), n, "{theme:?}");
        }
    }
}
