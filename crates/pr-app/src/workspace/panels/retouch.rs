//! Rust-only (no C# counterpart): the Retouch panel of Develop, above the Masks panel: the button of the spot tool and,
//! while it is open, the number of spots, the sliders of the selected one (without one of the next), its switches, the
//! rings' visibility and "Done". "Find blemishes" proposes places, and shows what is to be done with them. The rings
//! and handles on the photo are [`super::mask_overlay`]. Below them four buttons add a brush mask with preset values; its
//! sliders are those of the [`super::masks`] panel.

use pr_core::edit::local::{LOCAL_FEATHER_MAX, SPOT_RADIUS_MAX, SPOT_RADIUS_MIN, SpotMode};
use pr_imaging::develop::spot::{FEATHER_DEFAULT, OPACITY_MAX, RADIUS_DEFAULT};

use crate::input::primitives::RectD;
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::viewmodels::main::{
    BlemishView, ChangeSet, MainViewModel, MaskKind, Revisions, SENSITIVITY_DEFAULT, SpotSettings, SpotValue,
    VisiblePart,
};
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
const SIZE_CODE: u32 = 13;
const SIZE_LABEL_CODE: u32 = 14;
/// The first of the buttons of [`MaskKind::PORTRAIT`].
const PORTRAIT_CODE: u32 = 16;
const PORTRAIT_HINT_CODE: u32 = 20;
const FIND_CODE: u32 = 21;
const BLEMISH_CANCEL_CODE: u32 = 22;
const BLEMISH_BAR_CODE: u32 = 23;
const BLEMISH_HEAL_CODE: u32 = 24;
const BLEMISH_CHOOSE_CODE: u32 = 25;
const BLEMISH_DISCARD_CODE: u32 = 26;
const SENSITIVITY_CODE: u32 = 27;
const SENSITIVITY_LABEL_CODE: u32 = 28;
/// Three lines each, from these.
const BLEMISH_HINT_CODE: u32 = 29;
const BLEMISH_MOLE_CODE: u32 = 32;

/// The selected spot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SelectedSpot {
    pub index: usize,
    pub mode: SpotMode,
}

/// The open spot tool.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Spotting {
    /// The number of spots and the limit.
    pub count: String,
    /// The text and the value, of the selected spot or else of the next one; so are the two below.
    pub size: (String, i32),
    pub feather: (String, i32),
    pub opacity: (String, i32),
    pub selected: Option<SelectedSpot>,
    /// Whether the rings are shown.
    pub overlay: bool,
    pub blemishes: BlemishView,
    /// The text and the value of the sensitivity of the search.
    pub sensitivity: (String, i32),
    /// What a search looks at.
    pub visible: VisiblePart,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without an open recipe.
    pub target: Option<Target>,
    /// `None` while the spot tool is closed.
    pub spotting: Option<Spotting>,
    /// The selected mask is one of the portrait brushes.
    pub portrait: bool,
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
    /// Adds a portrait brush.
    Portrait(MaskKind),
    SpotMode(usize, SpotMode),
    SpotDelete(usize),
    /// The spot, `None` for the next one only.
    SpotSet(Option<usize>, SpotValue, i32),
    SpotDrag(Option<usize>, SpotValue, i32),
    /// The drag ended at the value; `None` when there is no release position.
    SpotDragEnd(Option<(Option<usize>, SpotValue, i32)>),
    Overlay,
    Done,
    /// Searches this part of the photo for blemishes.
    Find(VisiblePart),
    BlemishCancel,
    BlemishDiscard,
    BlemishHeal,
    /// "Choose all" or "Choose none".
    BlemishChoose(bool),
    /// The sensitivity slider; with a part the search is made again.
    Sensitivity(i32, Option<VisiblePart>),
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, shell: &ShellSnapshot) -> Snapshot {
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
            let shown = spot.map_or_else(
                || vm.spot_settings(),
                |(_, spot)| SpotSettings {
                    radius: spot.radius,
                    feather: spot.feather,
                    opacity: spot.opacity,
                },
            );
            // In percent of the long side of the photo.
            let size = f64::from(shown.radius) / 1000.0;
            let name = workspace_texts::text_for(code, WorkspaceText::SpotSize);
            Spotting {
                count: workspace_texts::spot_count(code, spot_count),
                size: (format!("{name}: {size:.1} %"), shown.radius),
                feather: value(WorkspaceText::MaskFeather, shown.feather),
                opacity: value(WorkspaceText::SpotOpacity, shown.opacity),
                selected: spot.map(|(index, spot)| SelectedSpot { index, mode: spot.mode }),
                overlay: tool.overlay,
                blemishes: vm.blemish_view(),
                sensitivity: value(WorkspaceText::BlemishSensitivity, i32::from(vm.blemish_sensitivity())),
                visible: VisiblePart::of(shell.photo, shell.viewport_extent),
            }
        })
    });
    Snapshot {
        target: Some(target),
        spotting,
        portrait: vm.portrait_mask_selected(),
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
    build_portrait(snapshot.portrait, target, out);
}

