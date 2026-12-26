//! Rust-only (no C# counterpart): the Retouch panel of Develop, above the Masks panel: the button of the spot tool and,
//! while it is open, the number of spots, the switches of the selected one, the rings' visibility and "Done". The rings
//! and handles on the photo are [`super::mask_overlay`].

use pr_core::edit::local::{LOCAL_FEATHER_MAX, SpotMode};
use pr_imaging::develop::spot::{FEATHER_DEFAULT, OPACITY_MAX};

use crate::input::primitives::RectD;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions, SpotValue};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::{ShellSnapshot, edit_rows, masks};
use crate::workspace::scene::ItemKind;

/// The item codes.
const TOOL_CODE: u32 = 1;
const HINT_CODE: u32 = 2;
const COUNT_CODE: u32 = 3;
const HEAL_CODE: u32 = 4;
const CLONE_CODE: u32 = 5;
const DELETE_CODE: u32 = 6;
const FEATHER_CODE: u32 = 7;
const FEATHER_LABEL_CODE: u32 = 8;
const OPACITY_CODE: u32 = 9;
const OPACITY_LABEL_CODE: u32 = 10;
const OVERLAY_CODE: u32 = 11;
const DONE_CODE: u32 = 12;

/// The selected spot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedSpot {
    pub index: usize,
    pub mode: SpotMode,
    /// The text and the value.
    pub feather: (String, i32),
    pub opacity: (String, i32),
}

/// The open spot tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spotting {
    /// The number of spots and the limit.
    pub count: String,
    pub selected: Option<SelectedSpot>,
    /// Whether the rings are shown.
    pub overlay: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without an open recipe.
    pub target: Option<Target>,
    /// `None` while the spot tool is closed.
    pub spotting: Option<Spotting>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Opens or closes the spot tool.
    Spot,
    SpotMode(usize, SpotMode),
    SpotDelete(usize),
    SpotSet(usize, SpotValue, i32),
    SpotDrag(usize, SpotValue, i32),
    /// The drag ended at the value; `None` when there is no release position.
    SpotDragEnd(Option<(usize, SpotValue, i32)>),
    Overlay,
    Done,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((_, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    let spot_count = vm.spots().len();
    let spot = vm.selected_spot();
    let spotting = vm.mask_tool().filter(|tool| tool.spots).map(|tool| {
        vm.with_ctx(|ctx| {
            let code = ctx.texts.code();
            let value = |text, value: i32| {
                let name = workspace_texts::text_for(code, text);
                (format!("{name} {value}"), value)
            };
            Spotting {
                count: workspace_texts::spot_count(code, spot_count),
                selected: spot.map(|(index, spot)| SelectedSpot {
                    index,
                    mode: spot.mode,
                    feather: value(WorkspaceText::MaskFeather, spot.feather),
                    opacity: value(WorkspaceText::SpotOpacity, spot.opacity),
                }),
                overlay: tool.overlay,
            }
        })
    });
    Snapshot {
        target: Some(target),
        spotting,
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelRetouch));
    let Some(target) = &snapshot.target else {
        return;
    };
    let area = out.row(ROW);
    let text = out.text(WorkspaceText::SpotTool);
    masks::button(out, target.index(TOOL_CODE), area, text, snapshot.spotting.is_some());
    let tip = out.text(WorkspaceText::SpotToolTip);
    out.tooltip(target.index(TOOL_CODE), tip);
    if let Some(spotting) = &snapshot.spotting {
        build_spots(spotting, target, out);
    }
}

fn build_spots(spotting: &Spotting, target: &Target, out: &mut PanelBuilder<'_>) {
    let hint = out.text(WorkspaceText::SpotHint);
    out.label(target.index(HINT_CODE), hint);
    out.label(target.index(COUNT_CODE), spotting.count.clone());
    if let Some(spot) = &spotting.selected {
        build_selected(spot, target, out);
    }
    let area = out.row(ROW);
    let text = out.text(WorkspaceText::SpotShowRings);
    out.push(
        target.index(OVERLAY_CODE),
        area,
        ItemKind::Check {
            text,
            checked: spotting.overlay,
        },
        true,
    );
    let area = out.row(ROW);
    let text = out.text(WorkspaceText::MaskDone);
    masks::button(out, target.index(DONE_CODE), area, text, false);
}

