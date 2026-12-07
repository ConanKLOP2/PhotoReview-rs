//! Rust-only (no C# counterpart): the theme-dependent look of the overlay elements ("LOOK A", the modern iOS-style chrome).
//!
//! Every function takes the [`Theme`] explicitly (the elements pass `theme::active()`), so the rules are pure and testable for each
//! theme. The rule that holds everywhere: for [`Theme::ClassicDark`] the result is exactly today's value (radius, padding, colour,
//! draw ops), so every golden and test of the C# port stays bit-identical.
//!
//! The iOS themes use rounded pill panels and buttons (radius from [`ThemeMetrics`]), translucent material fills (the palette's
//! `Dark.Overlay`), a soft two-line shadow instead of a heavy border, accent-tinted hover, pressed and checked states, and padding
//! scaled by `padding_scale`; tint alphas, shadow offset, pill height limit, focus-ring thickness and margin scale are `ThemeMetrics` fields.
//! `DrawContext` has no rounded stroke, so a border is not drawn on rounded shapes (the buttons of the iOS
//! themes have `border_thickness = 0`; the keyboard focus ring is inset so that it stays inside the rounded corners).

use crate::input::primitives::RectD;
use crate::overlay::element::OverlayThickness;
use crate::overlay::palette;
use crate::theme::{Theme, metrics::ThemeMetrics};
use crate::viewport::render_geometry::ColorF;

/// The palette key of the iOS shadow colour (iOS tables only; `ClassicDark` has no shadow).
const SHADOW_KEY: &str = "Dark.Shadow";

/// The shape a panel takes in the iOS themes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanelShape {
    /// Toolbar, status, zoom indicator, capture badge: a capsule (the classic radius stays in `ClassicDark`).
    Pill,
    /// Folder info, centre message: a rounded card with the metrics' corner radius.
    Card,
}

/// The font of the toolbar's icon glyphs (open folder, settings). `ClassicDark`: `Segoe UI` as C#, which falls back to the colour emoji font. iOS:
/// the Windows icon font `Segoe MDL2 Assets` (Windows 10 and 11) with its own code points (`toolbar::IOS_OPEN_FOLDER_GLYPH`,
/// `toolbar::IOS_SETTINGS_GLYPH`); the glyphs are monochrome, so they take the button's text colour (P-494).
pub const fn icon_font_family(theme: Theme) -> &'static str {
    if is_classic(theme) {
        "Segoe UI"
    } else {
        "Segoe MDL2 Assets"
    }
}

/// `(font size, vertical padding)` in DIP of the toolbar's settings button. `ClassicDark`: 12 and 4 as C# (the colour emoji is large at that size). iOS: the
/// icon of [`icon_font_family`] takes the size and box of the open-folder button, 16 and 2 (16 DIP is the usual Windows toolbar icon, P-494).
pub const fn settings_icon_metrics(theme: Theme) -> (f64, f64) {
    if is_classic(theme) { (12.0, 4.0) } else { (16.0, 2.0) }
}

/// Whether `theme` is the original look (no restyling at all).
pub const fn is_classic(theme: Theme) -> bool {
    matches!(theme, Theme::ClassicDark)
}

fn metrics_of(theme: Theme) -> ThemeMetrics {
    crate::theme::metrics::for_theme(theme)
}

/// The `corner_radius` to store in a panel at construction: `classic` in `ClassicDark`, else the metrics' pill or card radius.
/// A pill radius is only a request: [`effective_radius`] clamps it when the panel is drawn.
pub fn panel_radius(theme: Theme, shape: PanelShape, classic: f64) -> f64 {
    if is_classic(theme) {
        return classic;
    }
    let m = metrics_of(theme);
    match shape {
        PanelShape::Pill => m.pill_radius,
        PanelShape::Card => m.corner_radius,
    }
}

/// The `corner_radius` of a button at construction: `classic` in `ClassicDark`, else the metrics' button radius.
pub fn button_radius(theme: Theme, classic: f64) -> f64 {
    if is_classic(theme) {
        classic
    } else {
        metrics_of(theme).button_radius
    }
}

/// `padding` scaled by the theme's `padding_scale` (unchanged in `ClassicDark`).
pub fn scale_padding(theme: Theme, padding: OverlayThickness) -> OverlayThickness {
    if is_classic(theme) {
        return padding;
    }
    let m = metrics_of(theme);
    OverlayThickness::new(
        m.pad(padding.left),
        m.pad(padding.top),
        m.pad(padding.right),
        m.pad(padding.bottom),
    )
}

