//! Rust-only (no C# counterpart): the "Lens corrections" panel of Develop: one value text and one mouse slider per
//! value of the lens correction. The sliders act as those of [`super::develop`]. Above them a switch for the lens
//! profile inside the file, for a photo developed from sensor data whose file has one.

use crate::input::primitives::RectD;
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::edit::EditParam;
use crate::viewmodels::main::{ChangeSet, LensProfileInfo, MainViewModel, Revisions};
use crate::workspace::builder::{PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::edit_rows::{self, SliderRow};
use crate::workspace::panels::{PanelKind, ShellSnapshot};
use crate::workspace::scene::ItemKind;

pub use super::develop::Action;

/// The item ids, above the codes of the rows and buttons of the other Develop panels.
const PROFILE_CODE: u32 = 160;
const PROFILE_REASON_CODE: u32 = 161;

/// The switch of the lens profile inside the file, in the UI language.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileSwitch {
    pub text: String,
    pub on: bool,
    /// Why it cannot be used. The switch takes a click when it is on or there is no reason.
    pub refused: Option<String>,
    pub tip: String,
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
    /// `None`: nothing to say about a profile in the file.
    pub profile: Option<ProfileSwitch>,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((recipe, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    let (rows, sliders) = edit_rows::rows(vm, &recipe, PanelKind::Lens);
    Snapshot {
        rows,
        sliders,
        chosen: vm.edit_param(),
        target: Some(target),
        profile: vm
            .lens_profile_info()
            .map(|info| vm.with_ctx(|ctx| profile_switch(ctx.texts.code(), info))),
    }
}

fn profile_switch(language: &str, info: LensProfileInfo) -> ProfileSwitch {
    let text = |text: FeatureText<'_>| feature_texts::text_for(language, text);
    let refused = info.refused.map(|reason| text(FeatureText::LensProfileRefused(reason)));
    ProfileSwitch {
        text: text(FeatureText::LensProfileSwitch),
        on: info.on,
        tip: refused.clone().unwrap_or_else(|| text(FeatureText::LensProfileTip)),
        refused,
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelLens));
    let Some(target) = &snapshot.target else {
        return;
    };
    if let Some(profile) = &snapshot.profile {
        let area = out.row(ROW);
        out.push(
            target.index(PROFILE_CODE),
            area,
            ItemKind::Check {
                text: profile.text.clone(),
                checked: profile.on,
            },
            profile.on || profile.refused.is_none(),
        );
        out.tooltip(target.index(PROFILE_CODE), profile.tip.clone());
        if let Some(reason) = &profile.refused {
            out.label(target.index(PROFILE_REASON_CODE), reason.clone());
            out.tooltip(target.index(PROFILE_REASON_CODE), reason.clone());
        }
    }
    let values = edit_rows::params_of(PanelKind::Lens)
        .zip(&snapshot.rows)
        .zip(&snapshot.sliders);
    for ((param, row), &slider) in values {
        edit_rows::push(out, target, param, row, slider, snapshot.chosen == Some(param));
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
    let command = if code == PROFILE_CODE && matches!(outcome, Outcome::Click { .. }) {
        develop::Command::LensProfile
    } else {
        develop::slider_command(edit_rows::param_of(code)?, *outcome, item)?
    };
    Some(Action {
        target: target.clone(),
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    develop::apply(vm, action)
}
