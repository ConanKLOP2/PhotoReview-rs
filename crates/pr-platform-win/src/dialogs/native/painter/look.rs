//! Rust-only (no C# counterpart): the "modern iOS-style" look of the hand-painted dialog controls.
//!
//! The classic painter (`controls`, `widgets`, `frame`) is the port of `NativeDialogChromePainter.cs` and stays byte for byte what it was in
//! `Theme::ClassicDark`. When the active theme is an iOS one (`Look::is_ios`) each drawing function takes a branch built from this module instead:
//!
//! * every pure builder here turns the state of a control into plain data (rectangles, `COLORREF`s, corner diameters), so the look is tested
//!   without a window;
//! * the shapes are rounded rectangles whose radius comes from `pr_app::theme::metrics` (`button_radius`, `corner_radius`, `pill_radius`,
//!   clamped to half the shorter side, so the pill radius gives a capsule), scaled by the DPI;
//! * the colours come from the themed palette (`palette::get_in`); the one colour that is not a palette role is the white of text and marks on the
//!   accent colour (`Look::on_accent`), which keeps a check mark readable on `systemBlue` in the light theme;
//! * a Windows high-contrast theme always draws the classic way (`Look::active`), with the system colours, as before.
//!
//! GDI has no anti-aliasing: `RoundRect` and `Ellipse` edges are hard (a known limit of the hand painter).

use pr_app::overlay::palette;
use pr_app::theme::{self, Theme, ThemeMetrics};

use super::controls::{PushButtonDraw, PushButtonInput, push_button_draw};
use super::frame::GroupBoxLayout;
use super::geometry::{ChromePaintKind, MISSING_COLOR, keys, scaled};
use super::widgets::{CheckLayout, ComboLayout, TrackbarLayout};
use crate::dialogs::native::chrome::DialogColors;
use crate::win32::comctl::gdi32::{create_pen, round_rect};
use crate::win32::dialog_chrome::{ellipse, polyline};
use crate::win32::dialog_native::gdi32::{create_solid_brush, delete_object, select_object};
use crate::win32::structs::{Hdc, Hgdi, Point, Rect};

/// The `COLORREF` of white: text and marks on the accent fill.
pub const WHITE: u32 = 0x00FF_FFFF;

/// The shape language and palette a drawing uses: one theme, decided once per paint.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Look {
    theme: Theme,
}

impl Look {
    /// The classic look (`Theme::ClassicDark`): the painter keeps its original drawing.
    pub const CLASSIC: Look = Look {
        theme: Theme::ClassicDark,
    };

    /// The look of `theme`.
    pub const fn for_theme(theme: Theme) -> Self {
        Self { theme }
    }

    /// The look in force now: the active theme, except while a Windows high-contrast theme is on (then the classic drawing with system colours).
    pub fn active() -> Self {
        if crate::win32::high_contrast::is_high_contrast() {
            return Self::CLASSIC;
        }
        Self::for_theme(theme::active())
    }

    /// The theme behind this look.
    pub const fn theme(&self) -> Theme {
        self.theme
    }

    /// `true` for the iOS themes (rounded shapes, grouped look); `false` for the classic drawing.
    pub const fn is_ios(&self) -> bool {
        !matches!(self.theme, Theme::ClassicDark)
    }

    /// The shape language of this look.
    pub const fn metrics(&self) -> ThemeMetrics {
        theme::metrics::for_theme(self.theme)
    }

    /// The `COLORREF` of a `Dark.*` key in this look's palette; `MISSING_COLOR` (magenta) for an unknown key, like `geometry::color`.
    pub fn color(&self, key: &str) -> u32 {
        palette::get_in(self.theme, key).map_or(MISSING_COLOR, |c| DialogColors::to_color_ref(c.r, c.g, c.b))
    }

    /// White: the text and mark colour on the accent fill (not a palette role: the palette's text is black in the light theme).
    pub const fn on_accent(&self) -> u32 {
        WHITE
    }
}

// ---- colour and geometry helpers (pure) -------------------------------------------------------------------------------------------------------------------------

/// Mixes two `COLORREF`s: `from` moved `t` (0..1) of the way to `to`, per channel, rounded to even. `t` outside 0..1 is clamped.
pub fn mix(from: u32, to: u32, t: f64) -> u32 {
    let t = if t.is_finite() { t.clamp(0.0, 1.0) } else { 0.0 };
    let channel = |shift: u32| {
        let a = f64::from((from >> shift) & 0xFF);
        let b = f64::from((to >> shift) & 0xFF);
        ((a + (b - a) * t).round_ties_even() as u32).min(255)
    };
    channel(0) | (channel(8) << 8) | (channel(16) << 16)
}

