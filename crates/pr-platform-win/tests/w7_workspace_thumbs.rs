//! Rust-only (workspace plan W7): where a thumbnail lies in its cell. Pure geometry, no window.

#[path = "common/overlay_fakes.rs"]
mod overlay_fakes;

use overlay_fakes::RecordingDrawContext;
use pr_app::input::primitives::RectD;
use pr_app::workspace::palette::WorkspacePalette;
use pr_platform_win::shell_workspace::thumbs::{INSET, paint_selection, picture_rect};

#[test]
fn the_picture_keeps_its_aspect_inside_the_selection_frame() {
    let cell = RectD {
        x: 10.0,
        y: 20.0,
        width: 92.0,
        height: 92.0,
    };
    let room = 92.0 - 2.0 * INSET;

    let wide = picture_rect(cell, 320, 160);
    assert_eq!((wide.width, wide.height), (room, room / 2.0));
    assert_eq!((wide.x, wide.y), (10.0 + INSET, 20.0 + (92.0 - room / 2.0) / 2.0));

    let tall = picture_rect(cell, 160, 320);
    assert_eq!((tall.width, tall.height), (room / 2.0, room));
    assert_eq!(tall.y, 20.0 + INSET);
}

#[test]
fn the_current_cell_stands_out_among_the_selected_ones() {
    let cell = RectD {
        x: 0.0,
        y: 0.0,
        width: 92.0,
        height: 92.0,
    };
    let palette = WorkspacePalette::default();
    let drawn = |current| {
        let mut context = RecordingDrawContext::new();
        paint_selection(&mut context, cell, current, &palette);
        context
    };

    let (current, other) = (drawn(true), drawn(false));

    assert_eq!(current.strokes, [(cell, palette.text, 2.0)]);
    assert_eq!(other.strokes, [(cell, palette.accent, 2.0)]);
    assert_eq!((current.fills.len(), other.fills.len()), (1, 1), "both are washed");
}
