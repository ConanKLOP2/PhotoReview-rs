//! Rust-only (no C# counterpart): the thumbnail grid of the second window. The view model lays it out
//! (`MainViewModel::second_grid_layout`); this draws the cells of that snapshot with a GPU cache of its own.

use std::rc::Rc;

use pr_app::input::primitives::SizeD;
use pr_app::services::render::{DrawContext, TextRenderer};
use pr_app::viewport::render_geometry::ImageInterpolation;
use pr_app::workspace::palette::WorkspacePalette;
use pr_app::workspace::panels::filmstrip::Cell;

use crate::host::main_window::core::WindowImageCache;
use crate::render::image_cache::policy::{DEFAULT_STRIPE_BYTES, StripeScheduler, StripeToken};
use crate::render::image_cache::upload::{D2dGpuImageCache, DEFAULT_GUTTER, ResourcesBitmapDevice};
use crate::shell_workspace::thumbs::{
    MAX_UPLOADS_PER_FRAME, ThumbnailUploads, paint_badges, paint_selection, picture_rect, visible_pixel_ids,
};

/// GPU memory for the thumbnails of the grid.
const GRID_GPU_BUDGET: i64 = 96 * 1024 * 1024;

/// Thumbnails are uploaded whole: there is nothing to prefetch.
struct NoStripes;

impl StripeScheduler for NoStripes {
    fn schedule_stripe(&self, _token: StripeToken) {}
}

/// The thumbnail cache of the grid; `None` when it cannot be made.
pub(super) fn thumbnail_cache(device: Rc<ResourcesBitmapDevice>) -> Option<Rc<WindowImageCache>> {
    D2dGpuImageCache::with_options(
        device,
        Rc::new(NoStripes),
        GRID_GPU_BUDGET,
        DEFAULT_STRIPE_BYTES,
        None,
        DEFAULT_GUTTER,
    )
    .ok()
    .map(Rc::new)
}

/// Draws the cells on screen: picture, the mark of the current (and of a selected) photo, badges. True when an upload
/// was left for the next frame.
pub(super) fn draw(
    context: &mut dyn DrawContext,
    client: SizeD,
    cells: &[Cell],
    uploads: &dyn ThumbnailUploads,
    text: &dyn TextRenderer,
) -> bool {
    uploads.retain(&visible_pixel_ids(cells, &[]));
    let palette = WorkspacePalette::default();
    let mut budget = MAX_UPLOADS_PER_FRAME;
    let mut waiting = false;
    for cell in cells {
        if cell.rect.bottom() <= 0.0 || cell.rect.y >= client.height {
            continue;
        }
        if let Some(pixels) = &cell.pixels {
            let new = !uploads.is_uploaded(pixels.id());
            if new && budget == 0 {
                waiting = true;
            } else if let Some(image) = uploads.image(pixels) {
                budget = budget.saturating_sub(usize::from(new));
                let destination = picture_rect(cell.rect, pixels.width(), pixels.height());
                context.draw_image(image.as_ref(), destination, None, ImageInterpolation::Linear, 1.0);
            }
        }
        if cell.current || cell.selected {
            paint_selection(context, cell.rect, cell.current, &palette);
        }
        paint_badges(context, cell.rect, cell, &palette, text);
    }
    waiting
}
