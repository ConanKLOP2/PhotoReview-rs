//! Drawing of the workspace frame: panel backgrounds and the items of its scene, in client coordinates, with the fixed
//! colours of [`WorkspacePalette`]. The image area is never painted here.

use pr_app::input::primitives::{PointD, RectD};
use pr_app::overlay::look;
use pr_app::overlay::toolbar::{IOS_OPEN_FOLDER_GLYPH, IOS_SETTINGS_GLYPH};
use pr_app::services::render::{
    ColorF, DrawContext, GpuImageCache, ImageInterpolation, TextRenderer, TextStyle, TextTrimming,
};
use pr_app::theme::Theme;
use pr_app::viewing::image_layer::try_draw;
use pr_app::viewmodels::edit::{CurveChannel, CurvePoint};
use pr_app::workspace::crop::{CropPart, grid_lines};
use pr_app::workspace::layout::{FILMSTRIP_HEADER, WorkspaceLayout};
use pr_app::workspace::palette::WorkspacePalette;
use pr_app::workspace::panels::{PanelKind, Slot, crop, curve, mask_overlay, navigator, upright_guides};
use pr_app::workspace::scene::{HistogramBins, IconKind, ItemKind, SLIDER_KNOB_WIDTH, Scene, SceneItem, WidgetId};
use pr_core::edit::recipe::CURVE_UNIT;
use pr_imaging::pixels::PixelBuffer;

use super::thumbs::ThumbnailUploads;

/// Length and thickness of the grip mark of a handle.
const GRIP_LENGTH: f64 = 24.0;
const GRIP_THICKNESS: f64 = 2.0;
/// Alpha of the hover tint and of a disabled label.
const HOVER_ALPHA: f32 = 0.15;
const DISABLED_ALPHA: f32 = 0.4;
/// Side of a check box and space between a mark and its text.
const CHECK_SIDE: f64 = 12.0;
const MARK_GAP: f64 = 6.0;
/// Font size of an icon glyph.
const GLYPH_SIZE: f64 = 16.0;
/// Corner radius of the switch button in Classic, where it lies over the photo beside the toolbar.
const CLASSIC_RADIUS: f64 = 10.0;
/// Corner radius of the filled buttons of the panels.
const BUTTON_RADIUS: f64 = 4.0;
/// Alpha of the accent over an active flat button under the pointer; without the pointer it is half.
const ACTIVE_HOVER_ALPHA: f32 = 0.65;
/// Height and corner radius of the track of a progress bar.
const PROGRESS_HEIGHT: f64 = 4.0;
const PROGRESS_RADIUS: f64 = 2.0;
/// The width of the block of a progress bar without a known share, as a share of the track.
const PROGRESS_UNKNOWN: f64 = 0.3;
/// The time that block takes to go to the end of the track and back.
pub const PROGRESS_PERIOD_MS: f64 = 1600.0;
/// The phase at which it stands in the middle, for when nothing moves.
pub const PROGRESS_STILL_PHASE: f64 = 0.25;
/// Alpha and corner radius of the scroll mark of a column.
const MARK_ALPHA: f32 = 0.6;
const MARK_RADIUS: f64 = 1.5;
/// The navigator's picture and its drag area may differ by this much (preview size rounding) and still be one shape.
const SHAPE_TOLERANCE: f64 = 1.0;

fn rect(x: f64, y: f64, width: f64, height: f64) -> RectD {
    RectD { x, y, width, height }
}

/// A rectangle of the given size in the middle of `outer`.
fn centred(outer: RectD, width: f64, height: f64) -> RectD {
    rect(
        outer.x + (outer.width - width) / 2.0,
        outer.y + (outer.height - height) / 2.0,
        width,
        height,
    )
}

/// Draws the frame, without the grid's cells ([`paint_grid`]). `layout` is `None` in Classic (only the switch button is
/// in `scene` then). `phase` (0 to 1) is where the progress bars without a share are in their way.
pub fn paint(
    context: &mut dyn DrawContext,
    layout: Option<&WorkspaceLayout>,
    scene: &Scene,
    hover: Option<WidgetId>,
    pressed: Option<WidgetId>,
    text: &dyn TextRenderer,
    phase: f64,
) {
    let palette = WorkspacePalette::default();
    if let Some(layout) = layout {
        let bars = [layout.top_bar, layout.left_strip, layout.right_strip, layout.tool_bar];
        for part in bars.into_iter().flatten() {
            context.fill_rectangle(part, palette.bar);
        }
        for part in [layout.left, layout.right, layout.filmstrip].into_iter().flatten() {
            context.fill_rectangle(part, palette.panel);
        }
        if let Some(film) = layout.filmstrip {
            let line = rect(film.x, film.y + FILMSTRIP_HEADER, film.width, 1.0);
            context.fill_rectangle(line, palette.canvas);
        }
    }
    let part = if layout.is_none() { Part::Classic } else { Part::Frame };
    paint_items(context, scene, (hover, pressed), text, part, phase);
}

/// The scroll marks of the side columns, over their items.
pub fn paint_marks(context: &mut dyn DrawContext, marks: &[RectD]) {
    let color = ColorF {
        a: MARK_ALPHA,
        ..WorkspacePalette::default().accent
    };
    for &mark in marks {
        context.fill_rounded_rectangle(mark, MARK_RADIUS, color);
    }
}

/// Draws the cells of the grid, which lie under the overlay.
pub fn paint_grid(
    context: &mut dyn DrawContext,
    scene: &Scene,
    hover: Option<WidgetId>,
    pressed: Option<WidgetId>,
    text: &dyn TextRenderer,
) {
    // The grid has no progress bar.
    paint_items(context, scene, (hover, pressed), text, Part::Grid, PROGRESS_STILL_PHASE);
}

