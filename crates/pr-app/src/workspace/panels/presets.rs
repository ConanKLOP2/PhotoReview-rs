//! Rust-only (no C# counterpart): copy and paste of the edits and the presets, in Develop (step W9). The commands are
//! those of the "Quick edit" submenu of the right-click menu.

use pr_core::edit::preset::{Preset, PresetValues};

use crate::input::primitives::RectD;
use crate::localization::develop_texts;
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::menus::edit::EditAction;
use crate::menus::library::{MAX_VALUES, shorten};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::rating::Target;
use crate::workspace::scene::ItemKind;

const COPY: u32 = 0;
const PASTE: u32 = 1;
const SAVE: u32 = 2;
/// The note about presets that are not listed.
const MORE: u32 = 3;
const APPLY_PREVIOUS: u32 = 4;
/// Plus the place of the preset.
const PRESET: u32 = 100;

#[derive(Debug, Clone, PartialEq)]
pub struct View {
    pub target: Target,
    /// The recipe of the photo is read and can be changed.
    pub ready: bool,
    pub can_paste: bool,
    /// The values of the photo changed last, other than this one.
    pub previous: Option<PresetValues>,
    /// A preset store is connected.
    pub presets_enabled: bool,
    pub presets: Vec<Preset>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` outside Develop.
    pub view: Option<View>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub edit: EditAction,
}

pub fn key(revisions: &Revisions) -> Option<Revisions> {
    Some(Revisions {
        folder: revisions.folder,
        // A rename keeps the edit session and changes the name of its photo.
        list: revisions.list,
        edit: revisions.edit,
        language: revisions.language,
        ..Revisions::default()
    })
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    Snapshot {
        view: vm.edit_menu_state().filter(|state| state.editing).map(|state| View {
            target: Target {
                photo: state.photo,
                folder_epoch: state.folder_epoch,
            },
            ready: state.ready,
            can_paste: state.can_paste,
            previous: vm.previous_edit_values(),
            presets_enabled: state.presets_enabled,
            presets: state.presets,
        }),
    }
}

fn button(text: String) -> ItemKind {
    ItemKind::Button { text, active: false }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(view) = &snapshot.view else {
        return;
    };
    out.section(out.text(WorkspaceText::PanelPresets));
    let row = out.row(ROW);
    let half = ((row.width - GAP) / 2.0).max(0.0);
    for (index, x, text, enabled) in [
        (COPY, row.x, WorkspaceText::CopyEdits, view.ready),
        (PASTE, row.x + half + GAP, WorkspaceText::PasteEdits, view.can_paste),
    ] {
        let text = out.text(text);
        out.push(index, RectD { x, width: half, ..row }, button(text.clone()), enabled);
        // Half a row cuts the longer texts off.
        out.tooltip(index, text);
    }
    if view.previous.is_some() {
        let row = out.row(ROW);
        let text = develop_texts::apply_previous(out.language());
        out.push(APPLY_PREVIOUS, row, button(text), view.ready);
    }
    if !view.presets_enabled {
        return;
    }
    let row = out.row(ROW);
    let text = out.text(WorkspaceText::SavePreset);
    out.push(SAVE, row, button(text), view.ready);
    for (place, preset) in (0_u32..).zip(view.presets.iter().take(MAX_VALUES)) {
        let index = PRESET.saturating_add(place);
        let row = out.row(ROW);
        out.push(index, row, button(shorten(&preset.name)), view.ready);
        out.tooltip(index, preset.name.clone());
    }
    let left_out = view.presets.len().saturating_sub(MAX_VALUES);
    if left_out > 0 {
        let text = feature_texts::text_for(out.language(), FeatureText::MoreValues { count: left_out });
        out.label(MORE, text);
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = *outcome else {
        return None;
    };
    let view = snapshot.view.as_ref()?;
    let edit = match id.index {
        COPY => EditAction::Copy,
        PASTE => EditAction::Paste,
        SAVE => EditAction::SavePreset,
        // One history step, and the selection when there is one, as a preset.
        APPLY_PREVIOUS => EditAction::ApplyPreset(view.previous.clone()?),
        index => {
            let place = usize::try_from(index.checked_sub(PRESET)?).ok()?;
            EditAction::ApplyPreset(view.presets.get(place)?.values.clone())
        }
    };
    Some(Action {
        target: view.target.clone(),
        edit,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    vm.apply_edit_action(&action.target.photo, action.target.folder_epoch, &action.edit)
}
