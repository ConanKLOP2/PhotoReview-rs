//! Port of `NativeDialogChromePainter.cs` lines 751-775, 899-990 (baseline `d92d6aae`): the group box, the etched lines, the list view header filler and the flat
//! border painted over edit boxes, list boxes, list views and progress bars at `WM_NCPAINT`. Unit W8-18n. Contract: `contracts/W8-18n.md`.
//!
//! Pure core functions (`border_thickness`, `border_layers`, `group_box_layout`, `etched_shape`, `header_filler_rects`) and thin GDI functions around them.

use super::controls::{draw_text, fill, frame, text_height, text_width, ui_state, window_text};
use super::geometry::{ChromePaintKind, color, keys, scaled};
use super::look::{
    Look, MULTILINE_EDIT_RADIUS, RoundedFill, ShapeKind, border_is_hairline, border_outer_key, edit_corner_radius,
    edit_outline_key, edit_side_inset, focus_ring, ios_group_box_draw, ios_hairline, ios_header_style, paint_shape,
};
use crate::dialogs::native::chrome::DialogColors;
use crate::win32::api::user32::{
    get_client_rect, get_dpi_for_window, get_system_metrics_for_dpi, get_window_long_ptr, get_window_rect,
};
use crate::win32::dialog_chrome::{
    DT_HIDEPREFIX, HDM_GETITEMCOUNT, HDM_GETITEMRECT, LVM_GETBKCOLOR, SM_CXBORDER, SM_CXEDGE, SS_ETCHEDHORZ,
    SS_ETCHEDVERT, SS_TYPEMASK, WS_BORDER, WS_DLGFRAME, WS_EX_CLIENTEDGE, WS_EX_STATICEDGE, exclude_clip_rect,
    get_prop, restore_dc, save_dc,
};
use crate::win32::dialog_native::user32::{get_focus, is_window_enabled, screen_to_client, send_message};
use crate::win32::dialog_native::{DT_END_ELLIPSIS, DT_SINGLELINE, ES_MULTILINE};
use crate::win32::messages::{GWL_EXSTYLE, GWL_STYLE};
use crate::win32::structs::{Hdc, Hwnd, Point, Rect};

/// The most flat-border layers `border_layers` returns (the real metrics are single digits; the cap keeps a silly input from allocating without bound).
const MAX_BORDER_LAYERS: i32 = 1024;

// ---- border thickness and flat border -------------------------------------------------------------------------------------------------------------------------------

/// The pure core of `BorderThickness(hwnd)` (lines 939-960): `(edge, client_edge)`. `dpi = max(96, dpi)`; `ex_style & WS_EX_CLIENTEDGE (0x200)` -> `(max(2,
/// metric(SM_CXEDGE (45), dpi)), true)`; else `ex_style & WS_EX_STATICEDGE (0x20000)` -> `(max(1, metric(SM_CXBORDER (5), dpi)), false)`; else `style & WS_BORDER
/// (0x800000) != 0 && style & WS_DLGFRAME (0x400000) != WS_DLGFRAME` -> `(max(1, metric(SM_CXBORDER, dpi)), false)`; else `(0, false)`. `metric` is
/// `GetSystemMetricsForDpi`, passed in so the function is pure.
pub fn border_thickness(style: u32, ex_style: u32, dpi: u32, metric: &dyn Fn(i32, u32) -> i32) -> (i32, bool) {
    let dpi = dpi.max(96);
    if ex_style & WS_EX_CLIENTEDGE != 0 {
        return (metric(SM_CXEDGE, dpi).max(2), true);
    }
    if ex_style & WS_EX_STATICEDGE != 0 {
        return (metric(SM_CXBORDER, dpi).max(1), false);
    }
    if style & WS_BORDER != 0 && style & WS_DLGFRAME != WS_DLGFRAME {
        return (metric(SM_CXBORDER, dpi).max(1), false);
    }
    (0, false)
}

/// C# `BorderThickness(hwnd)`: `border_thickness(GWL_STYLE, GWL_EXSTYLE, get_dpi_for_window(hwnd), &get_system_metrics_for_dpi)`. `pub(crate)` for `widgets`
/// and `edit_centering`.
pub(crate) fn border_thickness_of(hwnd: Hwnd) -> (i32, bool) {
    let style = get_window_long_ptr(hwnd, GWL_STYLE) as u32;
    let ex_style = get_window_long_ptr(hwnd, GWL_EXSTYLE) as u32;
    border_thickness(style, ex_style, get_dpi_for_window(hwnd), &get_system_metrics_for_dpi)
}