/// Which items of the scene are painted.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Part {
    /// The switch button beside the Classic toolbar.
    Classic,
    /// Everything of the workspace but the cells of the grid.
    Frame,
    Grid,
}

fn paint_items(
    context: &mut dyn DrawContext,
    scene: &Scene,
    (hover, pressed): (Option<WidgetId>, Option<WidgetId>),
    text: &dyn TextRenderer,
    part: Part,
    phase: f64,
) {
    let palette = WorkspacePalette::default();
    let grid_owner = PanelKind::Grid.owner();
    for (item, clip) in scene.items() {
        if (item.id.owner == grid_owner) != (part == Part::Grid) {
            continue;
        }
        if let Some(clip) = clip {
            let r = item.rect;
            if r.right() <= clip.x || r.x >= clip.right() || r.bottom() <= clip.y || r.y >= clip.bottom() {
                continue;
            }
            context.push_clip(clip);
        }
        paint_item(
            context,
            item,
            &palette,
            part == Part::Classic,
            (hover == Some(item.id), pressed == Some(item.id)),
            text,
            phase,
        );
        if clip.is_some() {
            // Pushed above; a failure would only surface at `EndDraw`, which reports it.
            let _ = context.pop_clip();
        }
    }
}

/// The small image of the navigator, drawn over its drag area from the picture the photo area already uploaded, with the
/// frame of the visible part on top. Does nothing while the panel is closed or collapsed.
///
/// The items come from the panel snapshot, which is read after a photo change has already been painted. The picture keeps
/// the shape of `pixels` inside the drag area, and the frame is left out while the two shapes differ.
pub fn paint_navigator(context: &mut dyn DrawContext, scene: &Scene, cache: &dyn GpuImageCache, pixels: &PixelBuffer) {
    let find = |index| {
        let id = WidgetId {
            owner: PanelKind::Navigator.owner(),
            index,
        };
        scene.items().find(|(item, _)| item.id == id)
    };
    let Some((picture, clip)) = find(navigator::PICTURE_INDEX).filter(|(item, _)| item.enabled) else {
        return;
    };
    if let Some(clip) = clip {
        context.push_clip(clip);
    }
    // A failed upload leaves the area empty; the next frame tries again.
    let size = rect(0.0, 0.0, f64::from(pixels.width()), f64::from(pixels.height()));
    let shown = navigator::picture_rect(picture.rect, size);
    let _ = try_draw(cache, context, pixels, shown, ImageInterpolation::Linear, 1.0, 1);
    let same_shape = (shown.width - picture.rect.width).abs() <= SHAPE_TOLERANCE
        && (shown.height - picture.rect.height).abs() <= SHAPE_TOLERANCE;
    if same_shape && let Some((frame, _)) = find(navigator::FRAME_INDEX) {
        context.draw_rectangle(frame.rect, WorkspacePalette::default().text, 1.0);
    }
    if clip.is_some() {
        // Pushed above; a failure would only surface at `EndDraw`, which reports it.
        let _ = context.pop_clip();
    }
}

/// The grid over the photo while the straighten slider is held. `photo` is relative to `area`, the image area.
pub fn paint_straighten_grid(context: &mut dyn DrawContext, area: RectD, photo: RectD) {
    const CELLS: u32 = 8;
    const LINE_ALPHA: f32 = 0.45;
    let line = ColorF {
        a: LINE_ALPHA,
        ..WorkspacePalette::default().text
    };
    let photo = RectD {
        x: area.x + photo.x,
        y: area.y + photo.y,
        ..photo
    };
    context.push_clip(area);
    for part in grid_lines(photo, CELLS) {
        context.fill_rectangle(part, line);
    }
    // Pushed above; a failure would only surface at `EndDraw`, which reports it.
    let _ = context.pop_clip();
}

/// The crop frame: the rest of the photo darker, the frame, the lines of thirds and a mark at every edge and corner.
pub fn paint_crop(context: &mut dyn DrawContext, area: RectD, frame: &crop::Frame) {
    const DIM_ALPHA: f32 = 0.6;
    const THIRD_ALPHA: f32 = 0.35;
    const MARK_LENGTH: f64 = 18.0;
    const MARK_THICKNESS: f64 = 3.0;
    let palette = WorkspacePalette::default();
    let (photo, kept) = crop::frame_rects(area, frame);
    context.push_clip(area);
    let dim = ColorF {
        a: DIM_ALPHA,
        ..palette.bar
    };
    for part in [
        rect(photo.x, photo.y, photo.width, kept.y - photo.y),
        rect(photo.x, kept.bottom(), photo.width, photo.bottom() - kept.bottom()),
        rect(photo.x, kept.y, kept.x - photo.x, kept.height),
        rect(kept.right(), kept.y, photo.right() - kept.right(), kept.height),
    ] {
        if part.width > 0.0 && part.height > 0.0 {
            context.fill_rectangle(part, dim);
        }
    }
    let faint = ColorF {
        a: THIRD_ALPHA,
        ..palette.text
    };
    for third in [1.0, 2.0] {
        let (x, y) = (kept.x + kept.width * third / 3.0, kept.y + kept.height * third / 3.0);
        context.fill_rectangle(rect(x, kept.y, 1.0, kept.height), faint);
        context.fill_rectangle(rect(kept.x, y, kept.width, 1.0), faint);
    }
    context.draw_rectangle(kept, palette.text, 1.0);
    // Along one axis: from the edge inwards, or around the middle.
    let along = |start: f64, length: f64, edge: i8| {
        let mark = MARK_LENGTH.min(length);
        match edge {
            -1 => (start, mark),
            1 => (start + length - mark, mark),
            _ => (start + (length - mark) / 2.0, mark),
        }
    };
    let edge_line = |start: f64, length: f64, edge: i8| match edge {
        -1 => start - MARK_THICKNESS / 2.0,
        _ => start + length - MARK_THICKNESS / 2.0,
    };
    for part in CropPart::ALL {
        if part.horizontal != 0 {
            let (y, height) = along(kept.y, kept.height, part.vertical);
            let x = edge_line(kept.x, kept.width, part.horizontal);
            context.fill_rectangle(rect(x, y, MARK_THICKNESS, height), palette.text);
        }
        if part.vertical != 0 {
            let (x, width) = along(kept.x, kept.width, part.horizontal);
            let y = edge_line(kept.y, kept.height, part.vertical);
            context.fill_rectangle(rect(x, y, width, MARK_THICKNESS), palette.text);
        }
    }
    // Pushed above; a failure would only surface at `EndDraw`, which reports it.
    let _ = context.pop_clip();
}

