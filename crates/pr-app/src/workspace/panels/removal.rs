//! Rust-only (no C# counterpart): the "Remove object" panel of Develop, under the Masks panel: the button of the tool,
//! the brush while it is open with what is to be known before "Remove", and the list of the removed objects with
//! on/off, delete and, for the selected one, opacity, feather and "Make again". The painting on the photo is
//! [`super::mask_overlay`]. While the tool is open the question about a missing model, the progress and the note of
//! the AI tools show here.

use pr_core::edit::local::{BRUSH_RADIUS_MAX, BRUSH_RADIUS_MIN, LOCAL_FEATHER_MAX};

use crate::input::primitives::RectD;
use crate::localization::ai_texts::{self, AiText};
use crate::localization::workspace_texts::{self, WorkspaceText};
use crate::viewmodels::main::{
    AiPanelView, BrushSettings, BrushValue, ChangeSet, MainViewModel, RemovalValue, Revisions,
};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ai_status::{self, AI_CANCEL_CODE, DOWNLOAD_CODE, INSTALL_CODE};
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::{ShellSnapshot, edit_rows, masks};
use crate::workspace::scene::ItemKind;

/// The item codes, below the ones of the AI status; those of a row add its index.
const TOOL_CODE: u32 = 1;
const SIZE_LABEL_CODE: u32 = 2;
const SIZE_CODE: u32 = 3;
const ERASE_CODE: u32 = 4;
const CLEAR_CODE: u32 = 5;
const RUN_CODE: u32 = 6;
const OPACITY_LABEL_CODE: u32 = 7;
const OPACITY_CODE: u32 = 8;
const FEATHER_LABEL_CODE: u32 = 9;
const FEATHER_CODE: u32 = 10;
const REMAKE_CODE: u32 = 11;
const HINT_CODE: u32 = 12;
/// After the three rows of the hint.
const OVERLAY_CODE: u32 = 15;
const DONE_CODE: u32 = 16;
/// Three rows for each warning.
const WARNING_CODE: u32 = 18;
const SELECT_CODE: u32 = 32;
const ON_CODE: u32 = 48;
const DELETE_CODE: u32 = 64;
/// Three rows for each removal.
const STALE_CODE: u32 = 80;
const STALE_END: u32 = 128;

/// One removed object of the list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub name: String,
    pub on: bool,
    pub selected: bool,
    /// It should be made again.
    pub stale: bool,
}

/// The open tool.
#[derive(Debug, Clone, PartialEq)]
pub struct Tool {
    /// The text and the value.
    pub size: (String, i32),
    pub erase: bool,
    /// Whether the painting is shown.
    pub overlay: bool,
    /// Something is painted.
    pub painted: bool,
    /// What is to be known before "Remove".
    pub warnings: Vec<AiText>,
    pub ai: Option<AiPanelView>,
}

