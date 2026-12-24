//! Rust-only (no C# counterpart): the Tone curve panel of Develop (step D13): a read-only graph of the curve and one
//! value text and mouse slider for each of its three points. The sliders act as those of [`super::develop`].

use std::sync::Arc;

use pr_imaging::develop::lut::curve_points;

use crate::input::primitives::RectD;
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::edit::EditParam;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::develop::{self, Target};
use crate::workspace::panels::edit_rows::{self, SliderRow};
use crate::workspace::panels::{PanelKind, ShellSnapshot};
use crate::workspace::scene::ItemKind;

pub use super::develop::Action;

/// The item id of the graph, above the codes of the rows and the buttons of Develop.
const GRAPH_CODE: u32 = 132;
/// Height of the graph, DIP.
const HEIGHT: f64 = 100.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// One row per point of the curve, the chosen one marked; empty without an open recipe.
    pub rows: Vec<String>,
    /// The sliders, in the order of `rows`.
    pub sliders: Vec<SliderRow>,
    /// The parameter the keys change.
    pub chosen: Option<EditParam>,
    pub target: Option<Target>,
    /// What [`curve_points`] makes of the curve on screen; `None` without a recipe.
    pub points: Option<Arc<[f32; 256]>>,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let Some((recipe, target)) = develop::open_recipe(vm) else {
        return Snapshot::default();
    };
    let (rows, sliders) = edit_rows::rows(vm, &recipe, PanelKind::Curve);
    // Before shows the photo without its curve.
    let curve = if vm.is_before_shown() {
        [0; 3]
    } else {
        recipe.develop.curve
    };
    Snapshot {
        rows,
        sliders,
        chosen: vm.edit_param(),
        target: Some(target),
        points: Some(Arc::new(curve_points(curve))),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelCurve));
    let (Some(target), Some(points)) = (&snapshot.target, &snapshot.points) else {
        return;
    };
    let area = out.row(HEIGHT);
    let graph = ItemKind::Curve {
        points: Arc::clone(points),
    };
    out.push(target.index(GRAPH_CODE), area, graph, true);
    let values = edit_rows::params_of(PanelKind::Curve)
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
    let param = edit_rows::param_of(target.code(id.index)?)?;
    Some(Action {
        target: target.clone(),
        command: develop::slider_command(param, *outcome, item)?,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    develop::apply(vm, action)
}