/// One layer of the flat border: `inset` pixels from the window edge, `outer` for the strong outline (inset 0).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BorderLayer {
    pub inset: i32,
    /// `true` only for the first layer (colour `Dark.BorderStrong`); the inner layers use the control's own background colour.
    pub outer: bool,
}

/// The layers of `PaintBorder` (lines 962-990) for a window of `width x height` (window coordinates, `GetWindowDC`): `edge <= 0` -> empty; else the outer layer
/// (inset 0); and, only when `client_edge && edge > 1`, the inner layers `inset = 1 .. edge - 1`. Each layer is a 1 px frame `(inset, inset, width - inset,
/// height - inset)`.
pub fn border_layers(width: i32, height: i32, edge: i32, client_edge: bool) -> Vec<BorderLayer> {
    let _ = (width, height); // every layer is a frame of the window size inset by `inset`: the size is only needed by the caller
    if edge <= 0 {
        return Vec::new();
    }
    let mut layers = vec![BorderLayer { inset: 0, outer: true }];
    if client_edge && edge > 1 {
        layers.extend((1..edge.min(MAX_BORDER_LAYERS)).map(|inset| BorderLayer { inset, outer: false }));
    }
    layers
}

/// Rust-only (PARITY `D-ui-zoom-error-border`): the window property that marks an edit box whose value was refused.
pub const ERROR_BORDER_PROP: &str = "PhotoReviewRs.ErrorBorder";

/// The colour of border layer `layer` (pure): a marked edit box paints its two outermost layers with `warning`; every other case keeps `normal`.
pub fn error_border_color(marked: bool, layer: BorderLayer, normal: u32, warning: u32) -> u32 {
    if marked && layer.inset <= 1 { warning } else { normal }
}

/// C# `PaintBorder(hwnd, hdc, kind)`: `border_thickness_of`; `edge <= 0` -> nothing; `get_window_rect` fails -> nothing; layers over `border_layers(width, height,
/// ..)`; outer layer `Dark.BorderStrong`; inner layers `back` = `LVM_GETBKCOLOR` of the control (a `COLORREF`) for `ListViewBorder`, `Dark.Surface` for `Progress`,
/// `Dark.Input` otherwise. `frame` with thickness 1 per layer.
pub(super) fn paint_border(hwnd: Hwnd, hdc: Hdc, kind: ChromePaintKind) {
    let (edge, client_edge) = border_thickness_of(hwnd);
    if edge <= 0 {
        return;
    }
    let Ok(window) = get_window_rect(hwnd) else {
        return;
    };
    let width = window.right.wrapping_sub(window.left);
    let height = window.bottom.wrapping_sub(window.top);
    // Rust-only (P-494, PARITY `D-ui-edit-rounded-border`): the iOS themes round the edit boxes that have a client edge.
    let look = Look::active();
    if kind == ChromePaintKind::EditBorder && look.is_ios() && client_edge && edge >= 2 {
        paint_rounded_edit(hwnd, hdc, &look, edge, width, height);
        return;
    }
    let layers = border_layers(width, height, edge, client_edge);
    // The inner colour is only needed (and asked from the control) when there are inner layers.
    let back = layers.iter().any(|layer| !layer.outer).then(|| match kind {
        ChromePaintKind::ListViewBorder => {
            // SAFETY: `LVM_GETBKCOLOR` takes no parameters; the answer is a `COLORREF`.
            let answer = unsafe { send_message(hwnd, LVM_GETBKCOLOR, 0, 0) };
            answer as u32
        }
        ChromePaintKind::Progress => color(keys::SURFACE),
        _ => color(keys::INPUT),
    });
    // Rust-only: the iOS themes pick the outer colour by kind (`look::border_outer_key`); classic is `Dark.BorderStrong` as before.
    // An iOS list border is a hairline (the separator colour at `border_alpha` over the window colour); an edit box border and a progress bar's are not blended.
    let outer_key = border_outer_key(&look, kind);
    let marked = kind == ChromePaintKind::EditBorder && get_prop(hwnd, ERROR_BORDER_PROP) != 0;
    for layer in layers {
        let inset = layer.inset;
        let layer_color = if layer.outer {
            if border_is_hairline(&look, kind) {
                ios_hairline(&look, outer_key)
            } else {
                color(outer_key)
            }
        } else {
            back.unwrap_or_else(|| color(keys::INPUT))
        };
        let layer_color = error_border_color(marked, layer, layer_color, DialogColors::warning());
        frame(hdc, inset, inset, width - inset, height - inset, layer_color, 1);
    }
}

