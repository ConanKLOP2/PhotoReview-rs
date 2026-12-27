//! The painter of the second window. For now it only clears.

use std::rc::Rc;
use std::sync::Arc;

use pr_app::services::render::DrawContext;
use pr_app::services::render::text::TextRenderer;
use pr_imaging::pixels::PixelBuffer;

use super::{SecondFrame, SecondPainter};
use crate::host::frame_clock::base::HostFrameClock;
use crate::host::main_window::core::{WindowImageCache, canvas_color};
use crate::shell_viewing::composer::ScheduleOnUi;

struct ClearingPainter;

impl SecondPainter for ClearingPainter {
    fn set_picture(&self, _picture: Option<Arc<PixelBuffer>>, _is_file_change: bool) {}

    fn draw(&self, context: &mut dyn DrawContext, _frame: &SecondFrame) {
        context.clear(canvas_color());
    }

    fn retained_ids(&self) -> Vec<i64> {
        Vec::new()
    }

    fn clear(&self) {}

    fn dispose(&self) {}
}

/// The painter over the second window's own GPU `cache`, its frame clock, its repaint request, its UI timer and its text renderer.
pub fn create(
    _cache: Rc<WindowImageCache>,
    _clock: Rc<dyn HostFrameClock>,
    _invalidate: Rc<dyn Fn()>,
    _schedule_on_ui: ScheduleOnUi,
    _text: Rc<dyn TextRenderer>,
) -> Rc<dyn SecondPainter> {
    Rc::new(ClearingPainter)
}
