//! Rust-only (no C# counterpart): the Tone curve panel of Develop: a tab for all channels and one for each, a square
//! graph whose points are added, dragged and deleted with the mouse, the selected point's values and the resets. The
//! commands act through [`crate::viewmodels::main`].

use std::sync::Arc;

use pr_core::edit::recipe::{CURVE_UNIT, DevelopTone, PointCurve};
use pr_imaging::develop::lut::{curve_points, point_curve_samples};

use crate::input::primitives::{PointD, RectD};
use crate::localization::curve_texts::{self, CurveText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::edit::{CurveChannel, CurvePoint};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, GROUP_RIGHT, PAD, PanelBuilder, PanelUi, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::scene::ItemKind;

/// The item ids of the panel, as codes of [`Target::index`].
const GRAPH_CODE: u32 = 132;
/// The first tab; the other three follow it.
const TAB_CODE: u32 = 140;
const VALUES_CODE: u32 = 144;
const DELETE_CODE: u32 = 145;
const RESET_CHANNEL_CODE: u32 = 146;
const RESET_CURVE_CODE: u32 = 147;
/// The largest side of the graph, DIP.
const GRAPH_SIDE: f64 = 220.0;
/// How near a point the pointer takes it, DIP.
const REACH: f64 = 8.0;
/// Space between the edge of the graph item and its plot, DIP: the squares of the end points lie on it whole, so they
/// can be pressed.
const INSET: f64 = 6.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub target: Option<Target>,
    /// The tab shown.
    pub channel: CurveChannel,
    /// Which tabs have a curve, from left to right.
    pub edited: [bool; 4],
    /// The curve of the tab: the output at each input level; `None` without a recipe.
    pub samples: Option<Arc<[f32; 256]>>,
    /// Its points.
    pub points: Vec<CurvePoint>,
    /// The index of the selected point.
    pub selected: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action {
    pub target: Target,
    pub command: Command,
}

/// Positions and reaches are ten-thousandths of the graph's side.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Tab(CurveChannel),
    Click {
        at: CurvePoint,
        reach: CurvePoint,
    },
    Drag {
        from: CurvePoint,
        at: CurvePoint,
        reach: CurvePoint,
    },
    /// `None` when there is no release position (the capture was lost).
    DragEnd(Option<CurvePoint>),
    /// A right click on the graph.
    DeleteAt {
        at: CurvePoint,
        reach: CurvePoint,
    },
    DeleteSelected,
    ResetChannel,
    ResetCurve,
    /// A double click on the graph: resets the channel shown.
    DoubleClick,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

/// The curve of `channel` as the renderer draws it.
fn samples(channel: CurveChannel, tone: &DevelopTone) -> [f32; 256] {
    let stored = tone.curves.as_deref().map(|curves| channel.stored(curves));
    match stored.filter(|curve| !curve.is_empty()) {
        Some(curve) => point_curve_samples(curve),
        None if channel == CurveChannel::All => curve_points(tone.curve),
        None => point_curve_samples(&PointCurve::default()),
    }
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((recipe, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    let channel = vm.curve_channel();
    // Before shows the photo without its curves.
    let neutral = DevelopTone::default();
    let tone = if vm.is_before_shown() {
        &neutral
    } else {
        &recipe.develop
    };
    let points = channel.points(tone);
    // No mark during Before: the recycle key is the file's there.
    let selected = vm
        .curve_selection()
        .filter(|&(of, _)| of == channel && !vm.is_before_shown())
        .and_then(|(_, selected)| points.iter().position(|&point| point == selected));
    Snapshot {
        target: Some(target),
        channel,
        edited: CurveChannel::ALL.map(|channel| channel.is_edited(&recipe.develop)),
        samples: Some(Arc::new(samples(channel, tone))),
        points,
        selected,
    }
}

/// `value` of a point on 0..=255.
fn level(value: u16) -> u32 {
    let unit = u32::from(CURVE_UNIT);
    (u32::from(value) * 255 + unit / 2) / unit
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelCurve));
    let (Some(target), Some(samples)) = (&snapshot.target, &snapshot.samples) else {
        return;
    };
    let text = |out: &PanelBuilder<'_>, text| curve_texts::text_for(out.language(), text);
    let area = out.row(ROW);
    let width = ((area.width - 3.0 * GAP) / 4.0).max(0.0);
    for ((at, channel), edited) in (0_u32..).zip(CurveChannel::ALL).zip(snapshot.edited) {
        let mut label = text(
            out,
            match channel {
                CurveChannel::All => CurveText::All,
                CurveChannel::Red => CurveText::Red,
                CurveChannel::Green => CurveText::Green,
                CurveChannel::Blue => CurveText::Blue,
            },
        );
        if edited {
            label.push_str(" •");
        }
        out.push(
            target.index(TAB_CODE + at),
            RectD {
                x: area.x + f64::from(at) * (width + GAP),
                width,
                ..area
            },
            ItemKind::Button {
                text: label,
                active: channel == snapshot.channel,
            },
            true,
        );
    }

    let side = (out.area().width - 2.0 * PAD).clamp(0.0, GRAPH_SIDE);
    let area = out.row(side);
    out.push(
        target.index(GRAPH_CODE),
        RectD {
            x: area.x + (area.width - side) / 2.0,
            width: side,
            ..area
        },
        ItemKind::CurveEditor {
            samples: Arc::clone(samples),
            points: snapshot.points.clone(),
            selected: snapshot.selected,
            channel: snapshot.channel,
        },
        true,
    );

    let selected = snapshot.selected.and_then(|index| snapshot.points.get(index));
    let values = match selected {
        Some(&(input, output)) => CurveText::Values {
            input: level(input),
            output: level(output),
        },
        None => CurveText::Hint,
    };
    let values = text(out, values);
    // The line may be cut off.
    out.tooltip(target.index(VALUES_CODE), values.clone());
    out.label(target.index(VALUES_CODE), values);

    let area = out.row(ROW);
    let width = ((area.width - GAP) / 2.0).max(0.0);
    for (code, x, label) in [
        (RESET_CHANNEL_CODE, area.x, CurveText::ResetChannel),
        (RESET_CURVE_CODE, area.right() - width, CurveText::ResetCurve),
    ] {
        let label = text(out, label);
        out.push(
            target.index(code),
            RectD { x, width, ..area },
            ItemKind::Button {
                text: label,
                active: false,
            },
            true,
        );
    }
    // Last, so that the buttons above do not move when a point is selected.
    let inner = snapshot
        .selected
        .is_some_and(|index| index > 0 && index + 1 < snapshot.points.len());
    if inner {
        let label = text(out, CurveText::DeletePoint);
        let area = out.row(ROW);
        out.push(
            target.index(DELETE_CODE),
            area,
            ItemKind::Button {
                text: label,
                active: false,
            },
            true,
        );
    }
}

/// The part of the graph `item` that 0..=10000 covers on both axes.
pub fn plot(item: RectD) -> RectD {
    RectD {
        x: item.x + INSET,
        y: item.y + INSET,
        width: (item.width - 2.0 * INSET).max(0.0),
        height: (item.height - 2.0 * INSET).max(0.0),
    }
}

/// Where `at` lies on the graph `item`; `None` for a graph without a size.
fn position(item: RectD, at: PointD) -> Option<CurvePoint> {
    let item = plot(item);
    if !(item.width > 0.0 && item.height > 0.0) {
        return None;
    }
    let x = (at.x - item.x) / item.width;
    let y = 1.0 - (at.y - item.y) / item.height;
    Some((units(x), units(y)))
}

/// A share of the side in ten-thousandths, inside the graph.
fn units(share: f64) -> u16 {
    // In 0..=10000 after the clamp; a NaN becomes 0.
    (share.clamp(0.0, 1.0) * f64::from(CURVE_UNIT)).round() as u16
}

/// [`REACH`] on both axes of the graph `item`.
fn reach(item: RectD) -> CurvePoint {
    let item = plot(item);
    (units(REACH / item.width), units(REACH / item.height))
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let id = match *outcome {
        Outcome::Click { id, .. }
        | Outcome::Context { id, .. }
        | Outcome::Drag { id, .. }
        | Outcome::DragEnd { id, .. }
        | Outcome::DragCancel(id)
        | Outcome::DoubleClick(id) => id,
        _ => return None,
    };
    let target = snapshot.target.as_ref()?;
    let code = target.code(id.index)?;
    let command = match *outcome {
        Outcome::Click { at, .. } if code == GRAPH_CODE => Command::Click {
            at: position(item?, at)?,
            reach: reach(item?),
        },
        Outcome::Context { at, .. } if code == GRAPH_CODE => Command::DeleteAt {
            at: position(item?, at)?,
            reach: reach(item?),
        },
        Outcome::Drag { from, at, .. } if code == GRAPH_CODE => Command::Drag {
            from: position(item?, from)?,
            at: position(item?, at)?,
            reach: reach(item?),
        },
        // Without the item the drag still ends.
        Outcome::DragEnd { at, .. } if code == GRAPH_CODE => Command::DragEnd(item.and_then(|item| position(item, at))),
        Outcome::DragCancel(_) if code == GRAPH_CODE => Command::DragEnd(None),
        Outcome::DoubleClick(_) if code == GRAPH_CODE => Command::DoubleClick,
        Outcome::Click { .. } if code == DELETE_CODE => Command::DeleteSelected,
        Outcome::Click { .. } if code == RESET_CHANNEL_CODE => Command::ResetChannel,
        Outcome::Click { .. } if code == RESET_CURVE_CODE => Command::ResetCurve,
        Outcome::Click { .. } => {
            let at = usize::try_from(code.checked_sub(TAB_CODE)?).ok()?;
            Command::Tab(*CurveChannel::ALL.get(at)?)
        }
        _ => return None,
    };
    Some(Action {
        target: target.clone(),
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    let Some((photo, epoch)) = action.target.live(vm) else {
        return ChangeSet::default();
    };
    match action.command {
        Command::Tab(channel) => vm.curve_choose(photo, epoch, channel),
        Command::Click { at, reach } => vm.curve_click(photo, epoch, at, reach),
        Command::Drag { from, at, reach } => vm.curve_drag(photo, epoch, from, at, reach),
        Command::DragEnd(at) => vm.curve_drag_end(photo, epoch, at),
        Command::DeleteAt { at, reach } => vm.curve_delete(photo, epoch, at, reach),
        Command::DeleteSelected => vm.curve_delete_selected(photo, epoch),
        Command::ResetChannel => vm.curve_reset_channel(photo, epoch),
        Command::ResetCurve => vm.curve_reset(photo, epoch),
        Command::DoubleClick => vm.curve_double_click(photo, epoch),
    }
}

/// Call after [`apply`]: what is under the pointer stays where it is when the panel gets shorter.
pub fn keep_scroll(ui: &mut PanelUi) {
    ui.hold_scroll(GROUP_RIGHT);
}
