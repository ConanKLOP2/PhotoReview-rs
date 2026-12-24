//! Rust-only (no C# counterpart): the zoom buttons in the toolbar (step W14): zoom out, Fit, 100 %, zoom in. A click
//! runs the command of the matching key, which belongs to the window, so [`apply`] does nothing.

use crate::input::primitives::RectD;
use crate::input::review_command::ReviewCommand;
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::viewmodels::viewer_state::ACTUAL_SIZE_ZOOM;
use crate::workspace::builder::PanelBuilder;
use crate::workspace::frame::{SWITCH_GAP, SWITCH_HEIGHT, SWITCH_WIDTH};
use crate::workspace::interact::Outcome;
use crate::workspace::layout::WorkspaceView;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::ItemKind;

/// Width of the step buttons and of the two named ones.
const STEP: f64 = SWITCH_WIDTH;
const LABEL: f64 = 60.0;
/// The zoom counts as 100 % within this.
const TOLERANCE: f64 = 0.001;

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    pub shown: bool,
    /// The buttons do something; false in Survey, whose cells do not zoom.
    pub enabled: bool,
    /// The photo is fitted.
    pub fit: bool,
    /// The photo is at 100 %.
    pub actual: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action(pub ReviewCommand);

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    if !vm.has_images() || vm.workspace_chrome().view == WorkspaceView::Grid {
        return Snapshot::default();
    }
    // Several photos keep their own zoom, so neither button is marked.
    let single = !vm.multi_view_visible();
    let viewer = vm.viewer().borrow();
    Snapshot {
        shown: true,
        enabled: !vm.survey().is_open(),
        fit: single && viewer.is_fit(),
        actual: single && !viewer.is_fit() && (viewer.zoom() - ACTUAL_SIZE_ZOOM).abs() < TOLERANCE,
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    if !snapshot.shown {
        return;
    }
    let area = out.area();
    let buttons = [
        ("\u{2212}".to_owned(), STEP, false, Some(WorkspaceText::ZoomOut)),
        (out.text(WorkspaceText::ZoomFit), LABEL, snapshot.fit, None),
        (out.text(WorkspaceText::ZoomActual), LABEL, snapshot.actual, None),
        ("+".to_owned(), STEP, false, Some(WorkspaceText::ZoomIn)),
    ];
    let mut x = area.x + SWITCH_GAP;
    for (index, (text, width, active, tip)) in (0..).zip(buttons) {
        let rect = RectD {
            x,
            y: area.y + (area.height - SWITCH_HEIGHT) / 2.0,
            width,
            height: SWITCH_HEIGHT,
        };
        out.push(index, rect, ItemKind::Button { text, active }, snapshot.enabled);
        if let Some(tip) = tip {
            let tip = out.text(tip);
            out.tooltip(index, tip);
        }
        x += width + SWITCH_GAP;
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let Outcome::Click { id, .. } = outcome else {
        return None;
    };
    if !snapshot.enabled {
        return None;
    }
    let command = match id.index {
        0 => ReviewCommand::ZOOM_OUT,
        1 => ReviewCommand::TOGGLE_FIT,
        2 => ReviewCommand::ZOOM_ACTUAL_SIZE,
        3 => ReviewCommand::ZOOM_IN,
        _ => return None,
    };
    Some(Action(command))
}

pub fn apply(_vm: &mut MainViewModel, _action: &Action) -> ChangeSet {
    ChangeSet::default()
}

/// The room the segment takes in the toolbar; 0 while it shows nothing.
pub fn width(snapshot: &Snapshot) -> f64 {
    if snapshot.shown {
        2.0 * STEP + 2.0 * LABEL + 4.0 * SWITCH_GAP
    } else {
        0.0
    }
}
