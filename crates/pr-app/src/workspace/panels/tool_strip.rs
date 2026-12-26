//! Rust-only (no C# counterpart): the strip pinned over the Develop column, with a button for each local tool: Crop,
//! Spot, Remove, Masks, Neutral and Noise. It has no section header and cannot be folded.

use crate::input::primitives::RectD;
use crate::localization::tool_texts::{self, ToolText};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::{PanelKind, ShellSnapshot};
use crate::workspace::scene::ItemKind;

/// A tool of the strip.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Crop,
    Spot,
    Remove,
    Masks,
    Neutral,
    /// AI noise reduction: a button of the RAW panel, never an open tool.
    Noise,
}

/// The buttons, row by row.
const ROWS: [[Tool; 3]; 2] = [
    [Tool::Crop, Tool::Spot, Tool::Remove],
    [Tool::Masks, Tool::Neutral, Tool::Noise],
];

impl Tool {
    fn code(self) -> u32 {
        match self {
            Self::Crop => 1,
            Self::Spot => 2,
            Self::Remove => 3,
            Self::Masks => 4,
            Self::Neutral => 5,
            Self::Noise => 6,
        }
    }

    fn texts(self) -> (ToolText, ToolText) {
        match self {
            Self::Crop => (ToolText::Crop, ToolText::CropTip),
            Self::Spot => (ToolText::Spot, ToolText::SpotTip),
            Self::Remove => (ToolText::Remove, ToolText::RemoveTip),
            Self::Masks => (ToolText::Masks, ToolText::MasksTip),
            Self::Neutral => (ToolText::Neutral, ToolText::NeutralTip),
            Self::Noise => (ToolText::Noise, ToolText::NoiseTip),
        }
    }
}

/// The tool that is open now.
pub fn open_tool(vm: &MainViewModel) -> Option<Tool> {
    if vm.is_cropping() {
        Some(Tool::Crop)
    } else if vm.is_spotting() {
        Some(Tool::Spot)
    } else if vm.is_removing() {
        Some(Tool::Remove)
    } else if vm.is_masking() {
        Some(Tool::Masks)
    } else {
        vm.is_picking_neutral().then_some(Tool::Neutral)
    }
}

/// The section of the column that holds the controls of `tool`.
pub fn section(tool: Tool) -> Option<PanelKind> {
    match tool {
        Tool::Crop => Some(PanelKind::Geometry),
        Tool::Spot => Some(PanelKind::Retouch),
        Tool::Masks => Some(PanelKind::Masks),
        Tool::Remove => Some(PanelKind::Removal),
        Tool::Noise => Some(PanelKind::Raw),
        Tool::Neutral => None,
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without an open recipe: the strip shows nothing.
    pub target: Option<Target>,
    pub open: Option<Tool>,
    /// The AI tools can remove objects.
    pub remove: bool,
    /// The photo can have its noise reduced by AI.
    pub noise: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub tool: Tool,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((_, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    Snapshot {
        target: Some(target),
        open: open_tool(vm),
        remove: vm.ai_view().is_some(),
        noise: vm.ai_noise_view().is_some(),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(target) = &snapshot.target else {
        return;
    };
    // The space over the first row of buttons.
    out.row(0.0);
    for row in ROWS {
        let area = out.row(ROW);
        let width = ((area.width - 2.0 * GAP) / 3.0).max(0.0);
        for (column, tool) in (0_u32..).zip(row) {
            let (label, tip) = tool.texts();
            let text = tool_texts::text_for(out.language(), label);
            let tip = tool_texts::text_for(out.language(), tip);
            let enabled = match tool {
                Tool::Remove => snapshot.remove,
                Tool::Noise => snapshot.noise,
                Tool::Crop | Tool::Spot | Tool::Masks | Tool::Neutral => true,
            };
            let rect = RectD {
                x: area.x + f64::from(column) * (width + GAP),
                width,
                ..area
            };
            let index = target.index(tool.code());
            let active = snapshot.open == Some(tool);
            out.push(index, rect, ItemKind::Button { text, active }, enabled);
            out.tooltip(index, tip);
        }
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let target = snapshot.target.as_ref()?;
    let code = target.code(id.index)?;
    let tool = ROWS.into_iter().flatten().find(|tool| tool.code() == code)?;
    Some(Action {
        target: target.clone(),
        tool,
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
    match action.tool {
        Tool::Crop => vm.toggle_crop(),
        Tool::Spot => vm.toggle_spot_tool(photo, *folder_epoch),
        Tool::Remove => vm.toggle_removal_tool(photo, *folder_epoch),
        Tool::Neutral => vm.toggle_neutral_pick(photo, *folder_epoch),
        Tool::Masks => {
            if open_tool(vm) == Some(Tool::Masks) {
                return vm.close_masks();
            }
            match vm.masks().len().checked_sub(1) {
                Some(last) => vm.select_mask(photo, *folder_epoch, last),
                // Nothing to select: the other tool closes, and the column goes to the buttons that add a mask.
                None => match open_tool(vm) {
                    Some(Tool::Spot | Tool::Remove) => vm.close_masks(),
                    Some(Tool::Crop) => vm.toggle_crop(),
                    Some(Tool::Neutral) => vm.close_neutral_pick(),
                    Some(Tool::Masks | Tool::Noise) | None => ChangeSet::default(),
                },
            }
        }
        // Only the column goes to the controls.
        Tool::Noise => ChangeSet::default(),
    }
}