fn build_portrait(selected: bool, target: &Target, out: &mut PanelBuilder<'_>) {
    const TEXTS: [WorkspaceText; 4] = [
        WorkspaceText::SoftSkin,
        WorkspaceText::WhitenTeeth,
        WorkspaceText::BrightenEyes,
        WorkspaceText::RedEye,
    ];
    let mut area = RectD::default();
    for (at, label) in (0_u32..).zip(TEXTS) {
        let right = at % 2 == 1;
        if !right {
            area = out.row(ROW);
        }
        let width = ((area.width - GAP) / 2.0).max(0.0);
        let x = if right { area.right() - width } else { area.x };
        let text = out.text(label);
        masks::button(
            out,
            target.index(PORTRAIT_CODE + at),
            RectD { x, width, ..area },
            text,
            false,
        );
    }
    let tip = out.text(WorkspaceText::SoftSkinTip);
    out.tooltip(target.index(PORTRAIT_CODE), tip);
    if selected {
        let hint = out.text(WorkspaceText::PortraitHint);
        out.label(target.index(PORTRAIT_HINT_CODE), hint);
    }
}

fn build_spots(spotting: &Spotting, target: &Target, out: &mut PanelBuilder<'_>) {
    let hint = out.text(WorkspaceText::SpotHint);
    out.label(target.index(HINT_CODE), hint);
    out.label(target.index(COUNT_CODE), spotting.count.clone());
    if let Some(spot) = &spotting.selected {
        build_modes(spot, target, out);
    }
    let ids = (target.index(SIZE_LABEL_CODE), target.index(SIZE_CODE));
    masks::slider(
        out,
        ids,
        &spotting.size.0,
        spotting.size.1,
        (SPOT_RADIUS_MIN, SPOT_RADIUS_MAX),
    );
    let ids = (target.index(FEATHER_LABEL_CODE), target.index(FEATHER_CODE));
    masks::slider(
        out,
        ids,
        &spotting.feather.0,
        spotting.feather.1,
        (0, LOCAL_FEATHER_MAX),
    );
    let ids = (target.index(OPACITY_LABEL_CODE), target.index(OPACITY_CODE));
    masks::slider(out, ids, &spotting.opacity.0, spotting.opacity.1, (1, OPACITY_MAX));
    if spotting.selected.is_some() {
        let area = out.row(ROW);
        let text = out.text(WorkspaceText::MaskDelete);
        masks::button(out, target.index(DELETE_CODE), area, text, false);
    }
    build_blemishes(spotting, target, out);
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

fn build_blemishes(spotting: &Spotting, target: &Target, out: &mut PanelBuilder<'_>) {
    let wrapped = |out: &mut PanelBuilder<'_>, first: u32, text: WorkspaceText| {
        let text = out.text(text);
        out.wrapped_label([first, first + 1, first + 2].map(|code| target.index(code)), &text);
    };
    let button = |out: &mut PanelBuilder<'_>, code: u32, text: WorkspaceText| {
        let area = out.row(ROW);
        let text = out.text(text);
        masks::button(out, target.index(code), area, text, false);
    };
    let primary = |out: &mut PanelBuilder<'_>, code: u32, text: String, enabled: bool| {
        let area = out.row(ROW);
        out.push(target.index(code), area, ItemKind::Primary { text }, enabled);
    };
    let sensitivity = |out: &mut PanelBuilder<'_>| {
        let ids = (target.index(SENSITIVITY_LABEL_CODE), target.index(SENSITIVITY_CODE));
        masks::slider(out, ids, &spotting.sensitivity.0, spotting.sensitivity.1, (0, 100));
    };
    match spotting.blemishes {
        BlemishView::Idle => {
            let text = out.text(WorkspaceText::BlemishFind);
            primary(out, FIND_CODE, text, true);
            wrapped(out, BLEMISH_HINT_CODE, WorkspaceText::BlemishFindHint);
            sensitivity(out);
        }
        BlemishView::Searching | BlemishView::Healing => {
            let area = out.row(ROW);
            let kind = ItemKind::Progress { fraction: None };
            out.push(target.index(BLEMISH_BAR_CODE), area, kind, true);
            button(out, BLEMISH_CANCEL_CODE, WorkspaceText::BlemishCancel);
        }
        BlemishView::Proposals { chosen, moles } => {
            wrapped(out, BLEMISH_HINT_CODE, WorkspaceText::BlemishCheckRings);
            let text = workspace_texts::blemish_heal(out.language(), chosen);
            primary(out, BLEMISH_HEAL_CODE, text, chosen > 0);
            let choose = if chosen > 0 {
                WorkspaceText::BlemishChooseNone
            } else {
                WorkspaceText::BlemishChooseAll
            };
            button(out, BLEMISH_CHOOSE_CODE, choose);
            button(out, BLEMISH_DISCARD_CODE, WorkspaceText::BlemishDiscard);
            sensitivity(out);
            if moles {
                wrapped(out, BLEMISH_MOLE_CODE, WorkspaceText::BlemishMoles);
            }
        }
    }
}

