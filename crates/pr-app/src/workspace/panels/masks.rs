//! Rust-only (no C# counterpart): the Masks panel of Develop: the buttons that add a gradient or a radial mask, the list
//! of the masks with on/off and delete, and, while the tool is open, the values of the selected one. The handles on the
//! photo are [`super::mask_overlay`].

use pr_core::edit::local::{LOCAL_FEATHER_MAX, Shape};

use crate::input::primitives::RectD;
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::viewmodels::main::{ChangeSet, MASK_PARAMS, MainViewModel, MaskKind, MaskValue, Revisions, mask_tone_value};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::{ShellSnapshot, edit_rows};
use crate::workspace::scene::ItemKind;

/// The item codes; those of a row or a slider add its index.
const ADD_LINEAR_CODE: u32 = 1;
const ADD_RADIAL_CODE: u32 = 2;
const INVERT_CODE: u32 = 3;
const OVERLAY_CODE: u32 = 4;
const DONE_CODE: u32 = 5;
const FEATHER_CODE: u32 = 6;
const FEATHER_LABEL_CODE: u32 = 7;
const SELECT_CODE: u32 = 16;
const ON_CODE: u32 = 32;
const DELETE_CODE: u32 = 48;
const TONE_LABEL_CODE: u32 = 64;
const TONE_CODE: u32 = 80;

const LABEL_HEIGHT: f64 = 18.0;
const SLIDER_HEIGHT: f64 = 14.0;

/// One mask of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    pub on: bool,
    pub selected: bool,
}

/// The values of the selected mask, while the tool is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selected {
    pub index: usize,
    pub invert: bool,
    /// The text and the value; `None` for a gradient.
    pub feather: Option<(String, i32)>,
    /// The text and the value of each of [`MASK_PARAMS`].
    pub tones: Vec<(String, i32)>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without an open recipe.
    pub target: Option<Target>,
    pub rows: Vec<Row>,
    pub selected: Option<Selected>,
    /// Whether the overlay is shown; `None` while the tool is closed.
    pub overlay: Option<bool>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    Add(MaskKind),
    Select(usize),
    On(usize),
    Delete(usize),
    Invert(usize),
    Set(usize, MaskValue, i32),
    Drag(usize, MaskValue, i32),
    /// The drag ended at the value; `None` when there is no release position.
    DragEnd(Option<(usize, MaskValue, i32)>),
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
    let masks = vm.masks();
    let tool = vm.mask_tool();
    let (rows, selected) = vm.with_ctx(|ctx| {
        let code = ctx.texts.code();
        let rows: Vec<Row> = masks
            .iter()
            .enumerate()
            .map(|(at, mask)| Row {
                name: workspace_texts::mask_name(code, matches!(mask.shape, Shape::Radial { .. }), at + 1),
                on: mask.on,
                selected: tool.is_some_and(|tool| tool.selected == at),
            })
            .collect();
        let selected = tool.and_then(|tool| {
            let mask = masks.get(tool.selected)?;
            let feather = match mask.shape {
                Shape::Radial { feather, .. } => {
                    let name = workspace_texts::text_for(code, WorkspaceText::MaskFeather);
                    Some((format!("{name} {feather}"), feather))
                }
                _ => None,
            };
            let tones = MASK_PARAMS
                .into_iter()
                .enumerate()
                .map(|(at, param)| {
                    let value = mask_tone_value(mask.tone, at);
                    let text = feature_texts::text_for(code, FeatureText::EditPanelRow { param, value });
                    (text, value)
                })
                .collect();
            Some(Selected {
                index: tool.selected,
                invert: mask.invert,
                feather,
                tones,
            })
        });
        (rows, selected)
    });
    Snapshot {
        target: Some(target),
        rows,
        selected,
        overlay: tool.map(|tool| tool.overlay),
    }
}

fn button(out: &mut PanelBuilder<'_>, id: u32, area: RectD, text: String, active: bool) {
    out.push(id, area, ItemKind::Button { text, active }, true);
}