/// WCAG relative luminance of a `COLORREF` (`0x00BBGGRR`).
pub fn relative_luminance(colorref: u32) -> f64 {
    let lin = |shift: u32| {
        let c = f64::from((colorref >> shift) & 0xFF) / 255.0;
        if c <= 0.03928 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(0) + 0.7152 * lin(8) + 0.0722 * lin(16)
}

/// WCAG contrast ratio of two `COLORREF`s (1.0 .. 21.0).
pub fn contrast_ratio(a: u32, b: u32) -> f64 {
    let (la, lb) = (relative_luminance(a), relative_luminance(b));
    (la.max(lb) + 0.05) / (la.min(lb) + 0.05)
}

/// The corner diameter to hand to GDI `RoundRect` / `RoundedFill` for a `width` x `height` shape wanting `radius_dip`: the radius scaled by the DPI,
/// clamped to half the shorter side (`ThemeMetrics::clamp_radius`, a pill radius gives a capsule), doubled and rounded to even. Never negative.
pub fn round_diameter(radius_dip: f64, scale: f64, width: i32, height: i32) -> i32 {
    let radius = ThemeMetrics::clamp_radius(radius_dip * scale, f64::from(width.max(0)), f64::from(height.max(0)));
    // A saturating cast of a non-negative finite value; NaN counts as 0.
    ((radius * 2.0).round_ties_even() as i32).max(0)
}

/// `rect` moved inward by `dx` / `dy` on each side (an over-large inset gives an empty rectangle, never an inverted one).
pub fn inset_rect(rect: Rect, dx: i32, dy: i32) -> Rect {
    let left = rect.left.saturating_add(dx);
    let top = rect.top.saturating_add(dy);
    let right = rect.right.saturating_sub(dx).max(left);
    let bottom = rect.bottom.saturating_sub(dy).max(top);
    Rect {
        left,
        top,
        right,
        bottom,
    }
}

/// The largest square centred in `rect` (the circle of a trackbar thumb).
pub fn centered_square(rect: Rect) -> Rect {
    let width = rect.right.saturating_sub(rect.left).max(0);
    let height = rect.bottom.saturating_sub(rect.top).max(0);
    let side = width.min(height);
    let left = rect.left + (width - side) / 2;
    let top = rect.top + (height - side) / 2;
    Rect {
        left,
        top,
        right: left + side,
        bottom: top + side,
    }
}

fn is_empty(rect: Rect) -> bool {
    rect.right <= rect.left || rect.bottom <= rect.top
}

// ---- the shape primitive and its GDI executor -------------------------------------------------------------------------------------------------------------------

/// Which GDI shape a [`RoundedFill`] is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShapeKind {
    /// `RoundRect` with `diameter` as the corner ellipse size.
    RoundRect,
    /// `Ellipse` in the rectangle (`diameter` is ignored).
    Ellipse,
}

/// One filled shape with a 1 px outline (the outline colour equal to the fill gives a borderless shape).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RoundedFill {
    pub kind: ShapeKind,
    pub rect: Rect,
    pub diameter: i32,
    pub fill: u32,
    pub outline: u32,
}

impl RoundedFill {
    fn round(rect: Rect, diameter: i32, fill: u32, outline: u32) -> Self {
        Self {
            kind: ShapeKind::RoundRect,
            rect,
            diameter,
            fill,
            outline,
        }
    }
}

/// Deletes a GDI object when dropped; `0` is ignored.
struct Owned(Hgdi);

impl Drop for Owned {
    fn drop(&mut self) {
        if self.0 != 0 {
            delete_object(self.0);
        }
    }
}

/// Selects `old` back into `hdc` when dropped (`0` = nothing was selected).
struct Reselect {
    hdc: Hdc,
    old: Hgdi,
}

impl Drop for Reselect {
    fn drop(&mut self) {
        if self.old != 0 {
            select_object(self.hdc, self.old);
        }
    }
}

/// Paints `shape` on `hdc` (a 1 px pen of `outline`, a solid brush of `fill`, both restored and deleted on every path). An empty rectangle paints nothing.
pub fn paint_shape(hdc: Hdc, shape: &RoundedFill) {
    if is_empty(shape.rect) {
        return;
    }
    let pen = Owned(create_pen(0, 1, shape.outline));
    let brush = Owned(create_solid_brush(shape.fill));
    let _old_pen = Reselect {
        hdc,
        old: select_object(hdc, pen.0),
    };
    let _old_brush = Reselect {
        hdc,
        old: select_object(hdc, brush.0),
    };
    let r = shape.rect;
    match shape.kind {
        ShapeKind::RoundRect => {
            round_rect(hdc, r.left, r.top, r.right, r.bottom, shape.diameter, shape.diameter);
        }
        ShapeKind::Ellipse => {
            ellipse(hdc, r.left, r.top, r.right, r.bottom);
        }
    }
}

/// Strokes the polyline `points` with a pen of `width` and `color` (restored and deleted afterwards).
pub fn stroke_polyline(hdc: Hdc, width: i32, color: u32, points: &[Point]) {
    let pen = Owned(create_pen(0, width.max(1), color));
    let _old = Reselect {
        hdc,
        old: select_object(hdc, pen.0),
    };
    polyline(hdc, points);
}

// ---- push button ------------------------------------------------------------------------------------------------------------------------------------------------

/// What an iOS push button paints: a filled rounded shape (capsule for the default button), then the text; no focus rectangle (the accent outline is the
/// focus indicator).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IosButtonDraw {
    pub shape: RoundedFill,
    pub text_color: u32,
    pub text_rect: Rect,
    pub text_flags: u32,
}

/// The fill of a hot default button: the palette's `Dark.AccentHover` when white text keeps a contrast of at least 3 on it (the light theme's darker blue),
/// otherwise the accent mixed 10 % to black (the dark theme's `AccentHover` is a lighter blue that white text cannot be read on).
pub fn default_hover_fill(look: &Look) -> u32 {
    let hover = look.color(keys::ACCENT_HOVER);
    if contrast_ratio(look.on_accent(), hover) >= 3.0 {
        hover
    } else {
        mix(look.color(keys::ACCENT), 0x0000_0000, 0.1)
    }
}