fn build_modes(spot: &SelectedSpot, target: &Target, out: &mut PanelBuilder<'_>) {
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
}

/// The value a slider code belongs to, with its range and the value a double click gives.
fn slider_of(code: u32) -> Option<(SpotValue, (i32, i32), i32)> {
    match code {
        SIZE_CODE => Some((SpotValue::Size, (SPOT_RADIUS_MIN, SPOT_RADIUS_MAX), RADIUS_DEFAULT)),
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
    let command = if code == SENSITIVITY_CODE {
        let visible = snapshot.spotting.as_ref()?.visible;
        let at = |position| item.and_then(|item| edit_rows::value_at(item, position, (0, 100)));
        match *outcome {
            Outcome::Click { at: position, .. } => Command::Sensitivity(at(position)?, Some(visible)),
            Outcome::Drag { at: position, .. } => Command::Sensitivity(at(position)?, None),
            Outcome::DragEnd { at: position, .. } => Command::Sensitivity(at(position)?, Some(visible)),
            Outcome::DoubleClick(_) => Command::Sensitivity(i32::from(SENSITIVITY_DEFAULT), Some(visible)),
            _ => return None,
        }
    } else if let Some((value, range, neutral)) = slider_of(code) {
        let index = snapshot.spotting.as_ref()?.selected.as_ref().map(|spot| spot.index);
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
            FIND_CODE => Command::Find(snapshot.spotting.as_ref()?.visible),
            BLEMISH_CANCEL_CODE => Command::BlemishCancel,
            BLEMISH_DISCARD_CODE => Command::BlemishDiscard,
            BLEMISH_HEAL_CODE => Command::BlemishHeal,
            BLEMISH_CHOOSE_CODE => {
                let BlemishView::Proposals { chosen, .. } = snapshot.spotting.as_ref()?.blemishes else {
                    return None;
                };
                Command::BlemishChoose(chosen == 0)
            }
            _ => {
                let at = usize::try_from(code.checked_sub(PORTRAIT_CODE)?).ok()?;
                Command::Portrait(*MaskKind::PORTRAIT.get(at)?)
            }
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
        Command::Portrait(kind) => vm.add_mask(photo, epoch, kind),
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
        Command::Find(visible) => vm.find_blemishes(photo, epoch, visible),
        Command::BlemishCancel => vm.cancel_blemishes(photo, epoch),
        Command::BlemishDiscard => vm.discard_blemishes(photo, epoch),
        Command::BlemishHeal => vm.heal_blemishes(photo, epoch),
        Command::BlemishChoose(chosen) => vm.choose_blemishes(photo, epoch, chosen),
        Command::Sensitivity(to, search) => vm.set_blemish_sensitivity(photo, epoch, to, search),
    }
}
