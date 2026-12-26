//! Rust-only (no C# counterpart): the guide lines on the photo while the guided upright tool is open
//! ([`MainViewModel::toggle_guided_upright`]). A press and drag draws a line, one near an end moves that end. The
//! window paints the lines; the area that takes the presses is invisible.

use crate::input::primitives::{PointD, RectD};
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::PanelBuilder;
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::panels::develop::Target;
use crate::workspace::panels::mask_overlay::point_on;
use crate::workspace::scene::ItemKind;

/// The item code of the photo.
const AREA_CODE: u32 = 0;
/// How near to an end a press takes that end, DIP.
const GRIP: f64 = 12.0;

/// The photo and the lines on it.
#[derive(Debug, Clone, PartialEq)]
pub struct Frame {
    pub target: Target,
    /// The photo in viewport coordinates: origin and size on screen.
    pub photo: RectD,
    /// The two ends of each line, as fractions of the photo as it is shown.
    pub lines: Vec<(PointD, PointD)>,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// There whenever a recipe is open: a release must arrive also without a frame.
    pub target: Option<Target>,
    /// `None` without the tool, and until the picture without its perspective is on screen.
    pub frame: Option<Frame>,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    /// The press at `from` has moved to `to`, both fractions of the photo as it is shown; `grab`: the end it was on.
    Drag {
        grab: Option<(usize, bool)>,
        from: PointD,
        to: PointD,
    },
    DragEnd,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub command: Command,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, shell: &ShellSnapshot) -> Snapshot {
    let photo = shell.photo;
    let positive = |value: f64| value.is_finite() && value > 0.0;
    let target = || {
        Some(Target {
            photo: vm.edit_photo()?.to_owned(),
            folder_epoch: vm.workspace_revisions().folder,
            gesture: vm.edit_gesture()?,
        })
    };
    let frame = || {
        if !positive(photo.width) || !positive(photo.height) {
            return None;
        }
        let (look, upright) = vm.guide_frame()?;
        let (width, height) = look.size(upright.0, upright.1);
        let map = look.point_map(upright.0, upright.1);
        let share = |(x, y): (f64, f64)| {
            let (x, y) = map.shown(x, y);
            PointD {
                x: (x + 0.5) / f64::from(width),
                y: (y + 0.5) / f64::from(height),
            }
        };
        Some(Frame {
            target: target()?,
            photo,
            lines: vm
                .guide_lines(upright)
                .iter()
                .map(|line| (share(line.from), share(line.to)))
                .collect(),
        })
    };
    Snapshot {
        target: target(),
        frame: frame(),
    }
}

/// The photo of `frame` in the coordinates of the image area `area`.
pub fn photo_rect(area: RectD, frame: &Frame) -> RectD {
    RectD {
        x: area.x + frame.photo.x,
        y: area.y + frame.photo.y,
        ..frame.photo
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    let Some(frame) = &snapshot.frame else {
        return;
    };
    let photo = photo_rect(out.area(), frame);
    out.push(frame.target.index(AREA_CODE), photo, ItemKind::DragArea, true);
}

/// The line, and whether it is its second end, of the end of `frame` nearest to `at` within the grip.
fn grabbed(frame: &Frame, photo: RectD, at: PointD) -> Option<(usize, bool)> {
    frame
        .lines
        .iter()
        .enumerate()
        .flat_map(|(line, &(from, to))| [(line, false, from), (line, true, to)])
        .map(|(line, last, end)| {
            let end = point_on(photo, end);
            ((end.x - at.x).hypot(end.y - at.y), line, last)
        })
        .filter(|&(distance, ..)| distance <= GRIP)
        .min_by(|a, b| a.0.total_cmp(&b.0))
        .map(|(_, line, last)| (line, last))
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let target = snapshot.target.as_ref()?;
    let command = match *outcome {
        Outcome::Drag { id, from, at } => {
            let frame = snapshot.frame.as_ref()?;
            if frame.target.code(id.index) != Some(AREA_CODE) {
                return None;
            }
            // The item of the photo is the photo on screen.
            let photo = item?;
            let share = |point: PointD| PointD {
                x: (point.x - photo.x) / photo.width,
                y: (point.y - photo.y) / photo.height,
            };
            Command::Drag {
                grab: grabbed(frame, photo, from),
                from: share(from),
                to: share(at),
            }
        }
        // The last move came before it. The panel has one item, so also a press of an older gesture ends here.
        Outcome::DragEnd { .. } | Outcome::DragCancel(_) => Command::DragEnd,
        _ => return None,
    };
    Some(Action {
        target: target.clone(),
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    match action.command {
        // The scene on screen may be older than a photo change or a removed line.
        Command::Drag { .. } if vm.edit_gesture() != Some(action.target.gesture) => ChangeSet::default(),
        Command::Drag { grab, from, to } => {
            vm.guide_drag(&action.target.photo, action.target.folder_epoch, grab, from, to)
        }
        Command::DragEnd => vm.guide_drag_end(),
    }
}