fn slider(out: &mut PanelBuilder<'_>, ids: (u32, u32), text: &str, value: i32, (min, max): (i32, i32)) {
    let area = out.row(LABEL_HEIGHT + SLIDER_HEIGHT);
    out.push(
        ids.0,
        RectD {
            height: LABEL_HEIGHT,
            ..area
        },
        ItemKind::Label { text: text.to_owned() },
        true,
    );
    out.push(
        ids.1,
        RectD {
            y: area.y + LABEL_HEIGHT,
            height: SLIDER_HEIGHT,
            ..area
        },
        ItemKind::Slider {
            value: f64::from(value),
            min: f64::from(min),
            max: f64::from(max),
        },
        true,
    );
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelMasks));
    let Some(target) = &snapshot.target else {
        return;
    };
    let area = out.row(ROW);
    let width = ((area.width - GAP) / 2.0).max(0.0);
    let left = RectD { width, ..area };
    let right = RectD {
        x: area.right() - width,
        width,
        ..area
    };
    let text = out.text(WorkspaceText::AddLinear);
    button(out, target.index(ADD_LINEAR_CODE), left, text, false);
    let text = out.text(WorkspaceText::AddRadial);
    button(out, target.index(ADD_RADIAL_CODE), right, text, false);
    for (at, row) in (0..).zip(&snapshot.rows) {
        let area = out.row(ROW);
        let part = ((area.width - 2.0 * GAP) / 4.0).max(0.0);
        let name = RectD {
            width: 2.0 * part,
            ..area
        };
        button(
            out,
            target.index(SELECT_CODE + at),
            name,
            row.name.clone(),
            row.selected,
        );
        let text = out.text(WorkspaceText::MaskOn);
        out.push(
            target.index(ON_CODE + at),
            RectD {
                x: name.right() + GAP,
                width: part,
                ..area
            },
            ItemKind::Check { text, checked: row.on },
            true,
        );
        let text = out.text(WorkspaceText::MaskDelete);
        let delete = RectD {
            x: area.right() - part,
            width: part,
            ..area
        };
        button(out, target.index(DELETE_CODE + at), delete, text, false);
    }
    if let Some(selected) = &snapshot.selected {
        let area = out.row(ROW);
        let text = out.text(WorkspaceText::MaskInvert);
        out.push(
            target.index(INVERT_CODE),
            area,
            ItemKind::Check {
                text,
                checked: selected.invert,
            },
            true,
        );
        if let Some((text, value)) = &selected.feather {
            let ids = (target.index(FEATHER_LABEL_CODE), target.index(FEATHER_CODE));
            slider(out, ids, text, *value, (0, LOCAL_FEATHER_MAX));
        }
        for ((at, (text, value)), param) in (0..).zip(&selected.tones).zip(MASK_PARAMS) {
            let ids = (target.index(TONE_LABEL_CODE + at), target.index(TONE_CODE + at));
            slider(out, ids, text, *value, param.range());
        }
    }
    if let Some(checked) = snapshot.overlay {
        let area = out.row(ROW);
        let text = out.text(WorkspaceText::MaskShowOverlay);
        out.push(
            target.index(OVERLAY_CODE),
            area,
            ItemKind::Check { text, checked },
            true,
        );
        let area = out.row(ROW);
        let text = out.text(WorkspaceText::MaskDone);
        button(out, target.index(DONE_CODE), area, text, false);
    }
}

/// The value a slider code belongs to, with its range and the value a double click gives.
fn slider_of(code: u32) -> Option<(MaskValue, (i32, i32), i32)> {
    if code == FEATHER_CODE {
        let neutral = crate::viewmodels::main::DEFAULT_FEATHER;
        return Some((MaskValue::Feather, (0, LOCAL_FEATHER_MAX), neutral));
    }
    let at = usize::try_from(code.checked_sub(TONE_CODE)?).ok()?;
    let param = MASK_PARAMS.get(at)?;
    Some((MaskValue::Tone(at), param.range(), 0))
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let id = match *outcome {
        Outcome::Click { id, .. } | Outcome::Drag { id, .. } | Outcome::DragEnd { id, .. } => id,
        Outcome::DoubleClick(id) | Outcome::DragCancel(id) => id,
        _ => return None,
    };
    let target = snapshot.target.as_ref()?;
    let code = target.code(id.index)?;
    let command = if let Some((value, range, neutral)) = slider_of(code) {
        let index = snapshot.selected.as_ref()?.index;
        let at = |position| item.and_then(|item| edit_rows::value_at(item, position, range));
        match *outcome {
            Outcome::Click { at: position, .. } => Command::Set(index, value, at(position)?),
            Outcome::Drag { at: position, .. } => Command::Drag(index, value, at(position)?),
            // Without the item the drag still ends.
            Outcome::DragEnd { at: position, .. } => Command::DragEnd(at(position).map(|to| (index, value, to))),
            Outcome::DragCancel(_) => Command::DragEnd(None),
            Outcome::DoubleClick(_) => Command::Set(index, value, neutral),
            _ => return None,
        }
    } else {
        if !matches!(outcome, Outcome::Click { .. }) {
            return None;
        }
        let row = |base: u32| -> Option<usize> {
            let at = usize::try_from(code.checked_sub(base)?).ok()?;
            (at < snapshot.rows.len()).then_some(at)
        };
        match code {
            ADD_LINEAR_CODE => Command::Add(MaskKind::Linear),
            ADD_RADIAL_CODE => Command::Add(MaskKind::Radial),
            INVERT_CODE => Command::Invert(snapshot.selected.as_ref()?.index),
            OVERLAY_CODE => Command::Overlay,
            DONE_CODE => Command::Done,
            SELECT_CODE..ON_CODE => Command::Select(row(SELECT_CODE)?),
            ON_CODE..DELETE_CODE => Command::On(row(ON_CODE)?),
            DELETE_CODE..TONE_LABEL_CODE => Command::Delete(row(DELETE_CODE)?),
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
    // The scene on screen may be older than a photo change, a cancelled drag or another list of masks.
    if vm.edit_gesture() != Some(*gesture) {
        return ChangeSet::default();
    }
    let epoch = *folder_epoch;
    match action.command {
        Command::Add(kind) => vm.add_mask(photo, epoch, kind),
        Command::Select(index) => vm.select_mask(photo, epoch, index),
        Command::On(index) => vm.toggle_mask(photo, epoch, index),
        Command::Delete(index) => vm.delete_mask(photo, epoch, index),
        Command::Invert(index) => vm.invert_mask(photo, epoch, index),
        Command::Set(index, value, to) => vm.set_mask_value(photo, epoch, index, value, to, false),
        Command::Drag(index, value, to) => vm.set_mask_value(photo, epoch, index, value, to, true),
        Command::DragEnd(last) => {
            let mut changes = last
                .map(|(index, value, to)| vm.set_mask_value(photo, epoch, index, value, to, true))
                .unwrap_or_default();
            changes.merge(vm.edit_drag_end());
            changes
        }
        Command::Overlay => vm.toggle_mask_overlay(),
        Command::Done => vm.close_masks(),
    }
}
