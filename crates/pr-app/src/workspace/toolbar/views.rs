//! Rust-only (no C# counterpart): the view buttons in the middle of the toolbar. Their items belong to the frame
//! (`frame::action` and `frame::tooltip` answer for them).

use crate::input::primitives::RectD;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::workspace::GRID_AVAILABLE;
use crate::workspace::frame::{COMPARE, FrameInfo, GRID, LABEL_WIDTH, LOUPE, SURVEY, SWITCH_GAP, SWITCH_HEIGHT, push};
use crate::workspace::layout::WorkspaceView;
use crate::workspace::scene::{ItemKind, Scene};

pub(crate) fn build(scene: &mut Scene, info: &FrameInfo, bar: RectD) {
    let mut views = vec![
        (LOUPE, WorkspaceView::Loupe, WorkspaceText::ViewLoupe),
        (COMPARE, WorkspaceView::Compare, WorkspaceText::ViewCompare),
        (SURVEY, WorkspaceView::Survey, WorkspaceText::ViewSurvey),
    ];
    if GRID_AVAILABLE {
        views.insert(0, (GRID, WorkspaceView::Grid, WorkspaceText::ViewGrid));
    }
    let count = views.len() as f64;
    let gaps = SWITCH_GAP * (count - 1.0);
    let width = ((bar.width - 2.0 * SWITCH_GAP - gaps) / count).clamp(0.0, LABEL_WIDTH);
    let mut x = bar.x + (bar.width - count * width - gaps) / 2.0;
    for (index, view, text) in views {
        let rect = RectD {
            x,
            y: bar.y + (bar.height - SWITCH_HEIGHT) / 2.0,
            width,
            height: SWITCH_HEIGHT,
        };
        let kind = ItemKind::Button {
            text: workspace_texts::text_for(&info.language, text),
            active: info.chrome.view == view,
        };
        push(scene, index, rect, kind, info.has_images);
        x += width + SWITCH_GAP;
    }
}
