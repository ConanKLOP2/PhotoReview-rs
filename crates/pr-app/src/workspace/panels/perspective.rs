//! Rust-only (no C# counterpart): the Perspective panel of Develop: the sliders that correct a tilted camera
//! ([`super::look_rows`]). Their values are those of the photo as the screen shows it.

use crate::input::primitives::RectD;
use crate::localization::look_texts::{self, LookText};
use crate::viewmodels::edit::LookField;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::look_rows::{self, LookRow};

const FIELDS: [LookField; 6] = [
    LookField::PerspVertical,
    LookField::PerspHorizontal,
    LookField::PerspAspect,
    LookField::PerspScale,
    LookField::PerspOffsetX,
    LookField::PerspOffsetY,
];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub target: Option<Target>,
    /// Empty without an open recipe.
    pub rows: Vec<LookRow>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub command: look_rows::Command,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((recipe, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    Snapshot {
        target: Some(target),
        rows: look_rows::rows(vm, &recipe, &FIELDS),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(look_texts::text_for(out.language(), LookText::PanelPerspective));
    let Some(target) = &snapshot.target else {
        return;
    };
    for row in &snapshot.rows {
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
    let command = look_rows::command(target.code(id.index)?, *outcome, item)?;
    Some(Action {
        target: target.clone(),
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    look_rows::apply(vm, &action.target, action.command)
}
