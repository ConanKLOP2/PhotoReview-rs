//! Rust-only (no C# source): the zoom and pan commands of the Compare view (docs/LIGHTROOM-PLAN.md, C3), applied to the
//! [`SyncView`] both cells share. The shell gives the content rectangles of the cells; the bitmaps come from
//! [`CompareViewModel`]. The single view and its `ViewerState` are never touched here.

use std::sync::Arc;

use pr_core::model::enums::FitWidthAnchor;
use pr_imaging::decode_types::{DecodedImage, DecodedImageView, has_known_original};

use super::compare::{CompareChanges, CompareProperty, CompareViewModel};
use crate::input::mouse_gestures::{ClickZoomTarget, click_zoom_factor, decide_click_zoom};
use crate::input::primitives::{PointD, RectD, SizeD};
use crate::misc::window_helpers::{IMAGE_CENTRE, calculate_fit_width_anchor_point};
use crate::viewmodels::viewer_state::normalize_dpi;
use crate::viewport::sync_view::{SyncCell, SyncView};

/// One zoom or pan request of the Compare view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CompareGesture {
    Fit,
    ZoomIn,
    ZoomOut,
    ActualSize,
    /// The click-zoom key: go to `percent`; at that zoom go back to Fit when `toggles_fit`.
    ClickZoom {
        percent: i32,
        toggles_fit: bool,
    },
    /// A zoom level of the menu: `percent` of the original.
    Level(i32),
    FitWidth(FitWidthAnchor),
    FitHeight,
    /// Drag or touchpad pan, DIP; the photos follow the pointer.
    Pan(PointD),
    /// Changes nothing: true when a drag would move the photos.
    CanPan,
}

/// Where and on what a gesture acts.
#[derive(Debug, Clone, Copy)]
pub struct CompareRequest {
    /// The content rectangles of the left and right cells (client DIP).
    pub contents: [RectD; 2],
    pub dpi_scale: f64,
    pub gesture: CompareGesture,
    /// The cell the gesture works through (0 left, 1 right); `None` is the selected cell.
    pub acting: Option<usize>,
    /// The point to keep in place while zooming; used only when it lies in the acting cell, else the cell centre.
    pub anchor: Option<PointD>,
}

fn cell(image: Option<&std::sync::Arc<DecodedImage>>, content: RectD, dpi_scale: f64) -> SyncCell {
    let empty = SizeD {
        width: 0.0,
        height: 0.0,
    };
    let size = |width: i32, height: i32| SizeD {
        width: f64::from(width),
        height: f64::from(height),
    };
    SyncCell {
        content,
        bitmap: image.map_or(empty, |image| size(image.pixel_width(), image.pixel_height())),
        source: image
            .filter(|image| has_known_original(image.as_ref()))
            .map_or(empty, |image| size(image.original_width(), image.original_height())),
        dpi_scale,
    }
}

/// Applies `gesture` to `view` through `cell`. `step` is the keyboard zoom step (`0.25` = 25 %, relative). Returns whether
/// the view changed (for [`CompareGesture::CanPan`], whether a drag could move it).
pub fn apply_gesture(
    view: &mut SyncView,
    cell: &SyncCell,
    gesture: CompareGesture,
    anchor: Option<PointD>,
    step: f64,
) -> bool {
    let anchor = anchor.filter(|point| cell.content.contains(*point));
    let before = *view;
    match gesture {
        CompareGesture::Fit => *view = SyncView::fit(),
        CompareGesture::ZoomIn => {
            view.zoom_by(cell, 1.0 + step.abs(), anchor);
        }
        CompareGesture::ZoomOut => {
            view.zoom_by(cell, 1.0 / (1.0 + step.abs()), anchor);
        }
        CompareGesture::ActualSize => {
            view.actual_size(cell, anchor);
        }
        CompareGesture::ClickZoom { percent, toggles_fit } => {
            let target = click_zoom_factor(percent);
            if let Some(current) = view.original_zoom(cell) {
                if decide_click_zoom(view.zoom() == 1.0, current, target) == ClickZoomTarget::ClickZoom {
                    view.original_size_zoom(cell, target, anchor);
                } else if toggles_fit {
                    *view = SyncView::fit();
                }
            }
        }
        CompareGesture::Level(percent) => {
            view.original_size_zoom(cell, click_zoom_factor(percent), None);
        }
        CompareGesture::FitWidth(_) | CompareGesture::FitHeight => {
            let fitted = SyncView::fit().image_rect(cell);
            let (zoom, point) = match gesture {
                CompareGesture::FitWidth(anchor) => {
                    let point = calculate_fit_width_anchor_point(anchor);
                    (cell.content.width / fitted.width, point)
                }
                _ => (cell.content.height / fitted.height, IMAGE_CENTRE),
            };
            if zoom.is_finite() {
                view.zoom_to(cell, zoom, None);
                view.centre_on(cell, PointD { x: point.x, y: point.y });
            }
        }
        CompareGesture::Pan(delta) => {
            view.pan(cell, delta);
        }
        CompareGesture::CanPan => {
            let shown = view.image_rect(cell);
            return shown.width > cell.content.width + 0.5 || shown.height > cell.content.height + 0.5;
        }
    }
    before != *view
}

