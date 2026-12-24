//! Rust-only (no C# counterpart): the Develop panel (steps W6 and W10): one value text and one mouse slider per edit
//! parameter, Reset all and Before/After. While all its items are on screen the overlay's edit panel is hidden
//! (`develop_values_visible`).

use crate::input::primitives::{PointD, RectD};
use crate::localization::feature_texts::{self, FeatureText};
use crate::localization::workspace_texts::WorkspaceText;
use crate::viewmodels::edit::EditParam;
use crate::viewmodels::main::{ChangeSet, MainViewModel, Revisions};
use crate::workspace::builder::{GAP, PanelBuilder, ROW};
use crate::workspace::interact::Outcome;
use crate::workspace::panels::ShellSnapshot;
use crate::workspace::scene::{ItemKind, SLIDER_KNOB_WIDTH};

/// Heights of one parameter's row: its value text, and its slider under it.
const LABEL_HEIGHT: f64 = 18.0;
const SLIDER_HEIGHT: f64 = 14.0;

/// An item id is the gesture (low 24 bits of it) above one of these codes: the sliders are 0 to 7 in the order of
/// [`EditParam::ALL`], their texts follow from [`LABEL_CODE`].
const LABEL_CODE: u32 = 8;
const RESET_CODE: u32 = 16;
const BEFORE_CODE: u32 = 17;
const CROP_CODE: u32 = 18;
const KEEP_RATIO_CODE: u32 = 19;
const CODE_BITS: u32 = 8;

/// How near (DIP) the knob's neutral position a pointer still means 0 on a slider with values both ways. Without it no
/// physical pixel gives 0 at some display scales (150%); from 100% up the nearest one is never further than this.
const NEUTRAL_SNAP: f64 = 0.5;

/// What the commands of one scene are for. A press begun under another target does nothing.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub photo: String,
    pub folder_epoch: i64,
    /// [`MainViewModel::edit_gesture`].
    pub gesture: u64,
}

impl Target {
    /// The item id of `code`. Ids carry the gesture, so the pointer cannot carry a press over to another photo or past
    /// a cancelled drag.
    pub(super) fn index(&self, code: u32) -> u32 {
        // Cut on purpose: the low 24 bits tell consecutive gestures apart.
        let bits = (self.gesture & 0x00FF_FFFF) as u32;
        (bits << CODE_BITS) | code
    }

    /// The code of `index`; `None` for an id of another target.
    pub(super) fn code(&self, index: u32) -> Option<u32> {
        let code = index & ((1 << CODE_BITS) - 1);
        (self.index(code) == index).then_some(code)
    }
}

/// One slider as it is shown.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SliderRow {
    pub value: i32,
    /// An offset has nothing to move without a crop.
    pub enabled: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// One row per parameter, the chosen one marked; empty without an open recipe.
    pub rows: Vec<String>,
    /// The sliders, in the order of `rows`.
    pub sliders: Vec<SliderRow>,
    pub target: Option<Target>,
    /// The unedited photo is on screen.
    pub before: bool,
    /// The crop frame is open; the value: a drag keeps the ratio.
    pub crop: Option<bool>,
}

