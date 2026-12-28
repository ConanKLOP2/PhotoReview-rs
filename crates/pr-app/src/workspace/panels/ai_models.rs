//! Rust-only (no C# counterpart): the AI models panel of Library and Develop: every model of the list with its size and
//! whether it is installed, with buttons that remove it, download it or install it from a file, the progress of that,
//! and the space the stored denoised pictures take. Without the AI tools the panel has no items.

use pr_core::ai::models::ModelFile;

use crate::input::primitives::RectD;
use crate::localization::ai_texts::{self, AiText};
use crate::viewmodels::main::{AiProgressView, ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{BAR, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// The item indices of a model: its place times this, plus one of the offsets below.
const PER_MODEL: u32 = 5;
const NAME: u32 = 0;
const STATE: u32 = 1;
// "Delete" and "Download" differ, so that a press on one is never released as the other.
const DELETE: u32 = 2;
const DOWNLOAD: u32 = 3;
const INSTALL: u32 = 4;
/// The item indices of the rows that belong to no model, far above those of the models.
const DENOISED_INDEX: u32 = u32::MAX - 1;
const PROGRESS_BAR: u32 = u32::MAX - 2;
const CANCEL: u32 = u32::MAX - 3;
const PROGRESS_TEXT: [u32; 3] = [u32::MAX - 6, u32::MAX - 5, u32::MAX - 4];
/// The first index of the lines of an error.
const ERROR_TEXT: u32 = u32::MAX - 1000;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModelRow {
    pub id: String,
    pub bytes: u64,
    pub installed: bool,
    /// The list gives a download address.
    pub address: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub models: Vec<ModelRow>,
    /// The bytes of the stored denoised pictures.
    pub denoised: u64,
    /// The running download or copy.
    pub fetch: Option<AiProgressView>,
    /// Why the last one failed.
    pub error: Option<String>,
    /// Nothing can be downloaded or installed now.
    pub blocked: bool,
}

/// What a button of the panel asks for; the text is the id of the model.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Remove(String),
    Download(String),
    Install(String),
    CancelFetch,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let row = |(model, installed): (&ModelFile, bool)| ModelRow {
        id: model.id.clone(),
        bytes: model.bytes,
        installed,
        address: model.url.is_some(),
    };
    Snapshot {
        models: vm.ai_model_states().into_iter().map(row).collect(),
        denoised: vm.ai_denoised_bytes(),
        fetch: vm.ai_fetch_view(),
        error: vm.ai_fetch_error().map(str::to_owned),
        blocked: vm.ai_fetch_blocked(),
    }
}

fn button(out: &mut PanelBuilder<'_>, index: u32, text: AiText, enabled: bool) {
    let area: RectD = out.row(ROW);
    let text = ai_texts::text_for(out.language(), text);
    out.push(index, area, ItemKind::Button { text, active: false }, enabled);
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(ai_texts::text_for(out.language(), AiText::ModelsPanel));
    if let Some(fetch) = &snapshot.fetch {
        let area = out.row(BAR);
        let fraction = fetch.fraction;
        out.push(PROGRESS_BAR, area, ItemKind::Progress { fraction }, true);
        out.wrapped_label(PROGRESS_TEXT, &fetch.text);
        button(out, CANCEL, AiText::Cancel, true);
    }
    if let Some(error) = &snapshot.error {
        out.whole_label(ERROR_TEXT, error);
    }
    for (at, model) in (0u32..).zip(&snapshot.models) {
        let first = at * PER_MODEL;
        out.label(first + NAME, ai_texts::model_row(&model.id, model.bytes));
        let state = if model.installed {
            AiText::ModelInstalled
        } else {
            AiText::ModelMissing
        };
        let state = ai_texts::text_for(out.language(), state);
        out.label(first + STATE, state);
        if model.installed {
            button(out, first + DELETE, AiText::ModelDelete, true);
        } else {
            if model.address {
                button(out, first + DOWNLOAD, AiText::Download, !snapshot.blocked);
            }
            button(out, first + INSTALL, AiText::InstallFromFile, !snapshot.blocked);
        }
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
    if id.index == CANCEL {
        return Some(Action::CancelFetch);
    }
    let at = usize::try_from(id.index / PER_MODEL).ok()?;
    let model = snapshot.models.get(at)?.id.clone();
    match id.index % PER_MODEL {
        DELETE => Some(Action::Remove(model)),
        DOWNLOAD => Some(Action::Download(model)),
        INSTALL => Some(Action::Install(model)),
        _ => None,
    }
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    match action {
        Action::Remove(model) => vm.ai_remove_model(model),
        Action::Download(model) => vm.ai_download_model(model),
        Action::Install(model) => vm.ai_install_model(model),
        Action::CancelFetch => vm.ai_cancel_fetch(),
    }
}

pub(crate) fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    vm.ai_models_want(visible)
}