/// The iOS push button. Default button: accent fill, white text, pill (`pill_radius`); hover `Dark.AccentHover`, pressed or latched the accent mixed 20 % to
/// black. Other buttons: tertiary fill (`Dark.Button` / `Hover` / `Pressed`), `Dark.TextStrong`, `button_radius`; a focused one gets an accent outline,
/// otherwise the outline is the fill (borderless). A disabled button is the plain tertiary fill with `Dark.TextMuted` text. Text rectangle and flags are the
/// classic ones (`push_button_draw`).
pub fn ios_push_button_draw(look: &Look, input: PushButtonInput, width: i32, height: i32, scale: f64) -> IosButtonDraw {
    let base: PushButtonDraw = push_button_draw(input, width, height, scale);
    let metrics = look.metrics();
    let accent = look.color(keys::ACCENT);
    let (fill, text_color) = if !input.enabled {
        (look.color(keys::BUTTON), look.color(keys::TEXT_MUTED))
    } else if input.is_default {
        let fill = if input.pressed || input.latched {
            mix(accent, 0x0000_0000, 0.2)
        } else if input.hot {
            default_hover_fill(look)
        } else {
            accent
        };
        (fill, look.on_accent())
    } else {
        let key = if input.pressed || input.latched {
            keys::BUTTON_PRESSED
        } else if input.hot {
            keys::BUTTON_HOVER
        } else {
            keys::BUTTON
        };
        (look.color(key), look.color(keys::TEXT_STRONG))
    };
    // A focused plain button gets an accent outline; the default button is accent filled already, so its focus ring is the contrasting text colour
    // (dark on the light theme, light on the dark one), shown unless Windows hides keyboard cues (`hide_focus`).
    let outline = if input.enabled && input.focused && !input.is_default {
        accent
    } else if input.enabled && input.focused && input.is_default && !input.hide_focus {
        look.color(keys::TEXT_STRONG)
    } else {
        fill
    };
    let radius = if input.is_default {
        metrics.pill_radius
    } else {
        metrics.button_radius
    };
    IosButtonDraw {
        shape: RoundedFill::round(
            Rect {
                left: 0,
                top: 0,
                right: width,
                bottom: height,
            },
            round_diameter(radius, scale, width, height),
            fill,
            outline,
        ),
        text_color,
        text_rect: base.text_rect,
        text_flags: base.text_flags,
    }
}

// ---- check box ------------------------------------------------------------------------------------------------------------------------------------------------------

/// The check mark of an iOS check box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IosMark {
    pub color: u32,
    pub width: i32,
    pub points: [Point; 3],
}

/// What an iOS check box paints: a rounded square (corner = 40 % of `button_radius`) and, when checked, the mark.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IosCheckDraw {
    pub shape: RoundedFill,
    pub mark: Option<IosMark>,
}

/// The iOS check box from the classic `layout` (same box, mark points and colour roles): the mark is white when the box is filled with the accent colour
/// (checked and enabled), otherwise the classic mark colour.
pub fn ios_check_box_draw(look: &Look, layout: &CheckLayout, scale: f64) -> IosCheckDraw {
    let rect = Rect {
        left: layout.box_left,
        top: layout.box_top,
        right: layout.box_left + layout.box_size,
        bottom: layout.box_top + layout.box_size,
    };
    let diameter = round_diameter(
        look.metrics().button_radius * 0.4,
        scale,
        layout.box_size,
        layout.box_size,
    );
    let on_accent_fill = layout.fill_key == keys::ACCENT;
    let mark = layout.mark.map(|(key, width, points)| IosMark {
        color: if on_accent_fill {
            look.on_accent()
        } else {
            look.color(key)
        },
        width,
        points,
    });
    IosCheckDraw {
        shape: RoundedFill::round(
            rect,
            diameter,
            look.color(layout.fill_key),
            look.color(layout.border_key),
        ),
        mark,
    }
}

// ---- combo box -------------------------------------------------------------------------------------------------------------------------------------------------------

/// The iOS closed combo box: an input-coloured rounded rectangle; the idle outline is the thin separator colour (`Dark.Border`), a focused or dropped one
/// the accent, a hot one the classic hot colour, a disabled one `Dark.Border`.
pub fn ios_combo_draw(look: &Look, layout: &ComboLayout, width: i32, height: i32, scale: f64) -> RoundedFill {
    let outline_key = if layout.border_key == keys::BORDER_STRONG {
        keys::BORDER
    } else {
        layout.border_key
    };
    RoundedFill::round(
        Rect {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        },
        round_diameter(look.metrics().button_radius, scale, width, height),
        look.color(keys::INPUT),
        look.color(outline_key),
    )
}

// ---- progress bar ---------------------------------------------------------------------------------------------------------------------------------------------------

/// What an iOS progress bar paints: a capsule track (tertiary fill, no outline) and an accent capsule for the done part.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IosProgressDraw {
    pub track: RoundedFill,
    pub bar: Option<RoundedFill>,
}

/// The iOS progress bar for a client of `width` x `height`; `inset` is the classic inset (0 when the border is painted by `WM_NCPAINT`, else 1) and `filled`
/// the width from `progress_fill_width` (`None` or non-positive = no bar). The bar is never rounder than it is wide.
pub fn ios_progress_draw(look: &Look, width: i32, height: i32, inset: i32, filled: Option<i32>) -> IosProgressDraw {
    let pill = look.metrics().pill_radius;
    let surface = look.color(keys::SURFACE);
    let track = RoundedFill::round(
        Rect {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        },
        round_diameter(pill, 1.0, width, height),
        surface,
        surface,
    );
    let bar = filled.filter(|w| *w > 0).map(|w| {
        let rect = Rect {
            left: inset,
            top: inset,
            right: inset.saturating_add(w),
            bottom: height - inset,
        };
        let accent = look.color(keys::ACCENT);
        let capsule = round_diameter(pill, 1.0, w, height - 2 * inset);
        RoundedFill::round(rect, capsule.min(w), accent, accent)
    });
    IosProgressDraw { track, bar }
}