/// The radius to draw a `width` x `height` shape with, when it was asked for `radius`. `ClassicDark`: `radius` untouched (today's
/// code path). iOS: a pill request gives a capsule up to the metrics' `pill_max_height` and the card radius above it; every radius is
/// clamped to half the shorter side.
pub fn effective_radius(theme: Theme, radius: f64, width: f64, height: f64) -> f64 {
    if is_classic(theme) {
        return radius;
    }
    let m = metrics_of(theme);
    let wanted = if radius >= m.pill_radius && height > m.pill_max_height {
        m.corner_radius
    } else {
        radius
    };
    ThemeMetrics::clamp_radius(wanted, width, height)
}

/// The soft shadow under a floating panel with `bounds` and the radius to draw it with: `None` in `ClassicDark` (no shadow today)
/// and when the metrics' `shadow_alpha` is 0. The colour is the theme's `Dark.Shadow` (black when the key is missing), alpha
/// `shadow_alpha * 0.6`, shifted down by the metrics' `shadow_offset_y`.
pub fn shadow(theme: Theme, bounds: RectD, radius: f64) -> Option<(RectD, f64, ColorF)> {
    if is_classic(theme) {
        return None;
    }
    let m = metrics_of(theme);
    if m.shadow_alpha <= 0.0 {
        return None;
    }
    let rect = RectD {
        x: bounds.x,
        y: bounds.y + m.shadow_offset_y,
        width: bounds.width,
        height: bounds.height,
    };
    let base = palette::get_in(theme, SHADOW_KEY).unwrap_or(ColorF {
        r: 0.0,
        g: 0.0,
        b: 0.0,
        a: 1.0,
    });
    Some((
        rect,
        radius,
        ColorF {
            a: m.shadow_alpha * 0.6,
            ..base
        },
    ))
}

/// A fully transparent colour (the resting fill of an iOS toolbar button: the pill shows through).
pub const TRANSPARENT: ColorF = ColorF {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.0,
};

/// `Dark.Accent` of `theme` with alpha `alpha`.
fn accent_tint(theme: Theme, alpha: f32) -> ColorF {
    let accent = palette::get_in(theme, "Dark.Accent").unwrap_or_else(palette::text_bright);
    ColorF { a: alpha, ..accent }
}

/// The hover tint alpha of a button in `theme` (the metrics' `hover_tint_alpha`).
pub fn hover_tint_alpha(theme: Theme) -> f32 {
    metrics_of(theme).hover_tint_alpha
}

/// The pressed tint alpha of a button in `theme` (the metrics' `pressed_tint_alpha`).
pub fn pressed_tint_alpha(theme: Theme) -> f32 {
    metrics_of(theme).pressed_tint_alpha
}

/// The checked tint alpha of a button in `theme` (the metrics' `checked_tint_alpha`).
pub fn checked_tint_alpha(theme: Theme) -> f32 {
    metrics_of(theme).checked_tint_alpha
}

/// A panel taller than this (DIP) is not drawn as a capsule in `theme` (a multi-line status panel keeps the card radius).
pub fn pill_max_height(theme: Theme) -> f64 {
    metrics_of(theme).pill_max_height
}

/// The fill of a button in an iOS theme: `base` at rest and when disabled, an accent tint when hot, pressed or checked (pressed
/// wins over checked, checked over hot). Not used in `ClassicDark` (the button keeps its own rule).
pub fn ios_button_fill(
    theme: Theme,
    is_enabled: bool,
    is_pressed: bool,
    is_checked: bool,
    is_hot: bool,
    base: ColorF,
) -> ColorF {
    if !is_enabled {
        base
    } else if is_pressed {
        accent_tint(theme, pressed_tint_alpha(theme))
    } else if is_checked {
        accent_tint(theme, checked_tint_alpha(theme))
    } else if is_hot {
        accent_tint(theme, hover_tint_alpha(theme))
    } else {
        base
    }
}

/// The resting background of a toolbar-like button: `classic` (the `Dark.Input` of the C# code) in `ClassicDark`, transparent in iOS.
pub fn resting_button_background(theme: Theme, classic: ColorF) -> ColorF {
    if is_classic(theme) { classic } else { TRANSPARENT }
}

/// The border thickness of a toolbar-like button: `classic` in `ClassicDark`, 0 in iOS (fills and tints instead of a heavy border).
pub fn button_border_thickness(theme: Theme, classic: f64) -> f64 {
    if is_classic(theme) { classic } else { 0.0 }
}

/// `color` with its alpha multiplied by the theme's `border_alpha` (identity in `ClassicDark`): the border of a button in an iOS theme is a
/// hairline, not the heavy classic stroke.
pub fn border_color(theme: Theme, color: ColorF) -> ColorF {
    if is_classic(theme) {
        return color;
    }
    ColorF {
        a: color.a * metrics_of(theme).border_alpha,
        ..color
    }
}

/// `(outer, inner)` thickness of the keyboard focus ring: `(2, 1)` in `ClassicDark`, the metrics' values in iOS.
pub fn focus_ring_thickness(theme: Theme) -> (f64, f64) {
    let m = metrics_of(theme);
    (m.focus_ring_outer, m.focus_ring_inner)
}

