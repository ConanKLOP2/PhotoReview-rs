//! Rust-only (no C# counterpart): the Effects panel of Develop: one value text and one mouse slider per parameter of
//! the vignette, whose sliders act as those of [`super::develop`], and under them those of the film grain
//! ([`super::look_rows`]).

use crate::input::primitives::RectD;
use crate::localization::look_texts::{self, LookText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::edit::{EditParam, LookField};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{PanelBuilder, PanelUi};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::edit_rows::{self, SliderRow};
use crate::workspace::panels::look_rows::{self, LookRow};
use crate::workspace::panels::{PanelKind, ShellSnapshot};

/// The heading of the grain, above the codes of the buttons of the other Develop panels.
const GRAIN_CODE: u32 = 131;
const GRAIN: [LookField; 3] = [LookField::GrainAmount, LookField::GrainSize, LookField::GrainRoughness];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// One row per parameter of this panel, the chosen one marked; empty without an open recipe.
    pub rows: Vec<String>,
    /// The sliders, in the order of `rows`.
    pub sliders: Vec<SliderRow>,
    /// The parameter the keys change.
    pub chosen: Option<EditParam>,
    /// The sliders of the grain.
    pub grain: Vec<LookRow>,
    pub target: Option<Target>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Action {
    /// On a slider of the vignette.
    Vignette(develop::Action),
    /// On a slider of the grain.
    Grain {
        target: Target,
        command: look_rows::Command,
    },
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((recipe, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    let (rows, sliders) = edit_rows::rows(vm, &recipe, PanelKind::Effects);
    Snapshot {
        rows,
        sliders,
        chosen: vm.edit_param(),
        grain: look_rows::rows(vm, &recipe, &GRAIN),
        target: Some(target),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelEffects));
    let Some(target) = &snapshot.target else {
        return;
    };
    let values = edit_rows::params_of(PanelKind::Effects)
        .zip(&snapshot.rows)
        .zip(&snapshot.sliders);
    for ((param, row), &slider) in values {
        edit_rows::push(out, target, param, row, slider, snapshot.chosen == Some(param));
    }
    let heading = look_texts::text_for(out.language(), LookText::Grain);
    out.label(target.index(GRAIN_CODE), heading);
    for row in &snapshot.grain {
        look_rows::push(out, target, row);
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
    if let Some(command) = look_rows::command(code, *outcome, item) {
        return Some(Action::Grain {
            target: target.clone(),
            command,
        });
    }
    let param = edit_rows::param_of(code)?;
    Some(Action::Vignette(develop::Action {
        target: target.clone(),
        command: develop::slider_command(param, *outcome, item)?,
    }))
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    match action {
        Action::Vignette(action) => develop::apply(vm, action),
        Action::Grain { target, command } => look_rows::apply(vm, target, *command),
    }
}

/// Call after [`apply`]: see [`develop::keep_scroll`].
pub fn keep_scroll(ui: &mut PanelUi, vm: &MainViewModel, action: &Action) {
    match action {
        Action::Vignette(action) => develop::keep_scroll(ui, vm, action),
        Action::Grain { .. } => look_rows::keep_scroll(ui),
    }
}