// ---- trackbar -------------------------------------------------------------------------------------------------------------------------------------------------------

/// What an iOS trackbar paints, in painting order: capsule channel, accent capsule up to the thumb, the ticks, a white round thumb with a thin outline.
#[derive(Debug, Clone, PartialEq)]
pub struct IosTrackbarDraw {
    pub channel: RoundedFill,
    pub filled: RoundedFill,
    pub ticks: Vec<Rect>,
    pub tick_color: u32,
    pub thumb: RoundedFill,
}

/// The iOS trackbar from the classic `layout` (same channel, filled part, ticks and thumb rectangles; the thumb becomes the circle inscribed in its
/// rectangle). Disabled: faint filled part, thumb in the tertiary fill.
pub fn ios_trackbar_draw(look: &Look, layout: &TrackbarLayout) -> IosTrackbarDraw {
    let capsule = |keyed: &super::widgets::KeyedRect| {
        let rect = keyed.rect;
        let height = rect.bottom.saturating_sub(rect.top);
        let width = rect.right.saturating_sub(rect.left);
        let color = look.color(keyed.key);
        RoundedFill::round(
            rect,
            round_diameter(look.metrics().pill_radius, 1.0, width, height),
            color,
            color,
        )
    };
    let disabled = layout.thumb.key == keys::TEXT_FAINT;
    let thumb_fill = if disabled {
        look.color(keys::SURFACE)
    } else {
        look.on_accent()
    };
    IosTrackbarDraw {
        channel: capsule(&layout.channel),
        filled: capsule(&layout.filled),
        ticks: layout.ticks.clone(),
        tick_color: look.color(layout.tick_key),
        thumb: RoundedFill {
            kind: ShapeKind::Ellipse,
            rect: centered_square(layout.thumb.rect),
            diameter: 0,
            fill: thumb_fill,
            outline: look.color(if disabled { keys::BORDER } else { keys::BORDER_STRONG }),
        },
    }
}

// ---- group box and borders ----------------------------------------------------------------------------------------------------------------------------------

/// What an iOS group box paints: a rounded card outline in the separator colour (filled with the window colour: the children sit on the window colour, so the
/// card cannot be a different fill), and the caption in the secondary label colour over a window-coloured patch.
#[derive(Debug, Clone, PartialEq)]
pub struct IosGroupBoxDraw {
    pub card: RoundedFill,
    /// `(patch rectangle, patch colour, text rectangle, text flags, text colour)` of the caption; `None` for an empty caption.
    pub label: Option<IosGroupLabel>,
}

/// The caption of an iOS group box.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IosGroupLabel {
    pub patch: Rect,
    pub patch_color: u32,
    pub text_rect: Rect,
    pub text_flags: u32,
    pub text_color: u32,
}

/// The iOS group box from the classic `layout` (same frame rectangle and caption rectangles).
pub fn ios_group_box_draw(look: &Look, layout: &GroupBoxLayout, enabled: bool, scale: f64) -> IosGroupBoxDraw {
    let frame = layout.frame;
    let width = frame.right.saturating_sub(frame.left);
    let height = frame.bottom.saturating_sub(frame.top);
    let window = look.color(keys::WINDOW);
    let card = RoundedFill::round(
        frame,
        round_diameter(look.metrics().corner_radius, scale, width, height),
        window,
        look.color(keys::BORDER),
    );
    let label = layout.label.as_ref().map(|label| IosGroupLabel {
        patch: label.patch,
        patch_color: window,
        text_rect: label.text_rect,
        text_flags: label.text_flags,
        text_color: look.color(if enabled {
            keys::TEXT_SECONDARY
        } else {
            keys::TEXT_FAINT
        }),
    });
    IosGroupBoxDraw { card, label }
}

/// The colour of the OUTER layer of the flat border painted over edit boxes, list boxes, list views and progress bars at `WM_NCPAINT`: classic
/// `Dark.BorderStrong`; iOS the thin separator `Dark.Border` (a progress bar has no border: the window colour).
pub fn border_outer_key(look: &Look, kind: ChromePaintKind) -> &'static str {
    if !look.is_ios() {
        keys::BORDER_STRONG
    } else if kind == ChromePaintKind::Progress {
        keys::WINDOW
    } else {
        keys::BORDER
    }
}

// ---- list row selection ---------------------------------------------------------------------------------------------------------------------------------------

