//! Rust-only (no C# counterpart): where each part of the window lies (ADR-D-2026-12-24, plan section 1.2).
//! All values are DIP. Every inner edge is snapped to a device pixel and neighbouring parts share it.

use pr_core::settings::workspace_settings::{LayoutChoice, WorkspaceSettings};

use crate::input::primitives::{RectD, SizeD};

/// Height of the open top bar.
pub const TOP_BAR: f64 = 36.0;
/// Height of the collapsed top bar.
pub const TOP_STRIP: f64 = 8.0;
/// Width of the strip that opens or closes a side panel.
pub const SIDE_STRIP: f64 = 12.0;
/// Width of the left and right panel.
pub const PANEL_WIDTH: f64 = 250.0;
/// Height of the toolbar under the centre.
pub const TOOL_BAR: f64 = 36.0;
/// Height of the filmstrip, header included.
pub const FILMSTRIP: f64 = 112.0;
/// Height of the filmstrip header.
pub const FILMSTRIP_HEADER: f64 = 20.0;
/// Height of the Grid filter bar; it lies inside the image area.
pub const FILTER_BAR: f64 = 32.0;
/// Narrowest centre beside an open side panel.
pub const CENTRE_MIN_WIDTH: f64 = 360.0;
/// Lowest centre beside a side panel, above the toolbar and the filmstrip.
pub const CENTRE_MIN_HEIGHT: f64 = 200.0;
/// Narrowest client with side strips: one panel, both strips and the minimum centre.
pub const STRIPS_MIN_WIDTH: f64 = PANEL_WIDTH + CENTRE_MIN_WIDTH + 2.0 * SIDE_STRIP;

const BOTH_PANELS_MIN_WIDTH: f64 = STRIPS_MIN_WIDTH + PANEL_WIDTH;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceModule {
    Library,
    Develop,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkspaceView {
    Loupe,
    Grid,
    Compare,
    Survey,
}

/// A side panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Side {
    Left,
    Right,
}

/// Everything besides the window size that decides the layout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chrome {
    pub settings: WorkspaceSettings,
    pub module: WorkspaceModule,
    pub view: WorkspaceView,
    pub fullscreen: bool,
    /// The panel that stays when both are open and only one fits; `None`: the left one in the Library, the right one in
    /// Develop.
    pub wanted_side: Option<Side>,
}

/// The parts of the client area. `None` = the part is not shown.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct WorkspaceLayout {
    pub image_area: RectD,
    pub top_bar: Option<RectD>,
    pub left: Option<RectD>,
    pub right: Option<RectD>,
    pub tool_bar: Option<RectD>,
    pub filmstrip: Option<RectD>,
    pub left_strip: Option<RectD>,
    pub right_strip: Option<RectD>,
}

impl WorkspaceLayout {
    fn image_only(width: f64, height: f64) -> Self {
        Self {
            image_area: RectD {
                x: 0.0,
                y: 0.0,
                width,
                height,
            },
            top_bar: None,
            left: None,
            right: None,
            tool_bar: None,
            filmstrip: None,
            left_strip: None,
            right_strip: None,
        }
    }
}

fn between(x0: f64, y0: f64, x1: f64, y1: f64) -> RectD {
    RectD {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0.0),
        height: (y1 - y0).max(0.0),
    }
}

fn length(value: f64) -> f64 {
    if value.is_finite() { value.max(0.0) } else { 0.0 }
}

/// The layout of a client of `client` DIP at `dpi_scale`. In Classic the image area is exactly `(0, 0, client)`,
/// unrounded.
pub fn compute(client: SizeD, dpi_scale: f64, chrome: &Chrome) -> WorkspaceLayout {
    if chrome.settings.layout == LayoutChoice::Classic {
        return WorkspaceLayout::image_only(client.width, client.height);
    }
    let (w, h) = (length(client.width), length(client.height));
    let scale = if dpi_scale.is_finite() && dpi_scale > 0.0 {
        dpi_scale
    } else {
        1.0
    };
    let develop = chrome.module == WorkspaceModule::Develop;
    if chrome.fullscreen && chrome.view != WorkspaceView::Grid && !develop {
        return WorkspaceLayout::image_only(w, h);
    }
    let snap = |v: f64| (v * scale).round() / scale;
    let panels = chrome.settings.panels;

    // The fit rules compare nominal sizes; only the edges are snapped.
    let nominal_top = if panels.top { TOP_BAR } else { TOP_STRIP };
    let top = snap(nominal_top).min(h);
    let has_tool_bar = h - nominal_top - TOOL_BAR >= CENTRE_MIN_HEIGHT;
    let has_film = panels.film && has_tool_bar && h - nominal_top - TOOL_BAR - FILMSTRIP >= CENTRE_MIN_HEIGHT;
    let film_y = if has_film { snap(h - FILMSTRIP) } else { h };

    let has_strips = w >= STRIPS_MIN_WIDTH;
    let panels_fit = has_strips && h - nominal_top >= CENTRE_MIN_HEIGHT;
    let mut has_left = panels.left && panels_fit;
    let mut has_right = panels.right && panels_fit;
    if has_left && has_right && w < BOTH_PANELS_MIN_WIDTH {
        let stays = chrome
            .wanted_side
            .unwrap_or(if develop { Side::Right } else { Side::Left });
        has_left = stays == Side::Left;
        has_right = stays == Side::Right;
    }

    let side = |x0: f64, x1: f64| between(x0, top, x1, film_y);
    let left_strip = has_strips.then(|| side(0.0, snap(SIDE_STRIP)));
    let right_strip = has_strips.then(|| side(snap(w - SIDE_STRIP), w));
    let left = has_left.then(|| side(snap(SIDE_STRIP), snap(SIDE_STRIP + PANEL_WIDTH)));
    let right = has_right.then(|| side(snap(w - SIDE_STRIP - PANEL_WIDTH), snap(w - SIDE_STRIP)));

    let centre_x0 = left.or(left_strip).map_or(0.0, |r| r.right());
    let centre_x1 = right.or(right_strip).map_or(w, |r| r.x);
    let tool_y = if has_tool_bar { snap(film_y - TOOL_BAR) } else { film_y };

    WorkspaceLayout {
        image_area: between(centre_x0, top, centre_x1, tool_y),
        top_bar: Some(between(0.0, 0.0, w, top)),
        left,
        right,
        tool_bar: has_tool_bar.then(|| between(centre_x0, tool_y, centre_x1, film_y)),
        filmstrip: has_film.then(|| between(0.0, film_y, w, h)),
        left_strip,
        right_strip,
    }
}
