//! The pictures and badges of the workspace cells (ADR-D-2026-12-24, plan section 1.8, step W7), drawn over the empty
//! cells of the scene. Painting reads the snapshot only: no file and no view model. Thumbnails are uploaded whole into
//! their own small GPU cache, at most [`MAX_UPLOADS_PER_FRAME`] in one frame.

use std::rc::Rc;

use pr_app::input::primitives::{PointD, RectD};
use pr_app::services::render::gpu_image::{GpuImage, GpuImageCache};
use pr_app::services::render::{ColorF, DrawContext, TextRenderer, TextStyle, TextTrimming};
use pr_app::viewport::render_geometry::{ImageInterpolation, color_from_rgb};
use pr_app::workspace::palette::WorkspacePalette;
use pr_app::workspace::panels::filmstrip::Cell;
use pr_app::workspace::scene::{ItemKind, Scene};
use pr_core::metadata::{Flag, Label};
use pr_imaging::pixels::PixelBuffer;

use crate::render::image_cache::upload::{BitmapDevice, D2dGpuImageCache};

/// Thumbnails uploaded to the GPU in one frame at most.
pub const MAX_UPLOADS_PER_FRAME: usize = 12;
/// Space around the picture, where the selection frame shows.
pub const INSET: f64 = 3.0;
/// Height of the badge rows.
const BADGE_HEIGHT: f64 = 14.0;
/// Side of the label and survey marks.
const MARK: f64 = 8.0;
/// The star badge of 0 to 5 stars.
const STARS: [&str; 6] = [
    "",
    "\u{2605}",
    "\u{2605}\u{2605}",
    "\u{2605}\u{2605}\u{2605}",
    "\u{2605}\u{2605}\u{2605}\u{2605}",
    "\u{2605}\u{2605}\u{2605}\u{2605}\u{2605}",
];

/// The GPU side of the thumbnails (tests use a fake).
pub trait ThumbnailUploads {
    fn is_uploaded(&self, pixel_buffer_id: i64) -> bool;
    /// The image of `pixels`, uploaded now if it is not; `None` when it cannot be.
    fn image(&self, pixels: &PixelBuffer) -> Option<Rc<dyn GpuImage>>;
    /// Replaces the set of pictures that stay uploaded even over the budget. Ids not uploaded yet may be among them.
    fn retain(&self, ids: &[i64]);
}

impl<D: BitmapDevice + 'static> ThumbnailUploads for D2dGpuImageCache<D> {
    fn is_uploaded(&self, pixel_buffer_id: i64) -> bool {
        self.inner().contains(pixel_buffer_id)
    }

    fn image(&self, pixels: &PixelBuffer) -> Option<Rc<dyn GpuImage>> {
        // A failed upload leaves the cell empty; the next frame tries again.
        self.get_or_upload(pixels).ok()
    }

    fn retain(&self, ids: &[i64]) {
        // Only a disposed cache refuses, and then there is nothing left to keep.
        let _ = self.inner().retain(ids);
    }
}

/// The pictures of the cells on screen, of the grid and the filmstrip together: what one `retain` has to name. Without
/// it a cache smaller than the screen evicts pictures that the same frame still draws, and never stops uploading.
pub fn visible_pixel_ids(grid: &[Cell], film: &[Cell]) -> Vec<i64> {
    grid.iter()
        .chain(film)
        .filter_map(|cell| cell.pixels.as_ref().map(|pixels| pixels.id()))
        .collect()
}

/// The cell of photo `index`. The cells of a panel are a run of the list, so its place is tried first.
fn cell_at(cells: &[Cell], index: u32) -> Option<&Cell> {
    let first = cells.first()?.index;
    index
        .checked_sub(first)
        .and_then(|offset| cells.get(usize::try_from(offset).ok()?))
        .filter(|cell| cell.index == index)
        .or_else(|| cells.iter().find(|cell| cell.index == index))
}

/// Where a picture of `width` x `height` pixels lies in `cell`: inside the inset, centred, with its aspect.
pub fn picture_rect(cell: RectD, width: i32, height: i32) -> RectD {
    let room_width = (cell.width - 2.0 * INSET).max(0.0);
    let room_height = (cell.height - 2.0 * INSET).max(0.0);
    let (width, height) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let scale = (room_width / width).min(room_height / height);
    let (width, height) = (width * scale, height * scale);
    RectD {
        x: cell.x + (cell.width - width) / 2.0,
        y: cell.y + (cell.height - height) / 2.0,
        width,
        height,
    }
}

fn label_color(label: &Label) -> ColorF {
    let (r, g, b) = match label {
        Label::Red => (0xD9, 0x4A, 0x4A),
        Label::Yellow => (0xD9, 0xC2, 0x4A),
        Label::Green => (0x4A, 0xB3, 0x4A),
        Label::Blue => (0x4A, 0x78, 0xD9),
        Label::Custom(_) => (0xA0, 0xA0, 0xA0),
    };
    color_from_rgb(r, g, b, 0xFF)
}

