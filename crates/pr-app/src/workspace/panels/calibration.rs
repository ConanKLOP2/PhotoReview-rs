//! Rust-only (no C# counterpart): the Calibration panel of Develop: the shadow tint, then hue and saturation of the
//! three primaries ([`super::look_rows`]).

use crate::input::primitives::RectD;
use crate::localization::look_texts::{self, LookText};
use crate::viewmodels::edit::{LookField, Primary, PrimaryAxis};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::look_rows::{self, LookRow};

const FIELDS: [LookField; 7] = [
    LookField::ShadowTint,
    LookField::Primary(Primary::Red, PrimaryAxis::Hue),
    LookField::Primary(Primary::Red, PrimaryAxis::Saturation),
    LookField::Primary(Primary::Green, PrimaryAxis::Hue),
    LookField::Primary(Primary::Green, PrimaryAxis::Saturation),
    LookField::Primary(Primary::Blue, PrimaryAxis::Hue),
    LookField::Primary(Primary::Blue, PrimaryAxis::Saturation),
];

/// The item codes of the headings of the primaries, below those of the sliders.
const RED_CODE: u32 = 1;
const GREEN_CODE: u32 = 2;
const BLUE_CODE: u32 = 3;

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
    out.section(look_texts::text_for(out.language(), LookText::PanelCalibration));
    let Some(target) = &snapshot.target else {
        return;
    };
    for row in &snapshot.rows {
        if let LookField::Primary(primary, PrimaryAxis::Hue) = row.field {
            let code = match primary {
                Primary::Red => RED_CODE,
                Primary::Green => GREEN_CODE,
                Primary::Blue => BLUE_CODE,
            };
            let heading = look_texts::text_for(out.language(), LookText::Primary(primary));
            out.label(target.index(code), heading);
        }
        look_rows::push(out, target, row);
    }
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let (target, code) = develop::hit(outcome, snapshot.target.as_ref())?;
    Some(Action {
        target: target.clone(),
        command: look_rows::command(code, *outcome, item)?,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    look_rows::apply(vm, &action.target, action.command)
}
