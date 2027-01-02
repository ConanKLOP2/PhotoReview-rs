//! Rust-only (no C# counterpart): the Develop panel (steps W6 and W10): one value text and one mouse slider per edit
//! parameter but those of the tone curve ([`super::curve`]), the colour mix ([`super::colour_mix`]), sharpening and
//! noise ([`super::sharpness`]), the vignette ([`super::effects`]) and the crop ([`super::geometry`]), Reset all,
//! Before/After, the neutral point picker ([`super::neutral_pick`]) and the two Auto buttons: light and colour above
//! the first row, white balance above its two rows. When the overlay's edit panel
//! is hidden is `develop_values_visible`. The rows themselves are in [`edit_rows`].

use pr_core::edit::recipe::EditRecipe;

use crate::input::primitives::RectD;
use crate::localization::develop_texts;
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::edit::{AutoKind, EditParam, TypedValue};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, GROUP_RIGHT, PanelBuilder, PanelUi, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::edit_rows::{self, CODE_BITS, SliderRow};
use crate::workspace::panels::{PanelKind, ShellSnapshot};
use crate::workspace::scene::ItemKind;

/// An item id is the gesture (low 24 bits of it) above a code: the rows have those of
/// [`edit_rows`], the buttons these.
const RESET_CODE: u32 = 128;
const BEFORE_CODE: u32 = 129;
const PICK_CODE: u32 = 130;
const AUTO_TONE_CODE: u32 = 131;
const AUTO_BALANCE_CODE: u32 = 132;
/// "Reset section" of the panels that have one, above their own buttons.
pub(super) const RESET_SECTION_CODE: u32 = 148;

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

    /// The photo and the folder epoch while the gesture of the target is still the current one; `None` once the scene
    /// on screen is older than a photo change or a cancelled drag.
    pub(super) fn live(&self, vm: &MainViewModel) -> Option<(&str, i64)> {
        (vm.edit_gesture() == Some(self.gesture)).then_some((self.photo.as_str(), self.folder_epoch))
    }
}

