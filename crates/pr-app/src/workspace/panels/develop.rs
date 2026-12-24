//! Rust-only (no C# counterpart): the Develop panel (steps W6 and W10): one value text and one mouse slider per edit
//! parameter, Reset all and Before/After. While the row of the chosen parameter is on screen the overlay's edit panel
//! is hidden (`develop_values_visible`). The rows themselves are in [`edit_rows`](super::edit_rows).

use crate::input::primitives::RectD;
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::edit::EditParam;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, GROUP_RIGHT, PanelBuilder, PanelUi, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::edit_rows::{self, CODE_BITS, SliderRow};
use crate::workspace::scene::ItemKind;

/// An item id is the gesture (low 24 bits of it) above a code: the rows have those of
/// [`edit_rows`](super::edit_rows), the buttons these.
const RESET_CODE: u32 = 128;
const BEFORE_CODE: u32 = 129;
const CROP_CODE: u32 = 130;
const KEEP_RATIO_CODE: u32 = 131;

/// What the commands of one scene are for. A press begun under another target does nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub photo: String,
    pub folder_epoch: i64,
    /// [`MainViewModel::edit_gesture`].
    pub gesture: u64,
}

impl Target {
    /// The item id of `code`. Ids carry the gesture, so the pointer cannot carry a press over to another photo or past
    /// a cancelled drag.
    pub(super) fn index(&self, code: u32) -> u32 {
        // Cut on purpose: the low 24 bits tell consecutive gestures apart.
        let bits = (self.gesture & 0x00FF_FFFF) as u32;
        (bits << CODE_BITS) | code
    }

