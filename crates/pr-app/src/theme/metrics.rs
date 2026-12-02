//! Shape language per theme: radii, border strength, padding, shadow and motion. `ClassicDark` reproduces today's geometry exactly
//! (the overlay elements keep their own constants in that theme; these values are the ones those constants have today).
//! The per-element use of these values lives in `overlay::look`.

use super::Theme;

/// How animations ease.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionKind {
    /// Today's easing (`overlay::animator::ease`).
    Classic,
    /// Ease-out with a slight spring overshoot ([`ios_ease_out`]).
    Ios,
}

/// The shape language of one theme. All lengths are DIPs.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ThemeMetrics {
    /// Panels and cards (classic: the overlay panels' 4).
    pub corner_radius: f64,
    /// Buttons (classic: `OverlayButton` default 2).
    pub button_radius: f64,
    /// Pill shapes (toolbar, status, zoom indicator). Values at or above half the element height mean a full pill: the
    /// drawing code clamps the radius to half the shorter side. Classic: 4 (no pill).
    pub pill_radius: f64,
    /// Alpha multiplier of borders and separators (1.0 = as today).
    pub border_alpha: f32,
    /// Multiplier of panel/button padding (1.0 = as today).
    pub padding_scale: f64,
    /// Alpha of the soft shadow under floating panels (0.0 = none, as today).
    pub shadow_alpha: f32,
    /// Vertical offset of the soft shadow under a floating panel, DIP (classic: 0, no shadow).
    pub shadow_offset_y: f64,
    /// A panel taller than this (DIP) is not drawn as a capsule but keeps the card radius (classic: 48, unused: no pill).
    pub pill_max_height: f64,
    /// Alpha of the accent hover tint of a button (classic: 0.16, unused: the classic fills are palette colours).
    pub hover_tint_alpha: f32,
    /// Alpha of the accent pressed tint of a button (classic: 0.32, unused).
    pub pressed_tint_alpha: f32,
    /// Alpha of the accent checked (toggle on) tint of a button (classic: 0.22, unused).
    pub checked_tint_alpha: f32,
    /// Thickness of the outer stroke of the keyboard focus ring, DIP (classic: 2).
    pub focus_ring_outer: f64,
    /// Thickness of the inner contrast line of the keyboard focus ring, DIP (classic: 1).
    pub focus_ring_inner: f64,
    /// Multiplier of panel edge margins, button gaps and the Tools button size (1.0 = as today).
    pub margin_scale: f64,
    /// Easing family.
    pub motion: MotionKind,
    /// Font family names in order of preference.
    pub font_stack: &'static [&'static str],
}

/// The system font stack of the iOS themes.
pub const IOS_FONT_STACK: &[&str] = &["Segoe UI Variable Text", "Segoe UI"];

/// The metrics of `theme`.
pub const fn for_theme(theme: Theme) -> ThemeMetrics {
    match theme {
        Theme::ClassicDark => ThemeMetrics {
            corner_radius: 4.0,
            button_radius: 2.0,
            pill_radius: 4.0,
            border_alpha: 1.0,
            padding_scale: 1.0,
            shadow_alpha: 0.0,
            shadow_offset_y: 0.0,
            pill_max_height: 48.0,
            hover_tint_alpha: 0.16,
            pressed_tint_alpha: 0.32,
            checked_tint_alpha: 0.22,
            focus_ring_outer: 2.0,
            focus_ring_inner: 1.0,
            margin_scale: 1.0,
            motion: MotionKind::Classic,
            font_stack: &["Segoe UI"],
        },
        Theme::IosLight => ThemeMetrics {
            corner_radius: 12.0,
            button_radius: 10.0,
            pill_radius: 999.0,
            border_alpha: 0.5,
            padding_scale: 1.25,
            shadow_alpha: 0.18,
            shadow_offset_y: 2.0,
            pill_max_height: 52.0,
            hover_tint_alpha: 0.12,
            pressed_tint_alpha: 0.24,
            checked_tint_alpha: 0.16,
            focus_ring_outer: 3.0,
            focus_ring_inner: 1.0,
            margin_scale: 1.25,
            motion: MotionKind::Ios,
            font_stack: IOS_FONT_STACK,
        },
        Theme::IosDark => ThemeMetrics {
            corner_radius: 12.0,
            button_radius: 10.0,
            pill_radius: 999.0,
            border_alpha: 0.5,
            padding_scale: 1.25,
            shadow_alpha: 0.45,
            shadow_offset_y: 3.0,
            pill_max_height: 52.0,
            hover_tint_alpha: 0.20,
            pressed_tint_alpha: 0.36,
            checked_tint_alpha: 0.28,
            focus_ring_outer: 3.0,
            focus_ring_inner: 1.0,
            margin_scale: 1.25,
            motion: MotionKind::Ios,
            font_stack: IOS_FONT_STACK,
        },
    }
}

impl ThemeMetrics {
    /// The radius to draw for an element of `width` x `height` with the wanted `radius`: never more than half the shorter side
    /// (so a pill radius gives a full capsule) and never negative.
    pub fn clamp_radius(radius: f64, width: f64, height: f64) -> f64 {
        let limit = (width.min(height) / 2.0).max(0.0);
        radius.clamp(0.0, limit)
    }

    /// `value` scaled by [`Self::padding_scale`].
    pub fn pad(&self, value: f64) -> f64 {
        value * self.padding_scale
    }

    /// `value` scaled by [`Self::margin_scale`].
    pub fn margin(&self, value: f64) -> f64 {
        value * self.margin_scale
    }