/// Rust-only: the offset of the client area inside the window (`GetWindowDC` coordinates); `(0, 0)` when it cannot be asked.
pub(crate) fn client_origin(hwnd: Hwnd, window: Rect) -> Point {
    let mut point = Point {
        x: window.left,
        y: window.top,
    };
    if !screen_to_client(hwnd, &mut point) {
        return Point { x: 0, y: 0 };
    }
    Point {
        x: point.x.saturating_neg(),
        y: point.y.saturating_neg(),
    }
}

/// Rust-only: the rounded frame of an iOS edit box, painted on the non-client area only (the clip region keeps the client area, and for a multi-line box
/// everything inside the border, its scroll bar included): the window colour behind, then a rounded rectangle filled with the input colour. Focus is the
/// two-layer accent ring; a refused value (`ERROR_BORDER_PROP`) is two warning layers and wins over focus.
fn paint_rounded_edit(hwnd: Hwnd, hdc: Hdc, look: &Look, edge: i32, width: i32, height: i32) {
    let (Ok(window), Ok(client)) = (get_window_rect(hwnd), get_client_rect(hwnd)) else {
        return;
    };
    let multiline = (get_window_long_ptr(hwnd, GWL_STYLE) as u32) & ES_MULTILINE != 0;
    let scale = super::geometry::paint_scale(get_dpi_for_window(hwnd));
    let mut radius = edit_corner_radius(look, scale, width, height, multiline);
    let origin = client_origin(hwnd, window);
    // A single-line box whose frame was not widened (no centring subclass) keeps a small corner, so the client area does not cut the outline.
    if !multiline && origin.x < edit_side_inset(radius, edge) {
        radius = radius.min(MULTILINE_EDIT_RADIUS);
    }
    let saved = save_dc(hdc);
    if saved == 0 {
        return;
    }
    if multiline {
        exclude_clip_rect(hdc, edge, edge, width - edge, height - edge);
    } else {
        exclude_clip_rect(
            hdc,
            origin.x,
            origin.y,
            origin.x + (client.right - client.left),
            origin.y + (client.bottom - client.top),
        );
    }
    fill(hdc, 0, 0, width, height, look.color(keys::WINDOW));
    let enabled = is_window_enabled(hwnd);
    let focused = get_focus() == hwnd;
    let shape = RoundedFill {
        kind: ShapeKind::RoundRect,
        rect: Rect {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        },
        diameter: radius * 2,
        fill: look.color(keys::INPUT),
        outline: look.color(edit_outline_key(enabled, focused)),
    };
    if get_prop(hwnd, ERROR_BORDER_PROP) != 0 {
        let warning = DialogColors::warning();
        for mut layer in focus_ring(look, &shape) {
            layer.outline = warning;
            paint_shape(hdc, &layer);
        }
    } else if enabled && focused {
        for layer in focus_ring(look, &shape) {
            paint_shape(hdc, &layer);
        }
    } else {
        paint_shape(hdc, &shape);
    }
    restore_dc(hdc, saved);
}

// ---- group box ------------------------------------------------------------------------------------------------------------------------------------------------------

/// What `DrawGroupBox` paints, as data.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupBoxLayout {
    /// The 1 px outline `(0, text_height / 2, width, height)` in `Dark.BorderStrong`.
    pub frame: Rect,
    /// `None` for an empty caption: only the frame is drawn.
    pub label: Option<GroupBoxLabel>,
}

/// The caption of a group box.
#[derive(Debug, Clone, PartialEq)]
pub struct GroupBoxLabel {
    /// The patch that hides the frame behind the caption, filled with `Dark.Window`: `(left - pad, 0, left + shown + pad, text_height)`.
    pub patch: Rect,
    /// The text rectangle `(left, 0, left + shown, text_height)`.
    pub text_rect: Rect,
    /// `DT_SINGLELINE | DT_END_ELLIPSIS`, `| DT_HIDEPREFIX` when the accelerators are hidden.
    pub text_flags: u32,
}