    /// The code of `index`; `None` for an id of another target.
    pub(super) fn code(&self, index: u32) -> Option<u32> {
        let code = index & ((1 << CODE_BITS) - 1);
        (self.index(code) == index).then_some(code)
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// One row per parameter, the chosen one marked; empty without an open recipe.
    pub rows: Vec<String>,
    /// The sliders, in the order of `rows`.
    pub sliders: Vec<SliderRow>,
    /// The parameter the keys change.
    pub chosen: Option<EditParam>,
    pub target: Option<Target>,
    /// The unedited photo is on screen.
    pub before: bool,
    /// The crop frame is open; the value: a drag keeps the ratio.
    pub crop: Option<bool>,
}

impl Snapshot {
    /// The panel holds the edit values (whether they are on screen depends on the layout).
    pub fn shows_values(&self) -> bool {
        !self.rows.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// The slider is dragged to the value.
    Drag(EditParam, i32),
    /// The drag ended at the value; `None` when there is no release position (the capture was lost).
    DragEnd(Option<(EditParam, i32)>),
    /// A click on the slider.
    Set(EditParam, i32),
    /// A double click on the slider.
    Clear(EditParam),
    ResetAll,
    BeforeAfter,
    /// Opens the crop frame, or closes it and keeps the crop.
    Crop,
    KeepRatio,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let (Some(recipe), Some(photo), Some(gesture)) = (vm.edit_recipe(), vm.edit_photo(), vm.edit_gesture()) else {
        return Snapshot::default();
    };
    let chosen = vm.edit_param();
    let rows: Vec<String> = vm.with_ctx(|ctx| {
        EditParam::ALL
            .iter()
            .map(|&param| {
                let value = param.value(&recipe);
                let row = feature_texts::text_for(ctx.texts.code(), FeatureText::EditPanelRow { param, value });
                if chosen == Some(param) {
                    format!("▸ {row}")
                } else {
                    row
                }
            })
            .collect()
    });
    let sliders: Vec<SliderRow> = EditParam::ALL
        .iter()
        .map(|&param| SliderRow {
            value: param.value(&recipe),
            enabled: !matches!(param, EditParam::CropX | EditParam::CropY) || recipe.crop.is_some(),
        })
        .collect();
    Snapshot {
        rows,
        sliders,
        chosen,
        target: Some(Target {
            photo: photo.to_owned(),
            folder_epoch: vm.workspace_revisions().folder,
            gesture,
        }),
        before: vm.is_before_shown(),
        crop: vm.is_cropping().then(|| vm.crop_keeps_ratio()),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelDevelop));
    let Some(target) = &snapshot.target else {
        return;
    };
    let values = EditParam::ALL.iter().zip(&snapshot.rows).zip(&snapshot.sliders);
    for ((&param, row), &slider) in values {
        edit_rows::push(out, target, param, row, slider, snapshot.chosen == Some(param));
    }
    let area = out.row(ROW);
    let width = ((area.width - GAP) / 2.0).max(0.0);
    let reset = out.text(WorkspaceText::ResetAll);
    out.push(
        target.index(RESET_CODE),
        RectD { width, ..area },
        ItemKind::Button {
            text: reset,
            active: false,
        },
        true,
    );
    let before = out.text(WorkspaceText::BeforeAfter);
    out.push(
        target.index(BEFORE_CODE),
        RectD {
            x: area.right() - width,
            width,
            ..area
        },
        ItemKind::Button {
            text: before,
            active: snapshot.before,
        },
        true,
    );
    let area = out.row(ROW);
    let crop = out.text(WorkspaceText::Crop);
    out.push(
        target.index(CROP_CODE),
        RectD { width, ..area },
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
            RectD {
                x: area.right() - width,
                width,
                ..area
            },
            ItemKind::Check { text, checked },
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
    let param = edit_rows::param_of(code);
    let command = match (param, *outcome) {
        (Some(param), Outcome::Click { at, .. }) => Command::Set(param, edit_rows::value_at(item?, at, param.range())?),
        (Some(param), Outcome::Drag { at, .. }) => Command::Drag(param, edit_rows::value_at(item?, at, param.range())?),
        // Without the item the drag still ends.
        (Some(param), Outcome::DragEnd { at, .. }) => Command::DragEnd(
            item.and_then(|item| edit_rows::value_at(item, at, param.range()))
                .map(|value| (param, value)),
        ),
        (Some(_), Outcome::DragCancel(_)) => Command::DragEnd(None),
        (Some(param), Outcome::DoubleClick(_)) => Command::Clear(param),
        (None, Outcome::Click { .. }) if code == RESET_CODE => Command::ResetAll,
        (None, Outcome::Click { .. }) if code == BEFORE_CODE => Command::BeforeAfter,
        (None, Outcome::Click { .. }) if code == CROP_CODE => Command::Crop,
        (None, Outcome::Click { .. }) if code == KEEP_RATIO_CODE => Command::KeepRatio,
        _ => return None,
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
        Command::Drag(param, value) => vm.edit_drag(photo, epoch, param, value),
        Command::DragEnd(last) => {
            let mut changes = last
                .map(|(param, value)| vm.edit_drag(photo, epoch, param, value))
                .unwrap_or_default();
            changes.merge(vm.edit_drag_end());
            changes
        }
        Command::Set(param, value) => vm.edit_set(photo, epoch, param, value),
        Command::Clear(param) => vm.edit_clear(photo, epoch, param),
        Command::ResetAll => vm.edit_reset_all(photo, epoch),
        Command::BeforeAfter => vm.toggle_before_after(),
        Command::Crop => vm.toggle_crop(),
        Command::KeepRatio => vm.toggle_crop_ratio(),
    }
}

/// Call after [`apply`]. A parameter chosen with the pointer does not scroll the column: the second click of a double
/// click must find the same row. The crop button does: the row it chooses is not under the pointer.
pub fn keep_scroll(ui: &mut PanelUi, vm: &MainViewModel, action: &Action) {
    if action.command == Command::Crop {
        return;
    }
    if let Some(param) = vm.edit_param() {
        ui.keep_scroll(GROUP_RIGHT, edit_rows::reveal_key(param));
    }
}
