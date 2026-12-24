//! Rust-only (no C# counterpart): the edit values of the Develop module, as text (step W6; sliders come with W10). While
//! all its rows are on screen the overlay's edit panel is hidden (`develop_values_visible`).

use crate::input::primitives::RectD;
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::edit::EditParam;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// One row per parameter, the chosen one marked; empty without an open recipe.
    pub rows: Vec<String>,
}

impl Snapshot {
    /// The panel holds the edit values (whether they are on screen depends on the layout).
    pub fn shows_values(&self) -> bool {
        !self.rows.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action;

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some(recipe) = vm.edit_recipe() else {
        return Snapshot::default();
    };
    let chosen = vm.edit_param();
    Snapshot {
        rows: vm.with_ctx(|ctx| {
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
        }),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelDevelop));
    for (index, row) in (0..).zip(&snapshot.rows) {
        out.label(index, row.clone());
    }
}

pub fn action(_outcome: &Outcome, _item: Option<RectD>, _snapshot: &Snapshot) -> Option<Action> {
    None
}

pub fn apply(_vm: &mut MainViewModel, _action: &Action) -> ChangeSet {
    ChangeSet::default()
}