/// The target and the item code behind a click or a slider gesture; `None` for another outcome, without a target, or
/// for an id of another target.
pub(super) fn hit<'a>(outcome: &Outcome, target: Option<&'a Target>) -> Option<(&'a Target, u32)> {
    let id = match *outcome {
        Outcome::Click { id, .. } | Outcome::Drag { id, .. } | Outcome::DragEnd { id, .. } => id,
        Outcome::DoubleClick(id) | Outcome::DragCancel(id) => id,
        _ => return None,
    };
    let target = target?;
    Some((target, target.code(id.index)?))
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// One row per parameter of this panel, the chosen one marked; empty without an open recipe.
    pub rows: Vec<String>,
    /// The sliders, in the order of `rows`.
    pub sliders: Vec<SliderRow>,
    /// The parameter the keys change.
    pub chosen: Option<EditParam>,
    pub target: Option<Target>,
    /// The unedited photo is on screen.
    pub before: bool,
    /// The neutral point picker is open.
    pub picking: bool,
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
    /// A double click on the value text: asks for the value.
    Type(EditParam),
    /// Chooses the value without changing it (a tab of the colour mix).
    Choose(EditParam),
    ResetAll,
    /// Resets the sliders of one panel.
    ResetSection(PanelKind),
    BeforeAfter,
    /// Opens the neutral point picker, or closes it.
    PickNeutral,
    /// Sets values from the photo itself.
    Auto(AutoKind),
    /// Opens the crop frame, or closes it and keeps the crop.
    Crop,
    KeepRatio,
    /// Turns the photo by this many quarter turns clockwise.
    Turn(i32),
    /// Switches the lens profile inside the file on or off.
    LensProfile,
    /// Switches the correction by the lens database on or off.
    LensDatabase,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

/// The recipe being edited and the target of the commands on it; `None` outside edit mode and while it is read.
pub(super) fn open_recipe(vm: &MainViewModel) -> Option<(EditRecipe, Target)> {
    let target = Target {
        photo: vm.edit_photo()?.to_owned(),
        folder_epoch: vm.workspace_revisions().folder,
        gesture: vm.edit_gesture()?,
    };
    Some((vm.edit_recipe()?, target))
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((recipe, target)) = open_recipe(vm) else {
        return Snapshot::default();
    };
    let (rows, sliders) = edit_rows::rows(vm, &recipe, PanelKind::Develop);
    Snapshot {
        rows,
        sliders,
        chosen: vm.chosen_param(),
        target: Some(target),
        before: vm.is_before_shown(),
        picking: vm.is_picking_neutral(),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelDevelop));
    let Some(target) = &snapshot.target else {
        return;
    };
    let values = edit_rows::params_of(PanelKind::Develop)
        .zip(&snapshot.rows)
        .zip(&snapshot.sliders);
    for ((param, row), &slider) in values {
        let auto = match param {
            EditParam::Exposure => Some((AUTO_TONE_CODE, WorkspaceText::AutoTone)),
            EditParam::Temperature => Some((AUTO_BALANCE_CODE, WorkspaceText::AutoBalance)),
            _ => None,
        };
        if let Some((code, text)) = auto {
            let text = out.text(text);
            let area = out.row(ROW);
            out.push(target.index(code), area, ItemKind::Button { text, active: false }, true);
        }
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
    let pick = out.text(WorkspaceText::PickNeutral);
    let area = out.row(ROW);
    out.push(
        target.index(PICK_CODE),
        area,
        ItemKind::Button {
            text: pick,
            active: snapshot.picking,
        },
        true,
    );
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let (target, code) = hit(outcome, snapshot.target.as_ref())?;
    let command = match (row_command(code, *outcome, item), *outcome) {
        (Some(command), _) => command,
        (None, Outcome::Click { .. }) if code == RESET_CODE => Command::ResetAll,
        (None, Outcome::Click { .. }) if code == BEFORE_CODE => Command::BeforeAfter,
        (None, Outcome::Click { .. }) if code == PICK_CODE => Command::PickNeutral,
        (None, Outcome::Click { .. }) if code == AUTO_TONE_CODE => Command::Auto(AutoKind::Tone),
        (None, Outcome::Click { .. }) if code == AUTO_BALANCE_CODE => Command::Auto(AutoKind::Balance),
        _ => return None,
    };
    Some(Action {
        target: target.clone(),
        command,
    })
}

/// Adds the "Reset section" button of a panel; `edited`: there is something to reset.
pub(super) fn reset_button(out: &mut PanelBuilder<'_>, target: &Target, edited: bool) {
    let text = develop_texts::reset_section(out.language());
    let area = out.row(ROW);
    out.push(
        target.index(RESET_SECTION_CODE),
        area,
        ItemKind::Button { text, active: false },
        edited,
    );
}

/// The command of a click on the "Reset section" button of the panel `kind`.
pub(super) fn reset_command(code: u32, outcome: Outcome, kind: PanelKind) -> Option<Command> {
    (code == RESET_SECTION_CODE && matches!(outcome, Outcome::Click { .. })).then_some(Command::ResetSection(kind))
}

/// What `outcome` on the slider or the value text of a parameter row with `code` means; `None` for anything else.
pub(super) fn row_command(code: u32, outcome: Outcome, item: Option<RectD>) -> Option<Command> {
    if let Some(param) = edit_rows::param_of(code) {
        return slider_command(param, outcome, item);
    }
    let param = edit_rows::label_param_of(code)?;
    matches!(outcome, Outcome::DoubleClick(_)).then_some(Command::Type(param))
}

/// What `outcome` on the slider of `param` (`item`: its rectangle) means.
pub(super) fn slider_command(param: EditParam, outcome: Outcome, item: Option<RectD>) -> Option<Command> {
    Some(match outcome {
        Outcome::Click { at, .. } => Command::Set(param, edit_rows::value_at(item?, at, param.range())?),
        Outcome::Drag { at, .. } => Command::Drag(param, edit_rows::value_at(item?, at, param.range())?),
        // Without the item the drag still ends.
        Outcome::DragEnd { at, .. } => Command::DragEnd(
            item.and_then(|item| edit_rows::value_at(item, at, param.range()))
                .map(|value| (param, value)),
        ),
        Outcome::DragCancel(_) => Command::DragEnd(None),
        Outcome::DoubleClick(_) => Command::Clear(param),
        _ => return None,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    let Some((photo, epoch)) = action.target.live(vm) else {
        return ChangeSet::default();
    };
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
        Command::Type(param) => vm.edit_type(photo, epoch, TypedValue::Param(param)),
        Command::Choose(param) => vm.edit_choose(photo, epoch, param),
        Command::ResetAll => vm.edit_reset_all(photo, epoch),
        Command::ResetSection(kind) => vm.edit_reset_section(photo, epoch, kind),
        Command::BeforeAfter => vm.toggle_before_after(),
        Command::PickNeutral => vm.toggle_neutral_pick(photo, epoch),
        Command::Auto(kind) => vm.auto_adjust(photo, epoch, kind),
        Command::Crop => vm.toggle_crop(),
        Command::KeepRatio => vm.toggle_crop_ratio(),
        Command::Turn(turns) => vm.edit_turn(photo, epoch, turns),
        Command::LensProfile => vm.lens_profile_toggle(photo, epoch),
        Command::LensDatabase => vm.lens_database_toggle(photo, epoch),
    }
}

/// Call after [`apply`]. A parameter chosen with the pointer does not scroll the column, also when the history below
/// gets shorter: the second click of a double click must find the same row. The crop button does scroll: the row it
/// chooses is not under the pointer.
pub fn keep_scroll(ui: &mut PanelUi, vm: &MainViewModel, action: &Action) {
    if action.command == Command::Crop {
        return;
    }
    ui.hold_scroll(GROUP_RIGHT);
    if let Some(param) = vm.chosen_param() {
        ui.keep_scroll(GROUP_RIGHT, edit_rows::reveal_key(param));
    }
}
