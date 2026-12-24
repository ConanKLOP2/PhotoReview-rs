//! Rust-only (no C# counterpart): the thumbnail size slider of the grid (step W8), in the zoom place of the toolbar.

use pr_core::settings::workspace_settings::{DEFAULT_CELL_DIP, LayoutChoice, MAX_CELL_DIP, MIN_CELL_DIP};

use crate::input::primitives::RectD;
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{PAD, PanelBuilder};
use crate::workspace::interact::Outcome;
use crate::workspace::layout::WorkspaceView;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// Room of the segment, DIP.
const WIDTH: f64 = 120.0;
const HEIGHT: f64 = 16.0;
/// Width of the slider's knob as the painter draws it: its centre follows the pointer.
const KNOB_WIDTH: f64 = 6.0;
/// Sizes the slider stops at.
const STEP_DIP: f64 = 4.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// The cell size, only in the grid of the workspace.
    pub dip: Option<u16>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    Set(u16),
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let chrome = vm.workspace_chrome();
    let shown = chrome.settings.layout == LayoutChoice::Workspace && chrome.view == WorkspaceView::Grid;
    Snapshot {
        dip: shown.then_some(chrome.settings.cell_dip),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(dip) = snapshot.dip else {
        return;
    };
    let area = out.area();
    let rect = RectD {
        x: area.x + PAD,
        y: area.y + (area.height - HEIGHT) / 2.0,
        width: (area.width - 2.0 * PAD).max(0.0),
        height: HEIGHT,
    };
    let kind = ItemKind::Slider {
        value: f64::from(dip),
        min: f64::from(MIN_CELL_DIP),
        max: f64::from(MAX_CELL_DIP),
    };
    out.push(0, rect, kind, true);
    let tip = out.text(WorkspaceText::ThumbnailSize);
    out.tooltip(0, tip);
}

/// The size at pointer position `x` on a slider at `item`.
fn size_at(item: RectD, x: f64) -> Option<u16> {
    let track = item.width - KNOB_WIDTH;
    if track <= 0.0 {
        return None;
    }
    let share = (x - item.x - KNOB_WIDTH / 2.0) / track;
    if !share.is_finite() {
        return None;
    }
    let (min, max) = (f64::from(MIN_CELL_DIP), f64::from(MAX_CELL_DIP));
    let steps = (share.clamp(0.0, 1.0) * (max - min) / STEP_DIP).round();
    // Within the limits, so the cast is exact.
    Some((min + steps * STEP_DIP).clamp(min, max) as u16)
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    snapshot.dip?;
    let at = match *outcome {
        Outcome::DoubleClick(_) => return Some(Action::Set(DEFAULT_CELL_DIP)),
        Outcome::Click { at, .. } | Outcome::Drag { at, .. } | Outcome::DragEnd { at, .. } => at,
        _ => return None,
    };
    size_at(item?, at.x).map(Action::Set)
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    match action {
        Action::Set(dip) => vm.set_cell_size(*dip),
    }
}

/// The room the segment takes in the toolbar; 0 outside the grid.
pub fn width(snapshot: &Snapshot) -> f64 {
    if snapshot.dip.is_some() { WIDTH } else { 0.0 }
}
