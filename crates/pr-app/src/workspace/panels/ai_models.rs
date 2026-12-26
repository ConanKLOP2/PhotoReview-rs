//! Rust-only (no C# counterpart): the AI models panel of Develop: the installed model files with their size and a button
//! that removes one, and the space the stored denoised pictures take. Without either the panel has no items.

use pr_core::ai::models::ModelFile;

use crate::input::primitives::RectD;
use crate::localization::ai_texts::{self, AiText};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// Each model has a label and a button: their item indices are twice its place, and one more.
const PER_MODEL: u32 = 2;
/// The item index of the row of the denoised pictures; even, as a label.
const DENOISED_INDEX: u32 = u32::MAX - 1;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Snapshot {
    /// The id and the size in bytes of each installed model.
    pub models: Vec<(String, u64)>,
    /// The bytes of the stored denoised pictures.
    pub denoised: u64,
}

/// Removes the model of this id.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Action(pub String);

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let row = |model: &ModelFile| (model.id.clone(), model.bytes);
    Snapshot {
        models: vm.ai_models().iter().map(row).collect(),
        denoised: vm.ai_denoised_bytes(),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(ai_texts::text_for(out.language(), AiText::ModelsPanel));
    for (at, (id, bytes)) in (0u32..).zip(&snapshot.models) {
        let index = at * PER_MODEL;
        out.label(index, ai_texts::model_row(id, *bytes));
        let area: RectD = out.row(ROW);
        let text = ai_texts::text_for(out.language(), AiText::ModelDelete);
        out.push(index + 1, area, ItemKind::Button { text, active: false }, true);
    }
    if snapshot.denoised > 0 {
        let text = ai_texts::denoised_row(out.language(), snapshot.denoised);
        out.label(DENOISED_INDEX, text);
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    if id.index % PER_MODEL != 1 {
        return None;
    }
    let at = usize::try_from(id.index / PER_MODEL).ok()?;
    snapshot.models.get(at).map(|(model, _)| Action(model.clone()))
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    vm.ai_remove_model(&action.0)
}

pub(crate) fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    vm.ai_models_want(visible)
}
