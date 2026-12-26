//! Rust-only (no C# counterpart): panels as data (ADR-D-2026-12-24, plan section 1.5). A scene is a list of items
//! with rectangles and ids, grouped into scrolled clip areas. One painter and one hit test read it.

use std::sync::Arc;

use crate::input::primitives::{PointD, RectD};
use crate::viewmodels::edit::{CurveChannel, CurvePoint};

use super::covers;
use super::crop::CropPart;

/// Which builder made the item (`owner`) and which of its items it is (`index`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct WidgetId {
    pub owner: u16,
    pub index: u32,
}

/// A clipped, scrollable area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct GroupId(pub u16);

/// The curves of a histogram, each value 0..=1 of the highest bin.
#[derive(Debug, PartialEq)]
pub struct HistogramBins {
    pub red: [f32; 256],
    pub green: [f32; 256],
    pub blue: [f32; 256],
    pub luma: [f32; 256],
}

/// Width of the knob of a [`ItemKind::Slider`], DIP. The painter and the panels that turn a position into a value
/// share it: the knob moves over the item's width less this.
pub const SLIDER_KNOB_WIDTH: f64 = 6.0;

#[derive(Debug, Clone, PartialEq)]
pub enum ItemKind {
    Label {
        text: String,
    },
    Button {
        text: String,
        active: bool,
    },
    /// A button read from the left: a text wider than it is cut at the end.
    Row {
        text: String,
    },
    Check {
        text: String,
        checked: bool,
    },
    Slider {
        value: f64,
        min: f64,
        max: f64,
    },
    /// One item per star, so a click needs no position.
    Star {
        filled: bool,
    },
    Thumbnail {
        path: String,
        /// One of the selected photos.
        selected: bool,
        current: bool,
        /// Marked for the next survey.
        marked: bool,
    },
    Histogram {
        bins: Arc<HistogramBins>,
    },
    /// The graph of the tone curve of `channel`, a square: the output, 0..=1, at each input level, and the points the
    /// pointer selects, adds and drags.
    CurveEditor {
        samples: Arc<[f32; 256]>,
        points: Vec<CurvePoint>,
        /// The index in `points`.
        selected: Option<usize>,
        channel: CurveChannel,
    },
    /// A colour label button; `rgb` is `0xRRGGBB`.
    Swatch {
        rgb: u32,
        active: bool,
    },
    /// A frame only (the visible part in the navigator); it takes no pointer.
    Outline,
    /// An invisible area that follows the pointer (the navigator image).
    DragArea,
    /// A [`Self::DragArea`] that is painted on: every position of a drag counts, and the wheel over it sizes the brush.
    PaintArea,
    /// An invisible part of the crop frame.
    CropPart(CropPart),
    Header {
        text: String,
        open: bool,
    },
    /// A button showing one of the drawn icons.
    Icon {
        icon: IconKind,
        active: bool,
    },
    /// A strip or tab that opens or closes a panel.
    Handle,
}

/// The icons made of rectangles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IconKind {
    /// Changes between the Classic and the workspace layout.
    Switch,
    Library,
    Develop,
    OpenFolder,
    Settings,
    /// Opens the Tools menu.
    Tools,
}

impl ItemKind {
    /// Reacts to the pointer.
    pub fn is_interactive(&self) -> bool {
        !matches!(self, Self::Label { .. } | Self::Histogram { .. } | Self::Outline)
    }

    /// Follows the pointer while the left button is held.
    pub fn drags(&self) -> bool {
        matches!(
            self,
            Self::Slider { .. } | Self::DragArea | Self::PaintArea | Self::CropPart(_) | Self::CurveEditor { .. }
        )
    }

    /// The second click of a double click is its own action.
    pub fn takes_double_click(&self) -> bool {
        matches!(self, Self::Slider { .. } | Self::Thumbnail { .. })
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SceneItem {
    pub id: WidgetId,
    pub rect: RectD,
    pub kind: ItemKind,
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy)]
struct ClipGroup {
    id: GroupId,
    /// Screen coordinates, already intersected with the parents.
    clip: RectD,
    /// Scroll offset of this group and its parents.
    offset: PointD,
}

/// Items and clip groups. Stored rectangles are screen coordinates.
#[derive(Debug, Clone, Default)]
pub struct Scene {
    items: Vec<(SceneItem, Option<usize>)>,
    groups: Vec<ClipGroup>,
    open: Vec<usize>,
}

fn shifted(r: RectD, offset: PointD) -> RectD {
    RectD {
        x: r.x - offset.x,
        y: r.y - offset.y,
        ..r
    }
}

fn intersection(a: RectD, b: RectD) -> RectD {
    let x = a.x.max(b.x);
    let y = a.y.max(b.y);
    RectD {
        x,
        y,
        width: (a.right().min(b.right()) - x).max(0.0),
        height: (a.bottom().min(b.bottom()) - y).max(0.0),
    }
}

impl Scene {
    fn current_group(&self) -> Option<ClipGroup> {
        self.open.last().and_then(|&i| self.groups.get(i)).copied()
    }

    /// Opens a clip group inside the current one. `clip` is given as if the parents were not scrolled; `scroll` moves
    /// the content of this group.
    pub fn begin_group(&mut self, id: GroupId, clip: RectD, scroll: PointD) {
        let group = match self.current_group() {
            Some(parent) => ClipGroup {
                id,
                clip: intersection(shifted(clip, parent.offset), parent.clip),
                offset: PointD {
                    x: parent.offset.x + scroll.x,
                    y: parent.offset.y + scroll.y,
                },
            },
            None => ClipGroup {
                id,
                clip,
                offset: scroll,
            },
        };
        self.open.push(self.groups.len());
        self.groups.push(group);
    }

    /// Closes the innermost open group; does nothing without one.
    pub fn end_group(&mut self) {
        self.open.pop();
    }

    /// Adds an item on top of the earlier ones. Its rectangle is given at scroll 0.
    pub fn push(&mut self, mut item: SceneItem) {
        if let Some(group) = self.current_group() {
            item.rect = shifted(item.rect, group.offset);
        }
        self.items.push((item, self.open.last().copied()));
    }

    fn clip_of(&self, group: Option<usize>) -> Option<RectD> {
        group.and_then(|i| self.groups.get(i)).map(|g| g.clip)
    }

    /// The topmost visible item at `p`, disabled ones included.
    pub fn hit(&self, p: PointD) -> Option<&SceneItem> {
        self.items
            .iter()
            .rev()
            .find(|(item, group)| covers(item.rect, p) && self.clip_of(*group).is_none_or(|clip| covers(clip, p)))
            .map(|(item, _)| item)
    }

    /// The innermost group at `p` (the last one begun).
    pub fn scroll_group_at(&self, p: PointD) -> Option<GroupId> {
        self.groups.iter().rev().find(|g| covers(g.clip, p)).map(|g| g.id)
    }

    /// The item of `id` is painted on.
    pub fn paints(&self, id: WidgetId) -> bool {
        self.items
            .iter()
            .any(|(item, _)| item.id == id && matches!(item.kind, ItemKind::PaintArea))
    }

    /// Items in paint order, each with the area it is clipped to.
    pub fn items(&self) -> impl Iterator<Item = (&SceneItem, Option<RectD>)> {
        self.items.iter().map(|(item, group)| (item, self.clip_of(*group)))
    }
}
