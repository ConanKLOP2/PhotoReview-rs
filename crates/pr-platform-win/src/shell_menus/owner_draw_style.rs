//! Port of `PhotoReview.Shell.Win32/Menus/MenuOwnerDraw.cs` (59 lines, baseline `d92d6aae`). Unit W8-14e. Contract: `contracts/W8-14e.md`.
//!
//! The pure half of the owner-draw menu: colours by item state and sizes by DPI. The menu paints itself with the dark palette of the app
//! (`pr_app::overlay::palette`), so it does not depend on the undocumented uxtheme ordinals 133/135/136 (on Windows 11 build 26300 they give light text
//! on a white background). The GDI painting is `owner_draw` (W8-14g).

use pr_app::overlay::palette;
use pr_app::theme::{self, Theme, ThemeMetrics};
/// C# `OdsSelected` (`DRAWITEMSTRUCT.itemState`).
pub const ODS_SELECTED: u32 = 0x0001;
/// C# `OdsGrayed`.
pub const ODS_GRAYED: u32 = 0x0002;
/// C# `OdsDisabled`.
pub const ODS_DISABLED: u32 = 0x0004;
/// C# `OdsChecked`.
pub const ODS_CHECKED: u32 = 0x0008;

/// C# `Scale(px96, dpi)`: `max(1, round_ties_even(px96 * dpi / 96))`; `dpi == 0` counts as 96.
pub fn scale(px96: i32, dpi: u32) -> i32 {
    let scale = if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 };
    ((f64::from(px96) * scale).round_ties_even() as i32).max(1)
}

/// C# `ItemHeight(textHeight, dpi)`: `max(text_height + scale(10), scale(28))` (a touch-friendly floor).
pub fn item_height(text_height: i32, dpi: u32) -> i32 {
    (text_height + scale(10, dpi)).max(scale(28, dpi))
}

/// C# `SeparatorHeight(dpi)`: `scale(9)`.
pub fn separator_height(dpi: u32) -> i32 {
    scale(9, dpi)
}

/// C# `ItemWidth(textWidth, shortcutWidth, dpi)`: `scale(32) + text + (shortcut > 0 ? scale(32) + shortcut : 0) + scale(32)`.
pub fn item_width(text_width: i32, shortcut_width: i32, dpi: u32) -> i32 {
    let shortcut = if shortcut_width > 0 {
        scale(32, dpi) + shortcut_width
    } else {
        0
    };
    scale(32, dpi) + text_width + shortcut + scale(32, dpi)
}

/// C# `LeftGutter(dpi)`: `scale(32)` (room for the check mark).
pub fn left_gutter(dpi: u32) -> i32 {
    scale(32, dpi)
}

/// C# `RightPad(dpi)`: `scale(16)`.
pub fn right_pad(dpi: u32) -> i32 {
    scale(16, dpi)
}

/// C# `ColorRef(paletteKey)`: the `COLORREF` (`0x00BBGGRR`) of a `Dark.*` palette key; each channel is `round_ties_even(f32 channel * 255f)` clamped to 0..=255.
/// An unknown key gives `0` (the keys are constants; the C# `Get` threw).
pub fn color_ref(palette_key: &str) -> u32 {
    fn channel(v: f32) -> u32 {
        (f64::from(v * 255.0_f32).round_ties_even() as i32).clamp(0, 255) as u32
    }
    match palette::get(palette_key) {
        Some(c) => channel(c.r) | (channel(c.g) << 8) | (channel(c.b) << 16),
        None => 0,
    }
}

/// C# `Background` (`Dark.Panel`): also the menu's `hbrBack`, so borders and padding match.
pub fn background() -> u32 {
    color_ref("Dark.Panel")
}

/// C# `Separator` (`Dark.Border`).
pub fn separator() -> u32 {
    color_ref("Dark.Border")
}

