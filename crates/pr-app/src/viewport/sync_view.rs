//! Rust-only (no C# source): the pure geometry of synchronised zoom and pan over several photo cells (docs/LIGHTROOM-PLAN.md, C1).
//!
//! All cells share one [`SyncView`]: a zoom relative to each cell's own Fit and a normalised centre (the image point shown
//! in the middle of a cell, `0..=1` on both axes). Each cell turns that shared state into its own rectangle with
//! [`SyncView::image_rect`], clamping the centre to its own overflow without changing the shared state, so photos of
//! different shapes stay in step. Zoom, pan and 100 % are applied through one acting cell (the cell under the cursor, or
//! the selected cell). Lengths are DIP, pure: no clock, no I/O, no allocation.

use crate::input::primitives::{PointD, RectD, SizeD};
use crate::viewmodels::viewer_state::{ACTUAL_SIZE_ZOOM, MAX_ZOOM, MIN_ZOOM, normalize_dpi};

/// An image counts as larger than its cell only past this many DIP, so rounding at Fit never makes an axis pannable.
const OVERFLOW_TOLERANCE: f64 = 1e-6;

/// The centre of an image in normalised coordinates.
const CENTRE: PointD = PointD { x: 0.5, y: 0.5 };

/// One cell of a multi-photo view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SyncCell {
    /// Where the photo may be drawn (client DIP); the draw is clipped to it.
    pub content: RectD,
    /// Pixel size of the bitmap on screen; only its aspect ratio and Fit scale matter.
    pub bitmap: SizeD,
    /// Pixel size of the original photo, for 100 % and the zoom limits. Zero while unknown.
    pub source: SizeD,
    /// Device pixels per DIP.
    pub dpi_scale: f64,
}

impl SyncCell {
    /// Size of the photo at Fit, or `None` for an empty cell (no room, no bitmap, or a non-finite number).
    fn fit_size(&self) -> Option<SizeD> {
        let content = self.content;
        if !(positive(content.width) && positive(content.height) && content.x.is_finite() && content.y.is_finite()) {
            return None;
        }
        // Two negative sides would give a positive size, so the bitmap is checked too.
        if !(positive(self.bitmap.width) && positive(self.bitmap.height)) {
            return None;
        }
        let scale = (content.width / self.bitmap.width).min(content.height / self.bitmap.height);
        let size = SizeD {
            width: self.bitmap.width * scale,
            height: self.bitmap.height * scale,
        };
        // Extreme aspect ratios can still underflow a side to zero.
        (positive(size.width) && positive(size.height)).then_some(size)
    }

    /// Original-relative zoom at Fit (`1.0` = one source pixel per device pixel), `None` while unknown.
    fn fit_original_zoom(&self) -> Option<f64> {
        let fit = self.fit_size()?;
        if !(positive(self.source.width) && positive(self.source.height)) {
            return None;
        }
        let zoom = fit.width * normalize_dpi(self.dpi_scale) / self.source.width;
        positive(zoom).then_some(zoom)
    }

    /// The relative zoom range of this cell: the viewer's 10 %..800 % of the original, always including Fit.
    fn zoom_range(&self) -> (f64, f64) {
        match self.fit_original_zoom() {
            Some(fit) => ((MIN_ZOOM / fit).min(1.0), (MAX_ZOOM / fit).max(1.0)),
            None => (1.0, MAX_ZOOM),
        }
    }
}

/// The zoom and centre shared by all cells.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SyncView {
    zoom: f64,
    centre: PointD,
}

impl Default for SyncView {
    fn default() -> Self {
        Self::fit()
    }
}

impl SyncView {
    /// Every photo fitted in its cell.
    pub fn fit() -> Self {
        Self {
            zoom: 1.0,
            centre: CENTRE,
        }
    }

    /// Zoom relative to Fit (`1.0` = Fit).
    pub fn zoom(&self) -> f64 {
        self.zoom
    }

    /// The shared normalised centre, before any cell's own clamp.
    pub fn centre(&self) -> PointD {
        self.centre
    }

    /// Where `cell` draws its photo: centred on an axis where it is not larger than the cell, else scrolled to the shared
    /// centre without leaving a gap. An empty cell gives a zero rectangle at the content origin.
    pub fn image_rect(&self, cell: &SyncCell) -> RectD {
        let Some(fit) = cell.fit_size() else {
            let finite = |v: f64| if v.is_finite() { v } else { 0.0 };
            return RectD {
                x: finite(cell.content.x),
                y: finite(cell.content.y),
                width: 0.0,
                height: 0.0,
            };
        };
        let content = cell.content;
        let width = fit.width * self.zoom;
        let height = fit.height * self.zoom;
        let centre_x = clamp_centre(self.centre.x, width, content.width);
        let centre_y = clamp_centre(self.centre.y, height, content.height);
        // At the middle the last term is zero, so Fit gives exactly the uniform-stretch rectangle.
        RectD {
            x: content.x + ((content.width - width) / 2.0) + ((0.5 - centre_x) * width),
            y: content.y + ((content.height - height) / 2.0) + ((0.5 - centre_y) * height),
            width,
            height,
        }
    }

    /// Original-relative zoom of `cell` as shown (`1.0` = 100 %), `None` while its size is unknown.
    pub fn original_zoom(&self, cell: &SyncCell) -> Option<f64> {
        cell.fit_original_zoom().map(|fit| fit * self.zoom)
    }

