//! Rust-only (workspace plan W7): where a thumbnail lies in its cell. Pure geometry, no window.

use pr_app::input::primitives::RectD;
use pr_platform_win::shell_workspace::thumbs::{INSET, picture_rect};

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