/// C# `ItemBackground(state)`: `Dark.ButtonPressed` while `ODS_SELECTED`, else [`background`].
pub fn item_background(state: u32) -> u32 {
    if state & ODS_SELECTED != 0 {
        color_ref("Dark.ButtonPressed")
    } else {
        background()
    }
}

/// C# `ItemText(state)`: `Dark.TextFaint` while `ODS_GRAYED` or `ODS_DISABLED`, else `Dark.Text`.
pub fn item_text(state: u32) -> u32 {
    if state & (ODS_GRAYED | ODS_DISABLED) != 0 {
        color_ref("Dark.TextFaint")
    } else {
        color_ref("Dark.Text")
    }
}

// ---- Rust-only: the iOS look of the menu (rounded hover, thin separators, more room) ----------------------------------------------------------------------------
//
// `ClassicDark` keeps every function above and every draw call of `owner_draw` exactly as the port had them. In an iOS theme the menu paints the selected item
// as a rounded, accent-tinted shape inside the panel colour (the hover of an iOS menu), draws separators with a wider margin, and measures items with the
// theme's padding scale. The functions take the theme explicitly (`*_in`) so they are pure and testable; the callers pass `theme::active()`.

/// The theme the menu draws with now (the active one).
pub fn active_theme() -> Theme {
    theme::active()
}

/// Whether `theme` uses the iOS menu look.
pub const fn is_ios(theme: Theme) -> bool {
    !matches!(theme, Theme::ClassicDark)
}

/// [`color_ref`] for an explicit theme (an unknown key gives `0`).
pub fn color_ref_in(theme: Theme, palette_key: &str) -> u32 {
    fn channel(v: f32) -> u32 {
        (f64::from(v * 255.0_f32).round_ties_even() as i32).clamp(0, 255) as u32
    }
    match palette::get_in(theme, palette_key) {
        Some(c) => channel(c.r) | (channel(c.g) << 8) | (channel(c.b) << 16),
        None => 0,
    }
}

/// [`background`] for an explicit theme (`Dark.Panel`).
pub fn background_in(theme: Theme) -> u32 {
    color_ref_in(theme, "Dark.Panel")
}

/// The colour of the selected item's shape: classic `Dark.ButtonPressed` (the whole item rectangle), iOS the accent-tinted `Dark.Selection` (a rounded
/// shape inside the item rectangle, see [`hover_shape`]).
pub fn hover_fill_in(theme: Theme) -> u32 {
    if is_ios(theme) {
        color_ref_in(theme, "Dark.Selection")
    } else {
        color_ref_in(theme, "Dark.ButtonPressed")
    }
}

/// The text colour of an item in `theme` (as [`item_text`], for an explicit theme): faint when grayed or disabled, else `Dark.Text`.
pub fn item_text_in(theme: Theme, state: u32) -> u32 {
    if state & (ODS_GRAYED | ODS_DISABLED) != 0 {
        color_ref_in(theme, "Dark.TextFaint")
    } else {
        color_ref_in(theme, "Dark.Text")
    }
}

/// The rounded hover shape of a selected iOS item: the item rectangle inset by `4` dip sideways and `2` dip vertically, with the corner diameter of the theme's
/// `button_radius` at `dpi`, never more than the shorter side (`ThemeMetrics::clamp_radius`). `(left, top, right, bottom, diameter)`; never inverted.
pub fn hover_shape(item: (i32, i32, i32, i32), dpi: u32, theme: Theme) -> (i32, i32, i32, i32, i32) {
    let (left, top, right, bottom) = item;
    let dx = scale(4, dpi);
    let dy = scale(2, dpi);
    let l = left.saturating_add(dx);
    let t = top.saturating_add(dy);
    let r = right.saturating_sub(dx).max(l);
    let b = bottom.saturating_sub(dy).max(t);
    let metrics = theme::metrics::for_theme(theme);
    let dip_scale = if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 };
    let radius = ThemeMetrics::clamp_radius(
        metrics.button_radius * dip_scale,
        f64::from(r.saturating_sub(l)),
        f64::from(b.saturating_sub(t)),
    );
    (l, t, r, b, ((radius * 2.0).round_ties_even() as i32).max(0))
}