/// `margin` scaled by the theme's `margin_scale` (unchanged in `ClassicDark`): panel edge margins and button gaps.
pub fn scale_margin(theme: Theme, margin: OverlayThickness) -> OverlayThickness {
    if is_classic(theme) {
        return margin;
    }
    let m = metrics_of(theme);
    OverlayThickness::new(
        m.margin(margin.left),
        m.margin(margin.top),
        m.margin(margin.right),
        m.margin(margin.bottom),
    )
}

/// A length (DIP, e.g. the Tools button size) scaled by the theme's `margin_scale` (unchanged in `ClassicDark`).
pub fn scale_length(theme: Theme, value: f64) -> f64 {
    if is_classic(theme) {
        value
    } else {
        metrics_of(theme).margin(value)
    }
}

/// Height of the toolbar panel: the Tools button (32, scaled) plus the panel's vertical padding (4 each side, scaled): 40 in `ClassicDark`.
pub fn toolbar_height(theme: Theme) -> f64 {
    scale_length(theme, 32.0) + 2.0 * scale_padding(theme, OverlayThickness::symmetric(0.0, 4.0)).top
}

/// The top margin of the capture-pair badge: just under the toolbar, `toolbar top margin + toolbar height - 4`; 44 in `ClassicDark`.
pub fn capture_badge_top(theme: Theme) -> f64 {
    scale_length(theme, 8.0) + toolbar_height(theme) - 4.0
}

/// The outer colour of the keyboard focus ring: the C# `Dark.AccentHover` in `ClassicDark`, the accent of the theme in iOS.
pub fn focus_ring_color(theme: Theme, classic: ColorF) -> ColorF {
    if is_classic(theme) {
        classic
    } else {
        palette::get_in(theme, "Dark.Accent").unwrap_or(classic)
    }
}