/// The selected removal, while the tool is open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selected {
    pub index: usize,
    /// The text and the value.
    pub opacity: (String, i32),
    pub feather: (String, i32),
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without an open recipe.
    pub target: Option<Target>,
    /// The AI tools are connected.
    pub available: bool,
    pub tool: Option<Tool>,
    pub rows: Vec<Row>,
    pub selected: Option<Selected>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// Opens or closes the tool.
    Tool,
    /// The size of the brush.
    Size(i32),
    Erase,
    Overlay,
    Done,
    Clear,
    /// "Remove".
    Run,
    Select(usize),
    On(usize),
    Delete(usize),
    Remake(usize),
    Set(usize, RemovalValue, i32),
    Drag(usize, RemovalValue, i32),
    /// The drag ended at the value; `None` when there is no release position.
    DragEnd(Option<(usize, RemovalValue, i32)>),
    AiDownload,
    AiInstall,
    AiCancel,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((_, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    let code = vm.with_ctx(|ctx| ctx.texts.code().to_owned());
    let named = |text, value: i32| {
        let name = workspace_texts::text_for(&code, text);
        (format!("{name} {value}"), value)
    };
    let tool = vm.mask_tool().filter(|tool| tool.removing);
    let removals = vm.removals();
    let rows = removals
        .iter()
        .enumerate()
        .map(|(at, removal)| Row {
            name: ai_texts::removal_name(&code, at + 1),
            on: removal.on,
            selected: tool.is_some_and(|tool| tool.selected == at),
            stale: vm.removal_is_stale(at),
        })
        .collect();
    let selected = tool.and_then(|tool| {
        let removal = removals.get(tool.selected)?;
        Some(Selected {
            index: tool.selected,
            opacity: named(WorkspaceText::SpotOpacity, removal.opacity),
            feather: named(WorkspaceText::MaskFeather, removal.feather),
        })
    });
    let tool = tool.and_then(|open| {
        let brush: BrushSettings = vm.brush()?;
        // The size in percent of the long side of the photo.
        let size = f64::from(brush.radius) / 1000.0;
        let name = workspace_texts::text_for(&code, WorkspaceText::BrushSize);
        Some(Tool {
            size: (format!("{name}: {size:.1} %"), brush.radius),
            erase: brush.erase,
            overlay: open.overlay,
            painted: !vm.painted_strokes().is_empty(),
            warnings: vm.removal_warnings(),
            ai: vm.ai_view(),
        })
    });
    Snapshot {
        target: Some(target),
        available: vm.ai_view().is_some(),
        tool,
        rows,
        selected,
    }
}

fn build_tool(tool: &Tool, target: &Target, out: &mut PanelBuilder<'_>) {
    let text = |out: &PanelBuilder<'_>, text| ai_texts::text_for(out.language(), text);
    let hint = text(out, AiText::RemoveHint);
    ai_status::wrapped(out, target, HINT_CODE, &hint);
    let ids = (target.index(SIZE_LABEL_CODE), target.index(SIZE_CODE));
    masks::slider(
        out,
        ids,
        &tool.size.0,
        tool.size.1,
        (BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX),
    );
    let area = out.row(ROW);
    let erase = out.text(WorkspaceText::BrushErase);
    out.push(
        target.index(ERASE_CODE),
        area,
        ItemKind::Check {
            text: erase,
            checked: tool.erase,
        },
        true,
    );
    let area = out.row(ROW);
    let shown = text(out, AiText::ShowPaint);
    out.push(
        target.index(OVERLAY_CODE),
        area,
        ItemKind::Check {
            text: shown,
            checked: tool.overlay,
        },
        true,
    );
    // Above "Clear" and "Remove", which come with the first stroke.
    let area = out.row(ROW);
    let done = out.text(WorkspaceText::MaskDone);
    masks::button(out, target.index(DONE_CODE), area, done, false);
    if tool.painted {
        ai_status::wide_button(out, target.index(CLEAR_CODE), AiText::ClearPaint);
        ai_status::primary_button(out, target.index(RUN_CODE), AiText::RemoveRun, true);
        let wait = text(out, AiText::RemoveWait);
        out.tooltip(target.index(RUN_CODE), wait);
    }
    // Below the buttons: a warning that comes up while painting must not move them under the mouse.
    for (first, &warning) in (WARNING_CODE..).step_by(3).zip(&tool.warnings) {
        let line = text(out, warning);
        ai_status::wrapped(out, target, first, &line);
    }
    if let Some(ai) = &tool.ai {
        ai_status::build_ai_status(ai, target, out);
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(ai_texts::text_for(out.language(), AiText::RemoveTool));
    let Some(target) = &snapshot.target else {
        return;
    };
    if snapshot.available {
        let area = out.row(ROW);
        let text = ai_texts::text_for(out.language(), AiText::RemoveTool);
        masks::button(out, target.index(TOOL_CODE), area, text, snapshot.tool.is_some());
        let tip = ai_texts::text_for(out.language(), AiText::RemoveWait);
        out.tooltip(target.index(TOOL_CODE), tip);
    }
    if let Some(tool) = &snapshot.tool {
        build_tool(tool, target, out);
    }
    for (at, row) in (0..).zip(&snapshot.rows) {
        let area = out.row(ROW);
        let part = ((area.width - 2.0 * GAP) / 4.0).max(0.0);
        let name = RectD {
            width: 2.0 * part,
            ..area
        };
        masks::button(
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
        masks::button(out, target.index(DELETE_CODE + at), delete, text, false);
        if row.stale && STALE_CODE + 3 * at < STALE_END {
            let text = ai_texts::text_for(out.language(), AiText::RemoveStale);
            ai_status::wrapped(out, target, STALE_CODE + 3 * at, &text);
        }
    }
    if let Some(selected) = &snapshot.selected {
        let ids = (target.index(OPACITY_LABEL_CODE), target.index(OPACITY_CODE));
        masks::slider(out, ids, &selected.opacity.0, selected.opacity.1, (1, 100));
        let ids = (target.index(FEATHER_LABEL_CODE), target.index(FEATHER_CODE));
        masks::slider(
            out,
            ids,
            &selected.feather.0,
            selected.feather.1,
            (0, LOCAL_FEATHER_MAX),
        );
        if snapshot.available {
            ai_status::wide_button(out, target.index(REMAKE_CODE), AiText::MakeAgain);
        }
    }
}

/// The value a slider code belongs to, with its range and the value a double click gives.
fn slider_of(code: u32) -> Option<(RemovalValue, (i32, i32), i32)> {
    match code {
        OPACITY_CODE => Some((RemovalValue::Opacity, (1, 100), 100)),
        FEATHER_CODE => Some((RemovalValue::Feather, (0, LOCAL_FEATHER_MAX), 0)),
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
    } else if code == SIZE_CODE {
        let range = (BRUSH_RADIUS_MIN, BRUSH_RADIUS_MAX);
        let at = |position| item.and_then(|item| edit_rows::value_at(item, position, range));
        match *outcome {
            Outcome::Click { at: position, .. }
            | Outcome::Drag { at: position, .. }
            | Outcome::DragEnd { at: position, .. } => Command::Size(at(position)?),
            Outcome::DoubleClick(_) => Command::Size(BrushSettings::default().radius),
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
            TOOL_CODE => Command::Tool,
            ERASE_CODE => Command::Erase,
            OVERLAY_CODE => Command::Overlay,
            DONE_CODE => Command::Done,
            CLEAR_CODE => Command::Clear,
            RUN_CODE => Command::Run,
            REMAKE_CODE => Command::Remake(snapshot.selected.as_ref()?.index),
            DOWNLOAD_CODE => Command::AiDownload,
            INSTALL_CODE => Command::AiInstall,
            AI_CANCEL_CODE => Command::AiCancel,
            SELECT_CODE..ON_CODE => Command::Select(row(SELECT_CODE)?),
            ON_CODE..DELETE_CODE => Command::On(row(ON_CODE)?),
            DELETE_CODE..STALE_CODE => Command::Delete(row(DELETE_CODE)?),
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
    // The scene on screen may be older than a photo change, a cancelled drag or another list.
    if vm.edit_gesture() != Some(*gesture) {
        return ChangeSet::default();
    }
    let epoch = *folder_epoch;
    match action.command {
        Command::Tool => vm.toggle_removal_tool(photo, epoch),
        Command::Size(to) => vm.set_brush_value(BrushValue::Size, to),
        Command::Erase => vm.toggle_brush_erase(),
        Command::Overlay => vm.toggle_mask_overlay(),
        Command::Done => vm.close_masks(),
        Command::Clear => vm.clear_painted(),
        Command::Run => vm.remove_painted(photo, epoch),
        Command::Select(index) => vm.select_removal(photo, epoch, index),
        Command::On(index) => vm.toggle_removal(photo, epoch, index),
        Command::Delete(index) => vm.delete_removal(photo, epoch, index),
        Command::Remake(index) => vm.remake_removal(photo, epoch, index),
        Command::Set(index, value, to) => vm.set_removal_value(photo, epoch, index, value, to, false),
        Command::Drag(index, value, to) => vm.set_removal_value(photo, epoch, index, value, to, true),
        Command::DragEnd(last) => {
            let mut changes = last
                .map(|(index, value, to)| vm.set_removal_value(photo, epoch, index, value, to, true))
                .unwrap_or_default();
            changes.merge(vm.edit_drag_end());
            changes
        }
        Command::AiDownload => vm.ai_download(),
        Command::AiInstall => vm.ai_install_from_file(),
        Command::AiCancel => vm.cancel_ai(),
    }
}