/// The pure part of `DrawGroupBox` (lines 751-775): `pad = S(3)`, `left = S(8)`, `shown = min(max(0, width - left - 2 * pad), text_width)`; `frame` as above;
/// `label` is `None` when `has_text` is false.
pub fn group_box_layout(
    width: i32,
    height: i32,
    scale: f64,
    text_height: i32,
    text_width: i32,
    has_text: bool,
    hide_accel: bool,
) -> GroupBoxLayout {
    let top = text_height / 2;
    let pad = scaled(scale, 3);
    let left = scaled(scale, 8);
    let shown = (width - left - pad * 2).max(0).min(text_width);
    let label = has_text.then(|| GroupBoxLabel {
        patch: Rect {
            left: left - pad,
            top: 0,
            right: left + shown + pad,
            bottom: text_height,
        },
        text_rect: Rect {
            left,
            top: 0,
            right: left + shown,
            bottom: text_height,
        },
        text_flags: DT_SINGLELINE | DT_END_ELLIPSIS | if hide_accel { DT_HIDEPREFIX } else { 0 },
    });
    GroupBoxLayout {
        frame: Rect {
            left: 0,
            top,
            right: width,
            bottom: height,
        },
        label,
    }
}

/// C# `DrawGroupBox(hwnd, hdc, width, height, scale)`: reads the text, `text_height(hdc)`, `text_width`, `ui_state`; `frame` the outline, then the patch and the
/// text (`Dark.TextStrong` enabled, `Dark.TextMuted` disabled).
pub(super) fn draw_group_box(hwnd: Hwnd, hdc: Hdc, width: i32, height: i32, scale: f64) {
    let enabled = is_window_enabled(hwnd);
    let text = window_text(hwnd);
    let ui = ui_state(hwnd);
    let layout = group_box_layout(
        width,
        height,
        scale,
        text_height(hdc),
        text_width(hdc, &text),
        !text.is_empty(),
        ui.hide_accel,
    );
    // Rust-only: the iOS themes draw a rounded card outline and a secondary-label caption (`look::ios_group_box_draw`).
    let look = Look::active();
    if look.is_ios() {
        let ios = ios_group_box_draw(&look, &layout, enabled, scale);
        paint_shape(hdc, &ios.card);
        if let (Some(label), Some(ios_label)) = (layout.label, ios.label) {
            fill(
                hdc,
                ios_label.patch.left,
                ios_label.patch.top,
                ios_label.patch.right,
                ios_label.patch.bottom,
                ios_label.patch_color,
            );
            draw_text(hdc, &text, label.text_rect, ios_label.text_color, ios_label.text_flags);
        }
        return;
    }
    let outline = layout.frame;
    frame(
        hdc,
        outline.left,
        outline.top,
        outline.right,
        outline.bottom,
        color(keys::BORDER_STRONG),
        1,
    );
    if let Some(label) = layout.label {
        // The patch hides the frame behind the caption.
        fill(
            hdc,
            label.patch.left,
            label.patch.top,
            label.patch.right,
            label.patch.bottom,
            DialogColors::window(),
        );
        let text_key = if enabled { keys::TEXT_STRONG } else { keys::TEXT_MUTED };
        draw_text(hdc, &text, label.text_rect, color(text_key), label.text_flags);
    }
}

// ---- etched line ----------------------------------------------------------------------------------------------------------------------------------------------------

/// What `DrawEtched` paints (always in `Dark.Border`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EtchedShape {
    /// A filled 1 px line (`SS_ETCHEDHORZ` / `SS_ETCHEDVERT`).
    Line(Rect),
    /// A 1 px frame (`SS_ETCHEDFRAME` and any other type).
    Frame(Rect),
}