    /// Sets the shared zoom through `cell`, keeping the image point under `anchor` where it is (the cell centre when
    /// `anchor` is `None` or not finite), as far as the pan clamp allows. The zoom is limited to the range of `cell`
    /// without ever moving against the request. A zoom that stays the same changes nothing. Returns whether the view changed.
    pub fn zoom_to(&mut self, cell: &SyncCell, zoom: f64, anchor: Option<PointD>) -> bool {
        if zoom.is_nan() || zoom <= 0.0 || cell.fit_size().is_none() {
            return false;
        }
        let (low, high) = cell.zoom_range();
        let zoom = zoom.clamp(low.min(self.zoom), high.max(self.zoom));
        if zoom == self.zoom {
            // Nothing to anchor: recomputing would only write this cell's own clamp into the shared centre.
            return false;
        }
        let before = *self;
        if zoom <= 1.0 {
            // Nothing overflows any cell, so a later zoom starts from the middle again.
            *self = Self { zoom, centre: CENTRE };
            return before != *self;
        }
        let content = cell.content;
        let rect = self.image_rect(cell);
        let anchor = anchor
            .filter(|point| point.x.is_finite() && point.y.is_finite())
            .unwrap_or(PointD {
                x: content.x + content.width / 2.0,
                y: content.y + content.height / 2.0,
            });
        let factor = zoom / self.zoom;
        let axis = |current: f64, anchor: f64, start: f64, length: f64, origin: f64, room: f64| {
            let new_length = length * factor;
            if !overflows(new_length, room) {
                return current;
            }
            let image_point = (anchor - start) / length;
            let centre = image_point - (anchor - origin - room / 2.0) / new_length;
            clamp_centre(centre, new_length, room)
        };
        self.centre = PointD {
            x: axis(self.centre.x, anchor.x, rect.x, rect.width, content.x, content.width),
            y: axis(self.centre.y, anchor.y, rect.y, rect.height, content.y, content.height),
        };
        self.zoom = zoom;
        before != *self
    }

    /// Multiplies the zoom by `factor` (wheel, keys), see [`SyncView::zoom_to`].
    pub fn zoom_by(&mut self, cell: &SyncCell, factor: f64, anchor: Option<PointD>) -> bool {
        self.zoom_to(cell, self.zoom * factor, anchor)
    }

    /// 100 % of the selected cell's photo; the other cells take the same relative zoom. Nothing while its size is unknown.
    pub fn actual_size(&mut self, selected: &SyncCell, anchor: Option<PointD>) -> bool {
        self.original_size_zoom(selected, ACTUAL_SIZE_ZOOM, anchor)
    }

    /// Zooms so that `cell` shows `target` of its original (`1.0` = 100 %); nothing while its size is unknown.
    pub fn original_size_zoom(&mut self, cell: &SyncCell, target: f64, anchor: Option<PointD>) -> bool {
        match cell.fit_original_zoom() {
            Some(fit) => self.zoom_to(cell, target / fit, anchor),
            None => false,
        }
    }

    /// Puts the image point `point` (normalised) in the middle of `cell`, as far as the pan clamp allows; only the axes on
    /// which `cell` overflows move.
    pub fn centre_on(&mut self, cell: &SyncCell, point: PointD) -> bool {
        let Some(fit) = cell.fit_size() else {
            return false;
        };
        let axis = |current: f64, point: f64, length: f64, room: f64| {
            if overflows(length, room) {
                clamp_centre(point, length, room)
            } else {
                current
            }
        };
        let before = *self;
        self.centre = PointD {
            x: axis(self.centre.x, point.x, fit.width * self.zoom, cell.content.width),
            y: axis(self.centre.y, point.y, fit.height * self.zoom, cell.content.height),
        };
        before != *self
    }

    /// Drags the photos by `delta` DIP (the image follows the pointer). Only the axes on which `cell` overflows move, and
    /// they stop at its edges; an axis already at the edge in the drag direction keeps the shared centre. Returns whether the view changed.
    pub fn pan(&mut self, cell: &SyncCell, delta: PointD) -> bool {
        let Some(fit) = cell.fit_size() else {
            return false;
        };
        if !(delta.x.is_finite() && delta.y.is_finite()) {
            return false;
        }
        let axis = |current: f64, delta: f64, length: f64, room: f64| {
            if delta == 0.0 || !overflows(length, room) {
                return current;
            }
            // Start from what this cell shows, so a centre clamped for it has no dead zone.
            let shown = clamp_centre(current, length, room);
            let next = clamp_centre(shown - delta / length, length, room);
            // A cell that does not move must not pull the others to its own clamp.
            if next == shown { current } else { next }
        };
        let before = *self;
        self.centre = PointD {
            x: axis(self.centre.x, delta.x, fit.width * self.zoom, cell.content.width),
            y: axis(self.centre.y, delta.y, fit.height * self.zoom, cell.content.height),
        };
        before != *self
    }
}

fn positive(value: f64) -> bool {
    value > 0.0 && value.is_finite()
}

fn overflows(length: f64, room: f64) -> bool {
    length > room + OVERFLOW_TOLERANCE
}

/// The centre a cell can show on one axis: the middle unless the image overflows, else at least half a cell from each end.
fn clamp_centre(centre: f64, length: f64, room: f64) -> f64 {
    if !overflows(length, room) || centre.is_nan() {
        return 0.5;
    }
    let half = room / (2.0 * length);
    centre.clamp(half, 1.0 - half)
}

#[cfg(test)]
#[path = "sync_view_tests.rs"]
mod tests;
