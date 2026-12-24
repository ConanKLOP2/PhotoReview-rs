//! Drawing of the workspace frame: panel backgrounds and the items of its scene, in client coordinates, with the fixed
//! colours of [`WorkspacePalette`]. The image area is never painted here.

use pr_app::input::primitives::{PointD, RectD};
use pr_app::services::render::{ColorF, DrawContext, TextRenderer, TextStyle, TextTrimming};
use pr_app::workspace::layout::{FILMSTRIP_HEADER, WorkspaceLayout};
use pr_app::workspace::palette::WorkspacePalette;
use pr_app::workspace::scene::{IconKind, ItemKind, Scene, SceneItem, WidgetId};

/// Length and thickness of the grip mark of a handle.
const GRIP_LENGTH: f64 = 24.0;
const GRIP_THICKNESS: f64 = 2.0;
/// Alpha of the hover tint and of a disabled label.
const HOVER_ALPHA: f32 = 0.15;
const DISABLED_ALPHA: f32 = 0.4;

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

/// Draws the frame. `layout` is `None` in Classic (only the switch button is in `scene` then).
pub fn paint(
    context: &mut dyn DrawContext,
    layout: Option<&WorkspaceLayout>,
    scene: &Scene,
    hover: Option<WidgetId>,
    pressed: Option<WidgetId>,
    text: &dyn TextRenderer,
) {
    let palette = WorkspacePalette::default();
    if let Some(layout) = layout {
        let parts = [
            layout.top_bar,
            layout.left_strip,
            layout.right_strip,
            layout.left,
            layout.right,
            layout.tool_bar,
            layout.filmstrip,
        ];
        for part in parts.into_iter().flatten() {
            context.fill_rectangle(part, palette.panel);
        }
        if let Some(film) = layout.filmstrip {
            let line = rect(film.x, film.y + FILMSTRIP_HEADER, film.width, 1.0);
            context.fill_rectangle(line, palette.canvas);
        }
    }
    for (item, _) in scene.items() {
        paint_item(
            context,
            item,
            &palette,
            hover == Some(item.id),
            pressed == Some(item.id),
            text,
        );
    }
}

fn paint_item(
    context: &mut dyn DrawContext,
    item: &SceneItem,
    palette: &WorkspacePalette,
    hover: bool,
    pressed: bool,
    text: &dyn TextRenderer,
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
    if let ItemKind::Button { active, .. } | ItemKind::Icon { active, .. } = &item.kind {
        // Opaque: in Classic the switch button lies over the photo.
        context.fill_rectangle(item.rect, palette.panel);
        if *active || pressed {
            let accent = ColorF {
                a: 0.5,
                ..palette.accent
            };
            context.fill_rectangle(item.rect, accent);
        } else if hover {
            context.fill_rectangle(item.rect, tint);
        }
    }
    match &item.kind {
        ItemKind::Button { text: label, .. } => paint_label(context, label, item.rect, ink, text),
        ItemKind::Icon { icon, .. } => paint_icon(context, *icon, item.rect, ink),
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
        // Panel contents come with the later steps.
        ItemKind::Label { .. }
        | ItemKind::Check { .. }
        | ItemKind::Slider { .. }
        | ItemKind::Star { .. }
        | ItemKind::Thumbnail { .. }
        | ItemKind::Histogram
        | ItemKind::Header { .. } => {}
    }
}

/// One centred line, clipped to `bounds`. A layout or draw failure leaves the button without its name.
fn paint_label(context: &mut dyn DrawContext, label: &str, bounds: RectD, color: ColorF, text: &dyn TextRenderer) {
    let Ok(layout) = text.create_layout(label, &TextStyle::default(), f64::INFINITY, TextTrimming::None) else {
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

/// Icons made of rectangles.
fn paint_icon(context: &mut dyn DrawContext, icon: IconKind, bounds: RectD, color: ColorF) {
    match icon {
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