/// The sideways margin of a separator line: classic `8` dip, iOS `16` dip (the line starts under the text, like an iOS list).
pub fn separator_margin_in(theme: Theme, dpi: u32) -> i32 {
    scale(if is_ios(theme) { 16 } else { 8 }, dpi)
}

/// [`item_height`] for an explicit theme: classic unchanged; iOS pads the text height with the theme's padding scale and raises the floor the same way
/// (`28 dip * 1.25 = 35 dip`).
pub fn item_height_in(theme: Theme, text_height: i32, dpi: u32) -> i32 {
    if !is_ios(theme) {
        return item_height(text_height, dpi);
    }
    let metrics = theme::metrics::for_theme(theme);
    let padding = scale(metrics.pad(10.0).round_ties_even() as i32, dpi);
    let floor = scale(metrics.pad(28.0).round_ties_even() as i32, dpi);
    (text_height + padding).max(floor)
}

/// The colour of a separator line: classic `Dark.Border` (as [`separator`]), iOS the hairline `Dark.MenuSeparator` of the iOS tables.
pub fn separator_in(theme: Theme) -> u32 {
    if is_ios(theme) {
        color_ref_in(theme, "Dark.MenuSeparator")
    } else {
        color_ref_in(theme, "Dark.Border")
    }
}

/// `dip` scaled by the theme's padding scale (rounded to a whole dip), then to pixels at `dpi`. Classic: [`scale`] unchanged.
fn padded_scale(theme: Theme, dip: i32, dpi: u32) -> i32 {
    if !is_ios(theme) {
        return scale(dip, dpi);
    }
    let metrics = theme::metrics::for_theme(theme);
    scale(metrics.pad(f64::from(dip)).round_ties_even() as i32, dpi)
}

/// [`left_gutter`] for an explicit theme: classic `32` dip, iOS `32 * padding_scale` = `40` dip.
pub fn left_gutter_in(theme: Theme, dpi: u32) -> i32 {
    padded_scale(theme, 32, dpi)
}

/// [`right_pad`] for an explicit theme: classic `16` dip, iOS `20` dip.
pub fn right_pad_in(theme: Theme, dpi: u32) -> i32 {
    padded_scale(theme, 16, dpi)
}

/// The room the submenu chevron takes at the right of a shortcut: classic `16` dip, iOS `20` dip.
pub fn chevron_room_in(theme: Theme, dpi: u32) -> i32 {
    padded_scale(theme, 16, dpi)
}

/// [`item_width`] for an explicit theme (gutters and the shortcut gap use the theme's padding scale; classic unchanged).
pub fn item_width_in(theme: Theme, text_width: i32, shortcut_width: i32, dpi: u32) -> i32 {
    if !is_ios(theme) {
        return item_width(text_width, shortcut_width, dpi);
    }
    let shortcut = if shortcut_width > 0 {
        left_gutter_in(theme, dpi) + shortcut_width
    } else {
        0
    };
    left_gutter_in(theme, dpi) + text_width + shortcut + left_gutter_in(theme, dpi)
}

/// Horizontal centre of the check mark from the item's left edge: classic `14` dip, iOS `14 * padding_scale` (rounded) dip.
pub fn check_center_x_in(theme: Theme, dpi: u32) -> i32 {
    padded_scale(theme, 14, dpi)
}

/// Distance of the chevron tip from the item's right edge: classic `12` dip, iOS `15` dip.
pub fn chevron_tip_inset_in(theme: Theme, dpi: u32) -> i32 {
    padded_scale(theme, 12, dpi)
}

/// Half-height of the chevron: classic `4` dip, iOS `5` dip.
pub fn chevron_half_in(theme: Theme, dpi: u32) -> i32 {
    if is_ios(theme) { scale(5, dpi) } else { scale(4, dpi) }
}

