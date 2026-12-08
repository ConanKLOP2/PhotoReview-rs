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

/// iOS-only palette keys (`theme::tables::IOS_ONLY_KEYS`): only ever asked of an iOS look, so they are not in `geometry::keys::ALL`.
const TEXT_DISABLED: &str = "Dark.TextDisabled";
const FIELD_BORDER: &str = "Dark.FieldBorder";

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
/// otherwise the outline is the fill (borderless). A disabled button is the plain tertiary fill with `Dark.TextDisabled` text. Text rectangle and flags are the
/// classic ones (`push_button_draw`).
pub fn ios_push_button_draw(look: &Look, input: PushButtonInput, width: i32, height: i32, scale: f64) -> IosButtonDraw {
    let base: PushButtonDraw = push_button_draw(input, width, height, scale);
    let metrics = look.metrics();
    let accent = look.color(keys::ACCENT);
    let (fill, text_color) = if !input.enabled {
        (look.color(keys::BUTTON), look.color(TEXT_DISABLED))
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

/// The palette key of a check box, radio button or combo label, from the classic `text_key`: the iOS themes draw a disabled one (`Dark.TextMuted` in the
/// classic layout, which in iOS light is the colour of the enabled help text) in `Dark.TextDisabled`, like a disabled button. Classic keeps its key.
pub fn label_text_key(look: &Look, classic_key: &'static str) -> &'static str {
    if look.is_ios() && classic_key == keys::TEXT_MUTED {
        TEXT_DISABLED
    } else {
        classic_key
    }
}

// ---- combo box -------------------------------------------------------------------------------------------------------------------------------------------------------

/// The iOS closed combo box: an input-coloured rounded rectangle; the idle outline is the field border (`Dark.FieldBorder`, like the edit boxes), a focused
/// or dropped one the accent, a hot one the classic hot colour, a disabled one `Dark.Border`.
pub fn ios_combo_draw(look: &Look, layout: &ComboLayout, width: i32, height: i32, scale: f64) -> RoundedFill {
    let outline_key = if layout.border_key == keys::BORDER_STRONG {
        FIELD_BORDER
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
/// `Dark.BorderStrong`; iOS `Dark.FieldBorder` for an edit box (a field must be visible: 3:1 on the window) and the thin separator `Dark.Border` for lists
/// (a progress bar has no border: the window colour).
pub fn border_outer_key(look: &Look, kind: ChromePaintKind) -> &'static str {
    if !look.is_ios() {
        keys::BORDER_STRONG
    } else if kind == ChromePaintKind::Progress {
        keys::WINDOW
    } else if kind == ChromePaintKind::EditBorder {
        FIELD_BORDER
    } else {
        keys::BORDER
    }
}

/// Whether the outer layer of the flat border of `kind` is blended into a hairline (`ios_hairline`) instead of painted in the full colour of
/// [`border_outer_key`].
pub fn border_is_hairline(look: &Look, kind: ChromePaintKind) -> bool {
    look.is_ios() && !matches!(kind, ChromePaintKind::Progress | ChromePaintKind::EditBorder)
}

// ---- edit box (P-494) -----------------------------------------------------------------------------------------------------------------------------------------

/// The most a multi-line edit box (or a box without side padding) is rounded, in device pixels: the corner must stay inside the 2 px band of `SM_CXEDGE`.
pub const MULTILINE_EDIT_RADIUS: i32 = 4;

/// The corner radius of an iOS edit box of `width` x `height` (window size) in device pixels: `button_radius` scaled, at most half the shorter side; a
/// multi-line box at most [`MULTILINE_EDIT_RADIUS`] (its client area and scroll bar start right inside the border).
pub fn edit_corner_radius(look: &Look, scale: f64, width: i32, height: i32, multiline: bool) -> i32 {
    let radius = round_diameter(look.metrics().button_radius, scale, width, height) / 2;
    if multiline {
        radius.min(MULTILINE_EDIT_RADIUS)
    } else {
        radius
    }
}

/// How far from the left and right window edges the client area of a single-line box must start so that it does not cover the 1 px outline of a corner of
/// radius `radius`, whose client rows start `edge` px from the top: `ceil(r - sqrt((r - 1)^2 - (r - edge)^2))`; `edge` when the radius is not larger.
pub fn edit_side_inset(radius: i32, edge: i32) -> i32 {
    if radius <= edge {
        return edge;
    }
    let r = f64::from(radius);
    let across = (r - 1.0).powi(2) - (r - f64::from(edge)).powi(2);
    ((r - across.max(0.0).sqrt()).ceil() as i32).max(edge)
}

/// The outline of an iOS edit box: disabled `Dark.Border`, focused the accent, otherwise (read-only too) the field border.
pub fn edit_outline_key(enabled: bool, focused: bool) -> &'static str {
    if !enabled {
        keys::BORDER
    } else if focused {
        keys::ACCENT
    } else {
        FIELD_BORDER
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

// ---- list rows, badges, focus ring, radio, header, border alpha --------------------------------------------------------------------------------------------

/// How much of the tone colour tints the fill of an iOS list badge.
pub const BADGE_TINT: f64 = 0.12;

/// The pill of a list row's badge in the iOS look: a full capsule (`pill_radius`, scaled, clamped to half the height), filled with the grouped panel colour
/// tinted by the tone (`BADGE_TINT`) and outlined in the separator colour moved `border_alpha` of the way to the tone. Without a tone (`None`) the fill is
/// `Dark.Surface` and the outline `Dark.Border`. On a `selected` row the pill is `Dark.Input` (a tint disappears into the selection colour), outlined in the
/// full tone, or `Dark.FieldBorder` without one. Classic keeps its own `RoundRect` call in `ListBoxControl::draw_item`.
pub fn ios_badge_shape(look: &Look, rect: Rect, tone: Option<u32>, selected: bool, scale: f64) -> RoundedFill {
    let width = rect.right.saturating_sub(rect.left);
    let height = rect.bottom.saturating_sub(rect.top);
    let alpha = f64::from(look.metrics().border_alpha);
    let (fill, outline) = match tone {
        _ if selected => (
            look.color(keys::INPUT),
            tone.unwrap_or_else(|| look.color(FIELD_BORDER)),
        ),
        Some(tone) => (
            mix(look.color("Dark.Panel"), tone, BADGE_TINT),
            mix(look.color(keys::BORDER), tone, alpha),
        ),
        None => (look.color(keys::SURFACE), look.color(keys::BORDER)),
    };
    RoundedFill::round(
        rect,
        round_diameter(look.metrics().pill_radius, scale, width, height),
        fill,
        outline,
    )
}

/// The iOS focus ring of a rounded or elliptic `shape`: two accent-outlined layers (the shape itself, then the shape inset by 1 px with the same fill), which
/// reads as a 2 px ring and replaces the dotted XOR rectangle of the classic look. Paint both in order instead of the shape (the inner layer keeps the fill).
pub fn focus_ring(look: &Look, shape: &RoundedFill) -> [RoundedFill; 2] {
    let accent = look.color(keys::ACCENT);
    let outer = RoundedFill {
        outline: accent,
        ..*shape
    };
    let inner = RoundedFill {
        rect: inset_rect(shape.rect, 1, 1),
        diameter: (shape.diameter - 2).max(0),
        outline: accent,
        ..*shape
    };
    [outer, inner]
}

/// The row shape of an owner-drawn list in the iOS look when it is selected and/or focused: [`row_selection_shape`] (inset, rounded) filled with
/// `Dark.Selection` when selected and `Dark.Input` otherwise; a focused row has the accent outline instead of the dotted rectangle. `None` when the row is
/// neither selected nor focused.
pub fn ios_row_state_shape(look: &Look, row: Rect, scale: f64, selected: bool, focused: bool) -> Option<RoundedFill> {
    if !selected && !focused {
        return None;
    }
    let mut shape = row_selection_shape(look, row, scale);
    if !selected {
        shape.fill = look.color(keys::INPUT);
        shape.outline = shape.fill;
    }
    if focused {
        shape.outline = look.color(keys::ACCENT);
    }
    Some(shape)
}

/// What an iOS radio button paints: the circle and, when checked, the dot.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IosRadioDraw {
    pub circle: RoundedFill,
    pub dot: Option<RoundedFill>,
}

/// The iOS radio button from the classic `layout` (same circle and dot inset): off, an input-coloured circle with the thin separator outline (hot and disabled
/// keep their classic outline key); on and enabled, an accent circle with a white dot (like the check box mark); on and disabled, the faint dot on the input fill.
pub fn ios_radio_draw(look: &Look, layout: &CheckLayout) -> IosRadioDraw {
    let rect = Rect {
        left: layout.box_left,
        top: layout.box_top,
        right: layout.box_left + layout.box_size,
        bottom: layout.box_top + layout.box_size,
    };
    let on_accent = layout.dot.is_some_and(|(key, _)| key == keys::ACCENT);
    let outline_key = if layout.border_key == keys::BORDER_STRONG {
        keys::BORDER
    } else {
        layout.border_key
    };
    let circle = RoundedFill {
        kind: ShapeKind::Ellipse,
        rect,
        diameter: 0,
        fill: look.color(if on_accent { keys::ACCENT } else { layout.fill_key }),
        outline: look.color(outline_key),
    };
    let dot = layout.dot.map(|(key, inset)| {
        let color = if on_accent { look.on_accent() } else { look.color(key) };
        RoundedFill {
            kind: ShapeKind::Ellipse,
            rect: inset_rect(rect, inset, inset),
            diameter: 0,
            fill: color,
            outline: color,
        }
    });
    IosRadioDraw { circle, dot }
}

/// The colours of a list view header cell and of the free area after the last cell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HeaderStyle {
    pub fill: u32,
    /// The 1 px line under the cell.
    pub bottom_line: u32,
    /// The 1 px line at the right edge of a cell (`None`: no column separators).
    pub right_line: Option<u32>,
}

/// The iOS header: the grouped panel colour, a hairline under it (`Dark.BorderSubtle` blended `border_alpha` over the panel colour) and no vertical column
/// separators. Classic (`Dark.Surface`, full `Dark.BorderSubtle` lines at the right and bottom) stays in the callers.
pub fn ios_header_style(look: &Look) -> HeaderStyle {
    let fill = look.color("Dark.Panel");
    HeaderStyle {
        fill,
        bottom_line: mix(
            fill,
            look.color(keys::BORDER_SUBTLE),
            f64::from(look.metrics().border_alpha),
        ),
        right_line: None,
    }
}

/// The colour of a 1 px border or separator line in the iOS look: `key` blended `border_alpha` over the window colour (a GDI hairline has no alpha, so the
/// alpha is mixed into the colour).
pub fn ios_hairline(look: &Look, key: &str) -> u32 {
    mix(
        look.color(keys::WINDOW),
        look.color(key),
        f64::from(look.metrics().border_alpha),
    )
}

/// The horizontal padding of a list row in `look`: classic `base`, iOS `base` times `padding_scale`, rounded.
pub fn row_pad_x(look: &Look, base: i32) -> i32 {
    if look.is_ios() {
        look.metrics().pad(f64::from(base)).round() as i32
    } else {
        base
    }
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

    // ---- list badge, focus ring, radio, header, hairline, padding ----

    fn check_input(radio: bool, enabled: bool, checked: bool) -> CheckInput {
        CheckInput {
            width: 100,
            height: 20,
            scale: 1.0,
            radio,
            enabled,
            hot: false,
            checked,
            focused: false,
            multiline: false,
            left_text: false,
            text_height: 14,
            text_width: 40,
            hide_focus: false,
            hide_accel: false,
        }
    }

    #[test]
    fn tone_colours_are_readable_on_the_panel_and_window_in_every_ios_theme_and_classic_is_unchanged() {
        use crate::dialogs::recovery::list::to_color_ref_in;
        use pr_app::presenters::recovery_filter::RecoveryTone;
        let tones = [
            RecoveryTone::Good,
            RecoveryTone::Info,
            RecoveryTone::Warn,
            RecoveryTone::Bad,
            RecoveryTone::Neutral,
        ];
        for look in [LIGHT, DARK] {
            for tone in tones {
                let text = to_color_ref_in(look.theme(), tone);
                for key in [keys::WINDOW, "Dark.Panel"] {
                    let ratio = contrast_ratio(text, look.color(key));
                    assert!(
                        ratio >= 3.0,
                        "{:?} {tone:?} on {key}: {text:06X} is {ratio:.2}",
                        look.theme()
                    );
                }
            }
        }
        // C# ToColorRef: Good 6CCB7A -> 0x007ACB6C.
        assert_eq!(to_color_ref_in(Theme::ClassicDark, RecoveryTone::Good), 0x007A_CB6C);
        assert_ne!(to_color_ref_in(Theme::IosLight, RecoveryTone::Good), 0x007A_CB6C);
    }

    #[test]
    fn ios_badge_is_a_capsule_tinted_by_the_tone_with_a_half_alpha_outline() {
        let rect = Rect {
            left: 10,
            top: 4,
            right: 70,
            bottom: 22,
        };
        let tone = 0x0000_00FF;
        let badge = ios_badge_shape(&LIGHT, rect, Some(tone), false, 1.0);
        assert_eq!(badge.diameter, 18, "fully rounded: the height");
        assert_eq!(badge.fill, mix(LIGHT.color("Dark.Panel"), tone, BADGE_TINT));
        assert_eq!(badge.outline, mix(LIGHT.color(keys::BORDER), tone, 0.5));
        assert_ne!(badge.outline, tone, "not the full-strength tone of the classic pen");
        let plain = ios_badge_shape(&DARK, rect, None, false, 2.0);
        assert_eq!(
            (plain.fill, plain.outline),
            (DARK.color(keys::SURFACE), DARK.color(keys::BORDER))
        );
        assert_eq!(plain.diameter, 18);
    }

    #[test]
    fn focus_ring_is_two_accent_layers_and_keeps_the_fill() {
        let base = ios_check_box_draw(&LIGHT, &check_layout(check_input(false, true, false)), 1.0).shape;
        let [outer, inner] = focus_ring(&LIGHT, &base);
        let accent = LIGHT.color(keys::ACCENT);
        assert_eq!((outer.outline, inner.outline), (accent, accent));
        assert_eq!((outer.fill, inner.fill), (base.fill, base.fill));
        assert_eq!(outer.rect, base.rect);
        assert_eq!(inner.rect, inset_rect(base.rect, 1, 1));
        assert_eq!(inner.diameter, (base.diameter - 2).max(0));
    }

    #[test]
    fn row_state_shape_is_rounded_for_selected_rows_and_outlined_in_the_accent_when_focused() {
        let row = Rect {
            left: 0,
            top: 0,
            right: 200,
            bottom: 30,
        };
        assert_eq!(ios_row_state_shape(&LIGHT, row, 1.0, false, false), None);
        let selected = ios_row_state_shape(&LIGHT, row, 1.0, true, false).unwrap();
        assert_eq!(selected, row_selection_shape(&LIGHT, row, 1.0));
        let focused_only = ios_row_state_shape(&LIGHT, row, 1.0, false, true).unwrap();
        assert_eq!(focused_only.fill, LIGHT.color(keys::INPUT));
        assert_eq!(focused_only.outline, LIGHT.color(keys::ACCENT));
        let both = ios_row_state_shape(&DARK, row, 1.0, true, true).unwrap();
        assert_eq!(
            (both.fill, both.outline),
            (DARK.color(keys::SELECTION), DARK.color(keys::ACCENT))
        );
        assert!(both.diameter > 0);
    }

    #[test]
    fn ios_radio_is_an_accent_circle_with_a_white_dot_when_checked_and_a_plain_circle_when_off() {
        let layout = |checked: bool, enabled: bool| check_layout(check_input(true, enabled, checked));
        let on = ios_radio_draw(&LIGHT, &layout(true, true));
        assert_eq!(on.circle.kind, ShapeKind::Ellipse);
        assert_eq!(on.circle.fill, LIGHT.color(keys::ACCENT));
        assert_eq!(on.dot.unwrap().fill, WHITE);
        assert!(contrast_ratio(WHITE, on.circle.fill) >= 3.0);
        let off = ios_radio_draw(&LIGHT, &layout(false, true));
        assert_eq!(off.circle.fill, LIGHT.color(keys::INPUT));
        assert_eq!(
            off.circle.outline,
            LIGHT.color(keys::BORDER),
            "the thin separator, not BorderStrong"
        );
        assert_eq!(off.dot, None);
        let disabled = ios_radio_draw(&DARK, &layout(true, false));
        assert_eq!(disabled.circle.fill, DARK.color(keys::INPUT));
        assert_eq!(disabled.dot.unwrap().fill, DARK.color(keys::TEXT_FAINT));
        // Same box as the classic layout.
        let classic = layout(true, true);
        assert_eq!(on.circle.rect.right - on.circle.rect.left, classic.box_size);
    }

    #[test]
    fn ios_header_has_no_column_separators_and_a_blended_hairline_unlike_classic() {
        for look in [LIGHT, DARK] {
            let style = ios_header_style(&look);
            assert_eq!(style.right_line, None);
            assert_eq!(style.fill, look.color("Dark.Panel"));
            assert_eq!(
                style.bottom_line,
                mix(style.fill, look.color(keys::BORDER_SUBTLE), 0.5),
                "alpha blended into the colour"
            );
            assert_ne!(style.bottom_line, look.color(keys::BORDER_SUBTLE));
        }
    }

    #[test]
    fn hairline_blends_border_alpha_over_the_window_colour() {
        for look in [LIGHT, DARK] {
            let line = ios_hairline(&look, keys::BORDER);
            assert_eq!(line, mix(look.color(keys::WINDOW), look.color(keys::BORDER), 0.5));
            assert_ne!(line, look.color(keys::BORDER));
        }
    }

    #[test]
    fn row_padding_scales_in_ios_and_is_the_base_in_classic() {
        assert_eq!(row_pad_x(&Look::CLASSIC, 4), 4);
        assert_eq!(row_pad_x(&Look::CLASSIC, 6), 6);
        assert_eq!(row_pad_x(&LIGHT, 4), 5, "4 * 1.25");
        assert_eq!(row_pad_x(&DARK, 8), 10);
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
        assert_eq!(disabled.text_color, LIGHT.color("Dark.TextDisabled"));
        assert_ne!(
            disabled.text_color,
            LIGHT.color(keys::TEXT_MUTED),
            "lighter than the help text"
        );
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
        assert_eq!(idle.outline, LIGHT.color("Dark.FieldBorder"));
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
        assert_eq!(border_outer_key(&DARK, ChromePaintKind::EditBorder), "Dark.FieldBorder");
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

    // ---- contrast of the iOS light theme and of the selected list row (UI review 2026-12-07) ----

    fn assert_contrast(look: &Look, text: u32, back: u32, floor: f64, what: &str) {
        let ratio = contrast_ratio(text, back);
        assert!(
            ratio >= floor,
            "{:?} {what}: {text:06X} on {back:06X} is {ratio:.2}",
            look.theme()
        );
    }

    #[test]
    fn light_secondary_text_keys_reach_4_5_on_every_light_surface() {
        for text in [keys::TEXT_MUTED, keys::TEXT_SECONDARY, "Dark.TextSubtle"] {
            for back in [keys::WINDOW, "Dark.Panel", keys::SURFACE, keys::SELECTION] {
                assert_contrast(
                    &LIGHT,
                    LIGHT.color(text),
                    LIGHT.color(back),
                    4.5,
                    &format!("{text} on {back}"),
                );
            }
        }
    }

    #[test]
    fn light_warning_and_error_text_reach_4_5_also_on_the_overlay_over_the_canvas() {
        let warning = LIGHT.color("Dark.Warning");
        for back in [keys::WINDOW, "Dark.Panel", keys::SURFACE] {
            assert_contrast(&LIGHT, warning, LIGHT.color(back), 4.5, back);
        }
        for back in [keys::WINDOW, "Dark.Panel"] {
            assert_contrast(&LIGHT, LIGHT.color("Dark.ErrorText"), LIGHT.color(back), 4.5, back);
        }
        // The translucent overlay panel over the near-black photo canvas (`Look::color` drops the alpha).
        let overlay = palette::get_in(Theme::IosLight, "Dark.Overlay").expect("overlay");
        let panel = mix(
            LIGHT.color("Dark.Canvas"),
            LIGHT.color("Dark.Overlay"),
            f64::from(overlay.a),
        );
        assert_contrast(&LIGHT, warning, panel, 4.5, "Dark.Overlay over Dark.Canvas");
    }

    #[test]
    fn badge_on_a_selected_row_is_an_input_coloured_pill_with_readable_text() {
        use crate::dialogs::recovery::list::to_color_ref_in;
        use pr_app::presenters::recovery_filter::RecoveryTone;
        let rect = Rect {
            left: 0,
            top: 0,
            right: 60,
            bottom: 18,
        };
        for look in [LIGHT, DARK] {
            let input = look.color(keys::INPUT);
            let plain = ios_badge_shape(&look, rect, None, true, 1.0);
            assert_eq!((plain.fill, plain.outline), (input, look.color("Dark.FieldBorder")));
            assert_contrast(
                &look,
                look.color(keys::TEXT_SECONDARY),
                plain.fill,
                4.5,
                "untoned badge",
            );
            for tone in [
                RecoveryTone::Good,
                RecoveryTone::Info,
                RecoveryTone::Warn,
                RecoveryTone::Bad,
                RecoveryTone::Neutral,
            ] {
                let color = to_color_ref_in(look.theme(), tone);
                let badge = ios_badge_shape(&look, rect, Some(color), true, 1.0);
                assert_eq!((badge.fill, badge.outline), (input, color), "{tone:?}");
                assert_contrast(&look, color, badge.fill, 4.5, &format!("{tone:?} badge"));
            }
        }
    }

    #[test]
    fn subtitle_of_a_selected_row_reaches_4_5_on_the_selection_in_every_theme() {
        use crate::dialogs::native::controls::basic::subtitle_color_key;
        assert_eq!(subtitle_color_key(false), keys::TEXT_MUTED);
        for look in [Look::CLASSIC, LIGHT, DARK] {
            let text = look.color(subtitle_color_key(true));
            assert_contrast(&look, text, look.color(keys::SELECTION), 4.5, "selected subtitle");
        }
    }

    #[test]
    fn ios_field_borders_reach_3_to_1_on_the_window_and_are_not_blended() {
        for look in [LIGHT, DARK] {
            let key = border_outer_key(&look, ChromePaintKind::EditBorder);
            assert_eq!(key, "Dark.FieldBorder");
            assert_contrast(&look, look.color(key), look.color(keys::WINDOW), 3.0, "field border");
            assert!(!border_is_hairline(&look, ChromePaintKind::EditBorder), "full colour");
            assert!(border_is_hairline(&look, ChromePaintKind::ListViewBorder));
            assert!(border_is_hairline(&look, ChromePaintKind::ListBoxBorder));
            assert!(!border_is_hairline(&look, ChromePaintKind::Progress));
        }
        assert!(!border_is_hairline(&Look::CLASSIC, ChromePaintKind::EditBorder));
    }

    #[test]
    fn a_disabled_label_uses_the_disabled_colour_in_ios_and_keeps_its_key_in_classic() {
        for look in [LIGHT, DARK] {
            assert_eq!(label_text_key(&look, keys::TEXT_MUTED), "Dark.TextDisabled");
            assert_eq!(label_text_key(&look, keys::TEXT_STRONG), keys::TEXT_STRONG);
        }
        assert_eq!(label_text_key(&Look::CLASSIC, keys::TEXT_MUTED), keys::TEXT_MUTED);
    }

    // ---- native paint (real GDI) ----

    #[test]
    fn edit_corner_radius_scales_clamps_to_the_box_and_stays_small_for_multiline() {
        for (scale, radius) in [(1.0, 10), (1.25, 12), (1.5, 15), (2.0, 20)] {
            assert_eq!(edit_corner_radius(&LIGHT, scale, 400, 100, false), radius, "{scale}");
            assert_eq!(edit_corner_radius(&DARK, scale, 400, 100, true), 4, "{scale} multiline");
        }
        // A 24 px high box at 200 % cannot be rounder than half its height; a box created at 0 x 0 has no corner.
        assert_eq!(edit_corner_radius(&LIGHT, 2.0, 400, 24, false), 12);
        assert_eq!(edit_corner_radius(&LIGHT, 1.0, 0, 0, false), 0);
    }

    #[test]
    fn edit_side_inset_keeps_the_client_off_the_corner_outline() {
        for (radius, inset) in [(10, 6), (12, 8), (15, 10), (20, 14)] {
            assert_eq!(edit_side_inset(radius, 2), inset, "radius {radius}");
        }
        assert_eq!(edit_side_inset(2, 2), 2);
        assert_eq!(edit_side_inset(0, 2), 2);
    }

    #[test]
    fn edit_outline_key_shows_disabled_before_focus_and_both_ios_outlines_reach_3_to_1() {
        assert_eq!(edit_outline_key(false, true), keys::BORDER);
        assert_eq!(edit_outline_key(true, true), keys::ACCENT);
        assert_eq!(edit_outline_key(true, false), FIELD_BORDER);
        for look in [LIGHT, DARK] {
            let window = look.color(keys::WINDOW);
            for focused in [false, true] {
                let outline = look.color(edit_outline_key(true, focused));
                assert!(
                    contrast_ratio(outline, window) >= 3.0,
                    "{:?} focused {focused}",
                    look.theme()
                );
            }
        }
    }

    #[test]
    fn only_an_ios_edit_frame_is_repainted_on_focus_and_enable_changes() {
        use crate::dialogs::native::painter::repaints_edit_frame;
        for message in [0x0007, 0x0008, 0x000A] {
            assert!(
                repaints_edit_frame(ChromePaintKind::EditBorder, message, true),
                "{message}"
            );
            assert!(
                !repaints_edit_frame(ChromePaintKind::EditBorder, message, false),
                "classic {message}"
            );
            assert!(
                !repaints_edit_frame(ChromePaintKind::ListBoxBorder, message, true),
                "list {message}"
            );
        }
        assert!(!repaints_edit_frame(ChromePaintKind::EditBorder, 0x000F, true));
    }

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