impl Snapshot {
    /// The panel holds the edit values (whether they are on screen depends on the layout).
    pub fn shows_values(&self) -> bool {
        !self.rows.is_empty()
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct Action {
    pub target: Target,
    pub command: Command,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Command {
    /// The slider is dragged to the value.
    Drag(EditParam, i32),
    /// The drag ended at the value; `None` when there is no release position (the capture was lost).
    DragEnd(Option<(EditParam, i32)>),
    /// A click on the slider.
    Set(EditParam, i32),
    /// A double click on the slider.
    Clear(EditParam),
    ResetAll,
    BeforeAfter,
    /// Opens the crop frame, or closes it and keeps the crop.
    Crop,
    KeepRatio,
}

pub fn key(_revisions: &Revisions) -> Option<Revisions> {
    None
}

pub fn read(vm: &MainViewModel, _shell: &ShellSnapshot) -> Snapshot {
    let (Some(recipe), Some(photo), Some(gesture)) = (vm.edit_recipe(), vm.edit_photo(), vm.edit_gesture()) else {
        return Snapshot::default();
    };
    let chosen = vm.edit_param();
    let rows: Vec<String> = vm.with_ctx(|ctx| {
        EditParam::ALL
            .iter()
            .map(|&param| {
                let value = param.value(&recipe);
                let row = feature_texts::text_for(ctx.texts.code(), FeatureText::EditPanelRow { param, value });
                if chosen == Some(param) {
                    format!("▸ {row}")
                } else {
                    row
                }
            })
            .collect()
    });
    let sliders: Vec<SliderRow> = EditParam::ALL
        .iter()
        .map(|&param| SliderRow {
            value: param.value(&recipe),
            enabled: !matches!(param, EditParam::CropX | EditParam::CropY) || recipe.crop.is_some(),
        })
        .collect();
    Snapshot {
        rows,
        sliders,
        target: Some(Target {
            photo: photo.to_owned(),
            folder_epoch: vm.workspace_revisions().folder,
            gesture,
        }),
        before: vm.is_before_shown(),
        crop: vm.is_cropping().then(|| vm.crop_keeps_ratio()),
    }
}

pub fn build(snapshot: &Snapshot, out: &mut PanelBuilder<'_>) {
    out.section(out.text(WorkspaceText::PanelDevelop));
    let Some(target) = &snapshot.target else {
        return;
    };
    let values = EditParam::ALL.iter().zip(&snapshot.rows).zip(&snapshot.sliders);
    for (code, ((param, row), slider)) in (0..).zip(values) {
        let area = out.row(LABEL_HEIGHT + SLIDER_HEIGHT);
        out.push(
            target.index(LABEL_CODE + code),
            RectD {
                height: LABEL_HEIGHT,
                ..area
            },
            ItemKind::Label { text: row.clone() },
            true,
        );
        let (min, max) = param.range();
        out.push(
            target.index(code),
            RectD {
                y: area.y + LABEL_HEIGHT,
                height: SLIDER_HEIGHT,
                ..area
            },
            ItemKind::Slider {
                value: f64::from(slider.value),
                min: f64::from(min),
                max: f64::from(max),
            },
            slider.enabled,
        );
    }
    let area = out.row(ROW);
    let width = ((area.width - GAP) / 2.0).max(0.0);
    let reset = out.text(WorkspaceText::ResetAll);
    out.push(
        target.index(RESET_CODE),
        RectD { width, ..area },
        ItemKind::Button {
            text: reset,
            active: false,
        },
        true,
    );
    let before = out.text(WorkspaceText::BeforeAfter);
    out.push(
        target.index(BEFORE_CODE),
        RectD {
            x: area.right() - width,
            width,
            ..area
        },
        ItemKind::Button {
            text: before,
            active: snapshot.before,
        },
        true,
    );
    let area = out.row(ROW);
    let crop = out.text(WorkspaceText::Crop);
    out.push(
        target.index(CROP_CODE),
        RectD { width, ..area },
        ItemKind::Button {
            text: crop,
            active: snapshot.crop.is_some(),
        },
        true,
    );
    if let Some(checked) = snapshot.crop {
        let text = out.text(WorkspaceText::KeepRatio);
        out.push(
            target.index(KEEP_RATIO_CODE),
            RectD {
                x: area.right() - width,
                width,
                ..area
            },
            ItemKind::Check { text, checked },
            true,
        );
    }
}

/// The value of a slider of `range` at `at`: the inverse of where the painter puts the knob's middle, with 0 held
/// within [`NEUTRAL_SNAP`]. `None` for a slider too narrow to move.
fn value_at(item: RectD, at: PointD, (min, max): (i32, i32)) -> Option<i32> {
    let span = item.width - SLIDER_KNOB_WIDTH;
    if !span.is_finite() || span <= 0.0 || !at.x.is_finite() {
        return None;
    }
    let along = at.x - item.x - SLIDER_KNOB_WIDTH / 2.0;
    if min < 0 && max > 0 && (along - span * f64::from(-min) / f64::from(max - min)).abs() <= NEUTRAL_SNAP {
        return Some(0);
    }
    let share = (along / span).clamp(0.0, 1.0);
    // `share` is in 0..=1, so the result is within `min..=max`.
    Some((f64::from(min) + (share * f64::from(max - min)).round()) as i32)
}

pub fn action(outcome: &Outcome, item: Option<RectD>, snapshot: &Snapshot) -> Option<Action> {
    let id = match *outcome {
        Outcome::Click { id, .. } | Outcome::Drag { id, .. } | Outcome::DragEnd { id, .. } => id,
        Outcome::DoubleClick(id) | Outcome::DragCancel(id) => id,
        _ => return None,
    };
    let target = snapshot.target.as_ref()?;
    let code = target.code(id.index)?;
    let param = usize::try_from(code)
        .ok()
        .and_then(|at| EditParam::ALL.get(at).copied());
    let command = match (param, *outcome) {
        (Some(param), Outcome::Click { at, .. }) => Command::Set(param, value_at(item?, at, param.range())?),
        (Some(param), Outcome::Drag { at, .. }) => Command::Drag(param, value_at(item?, at, param.range())?),
        // Without the item the drag still ends.
        (Some(param), Outcome::DragEnd { at, .. }) => Command::DragEnd(
            item.and_then(|item| value_at(item, at, param.range()))
                .map(|value| (param, value)),
        ),
        (Some(_), Outcome::DragCancel(_)) => Command::DragEnd(None),
        (Some(param), Outcome::DoubleClick(_)) => Command::Clear(param),
        (None, Outcome::Click { .. }) if code == RESET_CODE => Command::ResetAll,
        (None, Outcome::Click { .. }) if code == BEFORE_CODE => Command::BeforeAfter,
        (None, Outcome::Click { .. }) if code == CROP_CODE => Command::Crop,
        (None, Outcome::Click { .. }) if code == KEEP_RATIO_CODE => Command::KeepRatio,
        _ => return None,
    };
    Some(Action {
        target: target.clone(),
        command,
    })
}

pub fn apply(vm: &mut MainViewModel, action: &Action) -> ChangeSet {
    let Target {
        photo,
        folder_epoch,
        gesture,
    } = &action.target;
    // The scene on screen may be older than a photo change or a cancelled drag.
    if vm.edit_gesture() != Some(*gesture) {
        return ChangeSet::default();
    }
    let epoch = *folder_epoch;
    match action.command {
        Command::Drag(param, value) => vm.edit_drag(photo, epoch, param, value),
        Command::DragEnd(last) => {
            let mut changes = last
                .map(|(param, value)| vm.edit_drag(photo, epoch, param, value))
                .unwrap_or_default();
            changes.merge(vm.edit_drag_end());
            changes
        }
        Command::Set(param, value) => vm.edit_set(photo, epoch, param, value),
        Command::Clear(param) => vm.edit_clear(photo, epoch, param),
        Command::ResetAll => vm.edit_reset_all(photo, epoch),
        Command::BeforeAfter => vm.toggle_before_after(),
        Command::Crop => vm.toggle_crop(),
        Command::KeepRatio => vm.toggle_crop_ratio(),
    }
}
