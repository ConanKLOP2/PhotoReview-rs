//! Rust-only (no C# counterpart): the crop frame over the photo (`docs/WORKSPACE-PLAN.md`, W15): an area that moves the
//! frame, four edges and four corners. It takes every pointer press inside the image area while it is open. The window
//! paints it ([`frame_rects`]); its items are invisible. It also says where the grid of a held straighten or
//! perspective slider lies ([`Snapshot::grid`]), which takes no press.

use crate::input::primitives::{PointD, RectD};
use crate::viewmodels::edit::EditParam;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::crop::CropPart;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::develop::Target;
use crate::workspace::panels::{PanelKind, ShellSnapshot};
use crate::workspace::scene::ItemKind;

/// How far an edge can be grabbed, across; a corner takes a square of twice this.
const GRIP: f64 = 12.0;

/// The frame as it is shown.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub target: Target,
    /// The photo in viewport coordinates: origin and size on screen.
    pub photo: RectD,
    /// The kept part, as fractions 0..=1 of the photo.
    pub kept: RectD,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `None` without the frame, and until the whole photo is on screen.
    pub frame: Option<Frame>,
    /// The photo in viewport coordinates while the straighten or a perspective slider is held: a grid lies over it.
    pub grid: Option<RectD>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    /// The part is this far (fractions of the photo) from where it was pressed.
    Drag(CropPart, PointD),
    DragEnd,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, shell: &ShellSnapshot) -> Snapshot {
    let photo = shell.photo;
    let positive = |value: f64| value.is_finite() && value > 0.0;
    let placed = positive(photo.width) && positive(photo.height);
    let frame = || {
        let (rect, (width, height)) = vm.crop_frame()?;
        if !placed {
            return None;
        }
        let (width, height) = (f64::from(width), f64::from(height));
        Some(Frame {
            target: Target {
                photo: vm.edit_photo()?.to_owned(),
                folder_epoch: vm.workspace_revisions().folder,
                gesture: vm.edit_gesture()?,
            },
            photo,
            kept: RectD {
                x: f64::from(rect.x) / width,
                y: f64::from(rect.y) / height,
                width: f64::from(rect.width) / width,
                height: f64::from(rect.height) / height,
            },
        })
    };
    let aligning =
        vm.edit_drag_param() == Some(EditParam::Straighten) || vm.edit_drag_panel() == Some(PanelKind::Perspective);
    Snapshot {
        frame: frame(),
        grid: (placed && aligning).then_some(photo),
    }
}

/// The photo and the frame on it, in the coordinates of `area` (the image area).
pub fn frame_rects(area: RectD, frame: &Frame) -> (RectD, RectD) {
    let photo = RectD {
        x: area.x + frame.photo.x,
        y: area.y + frame.photo.y,
        ..frame.photo
    };
    let kept = RectD {
        x: photo.x + frame.kept.x * photo.width,
        y: photo.y + frame.kept.y * photo.height,
        width: frame.kept.width * photo.width,
        height: frame.kept.height * photo.height,
    };
    (photo, kept)
}

/// Where `part` of the frame at `kept` can be grabbed.
fn grip(kept: RectD, part: CropPart) -> RectD {
    // One axis: the whole side for 0, else a band around that edge.
    let band = |start: f64, length: f64, edge: i8, width: f64| match edge {
        0 => (start, length),
        -1 => (start - width / 2.0, width),
        _ => (start + length - width / 2.0, width),
    };
    let corner = part.horizontal != 0 && part.vertical != 0;
    let width = if corner { 2.0 * GRIP } else { GRIP };
    let (x, across) = band(kept.x, kept.width, part.horizontal, width);
    let (y, down) = band(kept.y, kept.height, part.vertical, width);
    RectD {
        x,
        y,
        width: across,
        height: down,
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(frame) = &snapshot.frame else {
        return;
    };
    let (_, kept) = frame_rects(out.area(), frame);
    for (code, part) in (0..).zip(CropPart::ALL) {
        out.push(
            frame.target.index(code),
            grip(kept, part),
            ItemKind::CropPart(part),
            true,
        );
    }
}

pub fn action(outcome: &Outcome, _item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let frame = snapshot.frame.as_ref()?;
    let part = |index| {
        let code = usize::try_from(frame.target.code(index)?).ok()?;
        CropPart::ALL.get(code).copied()
    };
    let command = match *outcome {
        Outcome::Drag { id, from, at } => Command::Drag(
            part(id.index)?,
            PointD {
                x: (at.x - from.x) / frame.photo.width,
                y: (at.y - from.y) / frame.photo.height,
            },
        ),
        // The last move came before it.
        Outcome::DragEnd { id, .. } | Outcome::DragCancel(id) => {
            part(id.index)?;
            Command::DragEnd
        }
        _ => return None,
    };
    Some(Action {
        target: frame.target.clone(),
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    // The scene on screen may be older than a photo change or a cancelled drag.
    if vm.edit_gesture() != Some(action.target.gesture) {
        return ChangeSet::default();
    }
    match action.command {
        Command::Drag(part, by) => vm.crop_drag(&action.target.photo, action.target.folder_epoch, part, by),
        Command::DragEnd => vm.edit_drag_end(),
    }
}
