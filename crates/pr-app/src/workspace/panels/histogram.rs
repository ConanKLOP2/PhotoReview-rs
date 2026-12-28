//! Rust-only (no C# counterpart): the histogram of the image on screen, edit included (step W13). It is computed by
//! [`HistogramCoordinator`]; there is none for a photo that is not the one shown.

use std::sync::Arc;

use pr_core::text::eq_ignore_case;
use pr_imaging::decode_types::PlatformImage;
use pr_imaging::histogram::Histogram;

use crate::coordinators::histogram::HistogramCoordinator;
use crate::input::primitives::RectD;
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions, WorkspaceEvent};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::layout::WorkspaceView;
use crate::workspace::panels::{PanelKind, ShellSnapshot};
use crate::workspace::scene::{HistogramBins, ItemKind};

/// A worker's answer.
pub use crate::coordinators::histogram::HistogramEvent as Event;

/// Height of the curves, DIP.
const HEIGHT: f64 = 100.0;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// One photo is the view; without it there is no section.
    pub shown: bool,
    /// `None` until the curves of that photo are ready.
    pub bins: Option<Arc<HistogramBins>>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action;

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    vm.panel_states().histogram.shown.clone()
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    if !snapshot.shown {
        return;
    }
    out.section(out.text(WorkspaceText::PanelHistogram));
    // The area keeps its size while the curves are computed, so the column does not jump.
    let rect = out.row(HEIGHT);
    let bins = snapshot.bins.clone().unwrap_or_else(blank);
    out.push(0, rect, ItemKind::Histogram { bins }, true);
    let note = out.text(WorkspaceText::HistogramNote);
    out.label(1, note.clone());
    out.tooltip(1, note);
}

pub fn action(_outcome: &Outcome, _item: Option<RectD>, _snapshot: &Snapshot) -> Option<Action> {
    None
}

pub fn apply(_vm: &mut MainViewModel, _action: &Action) -> ChangeSet {
    ChangeSet::default()
}

/// What the view model keeps for the panel.
#[derive(Debug, Default)]
pub struct State {
    /// Made when the panel first has a photo.
    coordinator: Option<HistogramCoordinator>,
    /// The file the asked or shown histogram belongs to.
    photo: Option<String>,
    shown: Snapshot,
}

fn blank() -> Arc<HistogramBins> {
    Arc::new(HistogramBins {
        red: [0.0; 256],
        green: [0.0; 256],
        blue: [0.0; 256],
        luma: [0.0; 256],
    })
}

/// The counts as parts of the highest bin of the four channels.
fn curves(histogram: &Histogram) -> HistogramBins {
    let top = [&histogram.red, &histogram.green, &histogram.blue, &histogram.luma]
        .into_iter()
        .flat_map(|channel| channel.iter().copied())
        .max()
        .unwrap_or(0)
        .max(1);
    let scale = |channel: &[u32; 256]| -> [f32; 256] {
        std::array::from_fn(|bin| (f64::from(channel[bin]) / f64::from(top)) as f32)
    };
    HistogramBins {
        red: scale(&histogram.red),
        green: scale(&histogram.green),
        blue: scale(&histogram.blue),
        luma: scale(&histogram.luma),
    }
}

/// The photo whose picture is on screen and that picture, edit included. `None` while another photo is on its way: the
/// picture still drawn is then not the current one.
fn on_screen(vm: &MainViewModel) -> Option<(String, PlatformImage)> {
    let presented = vm.presenter().presented_file_path()?;
    let current = vm.presenter().current_presented_path()?;
    if !eq_ignore_case(presented, current) {
        return None;
    }
    Some((presented.to_owned(), vm.current_image()?.clone()))
}

/// Computes the histogram of the photo on screen while the panel is open.
pub fn want(vm: &mut MainViewModel, visible: bool) -> ChangeSet {
    // The grid, Compare and Survey do not show the one photo. A video has no histogram: its poster is not it.
    let shown = visible
        && vm.has_images()
        && !vm.multi_view_visible()
        && !vm.current_is_video()
        && vm.workspace_chrome().view != WorkspaceView::Grid;
    let target = if shown { on_screen(vm) } else { None };
    if target.is_some() && vm.panel_states().histogram.coordinator.is_none() {
        let runner = vm.panel_runner();
        let send = vm.panel_sender();
        let coordinator = HistogramCoordinator::new(runner, move |event| {
            send(WorkspaceEvent::Histogram(event));
        });
        vm.panel_states_mut().histogram.coordinator = Some(coordinator);
    }
    let state = &mut vm.panel_states_mut().histogram;
    let same = matches!(
        (state.photo.as_deref(), &target),
        (Some(old), Some((new, _))) if eq_ignore_case(old, new)
    );
    let mut bins = None;
    if let Some(coordinator) = state.coordinator.as_mut() {
        // Never the curves of another photo; a new picture of the same one keeps them until its own are ready.
        if !same {
            coordinator.clear();
        }
        coordinator.want(target.as_ref().map(|(_, image)| image));
        if coordinator.current().is_some() {
            bins = state.shown.bins.clone();
        }
    }
    state.photo = target.map(|(path, _)| path);
    publish(vm, Snapshot { shown, bins })
}

pub fn handle_event(vm: &mut MainViewModel, event: Event) -> ChangeSet {
    let state = &mut vm.panel_states_mut().histogram;
    let Some(coordinator) = state.coordinator.as_mut() else {
        return ChangeSet::default();
    };
    if !coordinator.complete(event) {
        return ChangeSet::default();
    }
    let next = Snapshot {
        shown: state.shown.shown,
        bins: coordinator.current().map(|histogram| Arc::new(curves(histogram))),
    };
    publish(vm, next)
}

/// Keeps `next` and reports it when it differs.
fn publish(vm: &mut MainViewModel, next: Snapshot) -> ChangeSet {
    let state = &mut vm.panel_states_mut().histogram;
    if next == state.shown {
        return ChangeSet::default();
    }
    state.shown = next;
    vm.note_panel_data(PanelKind::Histogram)
}