fn build_selected(spot: &SelectedSpot, target: &Target, out: &mut PanelBuilder<'_>) {
    let area = out.row(ROW);
    let width = ((area.width - GAP) / 2.0).max(0.0);
    let left = RectD { width, ..area };
    let right = RectD {
        x: area.right() - width,
        width,
        ..area
    };
    let text = out.text(WorkspaceText::SpotHeal);
    let heals = spot.mode == SpotMode::Heal;
    masks::button(out, target.index(HEAL_CODE), left, text, heals);
    let text = out.text(WorkspaceText::SpotClone);
    masks::button(out, target.index(CLONE_CODE), right, text, !heals);
    let ids = (target.index(FEATHER_LABEL_CODE), target.index(FEATHER_CODE));
    masks::slider(out, ids, &spot.feather.0, spot.feather.1, (0, LOCAL_FEATHER_MAX));
    let ids = (target.index(OPACITY_LABEL_CODE), target.index(OPACITY_CODE));
    masks::slider(out, ids, &spot.opacity.0, spot.opacity.1, (1, OPACITY_MAX));
    let area = out.row(ROW);
    let text = out.text(WorkspaceText::MaskDelete);
    masks::button(out, target.index(DELETE_CODE), area, text, false);
}

/// The value a slider code belongs to, with its range and the value a double click gives.
fn slider_of(code: u32) -> Option<(SpotValue, (i32, i32), i32)> {
    match code {
        FEATHER_CODE => Some((SpotValue::Feather, (0, LOCAL_FEATHER_MAX), FEATHER_DEFAULT)),
        OPACITY_CODE => Some((SpotValue::Opacity, (1, OPACITY_MAX), OPACITY_MAX)),
        _ => None,
    }
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let id = match *outcome {
        Outcome::Click { id, .. } | Outcome::Drag { id, .. } | Outcome::DragEnd { id, .. } => id,
        Outcome::DoubleClick(id) | Outcome::DragCancel(id) => id,
        _ => return None,
    };
    let target = snapshot.target.as_ref()?;
    let code = target.code(id.index)?;
    let selected = || -> Option<usize> { Some(snapshot.spotting.as_ref()?.selected.as_ref()?.index) };
    let command = if let Some((value, range, neutral)) = slider_of(code) {
        let index = selected()?;
        let at = |position| item.and_then(|item| edit_rows::value_at(item, position, range));
        match *outcome {
            Outcome::Click { at: position, .. } => Command::SpotSet(index, value, at(position)?),
            Outcome::Drag { at: position, .. } => Command::SpotDrag(index, value, at(position)?),
            // Without the item the drag still ends.
            Outcome::DragEnd { at: position, .. } => Command::SpotDragEnd(at(position).map(|to| (index, value, to))),
            Outcome::DragCancel(_) => Command::SpotDragEnd(None),
            Outcome::DoubleClick(_) => Command::SpotSet(index, value, neutral),
            _ => return None,
        }
    } else {
        if !matches!(outcome, Outcome::Click { .. }) {
            return None;
        }
        match code {
            TOOL_CODE => Command::Spot,
            HEAL_CODE => Command::SpotMode(selected()?, SpotMode::Heal),
            CLONE_CODE => Command::SpotMode(selected()?, SpotMode::Clone),
            DELETE_CODE => Command::SpotDelete(selected()?),
            OVERLAY_CODE => Command::Overlay,
            DONE_CODE => Command::Done,
            _ => return None,
        }
    };
    Some(Action {
        target: target.clone(),
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    let Target {
        photo,
        folder_epoch,
        gesture,
    } = &action.target;
    // The scene on screen may be older than a photo change or a cancelled drag.
    if vm.edit_gesture() != Some(*gesture) {
        return ChangeSet::default();
    }
    let epoch = *folder_epoch;
    match action.command {
        Command::Spot => vm.toggle_spot_tool(photo, epoch),
        Command::SpotMode(index, mode) => vm.set_spot_mode(photo, epoch, index, mode),
        Command::SpotDelete(index) => vm.delete_spot(photo, epoch, index),
        Command::SpotSet(index, value, to) => vm.set_spot_value(photo, epoch, index, value, to, false),
        Command::SpotDrag(index, value, to) => vm.set_spot_value(photo, epoch, index, value, to, true),
        Command::SpotDragEnd(last) => {
            let mut changes = last
                .map(|(index, value, to)| vm.set_spot_value(photo, epoch, index, value, to, true))
                .unwrap_or_default();
            changes.merge(vm.edit_drag_end());
            changes
        }
        Command::Overlay => vm.toggle_mask_overlay(),
        Command::Done => vm.close_masks(),
    }
}