/// Pen width of the check mark and the chevron in pixels: classic `scale(1)`, iOS about `1.5` dip (at least the classic width).
pub fn glyph_stroke_in(theme: Theme, dpi: u32) -> i32 {
    let classic = scale(1, dpi);
    if is_ios(theme) {
        let dip_scale = if dpi == 0 { 1.0 } else { f64::from(dpi) / 96.0 };
        ((1.5 * dip_scale).round_ties_even() as i32).max(classic)
    } else {
        classic
    }
}

#[cfg(test)]
mod ios_tests {
    use super::*;
    use crate::dialogs::native::painter::look::contrast_ratio;

    #[test]
    fn only_the_ios_themes_use_the_ios_menu_look() {
        assert!(!is_ios(Theme::ClassicDark));
        assert!(is_ios(Theme::IosLight) && is_ios(Theme::IosDark));
    }

    #[test]
    fn classic_helpers_equal_the_original_functions_for_the_classic_theme() {
        // The unit-test binary keeps the process default theme (ClassicDark): the `_in` twins must give the classic port's values.
        assert_eq!(active_theme(), Theme::ClassicDark);
        for key in ["Dark.Panel", "Dark.Border", "Dark.Text", "Dark.ButtonPressed"] {
            assert_eq!(color_ref_in(Theme::ClassicDark, key), color_ref(key), "{key}");
        }
        assert_eq!(background_in(Theme::ClassicDark), background());
        assert_eq!(hover_fill_in(Theme::ClassicDark), item_background(ODS_SELECTED));
        for dpi in [96, 120, 144, 192] {
            assert_eq!(item_height_in(Theme::ClassicDark, 17, dpi), item_height(17, dpi));
            assert_eq!(separator_margin_in(Theme::ClassicDark, dpi), scale(8, dpi));
        }
        for state in [0, ODS_GRAYED, ODS_DISABLED, ODS_SELECTED] {
            assert_eq!(item_text_in(Theme::ClassicDark, state), item_text(state));
        }
    }

    #[test]
    fn ios_menu_colours_come_from_the_ios_tables() {
        assert_eq!(background_in(Theme::IosLight), 0x00F7_F2F2); // #F2F2F7 as a COLORREF
        assert_eq!(background_in(Theme::IosDark), 0x001E_1C1C); // #1C1C1E
        assert_eq!(
            hover_fill_in(Theme::IosLight),
            color_ref_in(Theme::IosLight, "Dark.Selection")
        );
        assert_eq!(
            hover_fill_in(Theme::IosDark),
            color_ref_in(Theme::IosDark, "Dark.Selection")
        );
        assert_ne!(
            item_text_in(Theme::IosLight, 0),
            item_text_in(Theme::IosLight, ODS_DISABLED)
        );
        assert_eq!(color_ref_in(Theme::IosLight, "Dark.Nope"), 0);
    }

    #[test]
    fn menu_text_is_readable_on_the_panel_and_on_the_hover_shape_in_every_theme() {
        for theme in Theme::ALL {
            let panel = background_in(theme);
            let hover = hover_fill_in(theme);
            let text = item_text_in(theme, 0);
            assert!(contrast_ratio(text, panel) >= 4.5, "{theme:?} text on panel");
            assert!(contrast_ratio(text, hover) >= 3.0, "{theme:?} text on hover");
            // A grayed item stays visible against the panel (it is deliberately dimmer than the text).
            assert!(
                contrast_ratio(item_text_in(theme, ODS_GRAYED), panel) >= 1.8,
                "{theme:?} grayed"
            );
        }
    }