    /// Eases `t` (0..1) as this theme's motion kind says. `Classic` is the identity here: the caller keeps using its own
    /// `overlay::animator::ease` with its `Easing` in that theme.
    pub fn ease(&self, t: f64) -> f64 {
        match self.motion {
            MotionKind::Classic => t.clamp(0.0, 1.0),
            MotionKind::Ios => ios_ease_out(t),
        }
    }
}

/// Ease-out back with a small overshoot (about 2%): fast start, soft landing, like a critically damped spring.
/// `t` is clamped to 0..1; the result is 0 at 0 and exactly 1 at 1.
pub fn ios_ease_out(t: f64) -> f64 {
    if !t.is_finite() {
        return 1.0;
    }
    let t = t.clamp(0.0, 1.0);
    // Overshoot strength (easeOutBack default is 1.70158; 0.7 stays near 2%).
    const C1: f64 = 0.7;
    const C3: f64 = C1 + 1.0;
    let u = t - 1.0;
    1.0 + C3 * u * u * u + C1 * u * u
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_metrics_reproduce_todays_geometry() {
        let m = for_theme(Theme::ClassicDark);
        assert_eq!((m.corner_radius, m.button_radius, m.pill_radius), (4.0, 2.0, 4.0));
        assert_eq!((m.border_alpha, m.padding_scale, m.shadow_alpha), (1.0, 1.0, 0.0));
        assert_eq!((m.motion, m.font_stack), (MotionKind::Classic, &["Segoe UI"][..]));
        assert_eq!(m.pad(8.0), 8.0);
        assert_eq!((m.shadow_offset_y, m.pill_max_height, m.margin_scale), (0.0, 48.0, 1.0));
        assert_eq!(
            (m.hover_tint_alpha, m.pressed_tint_alpha, m.checked_tint_alpha),
            (0.16, 0.32, 0.22)
        );
        assert_eq!((m.focus_ring_outer, m.focus_ring_inner), (2.0, 1.0));
    }

    #[test]
    fn ios_metrics_are_rounder_and_softer_than_classic() {
        for theme in [Theme::IosLight, Theme::IosDark] {
            let m = for_theme(theme);
            let c = for_theme(Theme::ClassicDark);
            assert!(m.corner_radius >= 8.0 && m.corner_radius <= 14.0);
            assert!(m.button_radius > c.button_radius);
            assert!(m.pill_radius > m.corner_radius);
            assert!(m.border_alpha < 1.0 && m.padding_scale > 1.0 && m.shadow_alpha > 0.0);
            assert!(m.margin_scale > 1.0 && m.shadow_offset_y > 0.0 && m.pill_max_height > c.pill_max_height);
            assert!(m.focus_ring_outer > c.focus_ring_outer);
            assert!(m.hover_tint_alpha < m.checked_tint_alpha && m.checked_tint_alpha < m.pressed_tint_alpha);
            assert_eq!(m.motion, MotionKind::Ios);
            assert_eq!(m.font_stack, ["Segoe UI Variable Text", "Segoe UI"]);
        }
    }

    #[test]
    fn tint_alphas_are_stronger_on_the_dark_theme_and_margin_scales() {
        let light = for_theme(Theme::IosLight);
        let dark = for_theme(Theme::IosDark);
        assert!(dark.hover_tint_alpha > light.hover_tint_alpha);
        assert!(dark.pressed_tint_alpha > light.pressed_tint_alpha);
        assert!(dark.checked_tint_alpha > light.checked_tint_alpha);
        assert_eq!(for_theme(Theme::ClassicDark).margin(8.0), 8.0);
        assert_eq!(light.margin(8.0), 10.0);
    }

    #[test]
    fn clamp_radius_makes_a_capsule_from_a_pill_radius() {
        assert_eq!(ThemeMetrics::clamp_radius(999.0, 200.0, 30.0), 15.0);
        assert_eq!(ThemeMetrics::clamp_radius(12.0, 200.0, 100.0), 12.0);
        assert_eq!(ThemeMetrics::clamp_radius(-3.0, 10.0, 10.0), 0.0);
        assert_eq!(ThemeMetrics::clamp_radius(5.0, 0.0, 10.0), 0.0);
    }

    #[test]
    fn ios_ease_out_hits_both_ends_overshoots_a_little_and_is_monotone_early() {
        assert_eq!(ios_ease_out(0.0), 0.0);
        assert!((ios_ease_out(1.0) - 1.0).abs() < 1e-12);
        assert_eq!(ios_ease_out(-5.0), 0.0);
        assert!((ios_ease_out(5.0) - 1.0).abs() < 1e-12);
        assert_eq!(ios_ease_out(f64::NAN), 1.0);
        let max = (0..=100)
            .map(|i| ios_ease_out(f64::from(i) / 100.0))
            .fold(0.0, f64::max);
        assert!(max > 1.0 && max < 1.05, "overshoot {max}");
        let mut last = 0.0;
        for i in 0..=40 {
            let v = ios_ease_out(f64::from(i) / 100.0);
            assert!(v >= last, "rising until the overshoot");
            last = v;
        }
        // Faster than linear at the start (ease-out).
        assert!(ios_ease_out(0.2) > 0.2);
    }

    #[test]
    fn ease_uses_the_motion_kind() {
        assert_eq!(for_theme(Theme::ClassicDark).ease(0.3), 0.3);
        assert_eq!(for_theme(Theme::IosDark).ease(0.3), ios_ease_out(0.3));
    }
}
