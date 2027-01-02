//! Rust-only (no C# counterpart): the one pointer state machine of the panels (ADR-D-2026-12-24, plan section 2).
//! Idle, pressed, dragging. Click counting and mouse capture belong to the window glue.

use crate::input::primitives::{PointD, PointerButton};

use super::scene::{GroupId, ItemKind, Scene, SceneItem, WidgetId};

/// A drag starts when the pointer moves more than this far (DIP, on either axis).
pub const DRAG_THRESHOLD: f64 = 3.0;
/// Wheel delta of one notch.
pub const WHEEL_NOTCH: i32 = 120;
/// Scroll distance of one notch, DIP.
pub const WHEEL_SCROLL_DIP: f64 = 48.0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PointerEvent {
    Down {
        button: PointerButton,
        clicks: u32,
        ctrl: bool,
        shift: bool,
    },
    Move,
    /// Release of the button that was pressed; the glue forwards no other release.
    Up,
    /// The capture was lost or the drag was abandoned.
    Cancel,
    Wheel {
        delta: i32,
        ctrl: bool,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Outcome {
    None,
    Pressed(WidgetId),
    Drag {
        id: WidgetId,
        from: PointD,
        at: PointD,
    },
    DragEnd {
        id: WidgetId,
        at: PointD,
    },
    DragCancel(WidgetId),
    /// `at`: where the button was released; a slider or the navigator turns it into a value.
    Click {
        id: WidgetId,
        at: PointD,
        ctrl: bool,
        shift: bool,
    },
    /// Second left press without Ctrl or Shift on the item that the click just before it hit.
    DoubleClick(WidgetId),
    Context {
        id: WidgetId,
        at: PointD,
    },
    /// `delta` is added to the group's scroll offset.
    Scroll {
        group: GroupId,
        delta: f64,
    },
    /// Ctrl+wheel: whole notches, positive away from the user.
    Resize {
        group: GroupId,
        steps: i32,
    },
    /// The wheel over a [`ItemKind::PaintArea`]: whole notches, positive away from the user.
    BrushSize {
        id: WidgetId,
        steps: i32,
    },
}

#[derive(Debug, Clone, Copy)]
struct Press {
    id: WidgetId,
    button: PointerButton,
    at: PointD,
    ctrl: bool,
    shift: bool,
    drags: bool,
    dragging: bool,
}

#[derive(Debug, Default)]
pub struct PointerMachine {
    press: Option<Press>,
    /// The item of the last left click without Ctrl or Shift, until the next press. The glue counts clicks by time
    /// and place only, so a double click needs this too.
    last_click: Option<(WidgetId, Option<String>)>,
    /// Ctrl+wheel delta not yet worth a notch, and the group it was turned over.
    resize_rest: Option<(GroupId, i32)>,
    /// Wheel delta over a painted area not yet worth a notch.
    brush_rest: i32,
}

/// What must still match on the second press. A rebuilt scene may give an id to another photo, so a thumbnail also
/// carries its path.
fn identity(item: &SceneItem) -> (WidgetId, Option<String>) {
    let path = match &item.kind {
        ItemKind::Thumbnail { path, .. } => Some(path.clone()),
        _ => None,
    };
    (item.id, path)
}

impl PointerMachine {
    /// The item held down now.
    pub fn pressed(&self) -> Option<WidgetId> {
        self.press.map(|p| p.id)
    }

    /// Feeds one event at `at` (same coordinates as the scene) and says what it means.
    pub fn handle(&mut self, scene: &Scene, event: PointerEvent, at: PointD) -> Outcome {
        match event {
            PointerEvent::Down {
                button,
                clicks,
                ctrl,
                shift,
            } => self.down(scene, button, clicks, ctrl, shift, at),
            PointerEvent::Move => self.moved(at),
            PointerEvent::Up => self.up(scene, at),
            PointerEvent::Cancel => match self.press.take() {
                Some(press) if press.dragging => Outcome::DragCancel(press.id),
                _ => Outcome::None,
            },
            PointerEvent::Wheel { delta, ctrl } => self.wheel(scene, delta, ctrl, at),
        }
    }

    fn down(
        &mut self,
        scene: &Scene,
        button: PointerButton,
        clicks: u32,
        ctrl: bool,
        shift: bool,
        at: PointD,
    ) -> Outcome {
        if self.press.is_some() || !matches!(button, PointerButton::Left | PointerButton::Right) {
            return Outcome::None;
        }
        // Any new press ends the chain, also one on nothing.
        let last_click = self.last_click.take();
        let Some(item) = scene
            .hit(at)
            .filter(|i| i.enabled && (i.kind.is_interactive() || scene.takes_entry(i.id)))
        else {
            return Outcome::None;
        };
        let left = button == PointerButton::Left;
        // Ctrl+click toggles and Shift+click selects a range, so a fast second one is another click.
        if left
            && !ctrl
            && !shift
            && clicks >= 2
            && (item.kind.takes_double_click() || scene.takes_entry(item.id))
            && last_click == Some(identity(item))
        {
            // Not armed: the release of the second click means nothing.
            return Outcome::DoubleClick(item.id);
        }
        self.press = Some(Press {
            id: item.id,
            button,
            at,
            ctrl,
            shift,
            drags: left && item.kind.drags(),
            dragging: false,
        });
        if left { Outcome::Pressed(item.id) } else { Outcome::None }
    }

    fn moved(&mut self, at: PointD) -> Outcome {
        let Some(press) = self.press.as_mut().filter(|p| p.drags) else {
            return Outcome::None;
        };
        let far = (at.x - press.at.x).abs() > DRAG_THRESHOLD || (at.y - press.at.y).abs() > DRAG_THRESHOLD;
        if !press.dragging && !far {
            return Outcome::None;
        }
        press.dragging = true;
        Outcome::Drag {
            id: press.id,
            from: press.at,
            at,
        }
    }

    fn up(&mut self, scene: &Scene, at: PointD) -> Outcome {
        let Some(press) = self.press.take() else {
            return Outcome::None;
        };
        if press.dragging {
            return Outcome::DragEnd { id: press.id, at };
        }
        let Some(item) = scene.hit(at).filter(|i| i.id == press.id && i.enabled) else {
            return Outcome::None;
        };
        if press.button == PointerButton::Right {
            Outcome::Context { id: press.id, at }
        } else {
            if !press.ctrl && !press.shift {
                self.last_click = Some(identity(item));
            }
            Outcome::Click {
                id: press.id,
                at,
                ctrl: press.ctrl,
                shift: press.shift,
            }
        }
    }

    fn wheel(&mut self, scene: &Scene, delta: i32, ctrl: bool, at: PointD) -> Outcome {
        if self.press.is_some() {
            return Outcome::None;
        }
        let painted = |item: &&SceneItem| item.enabled && matches!(item.kind, ItemKind::PaintArea);
        if let Some(item) = scene.hit(at).filter(painted) {
            // A rest from the other direction is dropped.
            let rest = if self.brush_rest.signum() == -delta.signum() {
                0
            } else {
                self.brush_rest
            };
            let total = rest.saturating_add(delta);
            self.brush_rest = total % WHEEL_NOTCH;
            return match total / WHEEL_NOTCH {
                0 => Outcome::None,
                steps => Outcome::BrushSize { id: item.id, steps },
            };
        }
        let Some(group) = scene.scroll_group_at(at) else {
            return Outcome::None;
        };
        if !ctrl {
            return Outcome::Scroll {
                group,
                delta: -f64::from(delta) / f64::from(WHEEL_NOTCH) * WHEEL_SCROLL_DIP,
            };
        }
        // Precision touchpads send fractions of a notch.
        // A rest from another group or from the other direction is dropped.
        let rest = match self.resize_rest {
            Some((from, rest)) if from == group && rest.signum() != -delta.signum() => rest,
            _ => 0,
        };
        let total = rest.saturating_add(delta);
        self.resize_rest = Some((group, total % WHEEL_NOTCH));
        match total / WHEEL_NOTCH {
            0 => Outcome::None,
            steps => Outcome::Resize { group, steps },
        }
    }
}
