//! Rust-only (no C# counterpart): the small image with the visible part framed (step W14).
//!
//! The items are a frame around the visible part and a drag area over the small image; the window paints the picture it
//! already holds into the drag area, so nothing is decoded. A click or a drag centres the view on the pointer. Scrolling
//! belongs to the window, so [`apply`] does nothing.

use crate::input::primitives::{PointD, RectD, SizeD};
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::layout::WorkspaceView;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// Height of the small image's row. Fixed, so the column does not move when the photo changes.
const HEIGHT: f64 = 150.0;
/// The photo may stick out of the viewport by this much (rounding) without a frame.
const OVERFLOW_TOLERANCE: f64 = 0.5;
/// The item index of the frame around the visible part.
pub const FRAME_INDEX: u32 = 0;
/// The item index of the drag area the picture is painted into.
pub const PICTURE_INDEX: u32 = 1;

/// What the navigator shows.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Snapshot {
    /// One photo is on screen.
    pub shown: bool,
    /// The photo in viewport coordinates: origin and size on screen.
    pub photo: RectD,
    /// Scroll offset of the viewport.
    pub offset: PointD,
    /// Size of the viewport.
    pub viewport: SizeD,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// The scroll offset to ask the viewport for.
    Scroll(PointD),
}

fn positive(value: f64) -> bool {
    value.is_finite() && value > 0.0
}

/// The part of the photo inside the viewport, as fractions 0..=1 of the photo. `None` when all of it is (Fit, a photo
/// smaller than the centre) or a size or position is unknown.
pub fn visible_part(photo: RectD, viewport: SizeD) -> Option<RectD> {
    let sizes = [photo.width, photo.height, viewport.width, viewport.height];
    if !sizes.into_iter().all(positive) || !photo.x.is_finite() || !photo.y.is_finite() {
        return None;
    }
    let inside = photo.x >= -OVERFLOW_TOLERANCE
        && photo.y >= -OVERFLOW_TOLERANCE
        && photo.right() <= viewport.width + OVERFLOW_TOLERANCE
        && photo.bottom() <= viewport.height + OVERFLOW_TOLERANCE;
    if inside {
        return None;
    }
    let share = |edge: f64, origin: f64, length: f64| ((edge - origin) / length).clamp(0.0, 1.0);
    let x = share(0.0, photo.x, photo.width);
    let y = share(0.0, photo.y, photo.height);
    Some(RectD {
        x,
        y,
        width: share(viewport.width, photo.x, photo.width) - x,
        height: share(viewport.height, photo.y, photo.height) - y,
    })
}

/// Where the small image lies in `row`: the aspect of the photo, centred. The whole row while the size is unknown.
pub fn picture_rect(row: RectD, photo: RectD) -> RectD {
    if !positive(photo.width) || !positive(photo.height) {
        return row;
    }
    let scale = (row.width / photo.width).min(row.height / photo.height);
    let (width, height) = (photo.width * scale, photo.height * scale);
    RectD {
        x: row.x + (row.width - width) / 2.0,
        y: row.y + (row.height - height) / 2.0,
        width,
        height,
    }
}

/// The scroll offset that centres the view on the point at `fraction` of the photo, kept inside the photo. 0 on an axis
/// where the photo fits.
pub fn scroll_target(snapshot: &Snapshot, fraction: PointD) -> PointD {
    // `offset + origin` is the place of the photo in the scrolled content, which scrolling does not change.
    let axis = |offset: f64, origin: f64, length: f64, view: f64, fraction: f64| {
        (offset + origin + fraction * length - view / 2.0).clamp(0.0, (length - view).max(0.0))
    };
    let Snapshot {
        photo,
        offset,
        viewport,
        ..
    } = *snapshot;
    PointD {
        x: axis(offset.x, photo.x, photo.width, viewport.width, fraction.x),
        y: axis(offset.y, photo.y, photo.height, viewport.height, fraction.y),
    }
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, shell: &ShellSnapshot) -> Snapshot {
    let shown = vm.has_images() && !vm.multi_view_visible() && vm.workspace_chrome().view != WorkspaceView::Grid;
    if !shown {
        return Snapshot::default();
    }
    Snapshot {
        shown,
        photo: shell.photo,
        offset: shell.viewport_offset,
        viewport: shell.viewport_extent,
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    if !snapshot.shown {
        return;
    }
    out.section(out.text(WorkspaceText::PanelNavigator));
    let row = out.row(HEIGHT);
    let picture = picture_rect(row, snapshot.photo);
    // The frame first: the hit test takes the topmost item, which must be the drag area.
    if let Some(part) = visible_part(snapshot.photo, snapshot.viewport) {
        let frame = RectD {
            x: picture.x + part.x * picture.width,
            y: picture.y + part.y * picture.height,
            width: part.width * picture.width,
            height: part.height * picture.height,
        };
        out.push(FRAME_INDEX, frame, ItemKind::Outline, true);
    }
    let known = positive(snapshot.photo.width) && positive(snapshot.photo.height);
    out.push(PICTURE_INDEX, picture, ItemKind::DragArea, known);
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let (id, at) = match *outcome {
        Outcome::Click { id, at, .. } | Outcome::Drag { id, at, .. } | Outcome::DragEnd { id, at } => (id, at),
        _ => return None,
    };
    let item = item.filter(|item| positive(item.width) && positive(item.height))?;
    if id.index != PICTURE_INDEX {
        return None;
    }
    // At Fit there is nothing to move.
    visible_part(snapshot.photo, snapshot.viewport)?;
    let fraction = PointD {
        x: ((at.x - item.x) / item.width).clamp(0.0, 1.0),
        y: ((at.y - item.y) / item.height).clamp(0.0, 1.0),
    };
    Some(Action::Scroll(scroll_target(snapshot, fraction)))
}

pub fn apply(_vm: &mut MainViewModel, _action: &Action) -> ChangeSet {
    ChangeSet::default()
}
