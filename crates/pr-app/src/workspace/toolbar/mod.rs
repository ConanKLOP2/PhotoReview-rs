//! Rust-only (no C# counterpart): the segments of the toolbar (step W6): the view buttons in the middle and, from the
//! right, zoom, sort and rating. A segment that shows nothing takes no room.

use crate::input::primitives::RectD;

use super::frame::{SWITCH_GAP, SWITCH_WIDTH};

pub mod cell_size;
pub mod rating;
pub mod sort;
pub mod views;
pub mod zoom;

/// Room the four view buttons always keep.
const VIEWS_MIN_WIDTH: f64 = 4.0 * SWITCH_WIDTH + 5.0 * SWITCH_GAP;

/// Where each segment lies.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ToolbarRects {
    pub views: RectD,
    pub rating: Option<RectD>,
    pub sort: Option<RectD>,
    pub zoom: Option<RectD>,
}

/// Divides `bar`; a width of 0 = no segment. When the view buttons would get too little, sort goes first, then rating,
/// then zoom.
pub fn arrange(bar: RectD, rating_width: f64, sort_width: f64, zoom_width: f64) -> ToolbarRects {
    let mut widths = [rating_width.max(0.0), sort_width.max(0.0), zoom_width.max(0.0)];
    for segment in [1, 0, 2] {
        if bar.width - widths.iter().sum::<f64>() < VIEWS_MIN_WIDTH {
            widths[segment] = 0.0;
        }
    }
    let mut right = bar.right();
    let mut take = |width: f64| {
        (width > 0.0).then(|| {
            right -= width;
            RectD { x: right, width, ..bar }
        })
    };
    let zoom = take(widths[2]);
    let sort = take(widths[1]);
    let rating = take(widths[0]);
    ToolbarRects {
        views: RectD {
            width: (right - bar.x).max(0.0),
            ..bar
        },
        rating,
        sort,
        zoom,
    }
}