/// How far the focus ring is moved inside the bounds so that a square ring stays inside rounded corners of `radius`:
/// `radius * (1 - 1/sqrt 2)`, 0 in `ClassicDark` and for a square corner.
pub fn focus_ring_extra_inset(theme: Theme, radius: f64) -> f64 {
    if is_classic(theme) || radius <= 0.0 {
        0.0
    } else {
        radius * (1.0 - std::f64::consts::FRAC_1_SQRT_2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const IOS: [Theme; 2] = [Theme::IosLight, Theme::IosDark];

    #[test]
    fn classic_values_are_untouched() {
        let t = Theme::ClassicDark;
        assert_eq!(panel_radius(t, PanelShape::Pill, 4.0), 4.0);
        assert_eq!(panel_radius(t, PanelShape::Card, 6.0), 6.0);
        assert_eq!(button_radius(t, 0.0), 0.0);
        let p = OverlayThickness::symmetric(6.0, 4.0);
        assert_eq!(scale_padding(t, p), p);
        assert_eq!(effective_radius(t, 4.0, 3.0, 3.0), 4.0, "no clamp in classic");
        assert!(shadow(t, RectD::default(), 4.0).is_none());
        assert_eq!(button_border_thickness(t, 1.0), 1.0);
        assert_eq!(focus_ring_extra_inset(t, 10.0), 0.0);
        assert_eq!(focus_ring_thickness(t), (2.0, 1.0));
        assert_eq!(
            scale_margin(t, OverlayThickness::uniform(8.0)),
            OverlayThickness::uniform(8.0)
        );
        assert_eq!(scale_length(t, 34.0), 34.0);
        assert_eq!(toolbar_height(t), 40.0);
        assert_eq!(capture_badge_top(t), 44.0);
        assert_eq!(
            (hover_tint_alpha(t), pressed_tint_alpha(t), checked_tint_alpha(t)),
            (0.16, 0.32, 0.22)
        );
        assert_eq!(pill_max_height(t), 48.0);
        let c = palette::from_argb(0xFF4A_8BE5);
        assert_eq!(border_color(t, c), c);
        assert_eq!(focus_ring_color(t, c), c);
        assert_eq!(resting_button_background(t, c), c);
    }

    #[test]
    fn ios_panels_use_the_metrics_radii() {
        for t in IOS {
            let m = metrics_of(t);
            assert_eq!(panel_radius(t, PanelShape::Pill, 4.0), m.pill_radius);
            assert_eq!(panel_radius(t, PanelShape::Card, 6.0), m.corner_radius);
            assert_eq!(button_radius(t, 0.0), m.button_radius);
        }
    }

    #[test]
    fn ios_padding_is_scaled() {
        for t in IOS {
            let s = scale_padding(t, OverlayThickness::symmetric(8.0, 4.0));
            assert_eq!(s, OverlayThickness::symmetric(10.0, 5.0));
        }
    }

    #[test]
    fn a_pill_is_a_capsule_up_to_the_max_height_and_a_card_above_it() {
        for t in IOS {
            let m = metrics_of(t);
            assert_eq!(effective_radius(t, m.pill_radius, 300.0, 40.0), 20.0);
            assert_eq!(effective_radius(t, m.pill_radius, 300.0, 100.0), m.corner_radius);
            assert_eq!(effective_radius(t, m.corner_radius, 300.0, 100.0), m.corner_radius);
            assert_eq!(
                effective_radius(t, m.corner_radius, 300.0, 10.0),
                5.0,
                "clamped to half the height"
            );
            assert_eq!(effective_radius(t, m.pill_radius, 0.0, 0.0), 0.0);
        }
    }

    #[test]
    fn ios_shadow_is_black_offset_and_stronger_in_dark() {
        let b = RectD {
            x: 10.0,
            y: 20.0,
            width: 100.0,
            height: 30.0,
        };
        let light = shadow(Theme::IosLight, b, 15.0).expect("light shadow");
        let dark = shadow(Theme::IosDark, b, 15.0).expect("dark shadow");
        assert_eq!(light.0.y, 22.0);
        assert_eq!(
            (light.0.x, light.0.width, light.0.height, light.1),
            (10.0, 100.0, 30.0, 15.0)
        );
        assert_eq!(light.0.y, 20.0 + metrics_of(Theme::IosLight).shadow_offset_y);
        assert_eq!(dark.0.y, 20.0 + metrics_of(Theme::IosDark).shadow_offset_y);
        let key = |t| palette::get_in(t, SHADOW_KEY).expect("shadow key");
        assert_eq!(
            (light.2.r, light.2.g, light.2.b),
            (key(Theme::IosLight).r, key(Theme::IosLight).g, key(Theme::IosLight).b)
        );
        assert_eq!((dark.2.r, dark.2.g, dark.2.b), (0.0, 0.0, 0.0));
        assert!(dark.2.a > light.2.a && light.2.a > 0.0);
    }

    #[test]
    fn ios_border_alpha_focus_ring_and_margins_follow_the_metrics() {
        for t in IOS {
            let m = metrics_of(t);
            let c = palette::from_argb(0xFF11_2233);
            assert_eq!(border_color(t, c).a, m.border_alpha);
            assert_eq!(
                (border_color(t, c).r, border_color(t, c).g, border_color(t, c).b),
                (c.r, c.g, c.b)
            );
            assert_eq!(focus_ring_thickness(t), (m.focus_ring_outer, m.focus_ring_inner));
            assert!(focus_ring_thickness(t).0 > 2.0);
            assert_eq!(
                scale_margin(t, OverlayThickness::uniform(8.0)),
                OverlayThickness::uniform(10.0)
            );
            assert_eq!(scale_length(t, 32.0), 40.0);
            assert_eq!(toolbar_height(t), 50.0);
            assert!(
                toolbar_height(t) <= pill_max_height(t),
                "the scaled toolbar stays a capsule"
            );
            assert_eq!(capture_badge_top(t), 10.0 + 50.0 - 4.0);
        }
        assert!(hover_tint_alpha(Theme::IosDark) > hover_tint_alpha(Theme::IosLight));
    }

    #[test]
    fn ios_button_fill_tints_with_the_accent_by_state() {
        for t in IOS {
            let accent = palette::get_in(t, "Dark.Accent").expect("accent");
            let base = TRANSPARENT;
            let fill = |en, pr, ch, hot| ios_button_fill(t, en, pr, ch, hot, base);
            assert_eq!(fill(true, false, false, false), base);
            assert_eq!(
                fill(true, false, false, true),
                ColorF {
                    a: hover_tint_alpha(t),
                    ..accent
                }
            );
            assert_eq!(
                fill(true, false, true, true),
                ColorF {
                    a: checked_tint_alpha(t),
                    ..accent
                }
            );
            assert_eq!(
                fill(true, true, true, true),
                ColorF {
                    a: pressed_tint_alpha(t),
                    ..accent
                }
            );
            assert_eq!(fill(false, true, true, true), base, "disabled never tints");
        }
    }

    #[test]
    fn ios_buttons_have_no_border_and_a_ring_inside_the_corners() {
        for t in IOS {
            assert_eq!(button_border_thickness(t, 1.0), 0.0);
            let inset = focus_ring_extra_inset(t, 10.0);
            assert!((inset - 2.928_932).abs() < 1e-5, "{inset}");
            assert_eq!(focus_ring_extra_inset(t, 0.0), 0.0);
            assert_eq!(
                resting_button_background(t, palette::from_argb(0xFF11_1111)),
                TRANSPARENT
            );
            assert_eq!(
                focus_ring_color(t, TRANSPARENT),
                palette::get_in(t, "Dark.Accent").expect("accent")
            );
        }
    }
}