/// A badge glyph on a shade at `at`, kept left of `right`.
fn draw_glyph(
    context: &mut dyn DrawContext,
    at: PointD,
    right: f64,
    value: &str,
    shade: ColorF,
    ink: ColorF,
    text: &dyn TextRenderer,
) {
    let Ok(layout) = text.create_layout(value, &TextStyle::default(), f64::INFINITY, TextTrimming::None) else {
        return;
    };
    let size = layout.size();
    let x = at.x.min(right - size.width);
    context.fill_rectangle(
        RectD {
            x,
            y: at.y,
            width: size.width,
            height: BADGE_HEIGHT,
        },
        shade,
    );
    let origin = PointD {
        x,
        y: at.y + (BADGE_HEIGHT - size.height) / 2.0,
    };
    // A layout of another renderer is the only failure; the cell then has no glyph.
    let _ = context.draw_text(layout.as_ref(), origin, ink);
}

/// Draws the pictures and badges of the `cells` of the panel `owner` in `scene`. `budget`: the uploads left in this
/// frame. True when an upload was left for the next frame.
pub fn paint(
    context: &mut dyn DrawContext,
    scene: &Scene,
    owner: u16,
    cells: &[Cell],
    uploads: &dyn ThumbnailUploads,
    text: &dyn TextRenderer,
    budget: &mut usize,
) -> bool {
    let palette = WorkspacePalette::default();
    let mut waiting = false;
    for (item, clip) in scene.items() {
        if item.id.owner != owner || !matches!(item.kind, ItemKind::Thumbnail { .. }) {
            continue;
        }
        let Some(cell) = cell_at(cells, item.id.index) else {
            continue;
        };
        if let Some(clip) = clip {
            let r = item.rect;
            if r.right() <= clip.x || r.x >= clip.right() || r.bottom() <= clip.y || r.y >= clip.bottom() {
                continue;
            }
            context.push_clip(clip);
        }
        if let Some(pixels) = &cell.pixels {
            let new = !uploads.is_uploaded(pixels.id());
            if new && *budget == 0 {
                waiting = true;
            } else if let Some(image) = uploads.image(pixels) {
                *budget = budget.saturating_sub(usize::from(new));
                let destination = picture_rect(item.rect, pixels.width(), pixels.height());
                context.draw_image(image.as_ref(), destination, None, ImageInterpolation::Linear, 1.0);
            }
        }
        if let ItemKind::Thumbnail {
            selected: true,
            current,
            ..
        } = item.kind
        {
            paint_selection(context, item.rect, current, &palette);
        }
        paint_badges(context, item.rect, cell, &palette, text);
        if clip.is_some() {
            // Pushed above; a failure would only surface at `EndDraw`, which reports it.
            let _ = context.pop_clip();
        }
    }
    waiting
}

/// The wash and frame of a selected cell, over the picture so that they show on a photo that fills it. The current
/// photo is always one of the set: only the colour of its frame tells it apart.
pub fn paint_selection(context: &mut dyn DrawContext, cell: RectD, current: bool, palette: &WorkspacePalette) {
    let wash = ColorF {
        a: 0.25,
        ..palette.accent
    };
    context.fill_rectangle(cell, wash);
    let frame = if current { palette.text } else { palette.accent };
    context.draw_rectangle(cell, frame, 2.0);
}

pub(crate) fn paint_badges(
    context: &mut dyn DrawContext,
    cell: RectD,
    data: &Cell,
    palette: &WorkspacePalette,
    text: &dyn TextRenderer,
) {
    let badge = &data.badge;
    let left = cell.x + INSET;
    let right = cell.right() - INSET;
    let top = cell.y + INSET;
    let bottom = cell.bottom() - INSET - BADGE_HEIGHT;
    let shade = ColorF {
        a: 0.7,
        ..palette.canvas
    };
    let mut glyph = |x: f64, y: f64, value: &str| {
        draw_glyph(&mut *context, PointD { x, y }, right, value, shade, palette.text, text);
    };
    match badge.flag {
        Some(Flag::Picked) => glyph(left, top, "\u{2691}"),
        Some(Flag::Rejected) => glyph(left, top, "\u{2715}"),
        Some(Flag::Unflagged) | None => {}
    }
    if badge.stars > 0 {
        glyph(left, bottom, STARS[usize::from(badge.stars.min(5))]);
    }
    if badge.edited {
        glyph(right, bottom, "\u{25d1}");
    }
    if badge.raw_pending {
        // The preview, not yet developed from the sensor data.
        glyph(left, bottom - BADGE_HEIGHT, "RAW\u{2026}");
    }
    if badge.quick {
        glyph(right, bottom - BADGE_HEIGHT, "\u{25c6}");
    }
    if let Some(label) = &badge.label {
        let square = RectD {
            x: right - MARK,
            y: top,
            width: MARK,
            height: MARK,
        };
        context.fill_rectangle(square, label_color(label));
    }
    if badge.marked {
        let square = RectD {
            x: cell.x + (cell.width - MARK) / 2.0,
            y: top,
            width: MARK,
            height: MARK,
        };
        context.fill_rectangle(square, palette.text);
    }
}