impl CompareViewModel {
    /// Applies `request` to the shared view; `step` as in [`apply_gesture`]. Returns what [`apply_gesture`] returns.
    pub fn apply_request(&mut self, request: &CompareRequest, step: f64) -> bool {
        self.set_geometry(request.contents, request.dpi_scale);
        let acting = request
            .acting
            .unwrap_or_else(|| usize::from(self.is_right_selected()))
            .min(1);
        let image = if acting == 0 {
            self.left_image()
        } else {
            self.right_image()
        };
        let cell = cell(image, request.contents[acting], request.dpi_scale);
        apply_gesture(self.sync_view_mut(), &cell, request.gesture, request.anchor, step)
    }
}

/// Rust-only (C4): which image each cell is drawn from, and when a preview is no longer enough.
impl CompareViewModel {
    /// The image the left cell is drawn from: the original when one is in use, else the preview.
    pub fn left_shown(&self) -> Option<&Arc<DecodedImage>> {
        self.left_original.as_ref().or(self.left_image())
    }

    /// [`Self::left_shown`] for the right cell.
    pub fn right_shown(&self) -> Option<&Arc<DecodedImage>> {
        self.right_original.as_ref().or(self.right_image())
    }

    /// The cell contents (client DIP) and DPI scale [`Self::is_past_preview`] measures on.
    pub fn geometry(&self) -> Option<([RectD; 2], f64)> {
        self.geometry
    }

    /// Records where the cells are now; returns whether that changed.
    pub fn set_geometry(&mut self, contents: [RectD; 2], dpi_scale: f64) -> bool {
        let geometry = Some((contents, dpi_scale));
        let changed = self.geometry != geometry;
        self.geometry = geometry;
        changed
    }

    /// Whether the cell `side` (0 left, 1 right) shows more device pixels than its preview has: zoomed in past Fit, by the
    /// last known geometry. False at Fit, without a preview and before any geometry.
    pub fn is_past_preview(&self, side: usize) -> bool {
        let image = if side == 0 {
            self.left_image()
        } else {
            self.right_image()
        };
        let (Some(image), Some((contents, dpi_scale))) = (image, self.geometry) else {
            return false;
        };
        if self.view().zoom() <= 1.0 {
            return false;
        }
        let shown = self
            .view()
            .image_rect(&cell(Some(image), contents[side.min(1)], dpi_scale));
        shown.width * normalize_dpi(dpi_scale) > f64::from(image.pixel_width()) + 0.5
    }

    /// Puts `originals` (left, right) on the cells; `None` draws the preview. Returns the image bits that changed.
    pub fn set_originals(&mut self, originals: [Option<Arc<DecodedImage>>; 2]) -> CompareChanges {
        let same = |a: &Option<Arc<DecodedImage>>, b: &Option<Arc<DecodedImage>>| match (a, b) {
            (None, None) => true,
            (Some(a), Some(b)) => Arc::ptr_eq(a, b),
            _ => false,
        };
        let [left, right] = originals;
        let mut changes = CompareChanges::EMPTY;
        if !same(&self.left_original, &left) {
            self.left_original = left;
            changes.insert(CompareProperty::LeftImage);
        }
        if !same(&self.right_original, &right) {
            self.right_original = right;
            changes.insert(CompareProperty::RightImage);
        }
        changes
    }
}
