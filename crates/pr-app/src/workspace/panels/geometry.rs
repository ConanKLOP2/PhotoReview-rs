//! Rust-only (no C# counterpart): the Geometry panel of Develop (steps D14 and D15): the crop values and the straighten
//! angle with their sliders, the crop frame buttons and the quarter turns. The sliders act as those of [`super::develop`]; the crop values are those of the
//! photo as the screen shows it.

use crate::input::primitives::RectD;
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::edit::EditParam;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::develop::{self, Command, Target};
use crate::workspace::panels::edit_rows::{self, SliderRow};
use crate::workspace::panels::{PanelKind, ShellSnapshot};
use crate::workspace::scene::ItemKind;

pub use super::develop::Action;

/// The item ids of the buttons, above the codes of the rows.
const CROP_CODE: u32 = 130;
const KEEP_RATIO_CODE: u32 = 131;
const ROTATE_LEFT_CODE: u32 = 133;
const ROTATE_RIGHT_CODE: u32 = 134;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// One row per value, the chosen one marked; empty without an open recipe.
    pub rows: Vec<String>,
    /// The sliders, in the order of `rows`.
    pub sliders: Vec<SliderRow>,
    /// The parameter the keys change.
    pub chosen: Option<EditParam>,
    pub target: Option<Target>,
    /// The crop frame is open; the value: a drag keeps the ratio.
    pub crop: Option<bool>,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((recipe, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    let (rows, sliders) = edit_rows::rows(vm, &recipe, PanelKind::Geometry);
    Snapshot {
        rows,
        sliders,
        chosen: vm.edit_param(),
        target: Some(target),
        crop: vm.is_cropping().then(|| vm.crop_keeps_ratio()),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelGeometry));
    let Some(target) = &snapshot.target else {
        return;
    };
    let values = edit_rows::params_of(PanelKind::Geometry)
        .zip(&snapshot.rows)
        .zip(&snapshot.sliders);
    for ((param, row), &slider) in values {
        edit_rows::push(out, target, param, row, slider, snapshot.chosen == Some(param));
    }
    let area = out.row(ROW);
    let width = ((area.width - GAP) / 2.0).max(0.0);
    let left = RectD { width, ..area };
    let right = RectD {
        x: area.right() - width,
        width,
        ..area
    };
    let crop = out.text(WorkspaceText::Crop);
    out.push(
        target.index(CROP_CODE),
        left,
        ItemKind::Button {
            text: crop,
            active: snapshot.crop.is_some(),
        },
        true,
    );
    if let Some(checked) = snapshot.crop {
        let text = out.text(WorkspaceText::KeepRatio);
        out.push(
            target.index(KEEP_RATIO_CODE),
            right,
            ItemKind::Check { text, checked },
            true,
        );
    }
    let area = out.row(ROW);
    for (code, x, label) in [
        (ROTATE_LEFT_CODE, area.x, WorkspaceText::RotateLeft),
        (ROTATE_RIGHT_CODE, area.right() - width, WorkspaceText::RotateRight),
    ] {
        let text = out.text(label);
        out.push(
            target.index(code),
            RectD { x, width, ..area },
            ItemKind::Button { text, active: false },
            true,
        );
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
    let command = match (edit_rows::param_of(code), *outcome) {
        (Some(param), outcome) => develop::slider_command(param, outcome, item)?,
        (None, Outcome::Click { .. }) if code == CROP_CODE => Command::Crop,
        (None, Outcome::Click { .. }) if code == KEEP_RATIO_CODE => Command::KeepRatio,
        (None, Outcome::Click { .. }) if code == ROTATE_LEFT_CODE => Command::Turn(-1),
        (None, Outcome::Click { .. }) if code == ROTATE_RIGHT_CODE => Command::Turn(1),
        _ => return None,
    };
    Some(Action {
        target: target.clone(),
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    develop::apply(vm, action)
}
