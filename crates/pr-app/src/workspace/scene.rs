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
    /// The main button of a panel.
    Primary {
        text: String,
    },
    /// The bar of a running task: the share done, `None` while it is unknown. It takes no pointer.
    Progress {
        fraction: Option<f32>,
    },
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
        !matches!(
            self,
            Self::Label { .. } | Self::Histogram { .. } | Self::Outline | Self::Progress { .. }
        )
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
        matches!(
            self,
            Self::Slider { .. } | Self::Thumbnail { .. } | Self::CurveEditor { .. }
        )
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
    /// Items that take a double click to type their value, whatever their kind does otherwise.
    entries: Vec<WidgetId>,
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

    /// A double click on the item of `id` opens a box for its value.
    pub fn accept_entry(&mut self, id: WidgetId) {
        self.entries.push(id);
    }

    /// [`Self::accept_entry`] was called for `id`.
    pub fn takes_entry(&self, id: WidgetId) -> bool {
        self.entries.contains(&id)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::input::primitives::PointerButton;
    use crate::workspace::interact::{Outcome, PointerEvent, PointerMachine};

    fn click(kind: ItemKind) -> (bool, Outcome, Outcome) {
        let mut scene = Scene::default();
        scene.push(SceneItem {
            id: WidgetId { owner: 1, index: 0 },
            rect: RectD {
                x: 0.0,
                y: 0.0,
                width: 100.0,
                height: 20.0,
            },
            kind,
            enabled: true,
        });
        let at = PointD { x: 5.0, y: 5.0 };
        let down = PointerEvent::Down {
            button: PointerButton::Left,
            clicks: 1,
            ctrl: false,
            shift: false,
        };
        let mut machine = PointerMachine::default();
        let pressed = machine.handle(&scene, down, at);
        let released = machine.handle(&scene, PointerEvent::Up, at);
        (scene.hit(at).is_some(), pressed, released)
    }

    #[test]
    fn a_primary_button_is_clicked_and_a_progress_bar_is_not() {
        let id = WidgetId { owner: 1, index: 0 };
        let primary = ItemKind::Primary { text: "p".to_owned() };
        assert!(!primary.drags() && !primary.takes_double_click());
        let (hit, pressed, released) = click(primary);
        assert!(hit);
        assert_eq!(pressed, Outcome::Pressed(id));
        assert!(matches!(released, Outcome::Click { id: clicked, .. } if clicked == id));

        let (hit, pressed, released) = click(ItemKind::Progress { fraction: Some(0.5) });
        assert!(hit, "it covers what is under it");
        assert_eq!((pressed, released), (Outcome::None, Outcome::None));
    }
}