    #[test]
    fn hover_shape_is_inset_rounded_and_never_inverted() {
        // 96 dpi: 4 px sideways, 2 px vertically, button_radius 10 dip (below half of the 28 px height): diameter 20.
        assert_eq!(hover_shape((0, 0, 200, 32), 96, Theme::IosLight), (4, 2, 196, 30, 20));
        // A 14 px high item is limited to a capsule: diameter = height.
        assert_eq!(hover_shape((0, 0, 200, 20), 96, Theme::IosLight).4, 16);
        // 192 dpi: everything doubles (radius 20 px, diameter 40).
        let (l, t, r, b, d) = hover_shape((0, 0, 400, 56), 192, Theme::IosDark);
        assert_eq!((l, t, r, b), (8, 4, 392, 52));
        assert_eq!(d, 40);
        // A tiny item cannot invert.
        let (l, t, r, b, d) = hover_shape((0, 0, 3, 3), 96, Theme::IosLight);
        assert!(r >= l && b >= t && d >= 0);
        // dpi 0 counts as 96.
        assert_eq!(
            hover_shape((0, 0, 200, 32), 0, Theme::IosLight),
            hover_shape((0, 0, 200, 32), 96, Theme::IosLight)
        );
    }

    #[test]
    fn ios_items_are_taller_and_separators_have_a_wider_margin() {
        // 28 dip * 1.25 = 35 px floor at 96 dpi; a taller text height wins by its own padding (12.5 -> 12 with round-to-even).
        assert_eq!(item_height_in(Theme::IosLight, 10, 96), 35);
        assert_eq!(item_height_in(Theme::IosLight, 40, 96), 40 + 12);
        assert!(item_height_in(Theme::IosDark, 17, 96) > item_height(17, 96));
        assert_eq!(separator_margin_in(Theme::IosLight, 96), 16);
        assert_eq!(separator_margin_in(Theme::IosDark, 192), 32);
    }

    #[test]
    fn classic_menu_geometry_helpers_equal_the_original_functions() {
        for dpi in [0, 96, 120, 144, 192] {
            let c = Theme::ClassicDark;
            assert_eq!(left_gutter_in(c, dpi), left_gutter(dpi));
            assert_eq!(right_pad_in(c, dpi), right_pad(dpi));
            assert_eq!(chevron_room_in(c, dpi), scale(16, dpi));
            assert_eq!(item_width_in(c, 100, 40, dpi), item_width(100, 40, dpi));
            assert_eq!(item_width_in(c, 100, 0, dpi), item_width(100, 0, dpi));
            assert_eq!(check_center_x_in(c, dpi), scale(14, dpi));
            assert_eq!(chevron_tip_inset_in(c, dpi), scale(12, dpi));
            assert_eq!(chevron_half_in(c, dpi), scale(4, dpi));
            assert_eq!(glyph_stroke_in(c, dpi), scale(1, dpi));
        }
        assert_eq!(separator_in(Theme::ClassicDark), separator());
    }

    #[test]
    fn ios_menu_geometry_is_roomier_and_the_separator_comes_from_the_ios_tables() {
        for theme in [Theme::IosLight, Theme::IosDark] {
            assert_eq!(left_gutter_in(theme, 96), 40);
            assert_eq!(right_pad_in(theme, 96), 20);
            assert_eq!(left_gutter_in(theme, 192), 80);
            assert_eq!(item_width_in(theme, 100, 0, 96), 40 + 100 + 40);
            assert_eq!(item_width_in(theme, 100, 30, 96), 40 + 100 + 40 + 30 + 40);
            assert!(chevron_half_in(theme, 96) > chevron_half_in(Theme::ClassicDark, 96));
            assert!(chevron_tip_inset_in(theme, 96) > chevron_tip_inset_in(Theme::ClassicDark, 96));
            assert!(check_center_x_in(theme, 96) > check_center_x_in(Theme::ClassicDark, 96));
            assert_eq!(glyph_stroke_in(theme, 96), 2);
            assert_eq!(glyph_stroke_in(theme, 192), 3);
            assert_eq!(separator_in(theme), color_ref_in(theme, "Dark.MenuSeparator"));
            assert_ne!(separator_in(theme), 0);
        }
        assert_ne!(separator_in(Theme::IosLight), separator());
    }
}