/// The pure part of `DrawEtched` (lines 899-915); `style_type = style & SS_TYPEMASK`. `SS_ETCHEDHORZ (0x10)` -> `Line(0, height / 2, width, height / 2 + 1)`;
/// `SS_ETCHEDVERT (0x11)` -> `Line(width / 2, 0, width / 2 + 1, height)`; anything else -> `Frame(0, 0, width, height)`.
pub fn etched_shape(style_type: u32, width: i32, height: i32) -> EtchedShape {
    match style_type {
        SS_ETCHEDHORZ => EtchedShape::Line(Rect {
            left: 0,
            top: height / 2,
            right: width,
            bottom: height / 2 + 1,
        }),
        SS_ETCHEDVERT => EtchedShape::Line(Rect {
            left: width / 2,
            top: 0,
            right: width / 2 + 1,
            bottom: height,
        }),
        _ => EtchedShape::Frame(Rect {
            left: 0,
            top: 0,
            right: width,
            bottom: height,
        }),
    }
}

/// C# `DrawEtched(hwnd, hdc, width, height)`.
pub(super) fn draw_etched(hwnd: Hwnd, hdc: Hdc, width: i32, height: i32) {
    let style_type = (get_window_long_ptr(hwnd, GWL_STYLE) as u32) & SS_TYPEMASK;
    // Rust-only: the iOS themes draw the separator at `border_alpha` over the window colour.
    let look = Look::active();
    let line = if look.is_ios() {
        ios_hairline(&look, keys::BORDER)
    } else {
        color(keys::BORDER)
    };
    match etched_shape(style_type, width, height) {
        EtchedShape::Line(rect) => fill(hdc, rect.left, rect.top, rect.right, rect.bottom, line),
        EtchedShape::Frame(rect) => frame(hdc, rect.left, rect.top, rect.right, rect.bottom, line, 1),
    }
}

// ---- header filler ----------------------------------------------------------------------------------------------------------------------------------------------------

/// The pure part of `PaintHeaderFiller` (lines 917-934): `None` when `last_item.right >= client.right` (no free area); else `[surface, line]`: `surface =
/// (last_item.right, client.top, client.right, client.bottom)` in `Dark.Surface` and `line = (last_item.right, client.bottom - 1, client.right, client.bottom)` in
/// `Dark.BorderSubtle`.
pub fn header_filler_rects(client: Rect, last_item: Rect) -> Option<[Rect; 2]> {
    if last_item.right >= client.right {
        return None;
    }
    Some([
        Rect {
            left: last_item.right,
            top: client.top,
            right: client.right,
            bottom: client.bottom,
        },
        Rect {
            left: last_item.right,
            top: client.bottom.wrapping_sub(1),
            right: client.right,
            bottom: client.bottom,
        },
    ])
}

/// C# `PaintHeaderFiller(header, hdc)`: `count = HDM_GETITEMCOUNT`; `count <= 0` or `get_client_rect` fails -> nothing; `last = HDM_GETITEMRECT(count - 1)` (a
/// pointer to a local `RECT`, SAFETY comment; the message answers `0` on failure -> nothing); `header_filler_rects`; fill the two rectangles.
pub(super) fn paint_header_filler(header: Hwnd, hdc: Hdc) {
    // SAFETY: `HDM_GETITEMCOUNT` takes no parameters.
    let count = unsafe { send_message(header, HDM_GETITEMCOUNT, 0, 0) } as i32;
    if count <= 0 {
        return;
    }
    let Ok(client) = get_client_rect(header) else {
        return;
    };
    let mut last = Rect::default();
    let item = usize::try_from(count - 1).unwrap_or(0);
    // SAFETY: the pointer is to a live local `RECT`; the header fills at most `sizeof(RECT)` bytes during the synchronous call.
    let found = unsafe { send_message(header, HDM_GETITEMRECT, item, std::ptr::from_mut(&mut last) as isize) };
    if found == 0 {
        return;
    }
    if let Some([surface, line]) = header_filler_rects(client, last) {
        // Rust-only: the iOS header (grouped panel colour, hairline, no column separators) must match `draw_header_item`, or a seam shows.
        let look = Look::active();
        let (surface_color, line_color) = if look.is_ios() {
            let style = ios_header_style(&look);
            (style.fill, style.bottom_line)
        } else {
            (color(keys::SURFACE), color(keys::BORDER_SUBTLE))
        };
        fill(
            hdc,
            surface.left,
            surface.top,
            surface.right,
            surface.bottom,
            surface_color,
        );
        fill(hdc, line.left, line.top, line.right, line.bottom, line_color);
    }
}