/// The guide lines over the photo, with a square at each end. A line is a row of overlapping squares: their soft edges
/// add up, so one stroke or merged rectangles would not give the same pixels.
pub fn paint_guides(context: &mut dyn DrawContext, area: RectD, frame: &upright_guides::Frame) {
    const WIDTH: f64 = 2.0;
    const END: f64 = 8.0;
    /// More steps than a line across the screen needs.
    const MOST_STEPS: f64 = 8000.0;
    /// At least a pixel at 100 % and above: what the pixel-aligned clip can show outside `area`.
    const SLACK: f64 = 1.0;
    let accent = WorkspacePalette::default().accent;
    let photo = upright_guides::photo_rect(area, frame);
    context.push_clip(area);
    let square = |context: &mut dyn DrawContext, x: f64, y: f64, side: f64| {
        // Zoomed in, most of a line can be outside the clip, and each fill there still costs a draw call.
        let reach = side / 2.0 + SLACK;
        if x + reach > area.x && x - reach < area.right() && y + reach > area.y && y - reach < area.bottom() {
            context.fill_rectangle(rect(x - side / 2.0, y - side / 2.0, side, side), accent);
        }
    };
    for &(from, to) in &frame.lines {
        let (from, to) = (mask_overlay::point_on(photo, from), mask_overlay::point_on(photo, to));
        // Between 1 and `MOST_STEPS` (a NaN becomes 0).
        let steps = (to.x - from.x).hypot(to.y - from.y).ceil().clamp(1.0, MOST_STEPS) as u32;
        for step in 0..=steps {
            let t = f64::from(step) / f64::from(steps);
            square(
                context,
                from.x + (to.x - from.x) * t,
                from.y + (to.y - from.y) * t,
                WIDTH,
            );
        }
        square(context, from.x, from.y, END);
        square(context, to.x, to.y, END);
    }
    // Pushed above; a failure would only surface at `EndDraw`, which reports it.
    let _ = context.pop_clip();
}

