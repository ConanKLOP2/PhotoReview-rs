//! Rust-only (no C# counterpart): the Colour mix panel of Develop: three tabs (hue, saturation, luminance) with one
//! value text and one mouse slider per colour range of the shown tab. The sliders act as those of [`super::develop`].

use crate::input::primitives::RectD;
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::edit::{EditParam, MixAxis, MixBand};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::develop::{self, Command, Target};
use crate::workspace::panels::edit_rows::{self, SliderRow};
use crate::workspace::panels::{PanelKind, ShellSnapshot};
use crate::workspace::scene::ItemKind;

pub use super::develop::Action;

/// The item id of the first tab; the other two follow it, above the codes of the other Develop panels.
const TAB_CODE: u32 = 136;
/// The tabs from left to right.
const TABS: [(MixAxis, WorkspaceText); 3] = [
    (MixAxis::Hue, WorkspaceText::MixHue),
    (MixAxis::Saturation, WorkspaceText::MixSaturation),
    (MixAxis::Luminance, WorkspaceText::MixLuminance),
];

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// The tab shown.
    pub axis: MixAxis,
    /// Which tabs hold a value other than 0, from left to right.
    pub edited: [bool; 3],
    /// One row per colour range of the shown tab, the chosen one marked; empty without an open recipe.
    pub rows: Vec<String>,
    /// The sliders, in the order of `rows`.
    pub sliders: Vec<SliderRow>,
    /// The parameter the keys change.
    pub chosen: Option<EditParam>,
    pub target: Option<Target>,
    /// A slider of the panel is away from where it changes nothing.
    pub resettable: bool,
}

/// The parameters of the tab `axis`, in the order of its rows.
fn params(axis: MixAxis) -> impl Iterator<Item = EditParam> {
    MixBand::ALL.into_iter().map(move |band| EditParam::Mix(axis, band))
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((recipe, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    let axis = vm.mix_axis();
    let (rows, sliders) = edit_rows::rows_of(vm, &recipe, params(axis));
    Snapshot {
        axis,
        edited: TABS.map(|(tab, _)| params(tab).any(|param| param.value(&recipe) != 0)),
        rows,
        sliders,
        chosen: vm.chosen_param(),
        target: Some(target),
        resettable: edit_rows::cleared_section(recipe.clone(), PanelKind::ColourMix) != recipe,
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelColourMix));
    let Some(target) = &snapshot.target else {
        return;
    };
    let area = out.row(ROW);
    let width = ((area.width - 2.0 * GAP) / 3.0).max(0.0);
    for ((at, (axis, label)), edited) in (0_u32..).zip(TABS).zip(snapshot.edited) {
        let mut text = out.text(label);
        if edited {
            text.push_str(" •");
        }
        out.push(
            target.index(TAB_CODE + at),
            RectD {
                x: area.x + f64::from(at) * (width + GAP),
                width,
                ..area
            },
            ItemKind::Button {
                text,
                active: axis == snapshot.axis,
            },
            true,
        );
    }
    let values = params(snapshot.axis).zip(&snapshot.rows).zip(&snapshot.sliders);
    for ((param, row), &slider) in values {
        edit_rows::push(out, target, param, row, slider, snapshot.chosen == Some(param));
    }
    develop::reset_button(out, target, snapshot.resettable);
}

/// What a click on the tab `code` chooses: the colour chosen now on that tab, red without one. `None` for the tab that
/// already shows the chosen mix value.
fn tab_choice(snapshot: &Snapshot, code: u32) -> Option<EditParam> {
    let at = usize::try_from(code.checked_sub(TAB_CODE)?).ok()?;
    let &(axis, _) = TABS.get(at)?;
    let band = match snapshot.chosen {
        Some(EditParam::Mix(..)) if axis == snapshot.axis => return None,
        Some(EditParam::Mix(_, band)) => band,
        _ => MixBand::Red,
    };
    Some(EditParam::Mix(axis, band))
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let (target, code) = develop::hit(outcome, snapshot.target.as_ref())?;
    let command = match (develop::row_command(code, *outcome, item), *outcome) {
        (Some(command), _) => command,
        (None, outcome) if code == develop::RESET_SECTION_CODE => {
            develop::reset_command(code, outcome, PanelKind::ColourMix)?
        }
        (None, Outcome::Click { .. }) => Command::Choose(tab_choice(snapshot, code)?),
        _ => return None,
    };
    Some(Action {
        target: target.clone(),
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    develop::apply(vm, action)
}