/// The selected row of an owner-drawn list in the iOS look: the accent-tinted `Dark.Selection` as a rounded rectangle inset from the row (`4` dip sideways,
/// `1` dip vertically, so neighbouring rows do not touch), corner = `button_radius`.
pub fn row_selection_shape(look: &Look, row: Rect, scale: f64) -> RoundedFill {
    let rect = inset_rect(row, scaled(scale, 4), scaled(scale, 1));
    let width = rect.right - rect.left;
    let height = rect.bottom - rect.top;
    let selection = look.color(keys::SELECTION);
    RoundedFill::round(
        rect,
        round_diameter(look.metrics().button_radius, scale, width, height),
        selection,
        selection,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dialogs::native::painter::geometry::keys;
    use crate::dialogs::native::painter::widgets::{
        CheckInput, ComboInput, KeyedRect, TrackbarInput, check_layout, combo_layout, trackbar_layout,
    };

    const LIGHT: Look = Look::for_theme(Theme::IosLight);
    const DARK: Look = Look::for_theme(Theme::IosDark);

    fn button(enabled: bool, is_default: bool, hot: bool, pressed: bool, focused: bool) -> PushButtonInput {
        PushButtonInput {
            enabled,
            pressed,
            focused,
            is_default,
            latched: false,
            hot,
            multiline: false,
            hide_accel: false,
            hide_focus: false,
        }
    }

    // ---- palette mapping per theme ----

    #[test]
    fn color_maps_keys_through_the_palette_of_the_looks_own_theme_not_the_active_one() {
        // COLORREF is 0x00BBGGRR.
        assert_eq!(Look::CLASSIC.color(keys::WINDOW), 0x0017_1717);
        assert_eq!(LIGHT.color(keys::WINDOW), 0x00FF_FFFF);
        assert_eq!(DARK.color(keys::WINDOW), 0x0000_0000);
        assert_eq!(LIGHT.color(keys::ACCENT), 0x00FF_7A00);
        assert_eq!(DARK.color(keys::ACCENT), 0x00FF_840A);
        assert_eq!(LIGHT.color(keys::BORDER), 0x00C8_C6C6);
        assert_eq!(LIGHT.color("Dark.Nope"), MISSING_COLOR);
    }

    #[test]
    fn only_the_ios_themes_are_ios_and_classic_keeps_the_classic_drawing() {
        assert!(!Look::CLASSIC.is_ios());
        assert!(LIGHT.is_ios() && DARK.is_ios());
        assert_eq!(Look::CLASSIC.metrics().button_radius, 2.0);
        assert!(LIGHT.metrics().pill_radius > LIGHT.metrics().corner_radius);
    }

    #[test]
    fn light_themes_are_readable_for_every_text_and_fill_pair_the_ios_painter_uses() {
        for look in [LIGHT, DARK] {
            let c = |key| look.color(key);
            // (text, background) of the pairs drawn by this module and the classic painter on top of it.
            let pairs = [
                (c(keys::TEXT_STRONG), c(keys::WINDOW)),
                (c(keys::TEXT_STRONG), c(keys::BUTTON)),
                (c(keys::TEXT_STRONG), c(keys::BUTTON_PRESSED)),
                (c(keys::TEXT_STRONG), c(keys::INPUT)),
                (c(keys::TEXT_STRONG), c(keys::SELECTION)),
                (c(keys::TEXT_SECONDARY), c(keys::WINDOW)),
                (look.on_accent(), c(keys::ACCENT)),
                (look.on_accent(), default_hover_fill(&look)),
                (look.on_accent(), mix(c(keys::ACCENT), 0, 0.2)),
            ];
            for (text, back) in pairs {
                assert!(
                    contrast_ratio(text, back) >= 3.0,
                    "{:?}: {text:06X} on {back:06X} is {:.2}",
                    look.theme(),
                    contrast_ratio(text, back)
                );
            }
        }
    }

    #[test]
    fn mix_blends_per_channel_clamps_and_survives_nan() {
        assert_eq!(mix(0x0000_0000, 0x00FF_FFFF, 0.5), 0x0080_8080);
        assert_eq!(mix(0x0012_3456, 0x00FF_FFFF, 0.0), 0x0012_3456);
        assert_eq!(mix(0x0012_3456, 0x00FF_FFFF, 1.0), 0x00FF_FFFF);
        assert_eq!(mix(0x0012_3456, 0x00FF_FFFF, 7.0), 0x00FF_FFFF);
        assert_eq!(mix(0x0012_3456, 0x00FF_FFFF, f64::NAN), 0x0012_3456);
        // Shading the accent toward black darkens every channel.
        assert_eq!(mix(0x00FF_7A00, 0, 0.2), 0x00CC_6200);
    }

    #[test]
    fn contrast_ratio_is_21_for_black_on_white_and_symmetric() {
        assert!((contrast_ratio(0, WHITE) - 21.0).abs() < 1e-9);
        assert_eq!(contrast_ratio(0x0010_2030, WHITE), contrast_ratio(WHITE, 0x0010_2030));
        assert!((contrast_ratio(WHITE, WHITE) - 1.0).abs() < 1e-12);
    }

    // ---- rounded-rect geometry ----

    #[test]
    fn round_diameter_clamps_a_pill_to_the_height_and_scales_a_normal_radius() {
        // Pill radius: a capsule, the diameter is the shorter side.
        assert_eq!(round_diameter(999.0, 1.0, 200, 30), 30);
        assert_eq!(round_diameter(999.0, 2.0, 30, 200), 30);
        // 10 dip at 150 % on a big shape: 30 px diameter.
        assert_eq!(round_diameter(10.0, 1.5, 300, 100), 30);
        // The radius never exceeds half the shorter side: a 14 px high button with a 10 dip radius is a capsule.
        assert_eq!(round_diameter(10.0, 1.0, 100, 14), 14);
        // Degenerate shapes give 0, never a negative diameter.
        assert_eq!(round_diameter(10.0, 1.0, 0, 14), 0);
        assert_eq!(round_diameter(-4.0, 1.0, 50, 50), 0);
        assert_eq!(round_diameter(10.0, 1.0, -5, -5), 0);
    }

    #[test]
    fn inset_rect_never_inverts_and_centered_square_is_the_inscribed_square() {
        let r = Rect {
            left: 0,
            top: 0,
            right: 20,
            bottom: 10,
        };
        assert_eq!(
            inset_rect(r, 4, 1),
            Rect {
                left: 4,
                top: 1,
                right: 16,
                bottom: 9
            }
        );
        let flat = inset_rect(r, 50, 50);
        assert!(flat.right >= flat.left && flat.bottom >= flat.top);
        assert_eq!(
            centered_square(r),
            Rect {
                left: 5,
                top: 0,
                right: 15,
                bottom: 10
            }
        );
        let tall = Rect {
            left: 3,
            top: 0,
            right: 13,
            bottom: 25,
        };
        let sq = centered_square(tall);
        assert_eq!((sq.right - sq.left, sq.bottom - sq.top), (10, 10));
        assert_eq!(sq.top, 7);
    }

    // ---- push button ----

    #[test]
    fn default_button_is_an_accent_capsule_with_white_text() {
        let d = ios_push_button_draw(&LIGHT, button(true, true, false, false, false), 100, 28, 1.0);
        assert_eq!(d.shape.fill, LIGHT.color(keys::ACCENT));
        assert_eq!(d.shape.outline, d.shape.fill, "borderless");
        assert_eq!(d.text_color, WHITE);
        assert_eq!(d.shape.diameter, 28, "pill: the full height");
        assert_eq!(d.shape.kind, ShapeKind::RoundRect);
        assert_eq!(
            d.shape.rect,
            Rect {
                left: 0,
                top: 0,
                right: 100,
                bottom: 28
            }
        );
    }

    #[test]
    fn default_button_states_hover_and_pressed_change_the_accent_fill() {
        let normal = ios_push_button_draw(&DARK, button(true, true, false, false, false), 90, 26, 1.0)
            .shape
            .fill;
        let hot = ios_push_button_draw(&DARK, button(true, true, true, false, false), 90, 26, 1.0)
            .shape
            .fill;
        let pressed = ios_push_button_draw(&DARK, button(true, true, true, true, false), 90, 26, 1.0)
            .shape
            .fill;
        assert_eq!(hot, default_hover_fill(&DARK));
        assert_eq!(
            default_hover_fill(&LIGHT),
            LIGHT.color(keys::ACCENT_HOVER),
            "readable: the palette colour is kept"
        );
        assert_eq!(
            default_hover_fill(&DARK),
            mix(DARK.color(keys::ACCENT), 0, 0.1),
            "AccentHover is too light for white text"
        );
        assert_eq!(pressed, mix(normal, 0, 0.2));
        assert!(normal != hot && hot != pressed);
    }

    #[test]
    fn plain_button_is_a_tertiary_fill_with_strong_text_and_a_radius_below_the_pill() {
        let d = ios_push_button_draw(&LIGHT, button(true, false, false, false, false), 120, 60, 1.0);
        assert_eq!(d.shape.fill, LIGHT.color(keys::BUTTON));
        assert_eq!(d.text_color, LIGHT.color(keys::TEXT_STRONG));
        assert_eq!(d.shape.diameter, 20, "button_radius 10 dip");
        let hot = ios_push_button_draw(&LIGHT, button(true, false, true, false, false), 120, 60, 1.0);
        assert_eq!(hot.shape.fill, LIGHT.color(keys::BUTTON_HOVER));
        let pressed = ios_push_button_draw(&LIGHT, button(true, false, true, true, false), 120, 60, 1.0);
        assert_eq!(pressed.shape.fill, LIGHT.color(keys::BUTTON_PRESSED));
        // Pressed shifts the text by one pixel, exactly as the classic button does.
        assert_eq!(pressed.text_rect.left, d.text_rect.left + 1);
    }

    #[test]
    fn focused_plain_button_gets_an_accent_outline_and_a_disabled_one_is_flat() {
        let focused = ios_push_button_draw(&LIGHT, button(true, false, false, false, true), 100, 30, 1.0);
        assert_eq!(focused.shape.outline, LIGHT.color(keys::ACCENT));
        assert_ne!(focused.shape.fill, focused.shape.outline);
        let disabled = ios_push_button_draw(&LIGHT, button(false, true, true, true, true), 100, 30, 1.0);
        assert_eq!(disabled.shape.fill, LIGHT.color(keys::BUTTON));
        assert_eq!(disabled.shape.outline, disabled.shape.fill);
        assert_eq!(disabled.text_color, LIGHT.color(keys::TEXT_MUTED));
    }

    #[test]
    fn focused_default_button_draws_a_contrasting_ring_unless_focus_cues_are_hidden() {
        for look in [LIGHT, DARK] {
            let plain = ios_push_button_draw(&look, button(true, true, false, false, false), 100, 28, 1.0);
            let mut input = button(true, true, false, false, true);
            let focused = ios_push_button_draw(&look, input, 100, 28, 1.0);
            assert_eq!(focused.shape.fill, plain.shape.fill, "the accent fill is unchanged");
            assert_eq!(focused.shape.outline, look.color(keys::TEXT_STRONG));
            assert_ne!(
                focused.shape.outline, focused.shape.fill,
                "the ring contrasts with the fill"
            );
            assert_ne!(focused, plain);
            input.hide_focus = true;
            let hidden = ios_push_button_draw(&look, input, 100, 28, 1.0);
            assert_eq!(hidden.shape.outline, hidden.shape.fill, "no ring while cues are hidden");
        }
    }

    // ---- check box ----

    fn check(checked: bool, enabled: bool) -> CheckLayout {
        check_layout(CheckInput {
            width: 200,
            height: 20,
            scale: 1.0,
            radio: false,
            enabled,
            hot: false,
            checked,
            focused: false,
            multiline: false,
            left_text: false,
            text_height: 15,
            text_width: 80,
            hide_focus: false,
            hide_accel: false,
        })
    }

    #[test]
    fn checked_check_box_is_an_accent_square_with_a_white_mark_also_in_the_light_theme() {
        for look in [LIGHT, DARK] {
            let layout = check(true, true);
            let d = ios_check_box_draw(&look, &layout, 1.0);
            assert_eq!(d.shape.fill, look.color(keys::ACCENT));
            let mark = d.mark.expect("checked has a mark");
            assert_eq!(mark.color, WHITE);
            assert_eq!(mark.points, layout.mark.expect("classic mark").2);
            assert_eq!(d.shape.diameter, 8, "40 % of 10 dip = 4 px radius");
        }
    }

    #[test]
    fn unchecked_and_disabled_check_boxes_keep_the_classic_roles_with_no_white_mark() {
        let unchecked = ios_check_box_draw(&LIGHT, &check(false, true), 1.0);
        assert_eq!(unchecked.mark, None);
        assert_eq!(unchecked.shape.fill, LIGHT.color(keys::INPUT));
        assert_eq!(unchecked.shape.outline, LIGHT.color(keys::BORDER_STRONG));
        // Disabled but checked: the box is NOT accent filled, so the mark is the faint classic one, not white.
        let off = ios_check_box_draw(&LIGHT, &check(true, false), 1.0);
        assert_eq!(off.shape.fill, LIGHT.color(keys::INPUT));
        assert_eq!(off.mark.expect("mark").color, LIGHT.color(keys::TEXT_FAINT));
    }

    // ---- combo ----

    fn combo(focused: bool, hot: bool, enabled: bool) -> ComboLayout {
        combo_layout(
            ComboInput {
                width: 160,
                height: 24,
                enabled,
                focused,
                dropped: false,
                hot,
                hide_focus: false,
            },
            1.0,
        )
    }

    #[test]
    fn combo_is_a_rounded_input_with_a_thin_idle_outline_and_an_accent_focus_outline() {
        let idle = ios_combo_draw(&LIGHT, &combo(false, false, true), 160, 24, 1.0);
        assert_eq!(idle.fill, LIGHT.color(keys::INPUT));
        assert_eq!(idle.outline, LIGHT.color(keys::BORDER));
        assert_eq!(idle.diameter, 20, "button_radius 10 dip");
        let focused = ios_combo_draw(&LIGHT, &combo(true, false, true), 160, 24, 1.0);
        assert_eq!(focused.outline, LIGHT.color(keys::ACCENT));
        let hot = ios_combo_draw(&LIGHT, &combo(false, true, true), 160, 24, 1.0);
        assert_eq!(hot.outline, LIGHT.color(keys::TEXT_MUTED));
        let off = ios_combo_draw(&DARK, &combo(false, false, false), 160, 24, 1.0);
        assert_eq!(off.outline, DARK.color(keys::BORDER));
    }

    // ---- progress ----

    #[test]
    fn progress_is_a_capsule_track_with_an_accent_bar_never_rounder_than_wide() {
        let d = ios_progress_draw(&LIGHT, 200, 14, 0, Some(100));
        assert_eq!(d.track.diameter, 14);
        assert_eq!(d.track.fill, LIGHT.color(keys::SURFACE));
        let bar = d.bar.expect("bar");
        assert_eq!(bar.fill, LIGHT.color(keys::ACCENT));
        assert_eq!(bar.rect.right - bar.rect.left, 100);
        assert_eq!(bar.diameter, 14);
        // A sliver is no wider than itself.
        let sliver = ios_progress_draw(&DARK, 200, 14, 1, Some(5)).bar.expect("bar");
        assert_eq!(sliver.diameter, 5);
        assert_eq!(sliver.rect.top, 1);
        assert_eq!(sliver.rect.bottom, 13);
        assert!(ios_progress_draw(&DARK, 200, 14, 0, None).bar.is_none());
        assert!(ios_progress_draw(&DARK, 200, 14, 0, Some(0)).bar.is_none());
    }

    // ---- trackbar ----

    fn trackbar(enabled: bool, hot: bool) -> TrackbarLayout {
        trackbar_layout(&TrackbarInput {
            channel: Rect {
                left: 8,
                top: 10,
                right: 192,
                bottom: 18,
            },
            thumb: Rect {
                left: 90,
                top: 2,
                right: 100,
                bottom: 26,
            },
            height: 40,
            scale: 1.0,
            enabled,
            hot,
            no_ticks: false,
            auto_ticks: true,
            tick_count: 5,
            range_min: 0,
            range_max: 4,
            inner_ticks: None,
        })
    }

    #[test]
    fn trackbar_thumb_is_a_white_circle_inscribed_in_the_classic_thumb_rectangle() {
        let layout = trackbar(true, false);
        let d = ios_trackbar_draw(&LIGHT, &layout);
        assert_eq!(d.thumb.kind, ShapeKind::Ellipse);
        let t = d.thumb.rect;
        assert_eq!((t.right - t.left, t.bottom - t.top), (10, 10));
        assert_eq!(d.thumb.fill, WHITE);
        assert_eq!(d.thumb.outline, LIGHT.color(keys::BORDER_STRONG));
        assert_eq!(d.filled.fill, LIGHT.color(keys::ACCENT));
        assert_eq!(d.channel.fill, LIGHT.color(keys::BORDER_STRONG));
        assert_eq!(
            d.channel.diameter,
            d.channel.rect.bottom - d.channel.rect.top,
            "capsule"
        );
        assert_eq!(d.ticks, layout.ticks);
        assert_eq!(d.tick_color, LIGHT.color(keys::TEXT_MUTED));
    }

    #[test]
    fn disabled_trackbar_thumb_is_the_tertiary_fill() {
        let d = ios_trackbar_draw(&DARK, &trackbar(false, false));
        assert_eq!(d.thumb.fill, DARK.color(keys::SURFACE));
        assert_eq!(d.thumb.outline, DARK.color(keys::BORDER));
        assert_eq!(d.filled.fill, DARK.color(keys::TEXT_FAINT));
    }

    #[test]
    fn keyed_rect_equality_is_what_the_capsule_builder_reads() {
        let k = KeyedRect {
            rect: Rect::default(),
            key: keys::ACCENT,
        };
        assert_eq!(k.clone(), k);
    }

    // ---- group box and borders ----

    #[test]
    fn group_box_is_a_rounded_separator_outline_with_a_secondary_caption() {
        use crate::dialogs::native::painter::frame::group_box_layout;
        let layout = group_box_layout(300, 120, 1.0, 16, 60, true, false);
        let d = ios_group_box_draw(&LIGHT, &layout, true, 1.0);
        assert_eq!(d.card.rect, layout.frame);
        assert_eq!(d.card.outline, LIGHT.color(keys::BORDER));
        assert_eq!(d.card.fill, LIGHT.color(keys::WINDOW));
        assert_eq!(d.card.diameter, 24, "corner_radius 12 dip");
        let label = d.label.expect("caption");
        assert_eq!(label.text_color, LIGHT.color(keys::TEXT_SECONDARY));
        assert_eq!(label.patch_color, LIGHT.color(keys::WINDOW));
        assert_eq!(label.patch, layout.label.as_ref().expect("classic label").patch);
        let off = ios_group_box_draw(&LIGHT, &layout, false, 1.0);
        assert_eq!(off.label.expect("caption").text_color, LIGHT.color(keys::TEXT_FAINT));
        let no_caption = group_box_layout(300, 120, 1.0, 16, 0, false, false);
        assert!(ios_group_box_draw(&LIGHT, &no_caption, true, 1.0).label.is_none());
    }

    #[test]
    fn flat_border_outer_colour_is_classic_strong_in_classic_and_a_thin_separator_in_ios() {
        for kind in [
            ChromePaintKind::EditBorder,
            ChromePaintKind::ListViewBorder,
            ChromePaintKind::Progress,
        ] {
            assert_eq!(border_outer_key(&Look::CLASSIC, kind), keys::BORDER_STRONG, "{kind:?}");
        }
        assert_eq!(border_outer_key(&DARK, ChromePaintKind::EditBorder), keys::BORDER);
        assert_eq!(border_outer_key(&LIGHT, ChromePaintKind::ListViewBorder), keys::BORDER);
        assert_eq!(border_outer_key(&LIGHT, ChromePaintKind::Progress), keys::WINDOW);
    }

    // ---- list row ----

    #[test]
    fn selected_row_is_an_inset_accent_tinted_rounded_rectangle() {
        let row = Rect {
            left: 0,
            top: 40,
            right: 300,
            bottom: 62,
        };
        let s = row_selection_shape(&LIGHT, row, 1.0);
        assert_eq!(
            s.rect,
            Rect {
                left: 4,
                top: 41,
                right: 296,
                bottom: 61
            }
        );
        assert_eq!(s.fill, LIGHT.color(keys::SELECTION));
        assert_eq!(s.diameter, 20, "capsule-limited: 20 px high");
        let hi = row_selection_shape(&DARK, row, 2.0);
        assert_eq!(hi.rect.left, 8);
        assert_eq!(hi.fill, DARK.color(keys::SELECTION));
    }

    // ---- native paint (real GDI) ----

    // Paints into a memory bitmap and reads pixels back: needs a display context, so it is native.
    #[test]
    #[ignore = "native: paints into a GDI memory bitmap and reads pixels back"]
    fn paint_shape_fills_the_centre_and_leaves_the_rounded_corner_alone() {
        use windows::Win32::Foundation::{COLORREF, HWND};
        use windows::Win32::Graphics::Gdi::{
            CreateCompatibleBitmap, CreateCompatibleDC, DeleteDC, DeleteObject, GetDC, GetPixel, HGDIOBJ, ReleaseDC,
            SelectObject,
        };
        // SAFETY: the screen DC, the memory DC and the bitmap are created, used and released in this block only; handles are checked for null.
        unsafe {
            let screen = GetDC(Some(HWND(std::ptr::null_mut())));
            assert!(!screen.is_invalid());
            let dc = CreateCompatibleDC(Some(screen));
            let bitmap = CreateCompatibleBitmap(screen, 60, 30);
            assert!(!dc.is_invalid() && !bitmap.is_invalid());
            let old = SelectObject(dc, HGDIOBJ(bitmap.0));
            let background = Owned(create_solid_brush(0x00AB_CDEF));
            let all = Rect {
                left: 0,
                top: 0,
                right: 60,
                bottom: 30,
            };
            crate::win32::comctl::user32::fill_rect(dc.0 as isize, &all, background.0);
            let accent = LIGHT.color(keys::ACCENT);
            let d = ios_push_button_draw(&LIGHT, button(true, true, false, false, false), 60, 30, 1.0);
            paint_shape(dc.0 as isize, &d.shape);
            let centre: COLORREF = GetPixel(dc, 30, 15);
            let corner: COLORREF = GetPixel(dc, 0, 0);
            SelectObject(dc, old);
            let _ = DeleteObject(HGDIOBJ(bitmap.0));
            let _ = DeleteDC(dc);
            ReleaseDC(Some(HWND(std::ptr::null_mut())), screen);
            assert_eq!(centre.0, accent, "the capsule centre is the accent");
            assert_eq!(
                corner.0, 0x00AB_CDEF,
                "the corner outside the capsule keeps the background"
            );
        }
    }
}