/// The selected mask over the photo: its red picture, its lines as dots and its handles, and the ring of the brush
/// around `pointer`. Without `uploads` there is no picture.
pub fn paint_mask(
    context: &mut dyn DrawContext,
    area: RectD,
    frame: &mask_overlay::Frame,
    uploads: Option<&dyn ThumbnailUploads>,
    pointer: Option<PointD>,
) {
    /// Between two dots of a line, DIP.
    const DOT_STEP: f64 = 3.0;
    /// More dots than a line across the screen needs.
    const MOST_DOTS: f64 = 4000.0;
    const DOT: f64 = 1.5;
    const HANDLE: f64 = 8.0;
    let palette = WorkspacePalette::default();
    let photo = mask_overlay::photo_rect(area, frame);
    context.push_clip(area);
    if let Some(picture) = &frame.picture
        && let Some(image) = uploads.and_then(|uploads| uploads.image(&picture.0))
    {
        context.draw_image(image.as_ref(), photo, None, ImageInterpolation::Linear, 1.0);
    }
    for &(from, to) in &frame.lines {
        let (from, to) = (mask_overlay::point_on(photo, from), mask_overlay::point_on(photo, to));
        if !mask_overlay::line_reaches(area, from, to, DOT) {
            continue;
        }
        // Between 1 and `MOST_DOTS` (a NaN becomes 0).
        let steps = ((to.x - from.x).hypot(to.y - from.y) / DOT_STEP)
            .ceil()
            .clamp(1.0, MOST_DOTS) as u32;
        for step in 0..steps {
            let t = f64::from(step) / f64::from(steps);
            let (x, y) = (from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
            context.fill_rectangle(rect(x - DOT / 2.0, y - DOT / 2.0, DOT, DOT), palette.text);
        }
    }
    for &(_, at) in &frame.handles {
        let centre = mask_overlay::point_on(photo, at);
        let square = rect(centre.x - HANDLE / 2.0, centre.y - HANDLE / 2.0, HANDLE, HANDLE);
        context.fill_rectangle(square, palette.accent);
        context.draw_rectangle(square, palette.text, 1.0);
    }
    if let (Some(brush), Some(at)) = (frame.brush, pointer) {
        let radius = brush * photo.width;
        // Between 8 and `MOST_DOTS` (a NaN becomes 0).
        let steps = (std::f64::consts::TAU * radius / DOT_STEP).ceil().clamp(8.0, MOST_DOTS) as u32;
        for step in 0..steps {
            let (sin, cos) = (f64::from(step) / f64::from(steps) * std::f64::consts::TAU).sin_cos();
            let (x, y) = (at.x + radius * cos, at.y + radius * sin);
            context.fill_rectangle(rect(x - DOT / 2.0, y - DOT / 2.0, DOT, DOT), palette.text);
        }
    }
    // Pushed above; a failure would only surface at `EndDraw`, which reports it.
    let _ = context.pop_clip();
}

/// The item belongs to a panel of the side columns, where a button is filled.
fn on_side_panel(owner: u16) -> bool {
    PanelKind::from_owner(owner).map(PanelKind::slot).is_some_and(|slot| {
        !matches!(
            slot,
            Slot::Toolbar | Slot::FilterBar | Slot::Grid | Slot::Film | Slot::Photo
        )
    })
}

/// The fill of a button of a side panel.
fn button_fill(palette: &WorkspacePalette, enabled: bool, active: bool, hover: bool, pressed: bool) -> ColorF {
    if !enabled {
        ColorF {
            a: DISABLED_ALPHA,
            ..palette.button
        }
    } else if pressed {
        palette.button_pressed
    } else {
        match (active, hover) {
            (true, true) => palette.button_active_hover,
            (true, false) => palette.button_active,
            (false, true) => palette.button_hover,
            (false, false) => palette.button,
        }
    }
}

/// The text of an enabled button: the active greys are too light for the usual one.
fn button_ink(palette: &WorkspacePalette, active: bool, pressed: bool) -> ColorF {
    if active && !pressed {
        palette.bright
    } else {
        palette.text
    }
}

/// The fill and the text of a [`ItemKind::Primary`] button.
fn primary_colors(palette: &WorkspacePalette, enabled: bool, hover: bool, pressed: bool) -> (ColorF, ColorF) {
    let fill = if !enabled {
        ColorF {
            a: DISABLED_ALPHA,
            ..palette.primary
        }
    } else if pressed {
        palette.primary_pressed
    } else if hover {
        palette.primary_hover
    } else {
        palette.primary
    };
    let ink = ColorF {
        a: if enabled {
            palette.primary_text.a
        } else {
            DISABLED_ALPHA
        },
        ..palette.primary_text
    };
    (fill, ink)
}

/// How far along its way (0 the left end of the track, 1 the right) the block of an unknown progress is.
fn progress_position(phase: f64) -> f64 {
    1.0 - (2.0 * phase.clamp(0.0, 1.0) - 1.0).abs()
}

/// The track of a progress bar in `bounds` and the bar in it.
fn progress_rects(bounds: RectD, fraction: Option<f32>, phase: f64) -> (RectD, RectD) {
    let track = centred(bounds, bounds.width, PROGRESS_HEIGHT);
    let bar = match fraction {
        Some(share) => {
            let share = if share.is_nan() { 0.0 } else { share.clamp(0.0, 1.0) };
            rect(track.x, track.y, track.width * f64::from(share), track.height)
        }
        None => {
            let width = track.width * PROGRESS_UNKNOWN;
            let x = track.x + (track.width - width) * progress_position(phase);
            rect(x, track.y, width, track.height)
        }
    };
    (track, bar)
}

fn paint_item(
    context: &mut dyn DrawContext,
    item: &SceneItem,
    palette: &WorkspacePalette,
    classic: bool,
    (hover, pressed): (bool, bool),
    text: &dyn TextRenderer,
    phase: f64,
) {
    let tint = ColorF {
        a: HOVER_ALPHA,
        ..palette.text
    };
    let ink = ColorF {
        a: if item.enabled { palette.text.a } else { DISABLED_ALPHA },
        ..palette.text
    };
    // The background of a button.
    let active = match &item.kind {
        ItemKind::Button { active, .. } | ItemKind::Icon { active, .. } => Some(*active),
        ItemKind::Row { .. } => Some(false),
        _ => None,
    };
    // Frame, toolbar and filter bar buttons, icons and rows stay flat.
    let filled = !classic && matches!(item.kind, ItemKind::Button { .. }) && on_side_panel(item.id.owner);
    let label_ink = match active {
        Some(true) if item.enabled && !classic && (filled || hover) => button_ink(palette, true, pressed),
        _ => ink,
    };
    if let Some(active) = active {
        let fill = if active || pressed {
            let lighter = active && hover && !pressed && !classic;
            Some(ColorF {
                a: if lighter { ACTIVE_HOVER_ALPHA } else { 0.5 },
                ..palette.accent
            })
        } else {
            hover.then_some(tint)
        };
        if filled {
            let fill = button_fill(palette, item.enabled, active, hover, pressed);
            context.fill_rounded_rectangle(item.rect, BUTTON_RADIUS, fill);
        } else if classic {
            // Opaque: in Classic the switch button lies over the photo.
            context.fill_rounded_rectangle(item.rect, CLASSIC_RADIUS, palette.bar);
            if let Some(fill) = fill {
                context.fill_rounded_rectangle(item.rect, CLASSIC_RADIUS, fill);
            }
        } else if let Some(fill) = fill {
            context.fill_rectangle(item.rect, fill);
        }
    }
    match &item.kind {
        ItemKind::Button { text: label, .. } => paint_label(context, label, item.rect, label_ink, text),
        ItemKind::Row { text: label } => {
            let width = (item.rect.width - 2.0 * MARK_GAP).max(0.0);
            let inner = rect(item.rect.x + MARK_GAP, item.rect.y, width, item.rect.height);
            paint_line(context, label, inner, ink, text);
        }
        ItemKind::Icon { icon, .. } => paint_icon(context, *icon, item.rect, label_ink, text),
        ItemKind::Handle => {
            if hover || pressed {
                context.fill_rectangle(item.rect, tint);
            }
            let grip = if item.rect.width > item.rect.height {
                centred(item.rect, GRIP_LENGTH, GRIP_THICKNESS)
            } else {
                centred(item.rect, GRIP_THICKNESS, GRIP_LENGTH)
            };
            context.fill_rectangle(grip, palette.accent);
        }
        ItemKind::Label { text: label } => paint_line(context, label, item.rect, ink, text),
        ItemKind::Header { text: label, open } => {
            context.fill_rectangle(item.rect, palette.canvas);
            if hover && item.enabled {
                context.fill_rectangle(item.rect, tint);
            }
            let mark = rect(item.rect.x + MARK_GAP, item.rect.y, 8.0, item.rect.height);
            context.fill_rectangle(centred(mark, 8.0, 2.0), ink);
            if !open {
                context.fill_rectangle(centred(mark, 2.0, 8.0), ink);
            }
            let from = mark.right() + MARK_GAP;
            let title = rect(from, item.rect.y, (item.rect.right() - from).max(0.0), item.rect.height);
            paint_line(context, label, title, ink, text);
        }
        ItemKind::Check { text: label, checked } => {
            if hover && item.enabled {
                context.fill_rectangle(item.rect, tint);
            }
            let side = rect(item.rect.x, item.rect.y, CHECK_SIDE, item.rect.height);
            let square = centred(side, CHECK_SIDE, CHECK_SIDE);
            context.draw_rectangle(square, ink, 1.0);
            if *checked {
                context.fill_rectangle(centred(square, CHECK_SIDE - 4.0, CHECK_SIDE - 4.0), ink);
            }
            let from = side.right() + MARK_GAP;
            let name = rect(from, item.rect.y, (item.rect.right() - from).max(0.0), item.rect.height);
            paint_line(context, label, name, ink, text);
        }
        ItemKind::Slider { value, min, max } => {
            let lit = item.enabled && (hover || pressed);
            let track = centred(item.rect, item.rect.width, if lit { 3.0 } else { 2.0 });
            context.fill_rectangle(track, palette.accent);
            let share = if max > min { (value - min) / (max - min) } else { 0.0 };
            let share = if share.is_finite() { share.clamp(0.0, 1.0) } else { 0.0 };
            let x = item.rect.x + share * (item.rect.width - SLIDER_KNOB_WIDTH).max(0.0);
            let knob = if lit { palette.bright } else { ink };
            context.fill_rectangle(rect(x, item.rect.y, SLIDER_KNOB_WIDTH, item.rect.height), knob);
        }
        ItemKind::Star { filled } => {
            let glyph = if *filled { "\u{2605}" } else { "\u{2606}" };
            paint_label(context, glyph, item.rect, ink, text);
        }
        ItemKind::Swatch { rgb, active } => {
            let channel = |shift: u32| f32::from((rgb >> shift) as u8) / 255.0;
            let color = ColorF {
                r: channel(16),
                g: channel(8),
                b: channel(0),
                a: ink.a,
            };
            context.fill_rectangle(item.rect, color);
            if *active {
                context.draw_rectangle(item.rect, palette.text, 2.0);
            }
        }
        // The pictures, and the frame of a selected cell, are drawn over this by their own step.
        ItemKind::Thumbnail { current, marked, .. } => {
            context.fill_rectangle(item.rect, palette.canvas);
            if *marked || *current {
                context.draw_rectangle(item.rect, palette.accent, if *current { 2.0 } else { 1.0 });
            }
        }
        ItemKind::Histogram { bins } => paint_histogram(context, bins, item.rect, palette),
        ItemKind::CurveEditor {
            samples,
            points,
            selected,
            channel,
        } => {
            let color = curve_color(*channel, palette);
            paint_curve(context, samples, item.rect, color, palette);
            paint_curve_points(context, points, *selected, item.rect, color, palette);
        }
        ItemKind::Outline => context.draw_rectangle(item.rect, palette.text, 1.0),
        ItemKind::Primary { text: label } => {
            let (fill, ink) = primary_colors(palette, item.enabled, hover, pressed);
            context.fill_rounded_rectangle(item.rect, BUTTON_RADIUS, fill);
            paint_label(context, label, item.rect, ink, text);
        }
        ItemKind::Progress { fraction } => {
            let (track, bar) = progress_rects(item.rect, *fraction, phase);
            context.fill_rounded_rectangle(track, PROGRESS_RADIUS, palette.canvas);
            if bar.width > 0.0 {
                context.fill_rounded_rectangle(bar, PROGRESS_RADIUS, palette.primary);
            }
        }
        ItemKind::DragArea | ItemKind::PaintArea | ItemKind::CropPart(_) => {}
    }
}

/// The four curves as columns, drawn over each other.
fn paint_histogram(context: &mut dyn DrawContext, bins: &HistogramBins, bounds: RectD, palette: &WorkspacePalette) {
    context.fill_rectangle(bounds, palette.canvas);
    let channel = |r: f32, g: f32, b: f32| ColorF { r, g, b, a: 0.5 };
    let width = bounds.width / 256.0;
    for (curve, color) in [
        (&bins.luma, channel(0.8, 0.8, 0.8)),
        (&bins.red, channel(0.9, 0.2, 0.2)),
        (&bins.green, channel(0.2, 0.8, 0.2)),
        (&bins.blue, channel(0.3, 0.4, 0.9)),
    ] {
        let mut x = bounds.x;
        for &value in curve {
            let height = f64::from(value.clamp(0.0, 1.0)) * bounds.height;
            if height > 0.0 {
                context.fill_rectangle(rect(x, bounds.bottom() - height, width, height), color);
            }
            x += width;
        }
    }
}

/// The colour of the curve of `channel`; the channels have the tints of the histogram.
fn curve_color(channel: CurveChannel, palette: &WorkspacePalette) -> ColorF {
    let tint = |r: f32, g: f32, b: f32| ColorF { r, g, b, a: 1.0 };
    match channel {
        CurveChannel::All => palette.text,
        CurveChannel::Red => tint(0.9, 0.2, 0.2),
        CurveChannel::Green => tint(0.2, 0.8, 0.2),
        CurveChannel::Blue => tint(0.3, 0.4, 0.9),
    }
}

/// The graph: the diagonal of the neutral curve dotted, and over it the curve.
fn paint_curve(
    context: &mut dyn DrawContext,
    samples: &[f32; 256],
    bounds: RectD,
    color: ColorF,
    palette: &WorkspacePalette,
) {
    context.fill_rectangle(bounds, palette.canvas);
    let bounds = curve::plot(bounds);
    for step in 1..16 {
        let share = f64::from(step) / 16.0;
        let dot = rect(
            bounds.x + share * bounds.width - 1.0,
            bounds.bottom() - share * bounds.height - 1.0,
            2.0,
            2.0,
        );
        context.fill_rectangle(dot, palette.accent);
    }
    let width = bounds.width / 256.0;
    let y_of = |value: f32| bounds.bottom() - f64::from(value.clamp(0.0, 1.0)) * bounds.height;
    let mut x = bounds.x;
    let mut before = y_of(samples[0]);
    // One short upright piece per level, from the level before it: also a curve that falls steeply has no gap.
    for &value in samples {
        let y = y_of(value);
        let top = (y.min(before) - 1.0).max(bounds.y);
        let bottom = (y.max(before) + 1.0).min(bounds.bottom());
        let reach = (width + 1.0).min(bounds.right() - x);
        context.fill_rectangle(rect(x, top, reach, (bottom - top).max(0.0)), color);
        before = y;
        x += width;
    }
}

/// The points of the curve as squares, the selected one larger in the accent colour.
fn paint_curve_points(
    context: &mut dyn DrawContext,
    points: &[CurvePoint],
    selected: Option<usize>,
    bounds: RectD,
    color: ColorF,
    palette: &WorkspacePalette,
) {
    const POINT: f64 = 6.0;
    const SELECTED: f64 = 10.0;
    let share = |value: u16| f64::from(value) / f64::from(CURVE_UNIT);
    let bounds = curve::plot(bounds);
    for (index, &(input, output)) in points.iter().enumerate() {
        let chosen = selected == Some(index);
        let side = if chosen { SELECTED } else { POINT };
        let square = rect(
            bounds.x + share(input) * bounds.width - side / 2.0,
            bounds.bottom() - share(output) * bounds.height - side / 2.0,
            side,
            side,
        );
        if chosen {
            context.fill_rectangle(square, palette.accent);
            context.draw_rectangle(square, palette.text, 1.0);
        } else {
            context.fill_rectangle(square, color);
        }
    }
}

/// One line from the left edge of `bounds`, cut off with an ellipsis.
fn paint_line(context: &mut dyn DrawContext, label: &str, bounds: RectD, color: ColorF, text: &dyn TextRenderer) {
    let style = TextStyle::default();
    let Ok(layout) = text.create_layout(label, &style, bounds.width, TextTrimming::CharacterEllipsis) else {
        return;
    };
    let origin = PointD {
        x: bounds.x,
        y: bounds.y + (bounds.height - layout.size().height) / 2.0,
    };
    context.push_clip(bounds);
    let _ = context.draw_text(layout.as_ref(), origin, color);
    // The clip was pushed above; a failure would only surface at `EndDraw`, which reports it.
    let _ = context.pop_clip();
}

/// One centred line, clipped to `bounds`. A layout or draw failure leaves the button without its name.
fn paint_label(context: &mut dyn DrawContext, label: &str, bounds: RectD, color: ColorF, text: &dyn TextRenderer) {
    paint_centred(context, label, &TextStyle::default(), bounds, color, text);
}

fn paint_centred(
    context: &mut dyn DrawContext,
    label: &str,
    style: &TextStyle,
    bounds: RectD,
    color: ColorF,
    text: &dyn TextRenderer,
) {
    let Ok(layout) = text.create_layout(label, style, f64::INFINITY, TextTrimming::None) else {
        return;
    };
    let size = layout.size();
    let origin = PointD {
        x: bounds.x + (bounds.width - size.width) / 2.0,
        y: bounds.y + (bounds.height - size.height) / 2.0,
    };
    context.push_clip(bounds);
    let _ = context.draw_text(layout.as_ref(), origin, color);
    // The clip was pushed above; a failure would only surface at `EndDraw`, which reports it.
    let _ = context.pop_clip();
}

/// Icons made of rectangles; the folder and the gear are the glyphs of the Windows icon font that the toolbar uses.
fn paint_icon(context: &mut dyn DrawContext, icon: IconKind, bounds: RectD, color: ColorF, text: &dyn TextRenderer) {
    let mut glyph = |glyph: &str| {
        let style = TextStyle {
            font_family: look::icon_font_family(Theme::IosDark).to_owned(),
            font_size_dip: GLYPH_SIZE,
            bold: false,
        };
        paint_centred(context, glyph, &style, bounds, color, text);
    };
    match icon {
        IconKind::OpenFolder => glyph(IOS_OPEN_FOLDER_GLYPH),
        IconKind::Settings => glyph(IOS_SETTINGS_GLYPH),
        // Three dots, one above the other.
        IconKind::Tools => {
            let all = centred(bounds, 3.0, 15.0);
            for dy in [0.0, 6.0, 12.0] {
                context.fill_rectangle(rect(all.x, all.y + dy, 3.0, 3.0), color);
            }
        }
        // A frame with two side bars and a bottom strip.
        IconKind::Switch => {
            let outer = centred(bounds, 18.0, 14.0);
            context.draw_rectangle(outer, color, 1.0);
            let bar = |x: f64| rect(x, outer.y + 2.0, 3.0, 6.0);
            context.fill_rectangle(bar(outer.x + 2.0), color);
            context.fill_rectangle(bar(outer.right() - 5.0), color);
            context.fill_rectangle(rect(outer.x + 2.0, outer.bottom() - 5.0, outer.width - 4.0, 3.0), color);
        }
        // Four tiles.
        IconKind::Library => {
            let all = centred(bounds, 14.0, 14.0);
            for (dx, dy) in [(0.0, 0.0), (8.0, 0.0), (0.0, 8.0), (8.0, 8.0)] {
                context.fill_rectangle(rect(all.x + dx, all.y + dy, 6.0, 6.0), color);
            }
        }
        // Three slider tracks with their knobs.
        IconKind::Develop => {
            let all = centred(bounds, 16.0, 16.0);
            for (row, knob) in [(1.0, 10.0), (7.0, 3.0), (13.0, 8.0)] {
                context.fill_rectangle(rect(all.x, all.y + row, all.width, 2.0), color);
                context.fill_rectangle(rect(all.x + knob, all.y + row - 2.0, 3.0, 6.0), color);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use pr_app::services::render::{GpuImage, RenderError, TextLayout};

    use super::*;
    use crate::render::surface::D2dRenderSurface;

    /// WCAG contrast of two opaque greys.
    fn contrast(a: ColorF, b: ColorF) -> f64 {
        let luminance = |color: ColorF| {
            assert!(color.r == color.g && color.g == color.b && color.a == 1.0, "{color:?}");
            let level = f64::from(color.r);
            if level <= 0.040_45 {
                level / 12.92
            } else {
                ((level + 0.055) / 1.055).powf(2.4)
            }
        };
        let (a, b) = (luminance(a), luminance(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn every_state_of_a_panel_button_has_its_own_fill() {
        let palette = WorkspacePalette::default();
        let fill = |enabled, active, hover, pressed| button_fill(&palette, enabled, active, hover, pressed);
        let states = [
            fill(false, false, false, false),
            fill(true, false, false, true),
            fill(true, true, true, false),
            fill(true, true, false, false),
            fill(true, false, true, false),
            fill(true, false, false, false),
        ];
        for (index, state) in states.iter().enumerate() {
            assert!(!states[index + 1..].contains(state), "{index}: {state:?}");
        }
        assert_eq!(fill(false, true, true, true), states[0], "disabled comes first");
        assert_eq!(fill(true, true, true, true), states[1], "then pressed");
    }

    #[test]
    fn the_text_of_an_enabled_button_stands_out_from_its_fill() {
        let palette = WorkspacePalette::default();
        for active in [false, true] {
            for hover in [false, true] {
                for pressed in [false, true] {
                    let fill = button_fill(&palette, true, active, hover, pressed);
                    let ratio = contrast(button_ink(&palette, active, pressed), fill);
                    assert!(ratio >= 4.5, "{active} {hover} {pressed}: {ratio}");
                }
            }
        }
        for (hover, pressed) in [(false, false), (true, false), (false, true)] {
            let (fill, ink) = primary_colors(&palette, true, hover, pressed);
            let ratio = contrast(ink, fill);
            assert!(ratio >= 4.5, "{hover} {pressed}: {ratio}");
        }
    }

    #[test]
    fn a_progress_bar_is_as_wide_as_its_share() {
        let bounds = rect(10.0, 20.0, 200.0, 24.0);
        for (share, width) in [(0.0, 0.0), (0.5, 100.0), (1.0, 200.0), (2.0, 200.0), (f32::NAN, 0.0)] {
            let (track, bar) = progress_rects(bounds, Some(share), 0.0);
            assert_eq!(track, rect(10.0, 30.0, 200.0, 4.0));
            assert_eq!(bar, rect(10.0, 30.0, width, 4.0), "{share}");
        }
        let still = progress_rects(bounds, None, PROGRESS_STILL_PHASE).1;
        assert_eq!(still, rect(80.0, 30.0, 60.0, 4.0));
    }

    #[test]
    fn the_block_of_an_unknown_progress_goes_to_and_fro() {
        for (phase, position) in [(0.0, 0.0), (0.5, 1.0), (1.0, 0.0)] {
            assert_eq!(progress_position(phase), position, "{phase}");
        }
        let bounds = rect(10.0, 20.0, 200.0, 24.0);
        assert_eq!(progress_rects(bounds, None, 0.0).1, rect(10.0, 30.0, 60.0, 4.0));
        assert_eq!(progress_rects(bounds, None, 0.5).1, rect(150.0, 30.0, 60.0, 4.0));
    }

    #[test]
    fn only_the_side_columns_fill_their_buttons() {
        assert!(on_side_panel(PanelKind::Develop.owner()));
        assert!(on_side_panel(PanelKind::Filters.owner()));
        assert!(on_side_panel(PanelKind::Export.owner()));
        assert!(!on_side_panel(PanelKind::ToolSort.owner()));
        assert!(!on_side_panel(PanelKind::FilterBar.owner()));
        // The frame's own items.
        assert!(!on_side_panel(1));
    }

    /// The guide lines with no square left out: what [`paint_guides`] has to look like.
    fn every_square(context: &mut dyn DrawContext, area: RectD, frame: &upright_guides::Frame) {
        let accent = WorkspacePalette::default().accent;
        let photo = upright_guides::photo_rect(area, frame);
        context.push_clip(area);
        let mut square = |x: f64, y: f64, side: f64| {
            context.fill_rectangle(rect(x - side / 2.0, y - side / 2.0, side, side), accent);
        };
        for &(from, to) in &frame.lines {
            let (from, to) = (mask_overlay::point_on(photo, from), mask_overlay::point_on(photo, to));
            let steps = (to.x - from.x).hypot(to.y - from.y).ceil().clamp(1.0, 8000.0) as u32;
            for step in 0..=steps {
                let t = f64::from(step) / f64::from(steps);
                square(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t, 2.0);
            }
            square(from.x, from.y, 8.0);
            square(to.x, to.y, 8.0);
        }
        context.pop_clip().unwrap();
    }

    /// An image area away from the origin and off the pixel grid, under a photo zoomed to twice its width: lines
    /// across it, lines that run beside each edge (partly in, just out) and ends outside.
    fn zoomed_guides() -> (RectD, upright_guides::Frame) {
        let area = rect(40.3, 30.7, 150.0, 110.0);
        let photo = rect(-75.0, -55.0, 300.0, 220.0);
        // A point of the area's coordinates as fractions of the photo.
        let at = |x: f64, y: f64| PointD {
            x: (x - area.x - photo.x) / photo.width,
            y: (y - area.y - photo.y) / photo.height,
        };
        let mut lines = vec![(at(0.0, 0.0), at(260.0, 190.0)), (at(5.0, 180.0), at(250.0, 3.0))];
        for off in [-1.9, -1.25, -0.6, 0.0, 0.6, 1.25, 1.9] {
            let (from, to) = (60.0 + off * 20.0, 80.0 + off * 20.0);
            lines.push((at(from, area.y + off), at(to, area.y + off)));
            lines.push((at(from, area.bottom() + off), at(to, area.bottom() + off)));
            lines.push((at(area.x + off, from), at(area.x + off, to)));
            lines.push((at(area.right() + off, from), at(area.right() + off, to)));
        }
        let target = pr_app::workspace::panels::develop::Target {
            photo: String::new(),
            folder_epoch: 0,
            gesture: 0,
        };
        (area, upright_guides::Frame { target, photo, lines })
    }

    #[test]
    fn paint_guides_zoomed_past_the_area_keeps_the_pixels_of_every_square() {
        type Paint = fn(&mut dyn DrawContext, RectD, &upright_guides::Frame);
        let (area, frame) = zoomed_guides();
        for dpi in [1.0, 1.25, 1.5, 2.0] {
            let mut surface = D2dRenderSurface::create_offscreen_surface(400, 300, dpi, false).unwrap();
            let mut draw = |paint: Paint| {
                let context = surface.begin_draw_context().unwrap();
                DrawContext::clear(context, WorkspacePalette::default().canvas);
                paint(context, area, &frame);
                let pixels = DrawContext::try_read_pixels(context).unwrap().unwrap();
                surface.end_draw_and_present().unwrap();
                pixels.bytes().unwrap().to_vec()
            };
            let (all, painted) = (draw(every_square), draw(paint_guides));
            let empty = draw(|_, _, _| {});
            assert!(all != empty, "nothing drawn at {dpi}");
            assert!(all == painted, "pixels differ at {dpi}");
        }
    }

    #[test]
    fn paint_guides_zoomed_past_the_area_fills_only_the_squares_near_it() {
        let (area, frame) = zoomed_guides();
        let (mut all, mut painted) = (Fills::default(), Fills::default());
        every_square(&mut all, area, &frame);
        paint_guides(&mut painted, area, &frame);
        // Within a pixel of the area; the rest is left out.
        let near: Vec<RectD> = all
            .0
            .iter()
            .copied()
            .filter(|fill| {
                fill.right() + 1.0 > area.x
                    && fill.x - 1.0 < area.right()
                    && fill.bottom() + 1.0 > area.y
                    && fill.y - 1.0 < area.bottom()
            })
            .collect();
        assert!(near.len() < all.0.len() * 3 / 4, "{} of {}", near.len(), all.0.len());
        assert_eq!(painted.0, near);
    }

    /// Keeps the filled rectangles.
    #[derive(Default)]
    struct Fills(Vec<RectD>);

    impl DrawContext for Fills {
        fn clear(&mut self, _: ColorF) {}
        fn draw_image(&mut self, _: &dyn GpuImage, _: RectD, _: Option<RectD>, _: ImageInterpolation, _: f32) {}
        fn fill_rectangle(&mut self, rect: RectD, _: ColorF) {
            self.0.push(rect);
        }
        fn fill_rounded_rectangle(&mut self, _: RectD, _: f64, _: ColorF) {}
        fn draw_rectangle(&mut self, _: RectD, _: ColorF, _: f64) {}
        fn draw_text(&mut self, _: &dyn TextLayout, _: PointD, _: ColorF) -> Result<(), RenderError> {
            Ok(())
        }
        fn push_clip(&mut self, _: RectD) {}
        fn pop_clip(&mut self) -> Result<(), RenderError> {
            Ok(())
        }
        fn push_opacity(&mut self, _: f32) {}
        fn pop_opacity(&mut self) -> Result<(), RenderError> {
            Ok(())
        }
        fn try_read_pixels(&mut self) -> Result<Option<PixelBuffer>, RenderError> {
            Ok(None)
        }
    }
}
