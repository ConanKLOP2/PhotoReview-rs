//! Rust-only (no C# counterpart): the Sharpness and noise panel of Develop: one value text and one mouse slider per
//! parameter of sharpening and noise reduction, and a note on how to judge them.
//! The sliders act as those of [`super::develop`].

use crate::input::primitives::RectD;
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::edit::EditParam;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::edit_rows::{self, SliderRow};
use crate::workspace::panels::{PanelKind, ShellSnapshot};

pub use super::develop::Action;

/// The item id of the note, above the codes of the rows and of the buttons and graph of the other Develop panels.
const NOTE_CODE: u32 = 135;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// One row per parameter of this panel, the chosen one marked; empty without an open recipe.
    pub rows: Vec<String>,
    /// The sliders, in the order of `rows`.
    pub sliders: Vec<SliderRow>,
    /// The parameter the keys change.
    pub chosen: Option<EditParam>,
    pub target: Option<Target>,
    /// A slider of the panel is away from where it changes nothing.
    pub resettable: bool,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((recipe, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    let (rows, sliders) = edit_rows::rows(vm, &recipe, PanelKind::Sharpness);
    Snapshot {
        rows,
        sliders,
        chosen: vm.chosen_param(),
        target: Some(target),
        resettable: edit_rows::cleared_section(recipe.clone(), PanelKind::Sharpness) != recipe,
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelSharpness));
    let Some(target) = &snapshot.target else {
        return;
    };
    let values = edit_rows::params_of(PanelKind::Sharpness)
        .zip(&snapshot.rows)
        .zip(&snapshot.sliders);
    for ((param, row), &slider) in values {
        edit_rows::push(out, target, param, row, slider, snapshot.chosen == Some(param));
    }
    out.label(target.index(NOTE_CODE), out.text(WorkspaceText::JudgeAtActualSize));
    develop::reset_button(out, target, snapshot.resettable);
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let (target, code) = develop::hit(outcome, snapshot.target.as_ref())?;
    Some(Action {
        target: target.clone(),
        command: develop::reset_command(code, *outcome, PanelKind::Sharpness)
            .or_else(|| develop::row_command(code, *outcome, item))?,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    develop::apply(vm, action)
}
