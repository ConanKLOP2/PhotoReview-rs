//! Rust-only (no C# counterpart): the area over the photo that takes the click of the neutral point picker while it is
//! open ([`MainViewModel::toggle_neutral_pick`]). It paints nothing.

use crate::input::primitives::{PointD, RectD};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::develop::Target;
use crate::workspace::scene::ItemKind;

/// The item code of the photo.
const AREA_CODE: u32 = 0;

/// The photo that takes the click.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub target: Target,
    /// The photo in viewport coordinates: origin and size on screen.
    pub photo: RectD,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without the picker, and until a picture of the right size is on screen.
    pub frame: Option<Frame>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    /// The click, as fractions of the photo as it is shown.
    pub at: PointD,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, shell: &ShellSnapshot) -> Snapshot {
    let photo = shell.photo;
    let positive = |value: f64| value.is_finite() && value > 0.0;
    let frame = || {
        if !positive(photo.width) || !positive(photo.height) {
            return None;
        }
        vm.neutral_frame()?;
        Some(Frame {
            target: Target {
                photo: vm.edit_photo()?.to_owned(),
                folder_epoch: vm.workspace_revisions().folder,
                gesture: vm.edit_gesture()?,
            },
            photo,
        })
    };
    Snapshot { frame: frame() }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(frame) = &snapshot.frame else {
        return;
    };
    let area = out.area();
    let photo = RectD {
        x: area.x + frame.photo.x,
        y: area.y + frame.photo.y,
        ..frame.photo
    };
    out.push(frame.target.index(AREA_CODE), photo, ItemKind::DragArea, true);
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let frame = snapshot.frame.as_ref()?;
    let Outcome::Click { id, at, .. } = *outcome else {
        return None;
    };
    if frame.target.code(id.index)? != AREA_CODE {
        return None;
    }
    // The item of the photo is the photo on screen.
    let photo = item?;
    Some(Action {
        target: frame.target.clone(),
        at: PointD {
            x: (at.x - photo.x) / photo.width,
            y: (at.y - photo.y) / photo.height,
        },
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    // The scene on screen may be older than a photo change.
    if vm.edit_gesture() != Some(action.target.gesture) {
        return ChangeSet::default();
    }
    vm.pick_neutral(&action.target.photo, action.target.folder_epoch, action.at)
}
